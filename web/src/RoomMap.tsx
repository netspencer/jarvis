import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { ApiError, getVacuumRooms } from './api';
import type { RoomLayout, VacuumStatus, RunCommand } from './types';

interface Props {
  robot: VacuumStatus | null;
  runCommand: RunCommand;
  onUnauthorized: () => void;
  onRefresh: () => void;
  fallback: ReactNode;
}

// Keep labels inside irregular rooms, including L-shaped corridors.
function labelPoint(path: SVGPathElement) {
  const box = path.getBBox();
  const step = Math.max(box.width, box.height) / 24;
  let best = { x: box.x + box.width / 2, y: box.y + box.height / 2, score: -1 };
  if (step <= 0) return best;
  const contains = (x: number, y: number) => path.isPointInFill(new DOMPoint(x, y));
  for (let x = box.x + step / 2; x < box.x + box.width; x += step) {
    for (let y = box.y + step / 2; y < box.y + box.height; y += step) {
      if (!contains(x, y)) continue;
      let radius = step;
      while (radius < step * 13 && contains(x - radius, y) && contains(x + radius, y)
        && contains(x, y - radius) && contains(x, y + radius)) radius += step;
      const score = radius - Math.hypot(x - box.x - box.width / 2, y - box.y - box.height / 2) / 20;
      if (score > best.score) best = { x, y, score };
    }
  }
  return best;
}

function Zone({ room, selected, targeted, choose }: {
  room: RoomLayout['rooms'][number]; selected: boolean; targeted: boolean; choose: () => void;
}) {
  const shape = useRef<SVGPathElement>(null);
  const [point, setPoint] = useState<{x: number; y: number}>();
  useLayoutEffect(() => {
    if (shape.current) setPoint(labelPoint(shape.current));
  }, [room.path]);
  return (
    <g onClick={choose} className={targeted ? 'is-target' : selected ? 'is-room-selected' : ''}>
      <title>{room.name}</title>
      <path ref={shape} d={room.path} data-testid={'room-path-' + room.id} />
      {point && <g pointerEvents="none" transform={'translate(' + point.x + ' ' + point.y + ')'}>
        <circle r="7" />
        <text y="2.5" textAnchor="middle">{room.id}</text>
      </g>}
    </g>
  );
}

export function RoomMap({ robot, runCommand, onRefresh, onUnauthorized, fallback }: Props) {
  const [layout, setLayout] = useState<RoomLayout | null>(null);
  const [selected, setSelected] = useState<number>();
  const [sending, setSending] = useState(false);
  const [message, setMessage] = useState('');
  const [reload, setReload] = useState(0);
  const [waiting, setWaiting] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    getVacuumRooms(controller.signal).then(data => {
      if (!controller.signal.aborted) setLayout(data);
    }).catch(err => {
      if (controller.signal.aborted) return;
      setLayout(null);
      if (err instanceof ApiError && err.status === 401) onUnauthorized();
    });
    return () => controller.abort();
  }, [reload, onUnauthorized, robot?.observed_at]);
  const active = robot?.state === 'cleaning' || robot?.state === 'returning' || robot?.state === 'paused';
  useEffect(() => {
    if (active) {
      setWaiting(false);
      setMessage('');
      setSelected(undefined);
    }
  }, [active]);
  useEffect(() => {
    if (!waiting) return;
    const timer = window.setTimeout(() => setWaiting(false), 60000);
    return () => window.clearTimeout(timer);
  }, [waiting]);

  if (!layout) return <>{fallback}</>;
  const request = layout.last_request;
  const target = layout.rooms.find(room => room.id === request?.room_id);
  const reading = robot?.observed_at;
  const requested = request && new Date(request.requested_at);
  const age = requested && reading ? reading - requested.getTime() / 1000 : Infinity;
  const highlight = active && age >= 0 && age < 7200;
  const stateLabel = ({
    cleaning: 'Cleaning', returning: 'Returning to dock', paused: 'Paused', docked: 'Docked',
    idle: 'Idle', unavailable: 'Status unavailable', unknown: 'Checking status', error: 'Robot error'
  })[robot?.state ?? 'unavailable'];
  const chosen = layout.rooms.find(room => room.id === selected);
  const ready = robot?.state === 'idle' || robot?.state === 'docked';
  function choose(id: number) {
    if (sending || active) return;
    setSelected(id);
    if (!waiting) setMessage('');
  }
  async function clean() {
    if (!chosen || !layout || !ready || sending || waiting) return;
    setSending(true);
    setMessage('Checking the active map…');
    try {
      const receipt = await runCommand('vacuum.clean_room', { room_id: chosen.id, revision: layout.revision });
      setMessage(chosen.name + ' · ' + (receipt?.message ?? 'No confirmation. Check the robot before retrying.'));
      if (!receipt || ['uncertain', 'accepted_unconfirmed_state'].includes(receipt.status)) setWaiting(true);
      setReload(n => n + 1);
      setSelected(undefined);
      onRefresh();
    } finally {
      setSending(false);
    }
  }
  return (
    <>
      <div className="room-heading">
        <div><span className="cleaning-caption">ECOVACS · T90S OMNI</span>
          <h2 role="status" className={active ? 'vacuum-active' : ''}>{stateLabel}</h2>
        </div>
        <span className="room-state">{robot?.battery != null && robot.battery + '% battery'}</span>
      </div>
      <div className="room-observation">
        {target && requested && <div>Last request · <strong>{target.name}</strong> at {requested.toLocaleTimeString([], {hour:'numeric',minute:'2-digit'})}</div>}
        {robot?.station && <div>Station · {robot.station.replaceAll('_', ' ')}</div>}
        <div className="muted">{reading ? 'Robot update · ' + new Date(reading * 1000).toLocaleTimeString() : 'Waiting for a fresh reading'}</div>
      </div>
      <div className="room-grid">
        <svg className="floor-plan" viewBox={layout.viewBox} aria-label="Select a room on the floor plan">
          {layout.rooms.map(room => <Zone key={room.id} room={room} targeted={highlight && room.id === target?.id} selected={selected === room.id} choose={() => choose(room.id)} />)}
        </svg>
        <div className="room-choices">
          {layout.rooms.map(room => (
            <button key={room.id} type="button" disabled={sending || active} data-target={highlight && room.id === target?.id} aria-pressed={selected === room.id}
              onClick={() => choose(room.id)}><span>{room.id}</span>{room.name}</button>
          ))}
          <button type="button" className="btn btn-primary" disabled={!chosen || sending || waiting || !ready}
            onClick={() => void clean()}>
            {sending ? 'Sending…' : active ? stateLabel : waiting ? 'Waiting for vacuum' : !ready ? stateLabel : chosen ? 'Clean ' + chosen.name : 'Select a room'}
          </button>
          <small className="muted">{active ? (highlight ? 'Highlighted room is the requested target' : 'Robot activity reported by Ecovacs') : 'One pass · Current robot settings'}</small>
        </div>
      </div>
      {message && !active && <p role="status" className="muted room-result">{message}</p>}
    </>
  );
}
