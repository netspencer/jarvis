// Keep labels inside irregular rooms, including L-shaped corridors.
export function labelPoint(path: SVGPathElement) {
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
