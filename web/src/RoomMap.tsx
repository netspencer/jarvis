import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { ApiError, getVacuumRooms } from './api';
import { useFloorModel } from './useFloorModel';
import { useRoute } from './useRoute';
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

function Zone({ room, selected, targeted, choose, upright }: {
  upright?: string;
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
      {point && <g pointerEvents="none" transform={'translate(' + point.x + ' ' + point.y + ') ' + (upright ?? '')}>
        <circle r="7" />
        <text y="2.5" textAnchor="middle">{room.id}</text>
      </g>}
    </g>
  );
}

export function RoomMap({ robot, runCommand, onRefresh, onUnauthorized, fallback }: Props) {
  const tap = useRef<{x:number;y:number} | null>(null);
  const [showTrail, setShowTrail] = useState(true);
  const marker = useRef<SVGGElement>(null);
  const last = useRef<{x:number;y:number;count:number;revision:string} | null>(null);
  const [location, setLocation] = useState<string>();
  const plan = useRef<SVGSVGElement>(null);
  const [layout, setLayout] = useState<RoomLayout | null>(null);
  const model = useFloorModel(layout, onUnauthorized);
  const {projection, viewer} = model;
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
  const playback = useRoute(layout?.revision, track, active, onUnauthorized);
  const { frame, playing, points, saved } = playback;
  const count = points.length;
  // Only animate between nearby measured samples on a continuous trace.
  useLayoutEffect(() => {
    const previous = last.current;
    const current = frame == null && active ? track?.robot : undefined;
    last.current = current && track ? {x:current[0], y:current[1], count, revision:track.revision} : null;
    if (!current || !previous || !marker.current || previous.revision !== track?.revision ||
      count <= previous.count || count-previous.count > 30 ||
      window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const segment = points.slice(previous.count);
    if (!segment.every(p => p[2]) || Math.hypot(previous.x-current[0], previous.y-current[1]) > 35) return;
    const samples = [[previous.x,previous.y], ...segment, current];
    if (samples.some(([x,y],i) => i && Math.hypot(x-samples[i-1][0],y-samples[i-1][1]) > 12)) return;
    marker.current.animate(samples.map(([x,y]) => ({transform:'translate('+x+'px,'+y+'px)'})), 950);
  }, [frame, track, count, active, points]);
  useEffect(() => {
    setSelected(undefined);
  }, [layout?.revision, frame != null]);
  useLayoutEffect(() => {
    const pos = track?.robot;
    const shape = pos && layout?.rooms.find(room => {
      const path = plan.current?.querySelector<SVGPathElement>('[data-testid="room-path-' + room.id + '"]');
      return path?.isPointInFill(new DOMPoint(...pos));
    });
    setLocation(shape ? (model.aliases[shape.id] ?? shape.name) : undefined);
  }, [layout, track, model.aliases]);
  if (!layout) return <>{fallback}</>;
  const rooms = layout.rooms.map(r => ({...r, name: model.aliases[r.id] ?? r.name}));
  const visible = points.slice(0, (frame ?? count - 1) + 1);
  const route = (active && showTrail) || frame != null
    ? visible.map(([x,y,connected],i) => (i && connected ? 'L' : 'M') + x + ' ' + y).join(' ') : '';
  const dock = track?.dock;
  const docked = robot?.state === 'docked';
  const position = frame == null ? (track?.robot ?? (docked ? dock : null)) : visible.at(-1);
  const [left,top,width,height] = layout.viewBox.split(/\s+/).map(Number);
  const bounds = [left-8,top-8,width+16,height+16].join(' ');
  const request = layout.last_request;
  const target = rooms.find(room => room.id === request?.room_id);
  const reading = robot?.observed_at;
  const requested = request && new Date(request.requested_at);
  const age = requested && reading ? reading - requested.getTime() / 1000 : Infinity;
  const highlight = frame == null && active && age >= 0 && age < 7200;
  const stateLabel = ({
    cleaning: 'Cleaning', returning: 'Returning to dock', paused: 'Paused', docked: 'Docked',
    idle: 'Idle', unavailable: 'Status unavailable', unknown: 'Checking status', error: 'Robot error'
  })[robot?.state ?? 'unavailable'];
  const chosen = rooms.find(room => room.id === selected);
  const ready = (robot?.state === 'idle' || docked) && robot.station !== 'washing_mop' && frame == null;
  function choose(id: number) {
    if (sending || active || waiting || frame != null) return;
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
      <div className={'room-grid' + (layout.has_model ? ' has-model' : '')}>
        <div className="route-view">
        {layout.has_model && <div className="model-tools">
          <button type="button" aria-pressed={!!projection} disabled={model.failed} onClick={() => model.setFlat(false)}>3D</button>
          <button type="button" aria-pressed={!projection} onClick={() => model.setFlat(true)}>Flat map</button>
          {projection && <>
            <button type="button" aria-label="Zoom out" onClick={() => viewer.current?.zoom(.8)}>−</button>
            <button type="button" aria-label="Zoom in" onClick={() => viewer.current?.zoom(1.25)}>+</button>
            <button type="button" onClick={() => viewer.current?.reset()}>Reset view</button>
          </>}
          {model.failed && <small>3D unavailable</small>}
        </div>}
        <div className={projection ? 'map-stage dimensional' : 'map-stage'}
          onPointerDownCapture={e => {
            tap.current = projection && e.isPrimary && e.button === 0 ? {x:e.clientX, y:e.clientY} : null;
          }}
          onPointerMoveCapture={e => {
            if (tap.current && Math.hypot(e.clientX-tap.current.x,e.clientY-tap.current.y)>6) tap.current=null;
          }}
          onPointerCancel={() => { tap.current=null; }}
          onPointerUpCapture={e => {
            if (!projection || !tap.current) return;
            tap.current=null;
            // Orbit controls capture the pointer. Resolve a stationary tap on the same
            // projected polygons as the flat map, including areas under furniture.
            for (const room of rooms) {
              const path = plan.current?.querySelector<SVGPathElement>('[data-testid="room-path-' + room.id + '"]');
              const matrix = path?.getScreenCTM();
              if (matrix && path?.isPointInFill(new DOMPoint(e.clientX,e.clientY).matrixTransform(matrix.inverse()))) {
                choose(room.id);
                break;
              }
            }
          }}>
        {layout.has_model && <canvas ref={model.canvas} aria-hidden="true" />}
        {frame != null && <div className="replay-label">Replay · {visible.length} / {count}</div>}
        <svg className="floor-plan" ref={plan} viewBox={projection ? undefined : bounds} aria-label="Select a room on the floor plan">
          <g className="floor-zones" transform={projection?.floor}>
          {projection && route && <g pointerEvents="none" className="trail"><path className="trail-line" d={route} data-testid="vacuum-trail" /></g>}
          {rooms.map(room => <Zone key={room.id} room={room} upright={projection?.upright} targeted={highlight && room.id === target?.id} selected={selected === room.id} choose={() => { if (!projection) choose(room.id); }} />)}
          <g pointerEvents="none" className="trail">
            {!projection && route && <path className="trail-line" d={route} data-testid="vacuum-trail" />}
            {dock && <g transform={'translate(' + dock[0] + ' ' + dock[1] + ') ' + (projection?.upright ?? '')}>
              <title>Charging dock</title>
              <rect x="-5" y="-5" width="10" height="10" rx="2" fill="#193450" />
              <path className="charge-bolt" d="M1 -3.6L-2 0.4H0L-1 3.6L2 -0.5H0Z" />
            </g>}
            {position && <g ref={marker} transform={'translate(' + position[0] + ' ' + position[1] + ')'} data-testid="vacuum-position">
              <g transform={projection?.upright}>
              <title>{frame == null ? docked ? 'Robot at dock' : 'Last robot position' : 'Route replay'}</title>
              <circle className="locator-halo" r="9" />
              <circle className="locator-body" r="6" />
              <circle className="locator-sensor" r="1.6" cy="-1.7" />
              <path className="bumper" d="M-3 2 Q0 5 3 2" />
              </g>
            </g>}
          </g>
          </g>
        </svg>
        </div>
        <div className="route-legend">
          {position && <span>{frame != null ? '● Replay' : docked ? '● At dock' : '● Robot'}</span>}
          {!position && <span>Position unavailable</span>}
          {dock && (!docked || frame != null) && <span>ϟ Dock</span>}
          {active && frame == null && count > 0 && <label><input type="checkbox" checked={showTrail}
            onChange={e => setShowTrail(e.target.checked)} /> Trail</label>}
          {count > 0 && <span>{count.toLocaleString()} route points</span>}
        </div>
        <div className="route-tools">
          <label>History <select aria-label="Route history" value={saved?.saved_at ?? ''}
            onChange={e => playback.select(e.target.value)}>
            <option value="">Latest</option>
            {playback.history.map(item => <option key={item.saved_at} value={item.saved_at}>
              {new Date(item.saved_at*1000).toLocaleString([], {month:'short',day:'numeric',hour:'numeric',minute:'2-digit'})}
            </option>)}
          </select></label>
          {playback.failed && <small>History unavailable</small>}
          {count > 1 && <>
          <button type="button" className="btn btn-secondary" onClick={playback.toggle}>
            {playing ? 'Pause replay' : frame == null || frame === count-1 ? 'Replay' : 'Play'}</button>
          <input type="range" min="0" max={count-1} value={frame ?? count-1} aria-label="Route point"
            onChange={e => playback.seek(e.target.valueAsNumber)} />
          {frame != null && <select aria-label="Replay speed" value={playback.speed} onChange={e => playback.setSpeed(Number(e.target.value))}>
            {[1,4,12].map(speed => <option key={speed} value={speed}>{speed}×</option>)}
          </select>}
          </>}
          {frame != null && <button className="btn btn-secondary" type="button" onClick={playback.latest}>Back to live</button>}
        </div>
        </div>
        <div className="room-choices">
          {rooms.map(room => (
            <button key={room.id} type="button" disabled={sending || active || waiting || frame != null} data-target={highlight && room.id === target?.id} aria-pressed={selected === room.id}
              onClick={() => choose(room.id)}><span>{room.id}</span>{room.name}</button>
          ))}
          <button type="button" className="btn btn-primary" disabled={!chosen || sending || waiting || !ready}
            onClick={() => void clean()}>
            {sending ? 'Sending…' : frame != null ? 'Viewing replay' : active ? stateLabel : waiting ? 'Waiting for vacuum' : !ready ? stateLabel : chosen ? 'Clean ' + chosen.name : 'Select a room'}
          </button>
          <small className="muted">{active ? (highlight ? 'Highlighted room is the requested target' : 'Robot activity reported by Ecovacs') : 'One pass · Current robot settings'}</small>
        </div>
      </div>
      {message && !active && <p role="status" className="muted room-result">{message}</p>}
    </>
  );
}
