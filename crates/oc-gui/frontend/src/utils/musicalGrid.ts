import type { ProjectClock } from "./projectClock";

/** Both ruler and grid use quarter positions from the same bounded clock window.
 * The beat is the meter's denominator unit, independent of the editing snap. */
export function musicalGrid(clock: ProjectClock, start: number, end: number, pxPerQuarter: number) {
  const bars: number[] = [], beats: number[] = [];
  const labels = new Set<number>();
  const from = clock.barBeatAt(Math.max(0, start)).bar;
  const last = clock.barBeatAt(Math.max(0, end)).bar;
  const step = Math.max(1, Math.ceil((last - from) / 1200));
  let lastLabel = -Infinity;
  for (let bar = from; bar <= last; bar += step) {
    const q = clock.barStartQuarter(bar);
    bars.push(bar);
    if (q * pxPerQuarter - lastLabel >= 37) {
      labels.add(bar);
      lastLabel = q * pxPerQuarter;
    }
    if (step !== 1 || pxPerQuarter * 4 < 14) continue;
    const meter = clock.meterAtBar(bar);
    const beat = 4 / meter.denominator;
    if (beat * pxPerQuarter < 14) continue;
    for (let n = 1; n < meter.numerator; n++) {
      const position = q + n * beat;
      if (position > end) break;
      if (position >= start) beats.push(position);
    }
  }
  return { bars, labels, beats };
}
