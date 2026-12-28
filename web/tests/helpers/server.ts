import { execFile, spawn, type ChildProcess } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { expect, type Page } from '@playwright/test';

const execFileAsync = promisify(execFile);
const __dirname = path.dirname(fileURLToPath(import.meta.url));

interface PortFilePayload {
  control_addr: string;
  display_addr: string;
}

export interface IssuedCodeJson {
  id: string;
  code: string;
  device_name: string;
  role: string;
  expires_at: string;
}

export interface DeviceRecordJson {
  id: string;
  name: string;
  role: string;
  created_at: string;
  revoked_at: string | null;
}

export function resolveJarvisBinary(): string {
  if (process.env.JARVIS_BIN) {
    return process.env.JARVIS_BIN;
  }
  const debugBin = path.resolve(__dirname, '../../../target/debug/jarvis');
  if (fs.existsSync(debugBin)) {
    return debugBin;
  }
  const releaseBin = path.resolve(__dirname, '../../../target/release/jarvis');
  if (fs.existsSync(releaseBin)) {
    return releaseBin;
  }
  return debugBin;
}

async function sleep(ms: number): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, ms));
}

export class DisposableJarvisServer {
  readonly binPath: string;
  readonly tempDir: string;
  readonly dbPath: string;
  readonly portFilePath: string;
  controlAddr = '';
  displayAddr = '';
  private proc: ChildProcess | null = null;
  private logs: string[] = [];

  private constructor(binPath: string, tempDir: string) {
    this.binPath = binPath;
    this.tempDir = tempDir;
    this.dbPath = path.join(tempDir, 'jarvis-test.sqlite');
    this.portFilePath = path.join(tempDir, 'ports.json');
  }

  get controlUrl(): string {
    return `http://${this.controlAddr}`;
  }

  get displayUrl(): string {
    return `http://${this.displayAddr}`;
  }

  static async start(): Promise<DisposableJarvisServer> {
    const binPath = resolveJarvisBinary();
    if (!fs.existsSync(binPath)) {
      throw new Error(
        `Jarvis binary not found at ${binPath}. Build it first with \`cargo build\` or set JARVIS_BIN.`,
      );
    }

    const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'jarvis-e2e-'));
    const server = new DisposableJarvisServer(binPath, tempDir);
    await server.launch();
    return server;
  }

  private async launch(): Promise<void> {
    const args = [
      'serve',
      '--profile',
      'dev',
      '--control-addr',
      '127.0.0.1:0',
      '--display-addr',
      '127.0.0.1:0',
      '--data-dir',
      this.tempDir,
      '--db-path',
      this.dbPath,
      '--port-file',
      this.portFilePath,
    ];

    const child = spawn(this.binPath, args, {
      env: {
        ...process.env,
        RUST_LOG: 'jarvis=info',
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    this.proc = child;

    child.stdout?.on('data', (chunk: Buffer) => {
      this.logs.push(chunk.toString('utf8'));
    });
    child.stderr?.on('data', (chunk: Buffer) => {
      this.logs.push(chunk.toString('utf8'));
    });

    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      if (child.exitCode !== null) {
        throw new Error(
          `jarvis serve exited early (code ${child.exitCode}). Logs:\n${this.logs.join('')}`,
        );
      }
      if (fs.existsSync(this.portFilePath)) {
        try {
          const raw = fs.readFileSync(this.portFilePath, 'utf8');
          const parsed = JSON.parse(raw) as PortFilePayload;
          if (parsed.control_addr && parsed.display_addr) {
            this.controlAddr = parsed.control_addr;
            this.displayAddr = parsed.display_addr;
            break;
          }
        } catch {
          // Wait for atomic rename/write to finish.
        }
      }
      await sleep(50);
    }

    if (!this.controlAddr || !this.displayAddr) {
      await this.stop();
      throw new Error(
        `Timed out waiting for jarvis port file at ${this.portFilePath}. Logs:\n${this.logs.join('')}`,
      );
    }

    // Confirm both listeners respond to /health.
    const [ctrlHealth, dispHealth] = await Promise.all([
      fetch(`${this.controlUrl}/health`),
      fetch(`${this.displayUrl}/health`),
    ]);
    if (!ctrlHealth.ok || !dispHealth.ok) {
      await this.stop();
      throw new Error(
        `Health check failed: control=${ctrlHealth.status}, display=${dispHealth.status}`,
      );
    }
  }

  async issuePairCode(deviceName: string): Promise<IssuedCodeJson> {
    const { stdout } = await execFileAsync(this.binPath, [
      'admin',
      'pair-code',
      '--device-name',
      deviceName,
      '--db-path',
      this.dbPath,
      '--json',
    ]);
    return JSON.parse(stdout) as IssuedCodeJson;
  }

  async issueDisplayCode(deviceName: string): Promise<IssuedCodeJson> {
    const { stdout } = await execFileAsync(this.binPath, [
      'admin',
      'display-code',
      '--device-name',
      deviceName,
      '--db-path',
      this.dbPath,
      '--json',
    ]);
    return JSON.parse(stdout) as IssuedCodeJson;
  }

  async listDevices(): Promise<DeviceRecordJson[]> {
    const { stdout } = await execFileAsync(this.binPath, [
      'admin',
      'list-devices',
      '--db-path',
      this.dbPath,
      '--json',
    ]);
    return JSON.parse(stdout) as DeviceRecordJson[];
  }

  async revokeDevice(deviceId: string): Promise<void> {
    await execFileAsync(this.binPath, [
      'admin',
      'revoke-device',
      '--id',
      deviceId,
      '--db-path',
      this.dbPath,
    ]);
  }

  async stop(): Promise<void> {
    const proc = this.proc;
    this.proc = null;
    if (proc && proc.exitCode === null) {
      proc.kill('SIGTERM');
      await new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          if (proc.exitCode === null) {
            proc.kill('SIGKILL');
          }
          resolve();
        }, 3_000);
        proc.once('exit', () => {
          clearTimeout(timer);
          resolve();
        });
      });
    }
    try {
      fs.rmSync(this.tempDir, { recursive: true, force: true });
    } catch {
      // Ignore temp cleanup errors.
    }
  }
}

export async function pairControllerPage(
  page: Page,
  server: DisposableJarvisServer,
  deviceName: string,
): Promise<string> {
  const issued = await server.issuePairCode(deviceName);
  await page.goto(`${server.controlUrl}/control`);
  await expect(page.getByTestId('control-pair-screen')).toBeVisible();
  await page.getByTestId('pair-code-input').fill(issued.code);
  await page.getByTestId('pair-submit').click();
  await expect(page.getByTestId('control-app')).toBeVisible();
  await expect(page.getByTestId('ws-status')).toHaveText('Live');

  const status = await page.evaluate(async () => {
    const res = await fetch('/api/auth/status', { credentials: 'same-origin' });
    return (await res.json()) as { device_id: string };
  });
  return status.device_id;
}

export async function pairDisplayPage(
  page: Page,
  server: DisposableJarvisServer,
  deviceName: string,
): Promise<string> {
  const issued = await server.issueDisplayCode(deviceName);
  await page.goto(`${server.displayUrl}/display`);
  await expect(page.getByTestId('display-pair-screen')).toBeVisible();
  await page.getByTestId('display-code-input').fill(issued.code);
  await page.getByTestId('display-pair-submit').click();
  await expect(page.getByTestId('display-app')).toBeVisible();

  const status = await page.evaluate(async () => {
    const res = await fetch('/api/display/auth/status', { credentials: 'same-origin' });
    return (await res.json()) as { device_id: string };
  });
  return status.device_id;
}
