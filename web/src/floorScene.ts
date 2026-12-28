import * as THREE from 'three';
import { GLTFLoader } from 'three/addons/loaders/GLTFLoader.js';
import { OrbitControls } from 'three/addons/controls/OrbitControls.js';

// Model coordinates are metres. The Ecovacs plan uses 50 mm cells in X/Z.
const cell = 0.05;
export interface Projection {
  floor: string;
  upright: string;
}

export async function createFloorScene(canvas: HTMLCanvasElement, buffer: ArrayBuffer,
  viewBox: string, project: (value: Projection) => void, signal: AbortSignal) {
  const host = canvas.parentElement!;
  const manager = new THREE.LoadingManager();
  manager.setURLModifier(url => {
    if (!url.startsWith('blob:') && !url.startsWith('data:')) throw Error('Expected an embedded model');
    return url;
  });
  const { scene } = await new GLTFLoader(manager).parseAsync(buffer, '');
  const cutaways: THREE.Object3D[] = [];
  const aliases: Record<number, string> = {};
  const materials = new Set<THREE.Material>();
  const geometries = new Set<THREE.BufferGeometry>();
  scene.traverse(node => {
    if (Array.isArray(node.userData.cutaway)) cutaways.push(node);
    for (const [key, name] of Object.entries(node.userData.roomNames ?? {})) {
      if (typeof name === 'string' && name.trim()) aliases[Number(key)] = name;
    }
    if (node instanceof THREE.Mesh) {
      geometries.add(node.geometry);
      for (const mat of [node.material].flat()) materials.add(mat);
      node.castShadow = !node.material.transparent;
      node.receiveShadow = true;
    }
  });
  function release() {
    geometries.forEach(g => g.dispose());
    materials.forEach(m => {
      for (const value of Object.values(m)) if (value instanceof THREE.Texture) {
        value.image?.close?.();
        value.dispose();
      }
      m.dispose();
    });
  }
  if (signal.aborted) { release(); return; }

  const [x, z, w, d] = viewBox.split(/\s+/).map(v => Number(v) * cell);
  const center = new THREE.Vector3(x+w/2, 0.52, z+d/2);
  const extent = Math.hypot(w,d);
  const camera = new THREE.OrthographicCamera(-1,1,1,-1,0.01,extent * 6);
  const sun = new THREE.DirectionalLight(0xfff5df, 1.14);
  sun.target.position.copy(center);
  sun.position.copy(center).add(new THREE.Vector3(0.46,1,0.45).multiplyScalar(extent));
  sun.castShadow = true;
  const radius = extent * 0.6;
  Object.assign(sun.shadow.camera, { left:-radius, right:radius, top:radius, bottom:-radius, far:extent*3 });
  sun.shadow.mapSize.set(2048,2048);
  sun.shadow.bias = -0.0002;
  sun.shadow.normalBias = 0.009;
  const fill = new THREE.DirectionalLight(0xe2f2ff, 0.46);
  fill.position.set(-9,8,-6);
  scene.add(sun, sun.target, fill, new THREE.HemisphereLight(0xfffeff,0xfff8ee,2.32));

  let renderer: THREE.WebGLRenderer;
  try {
    renderer = new THREE.WebGLRenderer({canvas, alpha:true, antialias:true});
  } catch (error) {
    release();
    throw error;
  }
  renderer.shadowMap.enabled = true;
  renderer.shadowMap.type = THREE.PCFSoftShadowMap;
  renderer.setPixelRatio(Math.min(2, devicePixelRatio));
  const controls = new OrbitControls(camera, host);
  controls.maxPolarAngle = 1.02;
  controls.minZoom = 0.7;
  controls.maxZoom = 5;
  controls.zoomToCursor = true;
  let width = 0, height = 0;

  function draw() {
    if (!width || !height) return;
    const eye = camera.position.clone().sub(controls.target).normalize();
    for (const node of cutaways) {
      const [nx,nz] = node.userData.cutaway;
      node.visible = eye.y > .995 || nx * eye.x + nz * eye.z < .04;
    }
    renderer.render(scene, camera);
    // Project three floor points to get the exact map transform for both
    // SVG hit testing and telemetry, even while rotating or panning.
    function screen(u: number, v: number) {
      const p = new THREE.Vector3(u*cell,0,v*cell).project(camera);
      return new THREE.Vector2((1+p.x)*width/2,(1-p.y)*height/2);
    }
    const o = screen(0,0);
    const a = screen(1,0).sub(o), b = screen(0,1).sub(o);
    const linear = new DOMMatrix([a.x,a.y,b.x,b.y,0,0]);
    project({
      floor: new DOMMatrix([a.x,a.y,b.x,b.y,o.x,o.y]).toString(),
      upright: linear.inverse().scale(1.7).toString(),
    });
  }
  function reset() {
    width = host.clientWidth;
    height = host.clientHeight;
    if (!width || !height) return;
    renderer.setSize(width,height,false);
    const sideways = (width > height) === (d > w);
    const spanX = sideways ? d : w, spanY = sideways ? w : d;
    const half = Math.max((spanY*.86 + spanX*.23 + 2)/height,
      (spanX + spanY*.23 + .7)/width) * height/2;
    Object.assign(camera,{left:-half*width/height,right:half*width/height,top:half,bottom:-half,zoom:1});
    controls.target.copy(center);
    camera.position.setFromSphericalCoords(extent*2,.62,sideways ? 1.8 : .21).add(center);
    camera.updateProjectionMatrix();
    controls.update();
    redraw();
  }
  function zoom(multiplier: number) {
    camera.zoom = THREE.MathUtils.clamp(camera.zoom * multiplier, controls.minZoom, controls.maxZoom);
    camera.updateProjectionMatrix();
    draw();
  }
  let frame = 0;
  function redraw() {
    cancelAnimationFrame(frame);
    frame = requestAnimationFrame(draw);
  }
  controls.addEventListener('change', redraw);
  const resize = new ResizeObserver(() => {
    if (width !== host.clientWidth || height !== host.clientHeight) reset();
  });
  resize.observe(host);
  reset();
  draw();
  signal.addEventListener('abort', () => {
    resize.disconnect();
    cancelAnimationFrame(frame);
    controls.dispose();
    release();
    sun.shadow.dispose();
    renderer.dispose();
  }, {once:true});
  return { aliases, reset, zoom, controls };
}
