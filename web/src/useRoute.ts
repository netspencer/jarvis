import { useEffect, useState } from 'react';
import { ApiError, getRouteHistory } from './api';
import type { SavedRoute, Tracking } from './types';

export function useRoute(revision: string | undefined, track: Tracking | undefined,
  active: boolean, onUnauthorized: () => void) {
  const [history, setHistory] = useState<SavedRoute[]>([]);
  const [failed, setFailed] = useState(false);
  const [archive, setArchive] = useState<SavedRoute>();
  const [frame, setFrame] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState(1);

  function latest() {
    setPlaying(false);
    setArchive(undefined);
    setFrame(null);
  }
  useEffect(() => {
    latest();
    setHistory([]);
  }, [revision]);
  useEffect(() => {
    if (!revision) return;
    const controller = new AbortController();
    getRouteHistory(controller.signal).then(routes => {
      if (controller.signal.aborted) return;
      setHistory(routes.filter(r => r.revision === revision && r.points.length > 1));
      setFailed(false);
    }).catch(error => {
      if (controller.signal.aborted) return;
      setFailed(true);
      if (error instanceof ApiError && error.status === 401) onUnauthorized();
    });
    return () => controller.abort();
  }, [revision, active, onUnauthorized]);

  const saved = archive?.revision === revision ? archive : undefined;
  const points = saved?.points ?? track?.points ?? [];
  const count = points.length;
  useEffect(() => {
    if (!playing) return;
    const timer = window.setInterval(() =>
      setFrame(n => Math.min((n ?? 0) + speed, count - 1)), 70);
    return () => window.clearInterval(timer);
  }, [playing, speed, count]);
  useEffect(() => {
    if (frame != null && frame >= count - 1) {
      setPlaying(false);
      if (!count) latest();
    }
  }, [frame, count]);

  function select(value: string) {
    const entry = history.find(item => String(item.saved_at) === value);
    if (!entry) return latest();
    setArchive(entry);
    setFrame(0);
    setPlaying(true);
  }
  function toggle() {
    if (frame == null || frame >= count-1) setFrame(0);
    setPlaying(p => !p);
  }
  function seek(index: number) {
    setPlaying(false);
    setFrame(index);
  }
  return { history, failed, saved, frame, playing, speed, setSpeed, points, select, toggle, seek, latest };
}
