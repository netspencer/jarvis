import type {
  ControllerAuthStatus,
  ControllerWsClientMessage,
  ControllerWsServerMessage,
  DisplayAuthResponse,
  DisplayAuthStatus,
  DisplayWsClientMessage,
  DisplayWsServerMessage,
  EnableSessionResponse,
  OperationName,
  OperationReceipt,
  PairResponse,
  Snapshot,
  StopTurnResponse,
  TestCardResponse,
  TurnResponse,
  RoomLayout,
  SavedRoute,
  VacuumStatus,
  WsConnectionState,
} from './types';

export class ApiError extends Error {
  status: number;
  body: unknown;

  constructor(status: number, message: string, body?: unknown) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.body = body;
  }
}

export function newUuid(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  const bytes = new Uint8Array(16);
  if (typeof crypto !== 'undefined' && typeof crypto.getRandomValues === 'function') {
    crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < 16; i += 1) {
      bytes[i] = Math.floor(Math.random() * 256);
    }
  }
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

async function parseError(res: Response): Promise<ApiError> {
  let body: unknown = null;
  let message = `Request failed (${res.status})`;
  try {
    const text = await res.text();
    if (text) {
      try {
        body = JSON.parse(text);
        if (body && typeof body === 'object') {
          const record = body as Record<string, unknown>;
          if (typeof record.error === 'string' && record.error) {
            message = record.error;
          } else if (typeof record.message === 'string' && record.message) {
            message = record.message;
          }
        }
      } catch {
        message = text;
      }
    }
  } catch {
    // Ignore read failures on error bodies.
  }
  return new ApiError(res.status, message, body);
}

async function fetchJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    credentials: 'same-origin',
    ...init,
    headers: {
      Accept: 'application/json',
      ...(init?.headers ?? {}),
    },
  });
  if (!res.ok) {
    throw await parseError(res);
  }
  const text = await res.text();
  if (!text) {
    return undefined as T;
  }
  return JSON.parse(text) as T;
}

// ---------------------------------------------------------------------------
// Controller HTTP API (Port 8787)
// ---------------------------------------------------------------------------

export function getControllerAuthStatus(): Promise<ControllerAuthStatus> {
  return fetchJson<ControllerAuthStatus>('/api/auth/status');
}

export function pairController(code: string): Promise<PairResponse> {
  return fetchJson<PairResponse>('/api/auth/pair', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ code: code.trim() }),
  });
}

export async function logoutController(): Promise<void> {
  await fetchJson<unknown>('/api/auth/logout', { method: 'POST' });
}

export function getVacuumRooms(signal: AbortSignal): Promise<RoomLayout> {
  return fetchJson<RoomLayout>('/api/vacuum/rooms', { signal, cache: 'no-store' });
}

export function getRouteHistory(signal: AbortSignal): Promise<SavedRoute[]> {
  return fetchJson<SavedRoute[]>('/api/vacuum/history', { signal, cache: 'no-store' });
}

export function getVacuumStatus(signal: AbortSignal): Promise<VacuumStatus> {
  return fetchJson<VacuumStatus>('/api/vacuum', { signal, cache: 'no-store' });
}

export function getSnapshot(): Promise<Snapshot> {
  return fetchJson<Snapshot>('/api/snapshot');
}

export function sendCommand(
  operation: OperationName,
  args: Record<string, unknown>,
  requestId: string = newUuid(),
): Promise<OperationReceipt> {
  return fetchJson<OperationReceipt>('/api/commands', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      request_id: requestId,
      operation,
      args,
    }),
  });
}

export function submitTextTurn(
  turnId: string,
  text: string,
  signal?: AbortSignal,
): Promise<TurnResponse> {
  return fetchJson<TurnResponse>('/api/turns', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ turn_id: turnId, text }),
    signal,
  });
}

function extensionForMime(mimeType: string): string {
  const lower = mimeType.toLowerCase();
  if (lower.includes('wav')) return 'wav';
  if (lower.includes('mp4') || lower.includes('m4a')) return 'm4a';
  if (lower.includes('ogg')) return 'ogg';
  if (lower.includes('mpeg') || lower.includes('mp3')) return 'mp3';
  return 'webm';
}

export function submitAudioTurn(
  turnId: string,
  blob: Blob,
  mimeType: string,
  signal?: AbortSignal,
): Promise<TurnResponse> {
  const form = new FormData();
  form.append('turn_id', turnId);
  form.append('mime_type', mimeType);
  form.append('audio', blob, `recording.${extensionForMime(mimeType)}`);

  return fetchJson<TurnResponse>('/api/turns', {
    method: 'POST',
    body: form,
    signal,
  });
}

export function getTurn(turnId: string): Promise<TurnResponse> {
  return fetchJson<TurnResponse>(`/api/turns/${encodeURIComponent(turnId)}`);
}

export function stopTurn(turnId: string): Promise<StopTurnResponse> {
  return fetchJson<StopTurnResponse>(`/api/turns/${encodeURIComponent(turnId)}/stop`, {
    method: 'POST',
  });
}

// ---------------------------------------------------------------------------
// Display HTTP API (Port 8788)
// ---------------------------------------------------------------------------

export function getDisplayAuthStatus(): Promise<DisplayAuthStatus> {
  return fetchJson<DisplayAuthStatus>('/api/display/auth/status');
}

export function pairDisplay(code: string): Promise<DisplayAuthResponse> {
  return fetchJson<DisplayAuthResponse>('/api/display/auth', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ code: code.trim() }),
  });
}

export function requestTestCard(label: string): Promise<TestCardResponse> {
  return fetchJson<TestCardResponse>('/api/display/session/test-card', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ label }),
  });
}

export function enableDisplaySession(
  durationSeconds = 900,
  idleTimeoutSeconds = 120,
): Promise<EnableSessionResponse> {
  return fetchJson<EnableSessionResponse>('/api/display/session/enable', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      test_card_confirmed: true,
      duration_seconds: durationSeconds,
      idle_timeout_seconds: idleTimeoutSeconds,
    }),
  });
}

export async function endDisplaySession(): Promise<void> {
  await fetchJson<unknown>('/api/display/session/end', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({}),
  });
}

// ---------------------------------------------------------------------------
// WebSocket Managers
// ---------------------------------------------------------------------------

function buildWsUrl(path: string): string {
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${proto}//${window.location.host}${path}`;
}

export interface ManagedWsCallbacks<TServer> {
  onMessage: (msg: TServer) => void;
  onStateChange: (state: WsConnectionState) => void;
  onDisconnect?: () => void;
}

class ManagedWebSocket<TServer extends { type: string }, TClient extends { type: string }> {
  private path: string;
  private callbacks: ManagedWsCallbacks<TServer>;
  private ws: WebSocket | null = null;
  private closedByClient = false;
  private revoked = false;
  private reconnectAttempt = 0;
  private reconnectTimer: number | null = null;
  private pingTimer: number | null = null;

  constructor(path: string, callbacks: ManagedWsCallbacks<TServer>) {
    this.path = path;
    this.callbacks = callbacks;
  }

  connect(): void {
    this.closedByClient = false;
    this.revoked = false;
    this.openSocket();
  }

  send(msg: TClient): boolean {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(msg));
      return true;
    }
    return false;
  }

  close(): void {
    this.closedByClient = true;
    this.clearTimers();
    if (this.ws) {
      try {
        this.ws.close(1000, 'client closing');
      } catch {
        // Ignore close errors.
      }
      this.ws = null;
    }
  }

  private openSocket(): void {
    if (this.closedByClient || this.revoked) return;
    this.clearTimers();
    this.callbacks.onStateChange('connecting');

    const socket = new WebSocket(buildWsUrl(this.path));
    this.ws = socket;

    socket.onopen = () => {
      if (this.ws !== socket) return;
      this.reconnectAttempt = 0;
      this.callbacks.onStateChange('connected');
      this.pingTimer = window.setInterval(() => {
        if (this.ws === socket && socket.readyState === WebSocket.OPEN) {
          socket.send(JSON.stringify({ type: 'ping' }));
        }
      }, 25_000);
    };

    socket.onmessage = (event) => {
      if (this.ws !== socket || typeof event.data !== 'string') return;
      let parsed: TServer;
      try {
        parsed = JSON.parse(event.data) as TServer;
      } catch {
        return;
      }
      if (parsed.type === 'revoked') {
        this.revoked = true;
        this.clearTimers();
        this.callbacks.onStateChange('revoked');
      }
      this.callbacks.onMessage(parsed);
    };

    socket.onerror = () => {
      if (this.ws !== socket) return;
      this.callbacks.onDisconnect?.();
    };

    socket.onclose = () => {
      if (this.ws !== socket) return;
      this.ws = null;
      this.clearTimers();
      this.callbacks.onDisconnect?.();
      if (this.revoked) {
        this.callbacks.onStateChange('revoked');
        return;
      }
      if (this.closedByClient) {
        this.callbacks.onStateChange('disconnected');
        return;
      }
      this.callbacks.onStateChange('disconnected');
      const delayMs = Math.min(5_000, 500 * Math.pow(2, this.reconnectAttempt));
      this.reconnectAttempt += 1;
      this.reconnectTimer = window.setTimeout(() => this.openSocket(), delayMs);
    };
  }

  private clearTimers(): void {
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.pingTimer !== null) {
      window.clearInterval(this.pingTimer);
      this.pingTimer = null;
    }
  }
}

export class ControllerWebSocket extends ManagedWebSocket<
  ControllerWsServerMessage,
  ControllerWsClientMessage
> {
  constructor(callbacks: ManagedWsCallbacks<ControllerWsServerMessage>) {
    super('/ws', callbacks);
  }
}

export class DisplayWebSocket extends ManagedWebSocket<
  DisplayWsServerMessage,
  DisplayWsClientMessage
> {
  constructor(callbacks: ManagedWsCallbacks<DisplayWsServerMessage>) {
    super('/ws', callbacks);
  }
}
