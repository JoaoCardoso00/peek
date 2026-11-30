import { useCallback, useEffect, useRef, useState } from "react";
import { VolumeBooster } from "./boost";
import {
  getOrCreateViewerKey,
  getRememberedViewer,
  getVolume,
  rememberViewer,
  setVolume as persistVolume
} from "./identity";
import { noteRelayCandidate, routeFromStats, type Route, type Stats } from "./route";
import { CandidateQueue, fetchIceServers, hasTurnServer, withStereoAudio } from "./rtc";
import { Signal, signalUrl, type Frame } from "./signal";
import type { Viewer } from "./useHost";

export type ViewerStatus = "connecting" | "waiting" | "joining" | "live" | "ended" | "error";

const JOIN_TIMEOUT_MS = 12_000;
/** Wait before each automatic reconnect. Once they run out, the viewer gets a "Try again" button. */
const RETRY_DELAYS_MS = [0, 1_000, 2_000, 4_000, 8_000];
/** How often the route is read again: it can change while the connection stays up. */
const ROUTE_CHECK_MS = 2_000;

export function useViewer(roomId: string, videoRef: React.RefObject<HTMLVideoElement | null>, initialName: string) {
  const [status, setStatus] = useState<ViewerStatus>("connecting");
  const [hostName, setHostName] = useState("quem transmite");
  const [viewers, setViewers] = useState<Viewer[]>([]);
  const [you, setYou] = useState<string | null>(null);
  const [name, setNameState] = useState(initialName);
  const [remember, setRememberState] = useState(() => getRememberedViewer() !== null);
  const [route, setRoute] = useState<Route>("connecting");
  const [muted, setMuted] = useState(false);
  const [hasAudio, setHasAudio] = useState(false);
  const [volume, setVolumeState] = useState(1);
  const [error, setError] = useState<string | null>(null);

  const signalRef = useRef<Signal | null>(null);
  const pcRef = useRef<RTCPeerConnection | null>(null);
  const queueRef = useRef(new CandidateQueue());
  const iceRef = useRef<RTCIceServer[]>([]);
  const disconnectTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const joinTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const automaticRetries = useRef(0);
  const retryTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  /** Bumped on every closePeer so an offer still waiting on ICE config knows it was superseded. */
  const generation = useRef(0);
  const volumeRef = useRef(1);
  const nameRef = useRef(initialName);
  const sessionRef = useRef("");
  /** Proof for /api/ice that this page is connected to the room. */
  const passRef = useRef("");
  /** Addresses of the relay candidates the host announced. */
  const remoteRelays = useRef(new Set<string>());
  const routeTimer = useRef<ReturnType<typeof setInterval> | null>(null);
  /** What the viewer chose. The element is also muted while the booster plays instead of it. */
  const mutedRef = useRef(false);
  const boosterRef = useRef<VolumeBooster | null>(null);

  /** Routes sound through the element up to 100%, and through the booster above it. */
  const applyOutput = useCallback(() => {
    const video = videoRef.current;
    if (!video) return;
    const level = volumeRef.current;
    const stream = video.srcObject as MediaStream | null;
    if (!mutedRef.current && level > 1 && stream?.getAudioTracks().length) {
      boosterRef.current ??= new VolumeBooster(() => applyOutput());
      if (boosterRef.current.play(stream, level)) {
        video.muted = true;
        return;
      }
    }
    boosterRef.current?.stop();
    video.volume = Math.min(1, level);
    video.muted = mutedRef.current;
  }, [videoRef]);

  const closePeer = useCallback((clearCandidates = true) => {
    generation.current += 1;
    boosterRef.current?.stop();
    const pc = pcRef.current;
    if (pc) {
      pc.ontrack = null;
      pc.onicecandidate = null;
      pc.onconnectionstatechange = null;
      pc.close();
    }
    pcRef.current = null;
    queueRef.current.detach(clearCandidates);
    if (clearCandidates) remoteRelays.current.clear();
    if (routeTimer.current) clearInterval(routeTimer.current);
    routeTimer.current = null;
    setRoute("connecting");
    if (disconnectTimer.current) clearTimeout(disconnectTimer.current);
    disconnectTimer.current = null;
    if (joinTimer.current) clearTimeout(joinTimer.current);
    joinTimer.current = null;
    if (retryTimer.current) clearTimeout(retryTimer.current);
    retryTimer.current = null;
  }, []);

  /** Rejoin with a fresh connection id so the host sends a new offer. */
  const rejoin = useCallback((automatic = false) => {
    closePeer();
    const signal = signalRef.current;
    signal?.close();
    signalRef.current = null;

    if (automatic && automaticRetries.current >= RETRY_DELAYS_MS.length) {
      const hasTurn = hasTurnServer(iceRef.current);
      setError(
        hasTurn
          ? "Não foi possível estabelecer a conexão de vídeo. Confira a rede e tente de novo."
          : "Não houve conexão direta, e a retransmissão não está disponível neste Keep."
      );
      setStatus("error");
      return;
    }

    automaticRetries.current = automatic ? automaticRetries.current + 1 : 0;
    setError(null);
    setStatus("connecting");
    const delay = automatic ? RETRY_DELAYS_MS[automaticRetries.current - 1]! : 0;
    retryTimer.current = setTimeout(connect, delay);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [closePeer]);

  const attach = useCallback(
    (stream: MediaStream) => {
      const video = videoRef.current;
      // ontrack fires once per track. Reassigning srcObject aborts the pending play(),
      // which the fallback below would mistake for blocked autoplay and mute the video.
      if (!video || video.srcObject === stream) return;
      video.srcObject = stream;
      // The host always negotiates an audio sender. Only count it once data flows.
      const audioTrack = stream.getAudioTracks()[0];
      const syncAudio = () => setHasAudio(!!audioTrack && !audioTrack.muted);
      if (audioTrack) {
        audioTrack.addEventListener("mute", syncAudio);
        audioTrack.addEventListener("unmute", syncAudio);
      }
      syncAudio();
      boosterRef.current?.stop();
      mutedRef.current = false;
      video.volume = Math.min(1, volumeRef.current);
      video.muted = false;
      video.play().then(
        () => {
          setMuted(false);
          applyOutput();
        },
        () => {
          // Autoplay with sound was blocked. Play silently; the volume control unmutes.
          mutedRef.current = true;
          video.muted = true;
          setMuted(true);
          void video.play().catch(() => undefined);
        }
      );
    },
    [applyOutput, videoRef]
  );

  const acceptOffer = useCallback(
    async (sdp: RTCSessionDescriptionInit) => {
      const signal = signalRef.current;
      if (!signal) return;
      // Keep candidates that trickled in before the offer. Dropping these can make
      // a valid P2P path look like a network that requires TURN.
      closePeer(false);
      setStatus("joining");

      // Ask per offer: an early viewer may have fetched ICE config while the room was
      // still waiting. Saved TURN credentials are reused unless a connection just failed.
      const current = generation.current;
      const ice = await fetchIceServers(roomId, {
        fresh: automaticRetries.current > 0,
        session: sessionRef.current,
        pass: passRef.current
      });
      if (generation.current !== current) return;
      iceRef.current = ice;
      const pc = new RTCPeerConnection({ iceServers: ice });
      const queue = queueRef.current;
      queue.attach(pc);
      pcRef.current = pc;

      const checkRoute = async () => {
        if (pcRef.current !== pc) return;
        if (pc.connectionState !== "connected") return setRoute("connecting");
        const stats = await pc.getStats().catch(() => null);
        if (pcRef.current !== pc || pc.connectionState !== "connected") return;
        setRoute(stats ? routeFromStats(stats as unknown as Stats, ice, remoteRelays.current) : "unknown");
      };
      routeTimer.current = setInterval(() => void checkRoute(), ROUTE_CHECK_MS);

      pc.ontrack = (event) => {
        const stream = event.streams[0];
        if (stream) attach(stream);
      };
      pc.onicecandidate = (event) => {
        if (event.candidate) signal.send({ type: "signal", data: { candidate: event.candidate.toJSON() } });
      };
      pc.onconnectionstatechange = () => {
        void checkRoute();
        if (pc.connectionState === "connected") {
          if (disconnectTimer.current) clearTimeout(disconnectTimer.current);
          disconnectTimer.current = null;
          if (joinTimer.current) clearTimeout(joinTimer.current);
          joinTimer.current = null;
          automaticRetries.current = 0;
          setError(null);
          setStatus("live");
        } else if (pc.connectionState === "failed") {
          rejoin(true);
        } else if (pc.connectionState === "disconnected") {
          disconnectTimer.current = setTimeout(() => {
            if (pc.connectionState !== "connected") rejoin(true);
          }, 4000);
        }
      };
      joinTimer.current = setTimeout(() => {
        if (pcRef.current === pc && pc.connectionState !== "connected") rejoin(true);
      }, JOIN_TIMEOUT_MS);

      try {
        await pc.setRemoteDescription(sdp);
        await queue.flush();
        const answer = await pc.createAnswer();
        await pc
          .setLocalDescription({ type: "answer", sdp: withStereoAudio(answer.sdp ?? "") })
          // A browser that refuses the edited answer still gets mono sound.
          .catch(() => pc.setLocalDescription(answer));
        signal.send({ type: "signal", data: { sdp: pc.localDescription } });
      } catch (err) {
        console.error("answer failed", err);
        rejoin(true);
      }
    },
    [attach, closePeer, rejoin, roomId]
  );

  const handleFrame = useCallback(
    (frame: Frame) => {
      switch (frame.type) {
        case "state": {
          setHostName(String(frame.hostName));
          setViewers((frame.viewers as Viewer[]) ?? []);
          setYou(String(frame.you));
          sessionRef.current = frame.live ? String(frame.session ?? "") : "";
          passRef.current = String(frame.pass ?? "");
          if (frame.live) {
            setStatus((s) => (s === "live" || s === "joining" || s === "error" ? s : "joining"));
            // The host owes us an offer. If it never comes, reconnect instead of spinning forever.
            if (!pcRef.current && !joinTimer.current) {
              joinTimer.current = setTimeout(() => rejoin(true), JOIN_TIMEOUT_MS);
            }
          } else {
            closePeer();
            automaticRetries.current = 0;
            setStatus((s) => (s === "ended" ? s : "waiting"));
          }
          return;
        }
        case "viewers":
          setViewers((frame.viewers as Viewer[]) ?? []);
          return;
        case "signal": {
          const data = frame.data as { sdp?: RTCSessionDescriptionInit; candidate?: RTCIceCandidateInit };
          if (!data) return;
          if (data.sdp) {
            for (const line of data.sdp.sdp?.split(/\r?\n/) ?? []) {
              if (line.startsWith("a=candidate:")) noteRelayCandidate(line, remoteRelays.current);
            }
            void acceptOffer(data.sdp);
          } else if (data.candidate) {
            noteRelayCandidate(data.candidate.candidate ?? "", remoteRelays.current);
            void queueRef.current.add(data.candidate);
          }
          return;
        }
        case "ended":
          closePeer();
          automaticRetries.current = 0;
          if (videoRef.current) videoRef.current.srcObject = null;
          setStatus("ended");
          return;
        case "error":
          if (frame.code === "full") {
            setError(String(frame.message));
            setStatus("error");
            signalRef.current?.close();
          }
          return;
        default:
          return;
      }
    },
    [acceptOffer, closePeer, rejoin, videoRef]
  );

  const connect = useCallback(() => {
    const signal = new Signal({
      url: signalUrl(roomId, "viewer", nameRef.current || undefined, getOrCreateViewerKey()),
      onOpen: () => undefined,
      onFrame: handleFrame,
      onClose: () => {
        // Server restarts or hibernation hiccups: the media keeps flowing over WebRTC.
        // The reconnect gives us a new viewer id; the host offers again if needed.
      }
    });
    signalRef.current = signal;
    signal.connect();
  }, [handleFrame, roomId]);

  useEffect(() => {
    volumeRef.current = getVolume();
    setVolumeState(volumeRef.current);
    let cancelled = false;
    void fetchIceServers(roomId).then((ice) => {
      if (cancelled) return;
      iceRef.current = ice;
      connect();
    });
    return () => {
      cancelled = true;
      signalRef.current?.close();
      signalRef.current = null;
      closePeer();
    };
  }, [closePeer, connect]);

  const unmute = useCallback(() => {
    const video = videoRef.current;
    if (!video) return;
    mutedRef.current = false;
    applyOutput();
    void video.play().then(
      () => setMuted(false),
      () => {
        mutedRef.current = true;
      }
    );
  }, [applyOutput, videoRef]);

  // A saved boost can only start after the viewer interacts with the page.
  useEffect(() => {
    const retryBoost = () => {
      if (volumeRef.current > 1) applyOutput();
    };
    document.addEventListener("pointerdown", retryBoost);
    document.addEventListener("keydown", retryBoost);
    return () => {
      document.removeEventListener("pointerdown", retryBoost);
      document.removeEventListener("keydown", retryBoost);
      boosterRef.current?.close();
      boosterRef.current = null;
    };
  }, [applyOutput]);

  const setVolume = useCallback(
    (value: number) => {
      persistVolume(value);
      volumeRef.current = value;
      setVolumeState(value);
      if (value > 0 && mutedRef.current) unmute();
      else applyOutput();
    },
    [applyOutput, unmute]
  );

  const mute = useCallback(() => {
    mutedRef.current = true;
    setMuted(true);
    applyOutput();
  }, [applyOutput]);

  const setName = useCallback((value: string) => {
    const chosen = value.trim().slice(0, 32);
    if (chosen === nameRef.current) return;
    nameRef.current = chosen;
    setNameState(chosen);
    if (getRememberedViewer() !== null) rememberViewer(chosen);
    signalRef.current?.send({ type: "name", name: chosen });
  }, []);

  const setRemember = useCallback((keep: boolean) => {
    rememberViewer(keep ? nameRef.current : null);
    setRememberState(keep);
  }, []);

  const retry = useCallback(() => rejoin(false), [rejoin]);

  return {
    status,
    hostName,
    viewers,
    you,
    name,
    setName,
    remember,
    setRemember,
    route,
    muted,
    hasAudio,
    volume,
    setVolume,
    unmute,
    mute,
    error,
    retry
  };
}
