import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ApiError,
  DisplayWebSocket,
  enableDisplaySession,
  endDisplaySession,
  getDisplayAuthStatus,
  pairDisplay,
  requestTestCard,
} from './api';
import type {
  DisplayAuthStatus,
  DisplayCardType,
  DisplayGroceryItem,
  DisplayWsServerMessage,
  WsConnectionState,
} from './types';

interface PendingAck {
  command_id: string;
  presentation_session_id: string;
  revision: number;
}

function formatClock(date: Date): string {
  return date.toLocaleTimeString([], {
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  });
}

function formatCountdown(ms: number): string {
  const totalSec = Math.max(0, Math.ceil(ms / 1000));
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  return `${mins}:${String(secs).padStart(2, '0')}`;
}

export const Display: React.FC = () => {
  const [auth, setAuth] = useState<DisplayAuthStatus | null>(null);
  const [authLoading, setAuthLoading] = useState(true);
  const [revokedNotice, setRevokedNotice] = useState<string | null>(null);

  // Pairing form
  const [displayCode, setDisplayCode] = useState('');
  const [pairBusy, setPairBusy] = useState(false);
  const [pairError, setPairError] = useState<string | null>(null);

  // Presentation state — strictly blank by default on mount / reload
  const [wsState, setWsState] = useState<WsConnectionState>('disconnected');
  const [card, setCard] = useState<DisplayCardType>('blank');
  const [testLabel, setTestLabel] = useState<'A' | 'B'>('A');
  const [activeTestLabel, setActiveTestLabel] = useState<string>('A');
  const [testCardShown, setTestCardShown] = useState(false);
  const [clockNow, setClockNow] = useState<Date>(() => new Date());

  const [sessionId, setSessionId] = useState<string | null>(null);
  const [sessionExpiresAt, setSessionExpiresAt] = useState<string | null>(null);
  const [idleTimeoutSeconds, setIdleTimeoutSeconds] = useState<number>(120);
  const [remainingSessionMs, setRemainingSessionMs] = useState<number>(0);

  const [items, setItems] = useState<DisplayGroceryItem[]>([]);
  const [cardRevision, setCardRevision] = useState<number>(0);
  const [pendingAck, setPendingAck] = useState<PendingAck | null>(null);
  const [ackConfirmed, setAckConfirmed] = useState<boolean>(false);

  // Local Mac setup drawer
  const [setupOpen, setSetupOpen] = useState(false);
  const [actionBusy, setActionBusy] = useState(false);
  const [setupError, setSetupError] = useState<string | null>(null);
  const [lastBlankReason, setLastBlankReason] = useState<string | null>(null);

  // Refs for strict timer & WS safety
  const wsRef = useRef<DisplayWebSocket | null>(null);
  const cardRef = useRef<DisplayCardType>('blank');
  const sessionIdRef = useRef<string | null>(null);
  const cardRevisionRef = useRef<number>(0);
  const idleTimeoutSecRef = useRef<number>(120);
  const pendingCommandIdRef = useRef<string | null>(null);
  const ackSentForCommandRef = useRef<string | null>(null);

  const ackTimerRef = useRef<number | null>(null);
  const idleTimerRef = useRef<number | null>(null);
  const sessionTimerRef = useRef<number | null>(null);

  useEffect(() => {
    cardRef.current = card;
  }, [card]);

  useEffect(() => {
    sessionIdRef.current = sessionId;
  }, [sessionId]);

  useEffect(() => {
    cardRevisionRef.current = cardRevision;
  }, [cardRevision]);

  useEffect(() => {
    idleTimeoutSecRef.current = idleTimeoutSeconds;
  }, [idleTimeoutSeconds]);

  const clearCardTimers = useCallback(() => {
    if (ackTimerRef.current !== null) {
      window.clearTimeout(ackTimerRef.current);
      ackTimerRef.current = null;
    }
    if (idleTimerRef.current !== null) {
      window.clearTimeout(idleTimerRef.current);
      idleTimerRef.current = null;
    }
  }, []);

  const clearSessionTimer = useCallback(() => {
    if (sessionTimerRef.current !== null) {
      window.clearTimeout(sessionTimerRef.current);
      sessionTimerRef.current = null;
    }
  }, []);

  const blankImmediately = useCallback(
    (
      reason: string,
      notifyServerReason?: 'idle_timeout' | 'session_expired' | 'ack_timeout',
      clearSession = false,
    ) => {
      clearCardTimers();
      pendingCommandIdRef.current = null;
      ackSentForCommandRef.current = null;
      cardRef.current = 'blank';
      cardRevisionRef.current = 0;

      setPendingAck(null);
      setAckConfirmed(false);
      setCard('blank');
      setItems([]);
      setCardRevision(0);
      setLastBlankReason(reason);

      if (clearSession) {
        clearSessionTimer();
        sessionIdRef.current = null;
        setSessionId(null);
        setSessionExpiresAt(null);
        setRemainingSessionMs(0);
        setTestCardShown(false);
      }

      if (notifyServerReason) {
        wsRef.current?.send({
          type: 'client_blanked',
          reason: notifyServerReason,
        });
      }
    },
    [clearCardTimers, clearSessionTimer],
  );

  const armIdleTimer = useCallback(
    (seconds: number) => {
      if (idleTimerRef.current !== null) {
        window.clearTimeout(idleTimerRef.current);
      }
      const timeoutMs = Math.max(1_000, seconds * 1000);
      idleTimerRef.current = window.setTimeout(() => {
        if (cardRef.current === 'groceries') {
          blankImmediately('Idle timeout reached', 'idle_timeout', false);
        }
      }, timeoutMs);
    },
    [blankImmediately],
  );

  // Client-side session expiry timer (blanks even if server crashes)
  useEffect(() => {
    clearSessionTimer();
    if (!sessionExpiresAt) {
      setRemainingSessionMs(0);
      return;
    }
    const expiresMs = Date.parse(sessionExpiresAt);
    if (Number.isNaN(expiresMs)) {
      setRemainingSessionMs(0);
      return;
    }

    const updateRemaining = () => {
      const rem = expiresMs - Date.now();
      if (rem <= 0) {
        blankImmediately('Presentation session expired', 'session_expired', true);
      } else {
        setRemainingSessionMs(rem);
      }
    };

    updateRemaining();
    const delay = Math.max(0, expiresMs - Date.now());
    sessionTimerRef.current = window.setTimeout(() => {
      blankImmediately('Presentation session expired', 'session_expired', true);
    }, delay);

    const tick = window.setInterval(updateRemaining, 1_000);

    return () => {
      clearSessionTimer();
      window.clearInterval(tick);
    };
  }, [sessionExpiresAt, blankImmediately, clearSessionTimer]);

  // Live updating clock for Test Card
  useEffect(() => {
    if (card !== 'test') return;
    setClockNow(new Date());
    const id = window.setInterval(() => setClockNow(new Date()), 1_000);
    return () => window.clearInterval(id);
  }, [card]);

  // Send render_ack ONLY after React has committed the groceries card to DOM
  useEffect(() => {
    if (card !== 'groceries' || !pendingAck) return;
    if (ackSentForCommandRef.current === pendingAck.command_id) return;

    let sent = false;
    const sendAckOnce = () => {
      if (sent) return;
      if (
        cardRef.current !== 'groceries' ||
        pendingCommandIdRef.current !== pendingAck.command_id
      ) {
        return;
      }
      sent = true;
      ackSentForCommandRef.current = pendingAck.command_id;
      wsRef.current?.send({
        type: 'render_ack',
        command_id: pendingAck.command_id,
        presentation_session_id: pendingAck.presentation_session_id,
        revision: pendingAck.revision,
      });
    };

    const rafId = window.requestAnimationFrame(sendAckOnce);
    // Fallback in case background/headless tab throttles rAF
    const fallbackId = window.setTimeout(sendAckOnce, 50);

    return () => {
      window.cancelAnimationFrame(rafId);
      window.clearTimeout(fallbackId);
    };
  }, [card, pendingAck]);

  // Initial auth check
  useEffect(() => {
    let active = true;
    void getDisplayAuthStatus()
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
        });
      })
      .finally(() => {
        if (active) setAuthLoading(false);
      });
    return () => {
      active = false;
    };
  }, []);

  // Handle incoming Display WebSocket messages (strictly approved display content only)
  const handleWsMessage = useCallback(
    (msg: DisplayWsServerMessage) => {
      switch (msg.type) {
        case 'display_state': {
          sessionIdRef.current = msg.session_id;
          setSessionId(msg.session_id);
          setSessionExpiresAt(msg.session_expires_at);
          if (msg.idle_timeout_seconds > 0) {
            idleTimeoutSecRef.current = msg.idle_timeout_seconds;
            setIdleTimeoutSeconds(msg.idle_timeout_seconds);
          }
          // Always stay blank unless actively showing a card; never auto-restore groceries on reconnect
          if (msg.card === 'blank' && cardRef.current === 'groceries') {
            blankImmediately('Cleared by server', undefined, false);
          }
          break;
        }

        case 'show_groceries': {
          // Reject stale or mismatched presentation sessions
          if (
            sessionIdRef.current &&
            msg.presentation_session_id !== sessionIdRef.current
          ) {
            return;
          }
          sessionIdRef.current = msg.presentation_session_id;
          setSessionId(msg.presentation_session_id);

          clearCardTimers();
          const deadlineMs = msg.deadline_ms > 0 ? msg.deadline_ms : 3_000;
          const idleSec =
            msg.idle_timeout_seconds > 0
              ? msg.idle_timeout_seconds
              : idleTimeoutSecRef.current;

          idleTimeoutSecRef.current = idleSec;
          setIdleTimeoutSeconds(idleSec);

          pendingCommandIdRef.current = msg.command_id;
          ackSentForCommandRef.current = null;
          cardRef.current = 'groceries';
          cardRevisionRef.current = msg.revision;

          // Sanitize to ONLY approved grocery item fields (no extra properties/HTML)
          const approvedItems: DisplayGroceryItem[] = Array.isArray(msg.items)
            ? msg.items.map((item) => ({
                id: String(item.id),
                name: String(item.name),
                quantity: item.quantity ? String(item.quantity) : null,
                checked: Boolean(item.checked),
              }))
            : [];

          setSetupOpen(false);
          setLastBlankReason(null);
          setAckConfirmed(false);
          setItems(approvedItems);
          setCardRevision(msg.revision);
          setCard('groceries');
          setPendingAck({
            command_id: msg.command_id,
            presentation_session_id: msg.presentation_session_id,
            revision: msg.revision,
          });

          // Strict client-side ack confirmation timer (3s)
          ackTimerRef.current = window.setTimeout(() => {
            if (pendingCommandIdRef.current === msg.command_id) {
              blankImmediately(
                'Display acknowledgement timed out',
                'ack_timeout',
                false,
              );
            }
          }, deadlineMs);

          // Strict client-side idle timer (2m default)
          armIdleTimer(idleSec);
          break;
        }

        case 'ack_confirmed': {
          if (
            pendingCommandIdRef.current === msg.command_id &&
            sessionIdRef.current === msg.presentation_session_id
          ) {
            if (ackTimerRef.current !== null) {
              window.clearTimeout(ackTimerRef.current);
              ackTimerRef.current = null;
            }
            pendingCommandIdRef.current = null;
            setAckConfirmed(true);
          }
          break;
        }

        case 'update_groceries': {
          if (cardRef.current !== 'groceries') return;
          if (msg.presentation_session_id !== sessionIdRef.current) return;
          if (msg.revision < cardRevisionRef.current) return;

          const approvedItems: DisplayGroceryItem[] = Array.isArray(msg.items)
            ? msg.items.map((item) => ({
                id: String(item.id),
                name: String(item.name),
                quantity: item.quantity ? String(item.quantity) : null,
                checked: Boolean(item.checked),
              }))
            : [];

          cardRevisionRef.current = msg.revision;
          setCardRevision(msg.revision);
          setItems(approvedItems);
          // Reset client-side idle timer on committed updates
          armIdleTimer(idleTimeoutSecRef.current);
          break;
        }

        case 'blank': {
          const ended =
            msg.reason === 'session_expired' || msg.reason === 'session_ended';
          blankImmediately(`Blanked (${msg.reason})`, undefined, ended);
          break;
        }

        case 'revoked': {
          blankImmediately('Display revoked', undefined, true);
          setRevokedNotice('This display credential was revoked. Re-pair on the Mac.');
          setAuth({
            authenticated: false,
            device_id: null,
            device_name: null,
            role: null,
          });
          break;
        }

        case 'pong':
          break;
      }
    },
    [armIdleTimer, blankImmediately, clearCardTimers],
  );

  // Connect Display WS when authenticated; blank immediately on disconnect/error
  useEffect(() => {
    if (!auth?.authenticated) {
      wsRef.current?.close();
      wsRef.current = null;
      return;
    }

    const ws = new DisplayWebSocket({
      onMessage: handleWsMessage,
      onStateChange: (state) => setWsState(state),
      onDisconnect: () => {
        if (cardRef.current === 'groceries') {
          blankImmediately('Connection lost', undefined, false);
        }
      },
    });
    wsRef.current = ws;
    ws.connect();

    return () => {
      clearCardTimers();
      clearSessionTimer();
      ws.close();
      wsRef.current = null;
    };
  }, [auth?.authenticated, blankImmediately, clearCardTimers, clearSessionTimer, handleWsMessage]);

  // -------------------------------------------------------------------------
  // Local Mac Setup Actions
  // -------------------------------------------------------------------------

  const handlePairDisplay = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = displayCode.trim();
    if (!trimmed) {
      setPairError('Enter the display code generated on this Mac.');
      return;
    }
    setPairBusy(true);
    setPairError(null);
    setRevokedNotice(null);
    try {
      await pairDisplay(trimmed);
      const status = await getDisplayAuthStatus();
      setAuth(status);
      setDisplayCode('');
    } catch (err) {
      if (err instanceof ApiError && err.status === 429) {
        setPairError('Too many attempts. Please wait a minute.');
      } else if (err instanceof ApiError && err.status === 401) {
        setPairError('Invalid or expired display code.');
      } else {
        setPairError(err instanceof Error ? err.message : 'Display pairing failed.');
      }
    } finally {
      setPairBusy(false);
    }
  };

  const handleShowTestCard = async () => {
    setActionBusy(true);
    setSetupError(null);
    try {
      const res = await requestTestCard(testLabel);
      clearCardTimers();
      setItems([]);
      setActiveTestLabel(res?.label || testLabel);
      setCard('test');
      cardRef.current = 'test';
      setTestCardShown(true);
      setLastBlankReason(null);
    } catch (err) {
      setSetupError(err instanceof Error ? err.message : 'Could not start test card.');
    } finally {
      setActionBusy(false);
    }
  };

  const handleEnableSession = async () => {
    setActionBusy(true);
    setSetupError(null);
    try {
      const res = await enableDisplaySession(900, 120);
      sessionIdRef.current = res.session_id;
      idleTimeoutSecRef.current = res.idle_timeout_seconds;
      setSessionId(res.session_id);
      setSessionExpiresAt(res.expires_at);
      setIdleTimeoutSeconds(res.idle_timeout_seconds);
      // Clear test card back to blank and hide setup drawer so TV is clean & ready
      cardRef.current = 'blank';
      setCard('blank');
      setItems([]);
      setSetupOpen(false);
      setLastBlankReason(null);
    } catch (err) {
      setSetupError(
        err instanceof Error ? err.message : 'Could not enable presentation session.',
      );
    } finally {
      setActionBusy(false);
    }
  };

  const handleEndSession = async () => {
    setActionBusy(true);
    setSetupError(null);
    try {
      await endDisplaySession();
      blankImmediately('Session ended by user', undefined, true);
    } catch (err) {
      blankImmediately('Session ended locally', undefined, true);
      setSetupError(err instanceof Error ? err.message : 'Could not reach server, blanked locally.');
    } finally {
      setActionBusy(false);
    }
  };

  const openItems = useMemo(() => items.filter((item) => !item.checked), [items]);

  // -------------------------------------------------------------------------
  // Render: Loading & Unauthenticated Pairing Screen
  // -------------------------------------------------------------------------

  if (authLoading) {
    return (
      <main className="display-root display-centered">
        <p className="display-muted">Preparing presentation window…</p>
      </main>
    );
  }

  if (!auth?.authenticated) {
    return (
      <main className="display-root display-centered" data-testid="display-pair-screen">
        <div className="display-pair-card">
          <span className="display-badge">Mac Presentation Window</span>
          <h1>Connect Display</h1>
          <p className="display-muted">
            Pair this local Mac browser window once with a single-use display code. This
            window is read-only and stays blank until you start a session.
          </p>

          {revokedNotice && (
            <div className="alert alert-warn" role="alert" data-testid="display-revoked-notice">
              {revokedNotice}
            </div>
          )}

          <form onSubmit={handlePairDisplay} className="pair-form">
            <label className="field-label display-label" htmlFor="display-code-input">
              Display credential code
            </label>
            <input
              id="display-code-input"
              type="text"
              className="input input-dark input-code"
              placeholder="Paste single-use display code"
              autoComplete="one-time-code"
              autoCapitalize="none"
              spellCheck={false}
              value={displayCode}
              onChange={(e) => setDisplayCode(e.target.value)}
              disabled={pairBusy}
              data-testid="display-code-input"
            />
            {pairError && (
              <p className="field-error" role="alert" data-testid="display-pair-error">
                {pairError}
              </p>
            )}
            <button
              type="submit"
              className="btn btn-primary btn-lg btn-block"
              disabled={pairBusy}
              data-testid="display-pair-submit"
            >
              {pairBusy ? 'Connecting…' : 'Connect Display Window'}
            </button>
          </form>

          <p className="display-footnote">
            On this Mac, run:{' '}
            <code>jarvis admin display-code --device-name &quot;Mac Window&quot;</code>
          </p>
        </div>
      </main>
    );
  }

  // -------------------------------------------------------------------------
  // Render: Authenticated Presentation Window
  // -------------------------------------------------------------------------

  return (
    <div
      className="display-root"
      data-testid="display-app"
      data-card={card}
      data-session-active={sessionId ? 'true' : 'false'}
    >
      {/* Card Surface: Blank, Harmless Test Card, or Approved Live Groceries Card */}
      {card === 'blank' && (
        <main className="display-blank-surface" data-testid="display-blank-screen" aria-label="Blank presentation screen" />
      )}

      {card === 'test' && (
        <main className="display-test-surface" data-testid="display-test-card">
          <div className="test-card-eyebrow">AirPlay Window Test Card</div>
          <div className="test-card-letter" data-testid="test-card-label">
            {activeTestLabel}
          </div>
          <div className="test-card-clock" data-testid="test-card-clock">
            {formatClock(clockNow)}
          </div>
          <p className="test-card-caption">
            Confirm you see <strong>{activeTestLabel}</strong> and a ticking clock on the
            intended Apple TV — and nothing else from your Mac desktop.
          </p>
        </main>
      )}

      {card === 'groceries' && (
        <main
          className="display-groceries-surface"
          data-testid="display-groceries-card"
          data-ack-confirmed={ackConfirmed ? 'true' : 'false'}
        >
          <header className="tv-groceries-header">
            <h1 className="tv-title">Groceries</h1>
            <div className="tv-meta">
              <span className="tv-count" data-testid="display-groceries-count">
                {openItems.length === 1 ? '1 item' : `${openItems.length} items`}
              </span>
            </div>
          </header>

          {openItems.length === 0 ? (
            <div className="tv-empty" data-testid="display-groceries-empty">
              All items checked off!
            </div>
          ) : (
            <ul className="tv-groceries-grid" data-testid="display-groceries-list">
              {openItems.map((item) => (
                <li
                  key={item.id}
                  className="tv-grocery-card"
                  data-testid="display-grocery-item"
                >
                  <span className="tv-grocery-bullet" aria-hidden="true" />
                  <span className="tv-grocery-name">{item.name}</span>
                  {item.quantity && (
                    <span className="tv-grocery-qty">{item.quantity}</span>
                  )}
                </li>
              ))}
            </ul>
          )}
        </main>
      )}

      {/* Minimal Unobtrusive Local Mac Dock (bottom-right) */}
      <div className="display-dock">
        {sessionId && (
          <span className="dock-pill" data-testid="session-countdown">
            Session {formatCountdown(remainingSessionMs)}
          </span>
        )}
        <button
          type="button"
          className="dock-btn"
          onClick={() => setSetupOpen((v) => !v)}
          data-testid="setup-toggle-btn"
        >
          {setupOpen ? 'Hide Setup' : sessionId ? 'Session Controls' : 'AirPlay Setup'}
        </button>
      </div>

      {/* Built-in Family-Friendly AirPlay & Session Setup Drawer */}
      {setupOpen && (
        <aside className="setup-drawer" data-testid="setup-panel" aria-label="AirPlay and Session Setup">
          <div className="setup-header">
            <div>
              <h2>TV Presentation Setup</h2>
              <span className="setup-status-meta">
                {auth.device_name ?? 'Mac Window'} · WS {wsState}
                {sessionId ? ` · Active (${formatCountdown(remainingSessionMs)})` : ' · Standby'}
              </span>
            </div>
            <button
              type="button"
              className="btn btn-ghost btn-sm btn-dark-ghost"
              onClick={() => setSetupOpen(false)}
              data-testid="setup-close-btn"
            >
              Close
            </button>
          </div>

          {lastBlankReason && (
            <p className="setup-note" data-testid="last-blank-reason">
              Screen blanked: {lastBlankReason}
            </p>
          )}
          {setupError && (
            <p className="field-error" role="alert" data-testid="setup-error">
              {setupError}
            </p>
          )}

          <ol className="setup-steps">
            <li className="setup-step">
              <strong>1. Share only this window to your Apple TV</strong>
              <p>
                Open <em>Control Center</em> (top-right menu bar) → <em>Screen Mirroring</em>{' '}
                → pick your Apple TV → choose <strong>Share Only This Window</strong>.
              </p>
            </li>

            <li className="setup-step">
              <strong>2. Show a harmless Test Card</strong>
              <p>Pick a label to verify which TV is receiving this window.</p>
              <div className="setup-row">
                <div className="segmented" role="group" aria-label="Test card label">
                  <button
                    type="button"
                    className={`seg-btn ${testLabel === 'A' ? 'seg-btn-active' : ''}`}
                    onClick={() => setTestLabel('A')}
                    data-testid="test-label-a"
                  >
                    TV A
                  </button>
                  <button
                    type="button"
                    className={`seg-btn ${testLabel === 'B' ? 'seg-btn-active' : ''}`}
                    onClick={() => setTestLabel('B')}
                    data-testid="test-label-b"
                  >
                    TV B
                  </button>
                </div>
                <button
                  type="button"
                  className="btn btn-secondary btn-sm"
                  disabled={actionBusy}
                  onClick={() => void handleShowTestCard()}
                  data-testid="show-test-card-btn"
                >
                  Show Test Card
                </button>
              </div>
            </li>

            <li className="setup-step">
              <strong>3. Confirm Test Card &amp; start 15-minute session</strong>
              <p>
                Once you see the big letter and live clock on the right TV, enable phone
                presentations for 15 minutes (cards auto-blank after 2 minutes idle).
              </p>
              <button
                type="button"
                className="btn btn-primary btn-block"
                disabled={actionBusy}
                onClick={() => void handleEnableSession()}
                data-testid="enable-session-btn"
              >
                {actionBusy
                  ? 'Enabling…'
                  : testCardShown
                    ? 'Confirm Test Card & Enable 15-min Session'
                    : 'Confirm TV & Enable 15-min Session'}
              </button>
            </li>

            <li className="setup-step">
              <strong>4. End session before switching TVs</strong>
              <p>
                Always blank the window and stop Screen Mirroring before selecting a
                different Apple TV.
              </p>
              <button
                type="button"
                className="btn btn-danger btn-block"
                disabled={actionBusy || (!sessionId && card === 'blank')}
                onClick={() => void handleEndSession()}
                data-testid="end-session-btn"
              >
                End Session &amp; Blank Screen
              </button>
            </li>
          </ol>
        </aside>
      )}
    </div>
  );
};
