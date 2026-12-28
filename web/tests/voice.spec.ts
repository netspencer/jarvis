import { expect, test } from '@playwright/test';
import { DisposableJarvisServer, pairControllerPage } from './helpers/server';

const MOCK_MEDIA_INIT_SCRIPT = () => {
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

test.describe('U4/U5: Voice Push-to-Talk, Disclosure, Stop, Replay & Typed Fallback', () => {
  let server: DisposableJarvisServer;

  test.beforeEach(async () => {
    server = await DisposableJarvisServer.start();
  });

  test.afterEach(async () => {
    await server.stop();
  });

  test('shows cloud voice disclosure, handles typed turn with unavailable display, and preserves direct list controls', async ({
    browser,
  }) => {
    const ctx = await browser.newContext();
    const page = await ctx.newPage();

    try {
      await pairControllerPage(page, server, 'Kitchen Phone');

      // Cloud voice processing disclosure is prominently displayed before first mic use
      const disclosure = page.getByTestId('voice-disclosure');
      await expect(disclosure).toBeVisible();
      await expect(disclosure).toContainText('ElevenLabs');
      await expect(disclosure).toContainText('Anthropic');

      // Typed compound request with no display connected -> saves coffee & explains display unavailable
      await page
        .getByTestId('turn-text-input')
        .fill('Add coffee to groceries and show the list');
      await page.getByTestId('turn-text-submit').click();

      await expect(page.getByTestId('turn-transcript')).toContainText(
        'Add coffee to groceries and show the list',
      );
      await expect(page.getByTestId('turn-response')).toContainText(/coffee/i);
      await expect(page.getByTestId('turn-response')).toContainText(/display|ready/i);
      await expect(page.getByTestId('groceries-open-list')).toContainText('Coffee');

      // Direct grocery controls continue working independently
      await page.getByTestId('grocery-name-input').fill('Bread');
      await page.getByTestId('grocery-add-btn').click();
      await expect(page.getByTestId('groceries-open-list')).toContainText('Bread');
    } finally {
      await ctx.close();
    }
  });

  test('push-to-talk cancel discards audio, voice request adds item with Replay MP3, and Stop cancels in-flight turn', async ({
    browser,
  }) => {
    const ctx = await browser.newContext();
    await ctx.addInitScript(MOCK_MEDIA_INIT_SCRIPT);
    const page = await ctx.newPage();

    try {
      await pairControllerPage(page, server, 'Voice Phone');

      // Accept cloud voice disclosure to enable microphone
      await expect(page.getByTestId('voice-disclosure')).toBeVisible();
      await page.getByTestId('voice-disclosure-accept').click();
      await expect(page.getByTestId('voice-disclosure')).toBeHidden();

      // 1. Cancel during capture must discard unsent audio without calling POST /api/turns
      let turnPostCount = 0;
      page.on('request', (req) => {
        if (req.method() === 'POST' && new URL(req.url()).pathname === '/api/turns') {
          turnPostCount += 1;
        }
      });

      await page.getByTestId('mic-btn').click();
      await expect(page.getByTestId('recording-timer')).toBeVisible();
      await page.getByTestId('mic-cancel-btn').click();
      await expect(page.getByTestId('recording-timer')).toBeHidden();
      expect(turnPostCount).toBe(0);

      // 2. Spoken request via push-to-talk -> FakeSttProvider -> adds Milk + produces Replay MP3
      await page.evaluate(() => {
        (window as unknown as { __JARVIS_TEST_AUDIO_TEXT: string }).__JARVIS_TEST_AUDIO_TEXT =
          'Add milk to groceries';
      });

      await page.getByTestId('mic-btn').click();
      await expect(page.getByTestId('recording-timer')).toBeVisible();
      await page.getByTestId('mic-send-btn').click();

      await expect(page.getByTestId('turn-transcript')).toContainText('Add milk to groceries');
      await expect(page.getByTestId('turn-response')).toContainText(/milk/i);
      await expect(page.getByTestId('groceries-open-list')).toContainText('Milk');

      // Verify Replay button is visible and fetches valid audio/mpeg bytes
      const replayBtn = page.getByTestId('turn-replay-btn');
      await expect(replayBtn).toBeVisible();
      const audioRespPromise = page.waitForResponse(
        (resp) =>
          /\/api\/turns\/[^/]+\/audio$/.test(new URL(resp.url()).pathname) &&
          resp.status() === 200,
      );
      await replayBtn.click();
      const audioResp = await audioRespPromise;
      expect(audioResp.headers()['content-type']).toContain('audio/mpeg');

      // 3. Stop during an in-flight upload cancels the pre-allocated turn_id before server executes it
      const uploadGate: { release?: () => void } = {};
      await page.route('**/api/turns', async (route) => {
        if (route.request().method() !== 'POST') {
          await route.continue();
          return;
        }
        // Hold the upload briefly so the user can press Stop while in-flight
        await new Promise<void>((resolve) => {
          uploadGate.release = resolve;
          setTimeout(resolve, 4_000);
        });
        await route.continue().catch(() => {});
      });

      await page.evaluate(() => {
        (window as unknown as { __JARVIS_TEST_AUDIO_TEXT: string }).__JARVIS_TEST_AUDIO_TEXT =
          'Add bananas to groceries';
      });

      const stopRespPromise = page.waitForResponse(
        (resp) =>
          resp.request().method() === 'POST' &&
          /\/api\/turns\/[^/]+\/stop$/.test(new URL(resp.url()).pathname),
      );

      await page.getByTestId('mic-btn').click();
      await expect(page.getByTestId('recording-timer')).toBeVisible();
      await page.getByTestId('mic-send-btn').click();

      // Press Stop while upload is in-flight
      await expect(page.getByTestId('turn-stop-btn')).toBeVisible();
      await page.getByTestId('turn-stop-btn').click();

      const stopResp = await stopRespPromise;
      expect(stopResp.status()).toBe(200);
      uploadGate.release?.();
      await page.unroute('**/api/turns');

      await expect(page.getByTestId('turn-status')).toHaveText('canceled');
      await expect(page.getByTestId('groceries-open-list')).not.toContainText('Bananas');
    } finally {
      await ctx.close();
    }
  });
});
