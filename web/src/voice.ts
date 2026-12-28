import { newUuid } from './api';

export const MAX_RECORDING_MS = 20_000;
const TARGET_WAV_SAMPLE_RATE = 16_000;

const PREFERRED_MIME_TYPES = [
  'audio/webm;codecs=opus',
  'audio/mp4',
  'audio/ogg;codecs=opus',
  'audio/webm',
];

export function detectSupportedMimeType(): string | null {
  if (typeof MediaRecorder === 'undefined' || typeof MediaRecorder.isTypeSupported !== 'function') {
    return null;
  }
  for (const mime of PREFERRED_MIME_TYPES) {
    try {
      if (MediaRecorder.isTypeSupported(mime)) {
        return mime;
      }
    } catch {
      // Ignore unsupported mime check errors.
    }
  }
  return null;
}

/**
 * Downsamples mono Float32 PCM audio to 16 kHz (by default) and encodes a
 * standard 16-bit signed PCM RIFF/WAVE Blob for universal STT interoperability.
 */
export function encodeMonoWav(
  samples: Float32Array,
  inputSampleRate: number,
  targetSampleRate: number = TARGET_WAV_SAMPLE_RATE,
): Blob {
  const resampled = downsampleMono(samples, inputSampleRate, targetSampleRate);
  const dataBytes = resampled.length * 2;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);

  writeAscii(view, 0, 'RIFF');
  view.setUint32(4, 36 + dataBytes, true);
  writeAscii(view, 8, 'WAVE');
  writeAscii(view, 12, 'fmt ');
  view.setUint32(16, 16, true); // PCM fmt chunk length
  view.setUint16(20, 1, true); // PCM format
  view.setUint16(22, 1, true); // Mono
  view.setUint32(24, targetSampleRate, true);
  view.setUint32(28, targetSampleRate * 2, true); // Byte rate
  view.setUint16(32, 2, true); // Block align
  view.setUint16(34, 16, true); // Bits per sample
  writeAscii(view, 36, 'data');
  view.setUint32(40, dataBytes, true);

  let offset = 44;
  for (let i = 0; i < resampled.length; i += 1) {
    const clamped = Math.max(-1, Math.min(1, resampled[i]));
    view.setInt16(offset, clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff, true);
    offset += 2;
  }

  return new Blob([buffer], { type: 'audio/wav' });
}

function downsampleMono(
  samples: Float32Array,
  inputSampleRate: number,
  targetSampleRate: number,
): Float32Array {
  if (inputSampleRate <= targetSampleRate || samples.length === 0) {
    return samples;
  }
  const ratio = inputSampleRate / targetSampleRate;
  const outLength = Math.max(1, Math.round(samples.length / ratio));
  const out = new Float32Array(outLength);
  let offsetResult = 0;
  let offsetBuffer = 0;
  while (offsetResult < outLength) {
    const nextOffsetBuffer = Math.min(samples.length, Math.round((offsetResult + 1) * ratio));
    let accum = 0;
    let count = 0;
    for (let i = offsetBuffer; i < nextOffsetBuffer; i += 1) {
      accum += samples[i];
      count += 1;
    }
    out[offsetResult] = count > 0 ? accum / count : 0;
    offsetResult += 1;
    offsetBuffer = nextOffsetBuffer;
  }
  return out;
}

function writeAscii(view: DataView, offset: number, text: string): void {
  for (let i = 0; i < text.length; i += 1) {
    view.setUint8(offset + i, text.charCodeAt(i));
  }
}

export interface RecordedAudio {
  turnId: string;
  blob: Blob;
  mimeType: string;
  durationMs: number;
}

export interface VoiceRecorderEvents {
  onElapsedMs: (elapsedMs: number) => void;
  onAutoStop: (result: RecordedAudio) => void;
  onCanceled: (reason: string) => void;
  onError: (message: string) => void;
}

/**
 * Push-to-talk audio recorder with:
 * - User-gesture-only microphone request
 * - Pre-allocated turn_id before capture/upload
 * - 20-second strict capture cap
 * - MediaRecorder (WebM/MP4/OGG) with mono 16kHz WAV fallback
 * - Immediate abort & discard on Cancel, page hide, or window blur
 */
export class VoiceRecorder {
  private events: VoiceRecorderEvents;
  private stream: MediaStream | null = null;
  private mediaRecorder: MediaRecorder | null = null;
  private recordedChunks: Blob[] = [];
  private audioContext: AudioContext | null = null;
  private sourceNode: MediaStreamAudioSourceNode | null = null;
  private processorNode: ScriptProcessorNode | null = null;
  private pcmChunks: Float32Array[] = [];
  private pcmSampleRate = 48_000;
  private mimeType = 'audio/wav';
  private turnId: string | null = null;
  private startedAt = 0;
  private tickTimer: number | null = null;
  private maxCapTimer: number | null = null;
  private active = false;
  private finishing = false;
  private boundVisibilityHandler: (() => void) | null = null;
  private boundBlurHandler: (() => void) | null = null;

  constructor(events: VoiceRecorderEvents) {
    this.events = events;
  }

  get isRecording(): boolean {
    return this.active;
  }

  get currentTurnId(): string | null {
    return this.turnId;
  }

  /**
   * Must be invoked directly from a deliberate user gesture.
   * Pre-allocates and returns the turn_id synchronously once mic opens.
   */
  async start(preAllocatedTurnId?: string): Promise<string> {
    if (this.active) {
      return this.turnId ?? newUuid();
    }
    if (!navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') {
      throw new Error('Microphone capture is unavailable in this browser. Use text input below.');
    }

    const turnId = preAllocatedTurnId ?? newUuid();
    this.turnId = turnId;
    this.recordedChunks = [];
    this.pcmChunks = [];
    this.finishing = false;

    let stream: MediaStream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          channelCount: 1,
          echoCancellation: true,
          noiseSuppression: true,
        },
      });
    } catch (err) {
      // Retry with basic audio constraint before reporting permission error.
      if (err instanceof DOMException && (err.name === 'OverconstrainedError' || err.name === 'TypeError')) {
        stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      } else if (err instanceof DOMException && (err.name === 'NotAllowedError' || err.name === 'PermissionDeniedError')) {
        this.turnId = null;
        throw new Error('Microphone permission was denied. You can still type a request or edit the grocery list directly.');
      } else {
        this.turnId = null;
        throw new Error('Could not access the microphone. Check browser permissions or use text input.');
      }
    }

    this.stream = stream;
    this.startedAt = Date.now();
    this.active = true;

    const supportedMime = detectSupportedMimeType();
    if (supportedMime) {
      this.mimeType = supportedMime;
      const recorder = new MediaRecorder(stream, { mimeType: supportedMime });
      this.mediaRecorder = recorder;
      recorder.ondataavailable = (ev) => {
        if (this.active && ev.data && ev.data.size > 0) {
          this.recordedChunks.push(ev.data);
        }
      };
      recorder.onerror = () => {
        if (this.active) {
          this.cancel('Recording error occurred');
          this.events.onError('Recording failed. Please try again or use text input.');
        }
      };
      recorder.start(250);
    } else {
      // Interoperability fallback: capture mono Float32 PCM and encode 16kHz mono WAV.
      this.mimeType = 'audio/wav';
      const AudioCtx =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
      if (!AudioCtx) {
        this.cleanupMedia();
        this.active = false;
        this.turnId = null;
        throw new Error('This browser cannot record audio. Please use text input below.');
      }
      const ctx = new AudioCtx();
      this.audioContext = ctx;
      this.pcmSampleRate = ctx.sampleRate;
      const source = ctx.createMediaStreamSource(stream);
      const processor = ctx.createScriptProcessor(4096, 1, 1);
      this.sourceNode = source;
      this.processorNode = processor;
      processor.onaudioprocess = (ev) => {
        if (!this.active) return;
        const input = ev.inputBuffer.getChannelData(0);
        this.pcmChunks.push(new Float32Array(input));
      };
      source.connect(processor);
      processor.connect(ctx.destination);
    }

    this.attachSafetyListeners();
    this.events.onElapsedMs(0);

    this.tickTimer = window.setInterval(() => {
      if (!this.active) return;
      const elapsed = Math.min(MAX_RECORDING_MS, Date.now() - this.startedAt);
      this.events.onElapsedMs(elapsed);
    }, 100);

    this.maxCapTimer = window.setTimeout(() => {
      if (!this.active || this.finishing) return;
      void this.finish().then((result) => {
        if (result) {
          this.events.onAutoStop(result);
        }
      });
    }, MAX_RECORDING_MS);

    return turnId;
  }

  /**
   * Stops capture cleanly, builds the audio blob, releases hardware, and clears internal buffers.
   */
  async finish(): Promise<RecordedAudio | null> {
    if (!this.active || this.finishing) {
      return null;
    }
    this.finishing = true;
    const turnId = this.turnId ?? newUuid();
    const durationMs = Math.max(0, Date.now() - this.startedAt);

    this.clearTimers();
    this.detachSafetyListeners();

    try {
      if (this.mediaRecorder) {
        const recorder = this.mediaRecorder;
        const mimeType = recorder.mimeType || this.mimeType;
        const blob = await new Promise<Blob>((resolve) => {
          recorder.onstop = () => {
            const merged = new Blob(this.recordedChunks, { type: mimeType });
            this.recordedChunks = [];
            resolve(merged);
          };
          if (recorder.state !== 'inactive') {
            recorder.stop();
          } else {
            const merged = new Blob(this.recordedChunks, { type: mimeType });
            this.recordedChunks = [];
            resolve(merged);
          }
        });
        this.active = false;
        this.cleanupMedia();
        return { turnId, blob, mimeType, durationMs };
      }

      // WAV fallback path
      const totalLength = this.pcmChunks.reduce((acc, c) => acc + c.length, 0);
      const merged = new Float32Array(totalLength);
      let offset = 0;
      for (const chunk of this.pcmChunks) {
        merged.set(chunk, offset);
        offset += chunk.length;
        chunk.fill(0);
      }
      this.pcmChunks = [];
      const blob = encodeMonoWav(merged, this.pcmSampleRate, TARGET_WAV_SAMPLE_RATE);
      merged.fill(0);
      this.active = false;
      this.cleanupMedia();
      return { turnId, blob, mimeType: 'audio/wav', durationMs };
    } finally {
      this.finishing = false;
      this.turnId = null;
    }
  }

  /**
   * Immediately aborts capture, releases mic tracks, and discards unsent audio.
   */
  cancel(reason = 'Recording canceled'): void {
    const wasActive = this.active;
    this.active = false;
    this.finishing = false;
    this.clearTimers();
    this.detachSafetyListeners();

    if (this.mediaRecorder) {
      this.mediaRecorder.onstop = null;
      this.mediaRecorder.ondataavailable = null;
      try {
        if (this.mediaRecorder.state !== 'inactive') {
          this.mediaRecorder.stop();
        }
      } catch {
        // Ignore stop errors during cancel.
      }
    }

    this.recordedChunks = [];
    for (const chunk of this.pcmChunks) {
      chunk.fill(0);
    }
    this.pcmChunks = [];
    this.turnId = null;
    this.cleanupMedia();

    if (wasActive) {
      this.events.onCanceled(reason);
    }
  }

  private attachSafetyListeners(): void {
    this.boundVisibilityHandler = () => {
      if (document.hidden && this.active) {
        this.cancel('Page hidden — recording discarded');
      }
    };
    this.boundBlurHandler = () => {
      if (this.active) {
        this.cancel('Window lost focus — recording discarded');
      }
    };
    document.addEventListener('visibilitychange', this.boundVisibilityHandler);
    window.addEventListener('pagehide', this.boundVisibilityHandler);
    window.addEventListener('blur', this.boundBlurHandler);
  }

  private detachSafetyListeners(): void {
    if (this.boundVisibilityHandler) {
      document.removeEventListener('visibilitychange', this.boundVisibilityHandler);
      window.removeEventListener('pagehide', this.boundVisibilityHandler);
      this.boundVisibilityHandler = null;
    }
    if (this.boundBlurHandler) {
      window.removeEventListener('blur', this.boundBlurHandler);
      this.boundBlurHandler = null;
    }
  }

  private clearTimers(): void {
    if (this.tickTimer !== null) {
      window.clearInterval(this.tickTimer);
      this.tickTimer = null;
    }
    if (this.maxCapTimer !== null) {
      window.clearTimeout(this.maxCapTimer);
      this.maxCapTimer = null;
    }
  }

  private cleanupMedia(): void {
    if (this.processorNode) {
      try {
        this.processorNode.disconnect();
      } catch {
        // Ignore disconnect errors.
      }
      this.processorNode.onaudioprocess = null;
      this.processorNode = null;
    }
    if (this.sourceNode) {
      try {
        this.sourceNode.disconnect();
      } catch {
        // Ignore disconnect errors.
      }
      this.sourceNode = null;
    }
    if (this.audioContext) {
      void this.audioContext.close().catch(() => {});
      this.audioContext = null;
    }
    if (this.stream) {
      for (const track of this.stream.getTracks()) {
        try {
          track.stop();
        } catch {
          // Ignore track stop errors.
        }
      }
      this.stream = null;
    }
    this.mediaRecorder = null;
  }
}

// ---------------------------------------------------------------------------
// Local MP3 Playback Manager with Stop & Autoplay Handling
// ---------------------------------------------------------------------------

export type PlaybackState = 'idle' | 'loading' | 'playing' | 'autoplay_blocked' | 'ended' | 'error';

export class AudioPlaybackManager {
  private audio: HTMLAudioElement | null = null;
  private activeTurnId: string | null = null;
  private stoppedTurnIds = new Set<string>();
  private onStateChange: (state: PlaybackState, turnId: string | null) => void;

  constructor(onStateChange: (state: PlaybackState, turnId: string | null) => void) {
    this.onStateChange = onStateChange;
  }

  /**
   * Immediately halts any local audio playback and records the turn ID as stopped
   * so late-arriving chunks or responses for that turn never play.
   */
  stop(turnId?: string): void {
    if (turnId) {
      this.stoppedTurnIds.add(turnId);
    }
    if (this.activeTurnId) {
      this.stoppedTurnIds.add(this.activeTurnId);
    }
    this.activeTurnId = null;

    if (this.audio) {
      try {
        this.audio.pause();
        this.audio.currentTime = 0;
        this.audio.removeAttribute('src');
        this.audio.load();
      } catch {
        // Ignore teardown errors.
      }
      this.audio = null;
    }
    this.onStateChange('idle', null);
  }

  markTurnStopped(turnId: string): void {
    this.stoppedTurnIds.add(turnId);
    if (this.activeTurnId === turnId) {
      this.stop(turnId);
    }
  }

  isTurnStopped(turnId: string): boolean {
    return this.stoppedTurnIds.has(turnId);
  }

  async playTurn(turnId: string, audioUrl: string): Promise<void> {
    // Discard stale or canceled turns immediately.
    if (this.stoppedTurnIds.has(turnId)) {
      return;
    }

    // Stop any previous turn's audio cleanly without marking the new turn stopped.
    if (this.audio) {
      try {
        this.audio.pause();
        this.audio.currentTime = 0;
        this.audio.removeAttribute('src');
        this.audio.load();
      } catch {
        // Ignore teardown errors.
      }
      this.audio = null;
    }

    this.activeTurnId = turnId;
    this.onStateChange('loading', turnId);

    const el = new Audio();
    el.preload = 'auto';
    el.src = audioUrl;
    this.audio = el;

    el.onplaying = () => {
      if (this.activeTurnId === turnId && !this.stoppedTurnIds.has(turnId)) {
        this.onStateChange('playing', turnId);
      }
    };

    el.onended = () => {
      if (this.activeTurnId === turnId) {
        this.activeTurnId = null;
        this.onStateChange('ended', turnId);
      }
    };

    el.onerror = () => {
      if (this.activeTurnId === turnId && !this.stoppedTurnIds.has(turnId)) {
        this.activeTurnId = null;
        this.onStateChange('error', turnId);
      }
    };

    try {
      await el.play();
      // Check if stopped while awaiting play()
      if (this.activeTurnId !== turnId || this.stoppedTurnIds.has(turnId)) {
        el.pause();
        el.currentTime = 0;
        return;
      }
      this.onStateChange('playing', turnId);
    } catch (err) {
      if (this.activeTurnId !== turnId || this.stoppedTurnIds.has(turnId)) {
        return;
      }
      if (err instanceof DOMException && err.name === 'NotAllowedError') {
        this.onStateChange('autoplay_blocked', turnId);
      } else {
        this.onStateChange('autoplay_blocked', turnId);
      }
    }
  }

  dispose(): void {
    this.stop();
  }
}
