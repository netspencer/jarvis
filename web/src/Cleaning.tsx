import { useEffect, useState } from 'react';
import { ApiError, getVacuumStatus } from './api';
import type { RunCommand, VacuumStatus } from './types';

interface Props {
  runCommand: RunCommand;
  onUnauthorized: () => void;
}

export function Cleaning({ runCommand, onUnauthorized }: Props) {
  const [robot, setRobot] = useState<VacuumStatus | null>(null);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [refresh, setRefresh] = useState(0);

  useEffect(() => {
    if (busy) return;
    const controller = new AbortController();
    let timer: number;
    async function update() {
      try {
        const status = await getVacuumStatus(controller.signal);
        if (controller.signal.aborted) return;
        setRobot(status);
        setFailed(false);
      } catch (err) {
        if (controller.signal.aborted) return;
        if (err instanceof ApiError && err.status === 401) {
          onUnauthorized();
          return;
        }
        setRobot(null);
        setFailed(true);
      }
      timer = window.setTimeout(update, 15000);
    }
    void update();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [refresh, busy, onUnauthorized]);

  async function send(action: 'start' | 'pause' | 'dock') {
    setBusy(true);
    try {
      await runCommand('vacuum.command', { action });
    } finally {
      setBusy(false);
    }
  }

  const state = robot?.state;
  const available = state && !['unavailable', 'unknown', 'error'].includes(state);
  const cleaning = state === 'cleaning';
  return (
    <section className="card" data-testid="cleaning-section">
      <div className="section-header">
        <h2>Cleaning</h2>
        <button type="button" className="btn btn-secondary" disabled={busy}
          onClick={() => setRefresh(value => value + 1)}>Refresh</button>
      </div>
      <p role="status" className="vacuum-state">
        {state ? state.charAt(0).toUpperCase() + state.slice(1) : failed ? 'Status unavailable' : 'Checking vacuum…'}
        {robot?.battery != null && <span> · {robot.battery}% battery</span>}
      </p>
      <div className="vacuum-actions">
        <button type="button" className="btn btn-primary"
          disabled={busy || !available || state === 'returning'}
          onClick={() => void send(cleaning ? 'pause' : 'start')}>
          {cleaning ? 'Pause' : state === 'paused' ? 'Resume' : 'Clean whole home'}
        </button>
        <button type="button" className="btn btn-secondary"
          disabled={busy || !available || state === 'docked' || state === 'returning'}
          onClick={() => void send('dock')}>Return to dock</button>
      </div>
    </section>
  );
}
