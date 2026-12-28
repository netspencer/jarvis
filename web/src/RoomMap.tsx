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
  const [frame, setFrame] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const [location, setLocation] = useState<string>();
  const plan = useRef<SVGSVGElement>(null);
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

  const track = robot?.tracking?.revision === layout?.revision ? robot?.tracking : undefined;
  const points = track?.points ?? [];
  const count = points.length;
  useEffect(() => {
    if (!playing) return;
    const timer = window.setInterval(() => setFrame(n => Math.min((n ?? 0) + 1, count - 1)), 90);
    return () => window.clearInterval(timer);
  }, [playing, count]);
  useEffect(() => {
    if (frame != null && frame >= count - 1) {
      setPlaying(false);
      setFrame(null);
    }
  }, [frame, count]);
  useLayoutEffect(() => {
    const pos = track?.robot;
    const shape = pos && layout?.rooms.find(room => {
      const path = plan.current?.querySelector<SVGPathElement>('[data-testid="room-path-' + room.id + '"]');
      return path?.isPointInFill(new DOMPoint(...pos));
    });
    setLocation(shape?.name);
  }, [layout, track]);
  if (!layout) return <>{fallback}</>;
  const visible = points.slice(0, (frame ?? count - 1) + 1);
  const route = visible.map(([x,y,connected],i) => (i && connected ? 'L' : 'M') + x + ' ' + y).join(' ');
  const position = frame == null ? track?.robot : visible.at(-1);
  const dock = track?.dock;
  const [left,top,width,height] = layout.viewBox.split(/\s+/).map(Number);
  const bounds = [left-8,top-8,width+16,height+16].join(' ');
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
          <h2 aria-live="polite" className={active ? 'vacuum-active' : ''}>{stateLabel}{location && active ? ' · ' + location : ''}</h2>
        </div>
        <span className="room-state">{robot?.battery != null && robot.battery + '% battery'}</span>
      </div>
      <div className="room-observation">
        {target && requested && <div>Last request · <strong>{target.name}</strong> at {requested.toLocaleTimeString([], {hour:'numeric',minute:'2-digit'})}</div>}
        {robot?.station && <div>Station · {robot.station.replaceAll('_', ' ')}</div>}
        <div className="muted">{reading ? 'Robot update · ' + new Date(reading * 1000).toLocaleTimeString() : 'Waiting for a fresh reading'}</div>
      </div>
      <div className="room-grid">
        <div className="route-view">
        <svg className="floor-plan" ref={plan} viewBox={bounds} aria-label="Select a room on the floor plan">
          {layout.rooms.map(room => <Zone key={room.id} room={room} targeted={highlight && room.id === target?.id} selected={selected === room.id} choose={() => choose(room.id)} />)}
          <g pointerEvents="none" className="trail">
            {route && <path className="trail-line" d={route} data-testid="vacuum-trail" />}
            {dock && <g transform={'translate(' + dock[0] + ' ' + dock[1] + ')'}>
              <title>Charging dock</title>
              <rect x="-5" y="-5" width="10" height="10" rx="2" fill="#193450" />
              <path className="charge-bolt" d="M1 -3.6L-2 0.4H0L-1 3.6L2 -0.5H0Z" />
            </g>}
            {position && <g transform={'translate(' + position[0] + ' ' + position[1] + ')'} data-testid="vacuum-position">
              <title>{frame == null ? 'Last robot position' : 'Route replay'}</title>
              <circle className="locator-halo" r="7" />
              <circle className="locator-body" r="4.3" />
              <circle className="locator-sensor" r="1.5" cy="-0.9" />
            </g>}
          </g>
        </svg>
        <div className="route-legend">
          {position && <span>{frame == null ? '● Robot' : '● Replay'}</span>}
          {dock && <span>ϟ Dock</span>}
          {count > 0 && <span>{visible.length} route points</span>}
        </div>
        {count > 1 && <div className="route-tools">
          <button type="button" className="btn btn-secondary" onClick={() => {
            if (frame == null) setFrame(0);
            setPlaying(p => !p);
          }}>{playing ? 'Pause replay' : frame == null ? 'Replay' : 'Play'}</button>
          <input type="range" min="0" max={count-1} value={frame ?? count-1} aria-label="Route point"
            onChange={e => {setPlaying(false); setFrame(e.target.valueAsNumber);}} />
          {frame != null && <button className="btn btn-secondary" type="button" onClick={() => {setPlaying(false);setFrame(null);}}>Latest</button>}
        </div>}
        </div>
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
