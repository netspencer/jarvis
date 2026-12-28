import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ApiError,
  ControllerWebSocket,
  getControllerAuthStatus,
  getSnapshot,
  logoutController,
  newUuid,
  pairController,
  sendCommand,
  stopTurn,
  submitAudioTurn,
  submitTextTurn,
} from './api';
import { DueRemindersBanner, RemindersSection } from './Reminders';
import type {
  ControllerAuthStatus,
  ControllerWsServerMessage,
  DisplayStatus,
  GroceryItem,
  OperationReceipt,
  ReminderItem,
  Snapshot,
  TurnResponse,
  WsConnectionState,
} from './types';
import {
  AudioPlaybackManager,
  MAX_RECORDING_MS,
  VoiceRecorder,
  type PlaybackState,
  type RecordedAudio,
} from './voice';

const DISCLOSURE_STORAGE_KEY = 'jarvis_voice_disclosure_v1';

const DEFAULT_DISPLAY: DisplayStatus = {
  status: 'unavailable',
  label: 'Set up AirPlay',
  session_id: null,
  session_expires_at: null,
  active_card: 'blank',
  card_revision: 0,
};

function readDisclosureAck(): boolean {
  try {
    return window.localStorage.getItem(DISCLOSURE_STORAGE_KEY) === '1';
  } catch {
    return false;
  }
}

function saveDisclosureAck(): void {
  try {
    window.localStorage.setItem(DISCLOSURE_STORAGE_KEY, '1');
  } catch {
    // Ignore storage failures in restricted contexts.
  }
}

function receiptTone(status: string): 'ok' | 'warn' | 'error' {
  if (status === 'ok') return 'ok';
  if (
    status === 'already_on_list' ||
    status === 'display_unavailable' ||
    status === 'display_unconfirmed' ||
    status === 'conflict'
  ) {
    return 'warn';
  }
  return 'error';
}

export const Control: React.FC = () => {
  const [auth, setAuth] = useState<ControllerAuthStatus | null>(null);
  const [authLoading, setAuthLoading] = useState(true);
  const [revokedNotice, setRevokedNotice] = useState<string | null>(null);

  // Pairing form
  const [pairCode, setPairCode] = useState('');
  const [pairBusy, setPairBusy] = useState(false);
  const [pairError, setPairError] = useState<string | null>(null);

  // Shared household state
  const [wsState, setWsState] = useState<WsConnectionState>('disconnected');
  const [groceries, setGroceries] = useState<GroceryItem[]>([]);
  const [reminders, setReminders] = useState<ReminderItem[]>([]);
  const [display, setDisplay] = useState<DisplayStatus>(DEFAULT_DISPLAY);
  const [lastReceipt, setLastReceipt] = useState<OperationReceipt | null>(null);
  const [revision, setRevision] = useState(0);
  const revisionRef = useRef(0);

  // Direct grocery form
  const [itemName, setItemName] = useState('');
  const [itemQty, setItemQty] = useState('');
  const [addingItem, setAddingItem] = useState(false);
  const [busyItemIds, setBusyItemIds] = useState<Set<string>>(new Set());
  const [busyReminderIds, setBusyReminderIds] = useState<Set<string>>(new Set());
  const [creatingReminder, setCreatingReminder] = useState(false);
  const [displayBusy, setDisplayBusy] = useState(false);
  const [undoBusy, setUndoBusy] = useState(false);
  const [sceneBusy, setSceneBusy] = useState(false);

  // Voice & text turn state
  const [disclosureAck, setDisclosureAck] = useState<boolean>(readDisclosureAck);
  const [showDisclosureInfo, setShowDisclosureInfo] = useState(false);
  const [textInput, setTextInput] = useState('');
  const [isRecording, setIsRecording] = useState(false);
  const [recordingMs, setRecordingMs] = useState(0);
  const [turnBusy, setTurnBusy] = useState(false);
  const [activeTurnId, setActiveTurnId] = useState<string | null>(null);
  const [lastTurn, setLastTurn] = useState<TurnResponse | null>(null);
  const [turnError, setTurnError] = useState<string | null>(null);
  const [playbackState, setPlaybackState] = useState<PlaybackState>('idle');

  const wsRef = useRef<ControllerWebSocket | null>(null);
  const recorderRef = useRef<VoiceRecorder | null>(null);
  const playbackRef = useRef<AudioPlaybackManager | null>(null);
  const activeTurnIdRef = useRef<string | null>(null);
  const abortControllerRef = useRef<AbortController | null>(null);
  const pointerDownAtRef = useRef<number | null>(null);

  const handleUnauthorized = useCallback((message?: string) => {
    wsRef.current?.close();
    wsRef.current = null;
    playbackRef.current?.stop();
    recorderRef.current?.cancel('Session ended');
    setAuth((prev) =>
      prev
        ? { ...prev, authenticated: false, device_id: null, device_name: null, role: null }
        : {
            authenticated: false,
            device_id: null,
            device_name: null,
            role: null,
            profile: 'dev',
            cloud_voice_enabled: false,
            home_scene_name: null,
          },
    );
    if (message) {
      setRevokedNotice(message);
    }
  }, []);

  const applySnapshot = useCallback((snap: Snapshot) => {
    revisionRef.current = snap.revision;
    setRevision(snap.revision);
    setGroceries(snap.groceries);
    setReminders(snap.reminders);
    setDisplay(snap.display);
    if (snap.last_receipt) {
      setLastReceipt((prev) => prev ?? snap.last_receipt);
    }
  }, []);

  const refreshSnapshot = useCallback(async () => {
    try {
      const snap = await getSnapshot();
      applySnapshot(snap);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        handleUnauthorized('Your device session has expired or been revoked. Please pair again.');
      }
    }
  }, [applySnapshot, handleUnauthorized]);

  // Initial auth check
  useEffect(() => {
    let active = true;
    void getControllerAuthStatus()
      .then((status) => {
        if (!active) return;
        setAuth(status);
      })
      .catch(() => {
        if (!active) return;
        setAuth({
          authenticated: false,
          device_id: null,
          device_name: null,
          role: null,
          profile: 'dev',
          cloud_voice_enabled: false,
          home_scene_name: null,
        });
      })
      .finally(() => {
        if (active) setAuthLoading(false);
      });
    return () => {
      active = false;
    };
  }, []);

  // Playback manager lifecycle
  useEffect(() => {
    const manager = new AudioPlaybackManager((state) => {
      setPlaybackState(state);
    });
    playbackRef.current = manager;
    return () => {
      manager.dispose();
      playbackRef.current = null;
    };
  }, []);

  // Handle incoming controller WebSocket updates
  const handleWsMessage = useCallback(
    (msg: ControllerWsServerMessage) => {
      switch (msg.type) {
        case 'snapshot':
          applySnapshot(msg.data);
          break;
        case 'groceries_updated': {
          // Discard stale revisions
          if (msg.revision <= revisionRef.current) {
            return;
          }
          // Detect revision gap and request authoritative snapshot
          if (revisionRef.current > 0 && msg.revision > revisionRef.current + 1) {
            wsRef.current?.send({ type: 'request_snapshot' });
          }
          revisionRef.current = msg.revision;
          setRevision(msg.revision);
          setGroceries(msg.groceries);
          break;
        }
        case 'reminders_updated':
          setReminders(msg.reminders);
          break;
        case 'display_status':
          setDisplay(msg.display);
          break;
        case 'revoked':
          handleUnauthorized('This device was revoked by the household admin. Pair again to reconnect.');
          break;
        case 'pong':
          break;
      }
    },
    [applySnapshot, handleUnauthorized],
  );

  // Connect WS & fetch initial snapshot when authenticated
  useEffect(() => {
    if (!auth?.authenticated) {
      wsRef.current?.close();
      wsRef.current = null;
      return;
    }

    void refreshSnapshot();

    const ws = new ControllerWebSocket({
      onMessage: handleWsMessage,
      onStateChange: (state) => setWsState(state),
    });
    wsRef.current = ws;
    ws.connect();

    return () => {
      ws.close();
      wsRef.current = null;
    };
  }, [auth?.authenticated, handleWsMessage, refreshSnapshot]);

  // Helper to process a finished turn response (from audio or text)
  const applyTurnResponse = useCallback(
    (turn: TurnResponse) => {
      const stoppedLocally = playbackRef.current?.isTurnStopped(turn.turn_id) ?? false;
      setLastTurn(turn);

      if (turn.receipts && turn.receipts.length > 0) {
        const withUndo = [...turn.receipts].reverse().find((r) => Boolean(r.undo_token));
        setLastReceipt(withUndo ?? turn.receipts[turn.receipts.length - 1]);
      }

      // Ensure local state is always synced after a turn
      if (wsState !== 'connected') {
        void refreshSnapshot();
      }

      if (
        !stoppedLocally &&
        turn.status !== 'canceled' &&
        turn.audio_available &&
        turn.audio_url
      ) {
        void playbackRef.current?.playTurn(turn.turn_id, turn.audio_url);
      }
    },
    [refreshSnapshot, wsState],
  );

  // Upload recorded audio blob
  const uploadRecordedAudio = useCallback(
    async (recorded: RecordedAudio) => {
      if (playbackRef.current?.isTurnStopped(recorded.turnId)) {
        setTurnBusy(false);
        setActiveTurnId(null);
        activeTurnIdRef.current = null;
        return;
      }

      if (recorded.blob.size === 0) {
        setTurnError('No audio was captured. Try speaking a bit longer or type below.');
        setTurnBusy(false);
        setActiveTurnId(null);
        activeTurnIdRef.current = null;
        return;
      }

      setTurnBusy(true);
      setTurnError(null);
      activeTurnIdRef.current = recorded.turnId;
      setActiveTurnId(recorded.turnId);

      const controller = new AbortController();
      abortControllerRef.current = controller;

      try {
        const res = await submitAudioTurn(
          recorded.turnId,
          recorded.blob,
          recorded.mimeType,
          controller.signal,
        );
        applyTurnResponse(res);
      } catch (err) {
        if (err instanceof DOMException && err.name === 'AbortError') {
          return;
        }
        if (err instanceof ApiError && err.status === 401) {
          handleUnauthorized('Session expired or revoked.');
          return;
        }
        const message =
          err instanceof Error
            ? err.message
            : 'Voice request failed. You can still edit the grocery list directly below.';
        setTurnError(message);
      } finally {
        if (abortControllerRef.current === controller) {
          abortControllerRef.current = null;
        }
        if (activeTurnIdRef.current === recorded.turnId) {
          activeTurnIdRef.current = null;
          setActiveTurnId(null);
        }
        setTurnBusy(false);
      }
    },
    [applyTurnResponse, handleUnauthorized],
  );

  // VoiceRecorder instance
  useEffect(() => {
    const recorder = new VoiceRecorder({
      onElapsedMs: (ms) => setRecordingMs(ms),
      onAutoStop: (recorded) => {
        setIsRecording(false);
        setRecordingMs(0);
        void uploadRecordedAudio(recorded);
      },
      onCanceled: (reason) => {
        setIsRecording(false);
        setRecordingMs(0);
        setActiveTurnId(null);
        activeTurnIdRef.current = null;
        setTurnError(reason);
      },
      onError: (msg) => {
        setIsRecording(false);
        setRecordingMs(0);
        setTurnError(msg);
      },
    });
    recorderRef.current = recorder;
    return () => {
      recorder.cancel('Component unmounted');
      recorderRef.current = null;
    };
  }, [uploadRecordedAudio]);

  // -------------------------------------------------------------------------
  // Auth handlers
  // -------------------------------------------------------------------------

  const handlePair = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = pairCode.trim();
    if (!trimmed) {
      setPairError('Enter the pairing code shown on the Mac.');
      return;
    }
    setPairBusy(true);
    setPairError(null);
    setRevokedNotice(null);
    try {
      await pairController(trimmed);
      const status = await getControllerAuthStatus();
      setAuth(status);
      setPairCode('');
    } catch (err) {
      if (err instanceof ApiError && err.status === 429) {
        setPairError('Too many pairing attempts. Please wait a minute and try again.');
      } else if (err instanceof ApiError && err.status === 401) {
        setPairError('Invalid or expired pairing code. Generate a fresh code on the Mac.');
      } else {
        setPairError(err instanceof Error ? err.message : 'Pairing failed.');
      }
    } finally {
      setPairBusy(false);
    }
  };

  const handleLogout = async () => {
    try {
      await logoutController();
    } catch {
      // Clear local state regardless.
    }
    handleUnauthorized();
  };

  // -------------------------------------------------------------------------
  // Direct Command Helpers (work locally even when cloud APIs fail)
  // -------------------------------------------------------------------------

  const runCommand = useCallback(
    async (
      operation: Parameters<typeof sendCommand>[0],
      args: Record<string, unknown>,
    ): Promise<OperationReceipt | null> => {
      try {
        const receipt = await sendCommand(operation, args);
        setLastReceipt(receipt);
        if (wsState !== 'connected') {
          void refreshSnapshot();
        }
        return receipt;
      } catch (err) {
        if (err instanceof ApiError && err.status === 401) {
          handleUnauthorized('This device session was revoked or expired.');
          return null;
        }
        setLastReceipt({
          receipt_id: newUuid(),
          request_id: newUuid(),
          operation,
          status: 'error',
          message: err instanceof Error ? err.message : 'Action failed.',
        });
        return null;
      }
    },
    [handleUnauthorized, refreshSnapshot, wsState],
  );

  const handleAddGrocery = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmedName = itemName.trim();
    if (!trimmedName) return;
    setAddingItem(true);
    const args: Record<string, unknown> = { name: trimmedName };
    if (itemQty.trim()) {
      args.quantity = itemQty.trim();
    }
    const receipt = await runCommand('groceries.add', args);
    setAddingItem(false);
    if (receipt && (receipt.status === 'ok' || receipt.status === 'already_on_list')) {
      setItemName('');
      setItemQty('');
    }
  };

  const handleSetChecked = async (item: GroceryItem, checked: boolean) => {
    setBusyItemIds((prev) => new Set(prev).add(item.id));
    await runCommand('groceries.set_checked', { id: item.id, checked });
    setBusyItemIds((prev) => {
      const next = new Set(prev);
      next.delete(item.id);
      return next;
    });
  };

  const handleUndo = async () => {
    const token = lastReceipt?.undo_token;
    if (!token) return;
    setUndoBusy(true);
    await runCommand('groceries.undo', {
      receipt_id: token.receipt_id,
      item_id: token.item_id,
      expected_updated_at: token.expected_updated_at,
    });
    setUndoBusy(false);
  };

  const handleShowDisplay = async () => {
    setDisplayBusy(true);
    await runCommand('display.show_groceries', {});
    setDisplayBusy(false);
  };

  const handleDismissDisplay = async () => {
    setDisplayBusy(true);
    await runCommand('display.dismiss', {});
    setDisplayBusy(false);
  };

  const handleCreateReminder = async (title: string, localDatetime: string): Promise<boolean> => {
    setCreatingReminder(true);
    const receipt = await runCommand('reminders.create', {
      title,
      local_datetime: localDatetime,
    });
    setCreatingReminder(false);
    return Boolean(receipt && receipt.status === 'ok');
  };

  const handleAckReminder = async (id: string) => {
    setBusyReminderIds((prev) => new Set(prev).add(id));
    await runCommand('reminders.acknowledge', { id });
    setBusyReminderIds((prev) => {
      const next = new Set(prev);
      next.delete(id);
      return next;
    });
  };

  const handleCancelReminder = async (id: string) => {
    setBusyReminderIds((prev) => new Set(prev).add(id));
    await runCommand('reminders.cancel', { id });
    setBusyReminderIds((prev) => {
      const next = new Set(prev);
      next.delete(id);
      return next;
    });
  };

  const handleActivateScene = async () => {
    if (!auth?.home_scene_name) return;
    setSceneBusy(true);
    await runCommand('home.activate_scene', { scene_name: auth.home_scene_name });
    setSceneBusy(false);
  };

  // -------------------------------------------------------------------------
  // Voice & Text Turn Handlers
  // -------------------------------------------------------------------------

  const startVoiceCapture = async () => {
    if (isRecording || turnBusy) return;
    if (!disclosureAck) {
      setShowDisclosureInfo(true);
      return;
    }

    // Stop any currently playing reply audio before starting a new turn.
    playbackRef.current?.stop();
    setTurnError(null);

    // Pre-allocate turn_id BEFORE capture/upload so Stop works even before upload arrives.
    const turnId = newUuid();
    activeTurnIdRef.current = turnId;
    setActiveTurnId(turnId);

    try {
      await recorderRef.current?.start(turnId);
      setIsRecording(true);
      setRecordingMs(0);
    } catch (err) {
      activeTurnIdRef.current = null;
      setActiveTurnId(null);
      setIsRecording(false);
      setTurnError(err instanceof Error ? err.message : 'Unable to start microphone.');
    }
  };

  const finishVoiceCapture = async () => {
    if (!recorderRef.current?.isRecording) return;
    setIsRecording(false);
    setRecordingMs(0);
    const recorded = await recorderRef.current.finish();
    if (recorded) {
      await uploadRecordedAudio(recorded);
    }
  };

  const cancelVoiceCapture = () => {
    pointerDownAtRef.current = null;
    recorderRef.current?.cancel('Recording canceled — audio discarded.');
  };

  const handleMicPointerDown = (e: React.PointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0 && e.pointerType === 'mouse') return;
    if (isRecording) {
      pointerDownAtRef.current = null;
      void finishVoiceCapture();
      return;
    }
    pointerDownAtRef.current = Date.now();
    void startVoiceCapture();
  };

  const handleMicPointerUp = () => {
    if (pointerDownAtRef.current === null) return;
    const heldMs = Date.now() - pointerDownAtRef.current;
    pointerDownAtRef.current = null;
    // Press-and-hold (> 350ms): release submits once automatically.
    // Quick tap (< 350ms): stays recording until user taps Send / mic button again.
    if (heldMs >= 350 && recorderRef.current?.isRecording) {
      void finishVoiceCapture();
    }
  };

  const handleMicPointerCancel = () => {
    pointerDownAtRef.current = null;
    if (recorderRef.current?.isRecording) {
      recorderRef.current.cancel('Touch interrupted — recording discarded.');
    }
  };

  const handleTextTurnSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = textInput.trim();
    if (!trimmed || turnBusy) return;

    playbackRef.current?.stop();
    setTurnError(null);
    setTurnBusy(true);

    const turnId = newUuid();
    activeTurnIdRef.current = turnId;
    setActiveTurnId(turnId);

    const controller = new AbortController();
    abortControllerRef.current = controller;

    try {
      const res = await submitTextTurn(turnId, trimmed, controller.signal);
      setTextInput('');
      applyTurnResponse(res);
    } catch (err) {
      if (err instanceof DOMException && err.name === 'AbortError') {
        return;
      }
      if (err instanceof ApiError && err.status === 401) {
        handleUnauthorized('Session expired or revoked.');
        return;
      }
      setTurnError(
        err instanceof Error
          ? err.message
          : 'Could not complete request. Direct list controls below still work.',
      );
    } finally {
      if (abortControllerRef.current === controller) {
        abortControllerRef.current = null;
      }
      if (activeTurnIdRef.current === turnId) {
        activeTurnIdRef.current = null;
        setActiveTurnId(null);
      }
      setTurnBusy(false);
    }
  };

  const handleStopTurn = async () => {
    const targetTurnId =
      activeTurnIdRef.current ??
      recorderRef.current?.currentTurnId ??
      lastTurn?.turn_id ??
      null;

    // 1. Immediately halt local playback FIRST before any network round-trip.
    playbackRef.current?.stop(targetTurnId ?? undefined);

    // 2. If currently capturing audio, discard immediately.
    if (recorderRef.current?.isRecording) {
      recorderRef.current.cancel('Stopped.');
    }

    // 3. Abort any in-flight upload fetch.
    if (abortControllerRef.current) {
      abortControllerRef.current.abort();
      abortControllerRef.current = null;
    }

    setTurnBusy(false);

    if (!targetTurnId) return;

    // 4. Notify server to cancel or pre-cancel this turn_id and reconcile any committed work.
    try {
      const res = await stopTurn(targetTurnId);
      setLastTurn((prev) =>
        prev && prev.turn_id === targetTurnId
          ? {
              ...prev,
              status: 'canceled',
              audio_available: false,
              audio_url: null,
              receipts: res.receipts.length > 0 ? res.receipts : prev.receipts,
            }
          : {
              turn_id: targetTurnId,
              status: 'canceled',
              transcript: null,
              response_text: 'Stopped.',
              receipts: res.receipts,
              audio_available: false,
              audio_url: null,
            },
      );
      if (res.receipts.length > 0) {
        const withUndo = [...res.receipts].reverse().find((r) => Boolean(r.undo_token));
        setLastReceipt(withUndo ?? res.receipts[res.receipts.length - 1]);
      }
      void refreshSnapshot();
    } catch {
      // Local playback is already stopped.
    } finally {
      if (activeTurnIdRef.current === targetTurnId) {
        activeTurnIdRef.current = null;
        setActiveTurnId(null);
      }
    }
  };

  const handleReplay = () => {
    if (!lastTurn?.audio_available || !lastTurn.audio_url) return;
    if (lastTurn.status === 'canceled') return;
    if (playbackRef.current?.isTurnStopped(lastTurn.turn_id)) return;
    void playbackRef.current?.playTurn(lastTurn.turn_id, lastTurn.audio_url);
  };

  const openItems = useMemo(() => groceries.filter((g) => !g.checked), [groceries]);
  const completedItems = useMemo(() => groceries.filter((g) => g.checked), [groceries]);

  const canStop =
    isRecording ||
    turnBusy ||
    playbackState === 'playing' ||
    playbackState === 'loading' ||
    Boolean(activeTurnId);

  const canReplay =
    Boolean(lastTurn?.audio_available && lastTurn.audio_url) &&
    lastTurn?.status !== 'canceled' &&
    !(lastTurn && playbackRef.current?.isTurnStopped(lastTurn.turn_id));

  // -------------------------------------------------------------------------
  // Loading / Pairing views
  // -------------------------------------------------------------------------

  if (authLoading) {
    return (
      <main className="page-shell page-centered">
        <div className="card pair-card">
          <h1>Jarvis</h1>
          <p className="muted">Checking device session…</p>
        </div>
      </main>
    );
  }

  if (!auth?.authenticated) {
    return (
      <main className="page-shell page-centered" data-testid="control-pair-screen">
        <div className="card pair-card">
          <div className="pair-badge">Family Computer</div>
          <h1>Pair This Device</h1>
          <p className="muted">
            Enter a single-use pairing code generated on your household Mac to control the
            shared grocery list, reminders, and TV display.
          </p>

          {revokedNotice && (
            <div className="alert alert-warn" role="alert" data-testid="revoked-notice">
              {revokedNotice}
            </div>
          )}

          <form onSubmit={handlePair} className="pair-form">
            <label className="field-label" htmlFor="pair-code-input">
              Pairing code
            </label>
            <input
              id="pair-code-input"
              type="text"
              className="input input-code"
              placeholder="Paste single-use code"
              autoComplete="one-time-code"
              autoCapitalize="none"
              spellCheck={false}
              value={pairCode}
              onChange={(e) => setPairCode(e.target.value)}
              disabled={pairBusy}
              data-testid="pair-code-input"
            />
            {pairError && (
              <p className="field-error" role="alert" data-testid="pair-error">
                {pairError}
              </p>
            )}
            <button
              type="submit"
              className="btn btn-primary btn-lg btn-block"
              disabled={pairBusy}
              data-testid="pair-submit"
            >
              {pairBusy ? 'Pairing…' : 'Pair Device'}
            </button>
          </form>

          <p className="help-footnote">
            On the Mac, run: <code>jarvis admin pair-code --device-name &quot;Phone&quot;</code>
          </p>
        </div>
      </main>
    );
  }

  // -------------------------------------------------------------------------
  // Authenticated Controller UI
  // -------------------------------------------------------------------------

  const recordingPct = Math.min(100, (recordingMs / MAX_RECORDING_MS) * 100);
  const recordingSec = (recordingMs / 1000).toFixed(1);

  return (
    <div className="page-shell" data-testid="control-app">
      <header className="top-bar">
        <div className="top-bar-brand">
          <h1>Jarvis</h1>
          <span className="pill pill-muted" data-testid="device-name">
            {auth.device_name ?? 'Controller'}
          </span>
          <span
            className={`ws-dot ws-dot-${wsState}`}
            title={`Connection: ${wsState}`}
            data-testid="ws-status"
          >
            {wsState === 'connected'
              ? 'Live'
              : wsState === 'connecting'
                ? 'Connecting…'
                : 'Offline'}
          </span>
        </div>
        <button
          type="button"
          className="btn btn-ghost btn-sm"
          onClick={handleLogout}
          data-testid="logout-btn"
        >
          Sign out
        </button>
      </header>

      <main className="control-main">
        {/* Display Availability & TV Controls */}
        <section className="card display-bar" data-testid="display-control-bar">
          <div className="display-bar-status">
            <span
              className={`status-indicator ${
                display.status === 'ready' ? 'status-ready' : 'status-unavailable'
              }`}
              data-testid="display-status-badge"
            >
              <span className="status-dot" aria-hidden="true" />
              {display.label}
            </span>
            {display.active_card === 'groceries' && (
              <span className="pill pill-ok" data-testid="display-active-card">
                Showing Groceries
              </span>
            )}
          </div>
          <div className="display-bar-actions">
            <button
              type="button"
              className="btn btn-primary btn-sm"
              disabled={displayBusy}
              onClick={handleShowDisplay}
              data-testid="show-display-btn"
            >
              Show on TV
            </button>
            <button
              type="button"
              className="btn btn-secondary btn-sm"
              disabled={displayBusy}
              onClick={handleDismissDisplay}
              data-testid="dismiss-display-btn"
            >
              Dismiss
            </button>
          </div>
        </section>

        {/* Due Reminders Banner (always prominent when any reminder is due) */}
        <DueRemindersBanner
          reminders={reminders}
          busyIds={busyReminderIds}
          onAcknowledge={handleAckReminder}
        />

        {/* Last Action Receipt + One-Tap Undo */}
        {lastReceipt && (
          <section
            className={`receipt-bar receipt-${receiptTone(lastReceipt.status)}`}
            role="status"
            aria-live="polite"
            data-testid="receipt-bar"
          >
            <div className="receipt-content">
              <span className="receipt-message" data-testid="receipt-message">
                {lastReceipt.message}
              </span>
            </div>
            {lastReceipt.undo_token && (
              <button
                type="button"
                className="btn btn-secondary btn-sm"
                disabled={undoBusy}
                onClick={handleUndo}
                data-testid="undo-btn"
              >
                {undoBusy ? 'Undoing…' : 'Undo'}
              </button>
            )}
          </section>
        )}

        {/* Voice & Text Assistant */}
        <section className="card assistant-card" data-testid="assistant-section">
          <div className="section-header">
            <h2>Ask Jarvis</h2>
            <button
              type="button"
              className="link-btn"
              onClick={() => setShowDisclosureInfo((v) => !v)}
              data-testid="voice-privacy-toggle"
            >
              Voice privacy
            </button>
          </div>

          {(!disclosureAck || showDisclosureInfo) && (
            <div className="disclosure-box" data-testid="voice-disclosure">
              <p>
                <strong>Cloud voice processing notice:</strong> When you use the microphone,
                your deliberate recording and spoken reply are sent to ElevenLabs for
                transcription and speech synthesis, and transcripts are sent to Anthropic to
                run household actions. Raw audio is not kept locally after transcription, and
                third-party provider retention is separate from local deletion. Direct grocery
                controls below always work locally even without cloud services.
              </p>
              {!disclosureAck && (
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  onClick={() => {
                    saveDisclosureAck();
                    setDisclosureAck(true);
                    setShowDisclosureInfo(false);
                  }}
                  data-testid="voice-disclosure-accept"
                >
                  I understand — enable microphone
                </button>
              )}
            </div>
          )}

          {/* Push-to-Talk Controls */}
          <div className="ptt-row">
            <button
              type="button"
              className={`btn ptt-btn ${isRecording ? 'ptt-btn-recording' : 'btn-primary'}`}
              disabled={turnBusy}
              onPointerDown={handleMicPointerDown}
              onPointerUp={handleMicPointerUp}
              onPointerCancel={handleMicPointerCancel}
              aria-pressed={isRecording}
              data-testid="mic-btn"
            >
              {isRecording ? 'Recording… Tap to Send' : 'Hold or Tap to Talk'}
            </button>

            {isRecording && (
              <div className="ptt-recording-controls">
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  onClick={() => void finishVoiceCapture()}
                  data-testid="mic-send-btn"
                >
                  Send
                </button>
                <button
                  type="button"
                  className="btn btn-ghost btn-sm"
                  onClick={cancelVoiceCapture}
                  data-testid="mic-cancel-btn"
                >
                  Cancel
                </button>
              </div>
            )}

            {canStop && (
              <button
                type="button"
                className="btn btn-danger"
                onClick={() => void handleStopTurn()}
                data-testid="turn-stop-btn"
              >
                Stop
              </button>
            )}
          </div>

          {isRecording && (
            <div className="recording-meter" data-testid="recording-timer">
              <div className="recording-meter-bar">
                <div
                  className="recording-meter-fill"
                  style={{ width: `${recordingPct}%` }}
                />
              </div>
              <span className="recording-meter-label">
                {recordingSec}s / {MAX_RECORDING_MS / 1000}s max
              </span>
            </div>
          )}

          {/* Text Input Fallback */}
          <form
            className="text-turn-form"
            onSubmit={handleTextTurnSubmit}
            data-testid="turn-text-form"
          >
            <input
              type="text"
              className="input"
              placeholder='Type instead: "Add coffee to groceries and show the list"'
              value={textInput}
              onChange={(e) => setTextInput(e.target.value)}
              disabled={turnBusy || isRecording}
              aria-label="Ask Jarvis by text"
              data-testid="turn-text-input"
            />
            <button
              type="submit"
              className="btn btn-secondary"
              disabled={turnBusy || isRecording || !textInput.trim()}
              data-testid="turn-text-submit"
            >
              {turnBusy ? 'Working…' : 'Send'}
            </button>
          </form>

          {turnError && (
            <div className="alert alert-error" role="alert" data-testid="turn-error">
              {turnError}
            </div>
          )}

          {/* Active / Last Turn Transcript & Reply */}
          {(turnBusy || lastTurn) && (
            <div className="turn-panel" data-testid="turn-panel">
              {turnBusy && (
                <p className="muted" data-testid="turn-working">
                  Processing your request…
                </p>
              )}
              {lastTurn && (
                <>
                  {lastTurn.transcript && (
                    <div className="turn-heard" data-testid="turn-transcript">
                      <span className="turn-label">Heard:</span> &ldquo;{lastTurn.transcript}&rdquo;
                    </div>
                  )}
                  <div className="turn-reply" data-testid="turn-response">
                    {lastTurn.response_text}
                  </div>
                  <div className="turn-footer">
                    <span className="pill pill-muted" data-testid="turn-status">
                      {lastTurn.status}
                    </span>
                    {canReplay && (
                      <div className="replay-group">
                        <button
                          type="button"
                          className="btn btn-secondary btn-sm"
                          onClick={handleReplay}
                          data-testid="turn-replay-btn"
                        >
                          {playbackState === 'playing' ? 'Playing…' : 'Replay Audio'}
                        </button>
                        {playbackState === 'autoplay_blocked' && (
                          <span className="autoplay-hint" data-testid="autoplay-hint">
                            Tap Replay to hear response
                          </span>
                        )}
                      </div>
                    )}
                  </div>
                </>
              )}
            </div>
          )}
        </section>

        {/* Shared Grocery List (always directly usable) */}
        <section className="card" data-testid="groceries-section">
          <div className="section-header">
            <h2>Shared Groceries</h2>
            <span className="pill pill-muted" data-testid="groceries-count">
              {openItems.length} open · rev {revision}
            </span>
          </div>

          <form
            className="add-grocery-form"
            onSubmit={handleAddGrocery}
            data-testid="grocery-add-form"
          >
            <input
              type="text"
              className="input"
              placeholder="Add item (e.g., Coffee)"
              value={itemName}
              onChange={(e) => setItemName(e.target.value)}
              disabled={addingItem}
              aria-label="Grocery item name"
              data-testid="grocery-name-input"
            />
            <input
              type="text"
              className="input input-qty"
              placeholder="Qty (optional)"
              value={itemQty}
              onChange={(e) => setItemQty(e.target.value)}
              disabled={addingItem}
              aria-label="Quantity"
              data-testid="grocery-qty-input"
            />
            <button
              type="submit"
              className="btn btn-primary"
              disabled={addingItem || !itemName.trim()}
              data-testid="grocery-add-btn"
            >
              {addingItem ? 'Adding…' : 'Add'}
            </button>
          </form>

          {openItems.length === 0 ? (
            <p className="empty-hint" data-testid="groceries-empty">
              The grocery list is empty. Add an item above or ask Jarvis.
            </p>
          ) : (
            <ul className="grocery-list" data-testid="groceries-open-list">
              {openItems.map((item) => {
                const busy = busyItemIds.has(item.id);
                return (
                  <li
                    key={item.id}
                    className="grocery-row"
                    data-testid="grocery-open-item"
                    data-item-id={item.id}
                  >
                    <button
                      type="button"
                      className="grocery-check-target"
                      disabled={busy}
                      onClick={() => void handleSetChecked(item, true)}
                      aria-label={`Check off ${item.name}`}
                      data-testid="grocery-check-btn"
                    >
                      <span className="checkbox-circle" aria-hidden="true" />
                      <span className="grocery-name">{item.name}</span>
                      {item.quantity && (
                        <span className="grocery-qty">{item.quantity}</span>
                      )}
                    </button>
                  </li>
                );
              })}
            </ul>
          )}

          {completedItems.length > 0 && (
            <div className="completed-section">
              <h3 className="subsection-title">Completed ({completedItems.length})</h3>
              <ul className="grocery-list grocery-list-completed" data-testid="groceries-completed-list">
                {completedItems.map((item) => {
                  const busy = busyItemIds.has(item.id);
                  return (
                    <li
                      key={item.id}
                      className="grocery-row grocery-row-completed"
                      data-testid="grocery-completed-item"
                      data-item-id={item.id}
                    >
                      <div className="grocery-completed-info">
                        <span className="grocery-name-done">{item.name}</span>
                        {item.quantity && (
                          <span className="grocery-qty">{item.quantity}</span>
                        )}
                      </div>
                      <button
                        type="button"
                        className="btn btn-ghost btn-sm"
                        disabled={busy}
                        onClick={() => void handleSetChecked(item, false)}
                        data-testid="grocery-restore-btn"
                      >
                        Restore
                      </button>
                    </li>
                  );
                })}
              </ul>
            </div>
          )}
        </section>

        {/* Optional Lighting Scene (U7 — only when configured) */}
        {auth.home_scene_name && (
          <section className="card home-card" data-testid="home-scene-section">
            <div className="section-header">
              <h2>Home Lighting</h2>
              <span className="pill pill-info">Configured</span>
            </div>
            <div className="home-scene-row">
              <p className="muted">
                Activate the approved household scene on your Home Assistant hub.
              </p>
              <button
                type="button"
                className="btn btn-primary"
                disabled={sceneBusy}
                onClick={() => void handleActivateScene()}
                data-testid="home-scene-btn"
              >
                {sceneBusy ? 'Activating…' : `Activate "${auth.home_scene_name}"`}
              </button>
            </div>
          </section>
        )}

        {/* Household Reminders (U6) */}
        <RemindersSection
          reminders={reminders}
          busyIds={busyReminderIds}
          creating={creatingReminder}
          onCreate={handleCreateReminder}
          onAcknowledge={(id) => void handleAckReminder(id)}
          onCancel={(id) => void handleCancelReminder(id)}
        />
      </main>
    </div>
  );
};
