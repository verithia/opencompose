/** Evaluate an authored unit cubic at a horizontal progress value. */
export function bezierProgress(phase: number, [x1, y1, x2, y2]: readonly [number, number, number, number]): number {
  if (phase === 0 || phase === 1) return phase;
  const cubic = (u: number, a: number, b: number) => {
    const v = 1 - u;
    return ((3 * a * v + 3 * b * u) * v + u * u) * u;
  };
  let lo = 0, hi = 1;
  for (let step = 0; step < 25; step++) {
    const u = (lo + hi) / 2;
    if (cubic(u, x1, x2) < phase) lo = u;
    else hi = u;
  }
  return cubic((lo + hi) / 2, y1, y2);
}
