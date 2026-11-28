/**
 * Plays a stream louder than 100%, which a media element can't do on its own.
 * The caller keeps the element muted while this is audible, so nothing plays twice.
 */
export class VolumeBooster {
  private context: AudioContext | null = null;
  private gain: GainNode | null = null;
  private source: MediaStreamAudioSourceNode | null = null;
  private stream: MediaStream | null = null;

  /** `onStateChange` fires when the browser starts or suspends audio output. */
  constructor(private readonly onStateChange: () => void) {}

  /**
   * Returns false when boosted sound can't play yet (browsers wait for a click)
   * or at all, so the caller can fall back to the element at 100%.
   */
  play(stream: MediaStream, level: number): boolean {
    try {
      if (!this.context) {
        const context = new AudioContext();
        const gain = context.createGain();
        // A limiter, so boosted peaks get squeezed instead of clipping.
        const limiter = context.createDynamicsCompressor();
        limiter.threshold.value = -1;
        limiter.knee.value = 0;
        limiter.ratio.value = 20;
        limiter.attack.value = 0.003;
        limiter.release.value = 0.25;
        gain.connect(limiter).connect(context.destination);
        context.onstatechange = () => this.onStateChange();
        this.context = context;
        this.gain = gain;
      }
      if (this.context.state !== "running") {
        // Stays pending without a user gesture; the next click calls play() again.
        void this.context.resume().catch(() => undefined);
        return false;
      }
      if (this.stream !== stream) {
        this.stop();
        this.source = this.context.createMediaStreamSource(stream);
        this.source.connect(this.gain!);
        this.stream = stream;
      }
      this.gain!.gain.value = level;
      return true;
    } catch (err) {
      console.error("volume boost failed", err);
      this.stop();
      return false;
    }
  }

  stop(): void {
    this.source?.disconnect();
    this.source = null;
    this.stream = null;
  }

  close(): void {
    this.stop();
    if (this.context) {
      this.context.onstatechange = null;
      void this.context.close().catch(() => undefined);
    }
    this.context = null;
    this.gain = null;
  }
}
