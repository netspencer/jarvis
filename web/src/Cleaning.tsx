import { useEffect, useState } from 'react';
import { RoomMap } from './RoomMap';
import { ApiError, getVacuumStatus } from './api';
import type { RunCommand, VacuumStatus } from './types';

const stationLabels = {
  idle: 'Idle', washing_mop: 'Washing mop', drying_mop: 'Drying mop',
  emptying_dustbin: 'Emptying dustbin', unknown: 'Unknown',
};

interface Props {
  canControl: boolean;
  hasMap: boolean;
  runCommand: RunCommand;
  onUnauthorized: () => void;
}

export function Cleaning({ runCommand, onUnauthorized, canControl, hasMap }: Props) {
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
      timer = window.setTimeout(update, canControl ? 15000 : 4000);
    }
    void update();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [refresh, busy, onUnauthorized, canControl]);

  async function send(action: 'start' | 'pause' | 'dock') {
    setBusy(true);
    try {
      await runCommand('vacuum.command', { action });
    } finally {
      setBusy(false);
    }
  }

  const state = robot?.state;
  const [mapFailed, setMapFailed] = useState(false);
  const available = state && !['unavailable', 'unknown', 'error'].includes(state);
  const cleaning = state === 'cleaning';
  if (!canControl) {
    return (
      <section className="card" data-testid="cleaning-section">
        <RoomMap robot={robot} runCommand={runCommand} onUnauthorized={onUnauthorized}
          onRefresh={() => setRefresh(value => value + 1)}
          fallback={<div className="cleaning-panel">
        {hasMap && !mapFailed && (
          <img className="cleaning-map" alt="Saved floor plan from the T90S OMNI"
            src="/api/vacuum/map" onError={() => setMapFailed(true)} />
        )}
        <div className="cleaning-detail">
          <span className="cleaning-caption">ECOVACS · T90S OMNI</span>
          <h2>{state ? state.charAt(0).toUpperCase() + state.slice(1) : failed ? 'Status unavailable' : 'Checking vacuum…'}</h2>
          <dl aria-live="polite">
            <div><dt>Station</dt><dd>{robot?.station ? stationLabels[robot.station] : 'Unknown'}</dd></div>
            <div><dt>Battery</dt><dd>{robot?.battery == null ? 'Unknown' : robot.battery + '%'}</dd></div>
          </dl>
          <p className="muted">{robot?.observed_at
            ? 'Status at ' + new Date(robot.observed_at * 1000).toLocaleTimeString()
            : 'Waiting for a recent reading'}</p>
          <small>ECOVACS direct</small>
        </div>
        </div>} />
      </section>
    );
  }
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
