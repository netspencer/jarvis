import { useEffect, useRef, useState } from 'react';
import type { RoomLayout } from './types';
import type { createFloorScene, Projection } from './floorScene';

type Viewer = NonNullable<Awaited<ReturnType<typeof createFloorScene>>>;

export function useFloorModel(layout: RoomLayout | null, onUnauthorized: () => void) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const viewer = useRef<Viewer | null>(null);
  const [projection, setProjection] = useState<Projection>();
  const [aliases, setAliases] = useState<Record<number, string>>({});
  const [flat, setFlat] = useState(false);
  const [failed, setFailed] = useState(false);
  const revision = layout?.has_model ? layout.revision : undefined;
  const viewBox = layout?.viewBox;
  useEffect(() => {
    setFailed(false);
    setAliases({});
    setProjection(undefined);
    const element = canvas.current;
    if (!element || !revision || !viewBox) return;
    const controller = new AbortController();
    const {signal} = controller;
    function fallback() {
      if (signal.aborted) return;
      setFailed(true);
      setProjection(undefined);
      controller.abort();
    }
    element.addEventListener('webglcontextlost', fallback, {signal});
    const load = async () => {
      const result = await fetch('/api/vacuum/model/' + encodeURIComponent(revision), {signal, cache:'no-store'});
      if (result.status === 401) { onUnauthorized(); return; }
      if (!result.ok) throw Error('Model unavailable');
      const [module, buffer] = await Promise.all([import('./floorScene'), result.arrayBuffer()]);
      if (signal.aborted) return;
      const scene = await module.createFloorScene(element, buffer, viewBox, setProjection, signal);
      if (!scene || signal.aborted) return;
      viewer.current = scene;
      setAliases(scene.aliases);
    };
    void load().catch(fallback);
    return () => {
      viewer.current = null;
      controller.abort();
    };
  }, [revision, viewBox, onUnauthorized]);
  useEffect(() => {
    if (viewer.current) viewer.current.controls.enabled = !flat;
  }, [flat, aliases]);
  return { canvas, viewer, aliases, failed, flat, setFlat, projection: flat ? undefined : projection };
}
