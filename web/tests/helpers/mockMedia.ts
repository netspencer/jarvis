export const MOCK_MEDIA_INIT_SCRIPT = () => {
  const win = window as unknown as {
    __JARVIS_TEST_AUDIO_TEXT?: string;
    MediaRecorder?: unknown;
  };
  win.__JARVIS_TEST_AUDIO_TEXT = 'Add milk to groceries';

  const fakeTrack = {
    kind: 'audio',
    stop: () => {},
  };
  const fakeStream = {
    getTracks: () => [fakeTrack],
    getAudioTracks: () => [fakeTrack],
  };

  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: {
      getUserMedia: async () => fakeStream,
    },
  });

  class MockMediaRecorder {
    static isTypeSupported(mime: string): boolean {
      return mime === 'audio/webm;codecs=opus' || mime === 'audio/webm';
    }

    mimeType: string;
    state: 'inactive' | 'recording' = 'inactive';
    ondataavailable: ((ev: { data: Blob }) => void) | null = null;
    onstop: (() => void) | null = null;
    onerror: ((ev: unknown) => void) | null = null;

    constructor(_stream: MediaStream, opts?: { mimeType?: string }) {
      this.mimeType = opts?.mimeType || 'audio/webm;codecs=opus';
    }

    start(_timeslice?: number): void {
      this.state = 'recording';
    }

    stop(): void {
      if (this.state === 'inactive') return;
      this.state = 'inactive';
      const spoken = win.__JARVIS_TEST_AUDIO_TEXT ?? 'Add milk to groceries';
      const blob = new Blob([`FAKE_TEXT:${spoken}`], { type: this.mimeType });
      this.ondataavailable?.({ data: blob });
      this.onstop?.();
    }
  }

  win.MediaRecorder = MockMediaRecorder;
};
