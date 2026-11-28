/** WebRTC helpers shared by the host and viewer sides. */
import type { Optimize, Resolution, StreamSettings } from "./identity";

export const VIDEO_MAX_BITRATE = 8_000_000;
export const DEFAULT_ICE_SERVERS: RTCIceServer[] = [
  { urls: "stun:stun.cloudflare.com:3478" },
  { urls: "stun:stun.l.google.com:19302" }
];

let iceCache: RTCIceServer[] | null = null;

export async function fetchIceServers(roomId: string, force = false): Promise<RTCIceServer[]> {
  if (iceCache && !force) return iceCache;
  try {
    const url = new URL("/api/ice", window.location.href);
    url.searchParams.set("room", roomId);
    // Offers wait on this request, so a hung one must not stall the connection.
    const response = await fetch(url, { cache: "no-store", signal: AbortSignal.timeout(5000) });
    if (!response.ok) throw new Error(`ICE endpoint returned ${response.status}`);
    const body = (await response.json()) as { iceServers?: RTCIceServer[] };
    iceCache = body.iceServers?.length ? body.iceServers : DEFAULT_ICE_SERVERS;
  } catch {
    iceCache = DEFAULT_ICE_SERVERS;
  }
  return iceCache;
}

export function hasTurnServer(servers: RTCIceServer[]): boolean {
  return servers.some((server) => {
    const urls = Array.isArray(server.urls) ? server.urls : [server.urls];
    return urls.some((url) => url.startsWith("turn:") || url.startsWith("turns:"));
  });
}

/**
 * Screen content compresses much better with VP9/AV1 than VP8, and H264 keeps
 * hardware decoders busy on phones. Keep the browser's list, just reorder it.
 */
export function preferScreenCodecs(transceiver: RTCRtpTransceiver): void {
  try {
    const caps = RTCRtpSender.getCapabilities("video");
    if (!caps || typeof transceiver.setCodecPreferences !== "function") return;
    const order = ["video/VP9", "video/H264", "video/AV1", "video/VP8"];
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

export async function applyDegradation(sender: RTCRtpSender, mode: "motion" | "detail"): Promise<void> {
  try {
    const params = sender.getParameters();
    params.degradationPreference = mode === "motion" ? "maintain-framerate" : "maintain-resolution";
    await sender.setParameters(params);
  } catch {
    // Not supported here; contentHint is the fallback.
  }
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

/** Grabs the current frame as a small JPEG for the link preview. Returns null until video has data. */
export async function snapshotFrame(video: HTMLVideoElement, maxBytes: number): Promise<Blob | null> {
  if (video.readyState < 2 || video.videoWidth === 0) return null;
  const canvas = document.createElement("canvas");
  canvas.width = 640;
  canvas.height = 360;
  const ctx = canvas.getContext("2d");
  if (!ctx) return null;
  ctx.fillStyle = "#000";
  ctx.fillRect(0, 0, canvas.width, canvas.height);
  const scale = Math.min(canvas.width / video.videoWidth, canvas.height / video.videoHeight);
  const w = Math.round(video.videoWidth * scale);
  const h = Math.round(video.videoHeight * scale);
  ctx.drawImage(video, (canvas.width - w) / 2, (canvas.height - h) / 2, w, h);
  for (const quality of [0.6, 0.4, 0.25]) {
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/jpeg", quality));
    if (blob && blob.size <= maxBytes) return blob;
  }
  return null;
}
