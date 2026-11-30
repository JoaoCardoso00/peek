/** WebRTC helpers shared by the host and viewer sides. */
import type { Optimize, Resolution, StreamSettings } from "./identity";

export const VIDEO_MAX_BITRATE = 8_000_000;
export const DEFAULT_ICE_SERVERS: RTCIceServer[] = [
  { urls: "stun:stun.cloudflare.com:3478" },
  { urls: "stun:stun.l.google.com:19302" }
];

/** TURN credentials last two hours; reusing them this long leaves every new connection 90 minutes or more. */
const ICE_REUSE_MS = 30 * 60 * 1000;
let iceCache: { roomId: string; session?: string; at: number; servers: RTCIceServer[] } | null = null;
const icePending = new Map<string, Promise<RTCIceServer[]>>();

export interface IceRequest {
  /** Skips the saved credentials, for retrying after a connection failed. */
  fresh?: boolean;
  /** The live being joined. Credentials are counted per live, so another one's are not reused. */
  session?: string;
  /** The room token, sent by the streamer: it gets the relay and tells their traffic apart. */
  token?: string;
  /** A viewer's pass from the room, without which there is no relay. */
  pass?: string;
}

export function fetchIceServers(
  roomId: string,
  { fresh, session, token, pass }: IceRequest = {}
): Promise<RTCIceServer[]> {
  const usable =
    iceCache?.roomId === roomId && Date.now() - iceCache.at < ICE_REUSE_MS && (!session || iceCache.session === session);
  const kept = usable ? iceCache! : null;
  const saved = kept?.servers ?? null;
  if (saved && !fresh) return Promise.resolve(saved);
  // Viewers joining together share one request.
  const key = `${roomId} ${session ?? ""} ${pass ?? ""}`;
  let pending = icePending.get(key);
  if (!pending) {
    pending = requestIceServers(roomId, token, pass)
      .then((answer) => {
        const { servers } = answer;
        // Refused the relay for the same live: the credentials already held still work.
        if (kept && !hasTurnServer(servers) && answer.session !== undefined && answer.session === kept.session) {
          return kept.servers;
        }
        // STUN-only answers are never saved: the room may not be live yet.
        iceCache = hasTurnServer(servers) ? { roomId, session: answer.session, at: Date.now(), servers } : null;
        return servers;
      })
      .catch(() => saved ?? DEFAULT_ICE_SERVERS)
      .finally(() => icePending.delete(key));
    icePending.set(key, pending);
  }
  return pending;
}

async function requestIceServers(
  roomId: string,
  token?: string,
  pass?: string
): Promise<{ servers: RTCIceServer[]; session?: string }> {
  const url = new URL("/api/ice", window.location.href);
  url.searchParams.set("room", roomId);
  const proof: Record<string, string> = {};
  if (token) proof["x-peek-token"] = token;
  if (pass) proof["x-peek-pass"] = pass;
  // Offers wait on this request, so a hung one must not stall the connection.
  const response = await fetch(url, {
    cache: "no-store",
    headers: token || pass ? proof : undefined,
    signal: AbortSignal.timeout(5000)
  });
  if (!response.ok) throw new Error(`ICE endpoint returned ${response.status}`);
  const body = (await response.json()) as { iceServers?: RTCIceServer[]; session?: string };
  return { servers: body.iceServers?.length ? body.iceServers : DEFAULT_ICE_SERVERS, session: body.session };
}

export function hasTurnServer(servers: RTCIceServer[]): boolean {
  return servers.some((server) => {
    const urls = Array.isArray(server.urls) ? server.urls : [server.urls];
    return urls.some((url) => url.startsWith("turn:") || url.startsWith("turns:"));
  });
}

/** Opus is negotiated as 32 kbps mono unless the receiver asks for more. Shared game and video sound needs both channels. */
export function withStereoAudio(sdp: string): string {
  const wanted = [
    ["stereo", "1"],
    ["sprop-stereo", "1"],
    ["maxaveragebitrate", "160000"]
  ] as const;
  const payloads = [...sdp.matchAll(/^a=rtpmap:(\d+) opus\//gim)].map((match) => match[1]);
  return payloads.reduce<string>(
    (result, payload) =>
      result.replace(new RegExp(`^a=fmtp:${payload} .*$`, "m"), (line) =>
        wanted.reduce(
          (next, [key, value]) => (new RegExp(`[ ;]${key}=`).test(next) ? next : `${next};${key}=${value}`),
          line
        )
      ),
    sdp
  );
}

/** Upload shared by every connection: up to four get the full 8 Mbps, ten get 3.2 Mbps each. */
export const UPLOAD_BUDGET = 32_000_000;

export function bitratePerViewer(connections: number): number {
  return Math.min(VIDEO_MAX_BITRATE, Math.floor(UPLOAD_BUDGET / Math.max(1, connections)));
}

/**
 * Text compresses best with VP9. For motion, H264 takes far less encoding time per
 * viewer, which leaves more of the processor to the game. Keep the browser's list,
 * just reorder it.
 */
export function preferScreenCodecs(transceiver: RTCRtpTransceiver, mode: "motion" | "detail"): void {
  try {
    const caps = RTCRtpSender.getCapabilities("video");
    if (!caps || typeof transceiver.setCodecPreferences !== "function") return;
    const order =
      mode === "motion"
        ? ["video/H264", "video/VP9", "video/AV1", "video/VP8"]
        : ["video/VP9", "video/H264", "video/AV1", "video/VP8"];
    const rank = (codec: RTCRtpCodec) => {
      const index = order.indexOf(codec.mimeType);
      return index === -1 ? order.length : index;
    };
    const sorted = [...caps.codecs].sort((a, b) => rank(a) - rank(b));
    transceiver.setCodecPreferences(sorted);
  } catch {
    // Not supported here. The default order still works.
  }
}

/** Buffers ICE candidates that arrive before the remote description is set. */
export interface IceCandidateTarget {
  readonly remoteDescription: RTCSessionDescriptionInit | null;
  addIceCandidate(candidate?: RTCIceCandidateInit | null): Promise<void>;
}

export class CandidateQueue {
  private pending: RTCIceCandidateInit[] = [];
  private pc: IceCandidateTarget | null;

  constructor(pc?: IceCandidateTarget) {
    this.pc = pc ?? null;
  }

  /** Attach after an offer arrives. Candidates received before the offer stay queued. */
  attach(pc: IceCandidateTarget): void {
    this.pc = pc;
  }

  detach(clear = true): void {
    this.pc = null;
    if (clear) this.pending = [];
  }

  async add(candidate: RTCIceCandidateInit): Promise<void> {
    if (this.pc?.remoteDescription) {
      await this.pc.addIceCandidate(candidate).catch(() => undefined);
    } else {
      this.pending.push(candidate);
    }
  }

  async flush(): Promise<void> {
    if (!this.pc?.remoteDescription) return;
    const queued = this.pending;
    this.pending = [];
    for (const candidate of queued) {
      await this.pc.addIceCandidate(candidate).catch(() => undefined);
    }
  }
}

export function getDisplayMediaSupported(): boolean {
  return typeof navigator !== "undefined" && !!navigator.mediaDevices?.getDisplayMedia;
}

const RESOLUTIONS: Record<Exclude<Resolution, "source">, { width: number; height: number }> = {
  "720": { width: 1280, height: 720 },
  "1080": { width: 1920, height: 1080 }
};

/** Capture constraints for the video track. Omitting width/height clears them, which is how "source" works. */
export function videoConstraints(settings: StreamSettings): MediaTrackConstraints {
  const constraints: MediaTrackConstraints = { frameRate: { ideal: settings.fps, max: settings.fps } };
  if (settings.resolution !== "source") {
    const size = RESOLUTIONS[settings.resolution];
    constraints.width = { ideal: size.width };
    constraints.height = { ideal: size.height };
  }
  return constraints;
}

/** Resolves "auto": whole-screen captures are usually games; windows are usually apps with text. */
export function resolveOptimize(track: MediaStreamTrack, optimize: Optimize): "motion" | "detail" {
  if (optimize !== "auto") return optimize;
  const surface = (track.getSettings() as MediaTrackSettings & { displaySurface?: string }).displaySurface;
  return surface === "monitor" ? "motion" : "detail";
}

/**
 * contentHint is advisory (Chrome and Firefox use it, Safari ignores it).
 * degradationPreference on the sender is the explicit WebRTC control for
 * "keep frame rate" vs "keep resolution" when bandwidth runs short.
 */
export function applyContentHint(track: MediaStreamTrack, optimize: Optimize): void {
  track.contentHint = resolveOptimize(track, optimize);
}

const tuning = new WeakMap<RTCRtpSender, Promise<void>>();

/** Calls for one sender run in order: overlapping setParameters calls reject each other. */
export function tuneSender(sender: RTCRtpSender, mode: "motion" | "detail", maxBitrate: number): Promise<void> {
  const next = (tuning.get(sender) ?? Promise.resolve()).then(async () => {
    try {
      const params = sender.getParameters();
      params.degradationPreference = mode === "motion" ? "maintain-framerate" : "maintain-resolution";
      for (const encoding of params.encodings) encoding.maxBitrate = maxBitrate;
      await sender.setParameters(params);
    } catch {
      // Not supported here; contentHint is the fallback.
    }
  });
  tuning.set(sender, next);
  return next;
}

export async function captureScreen(settings: StreamSettings): Promise<MediaStream> {
  const constraints: DisplayMediaStreamOptions & Record<string, unknown> = {
    video: videoConstraints(settings),
    // Ask for audio unless a device supplies it; the picker lets the user opt in. The settings toggle mutes the track.
    audio: settings.audioDevice ? false : { echoCancellation: false, noiseSuppression: false, autoGainControl: false },
    // Chromium extras. Ignored elsewhere.
    selfBrowserSurface: "exclude",
    surfaceSwitching: "include",
    systemAudio: "include",
    // A shared window carries only that app's sound. System audio would include the
    // Discord call the viewers are on, so they would hear themselves back.
    windowAudio: "window",
    monitorTypeSurfaces: "include"
  };
  const stream = await navigator.mediaDevices.getDisplayMedia(constraints);
  const video = stream.getVideoTracks()[0];
  if (video) applyContentHint(video, settings.optimize);
  if (settings.audioDevice) {
    // Never fall back to the capture's sound: it may include the call the viewers are on.
    for (const track of stream.getAudioTracks()) {
      stream.removeTrack(track);
      track.stop();
    }
    const device = await captureAudioDevice(settings.audioDevice);
    if (device) stream.addTrack(device);
  }
  const audio = stream.getAudioTracks()[0];
  if (audio) audio.enabled = settings.audio;
  return stream;
}

/** What to tell the host when a capture fails. Null when they simply closed the picker. */
export function captureErrorMessage(err: unknown): string | null {
  const { name = "Error", message = String(err) } = (err ?? {}) as Partial<Error>;
  // The same name covers a cancelled picker and an operating system that blocks capture.
  if (name === "NotAllowedError" && !/system/i.test(message)) return null;
  const hint = /audio/i.test(message)
    ? " Compartilhe sem o áudio do sistema, compartilhe uma aba do navegador ou escolha outra Fonte de áudio."
    : "";
  return `Não foi possível iniciar a captura (${name}: ${message}).${hint}`;
}

/** Opens one input device without the voice processing browsers apply to microphones. Null if unavailable. */
export async function captureAudioDevice(deviceId: string): Promise<MediaStreamTrack | null> {
  try {
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: {
        deviceId: { exact: deviceId },
        echoCancellation: false,
        noiseSuppression: false,
        autoGainControl: false,
        channelCount: { ideal: 2 }
      }
    });
    return stream.getAudioTracks()[0] ?? null;
  } catch (err) {
    console.error("audio device failed", err);
    return null;
  }
}

export interface AudioInput {
  id: string;
  label: string;
}

/** Inputs the browser is willing to name. Empty until the user has granted audio access. */
export async function listAudioInputs(): Promise<AudioInput[]> {
  try {
    const devices = await navigator.mediaDevices.enumerateDevices();
    return devices
      .filter((d) => d.kind === "audioinput" && d.label)
      // Chromium's aliases follow whatever the system default is, usually the microphone.
      .filter((d) => d.deviceId && d.deviceId !== "default" && d.deviceId !== "communications")
      .map((d) => ({ id: d.deviceId, label: d.label }));
  } catch {
    return [];
  }
}

/** Triggers the permission prompt, then releases the input right away. */
export async function requestAudioAccess(): Promise<boolean> {
  try {
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    stream.getTracks().forEach((track) => track.stop());
    return true;
  } catch {
    return false;
  }
}

