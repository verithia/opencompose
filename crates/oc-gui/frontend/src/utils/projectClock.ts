import { PROJECT_TEMPO_MIN_BPM, PROJECT_TEMPO_MAX_BPM } from "../data/deviceCatalog.gen";
import type { BarBeat, ProjectProperties, ResolvedClock, TempoPoint, TimeSignature } from "../types/project";

/** A clock built from one document revision's properties. */
export type ProjectClock = ReturnType<typeof buildProjectClock>;

/** Clocks built since the last reset; the timeline layout benchmark reads it. */
let builds = 0;

/** How many clocks `createProjectClock` has built since `resetClockBuilds`. */
export function clockBuildCount(): number { return builds; }

export function resetClockBuilds(): void { builds = 0; }

/** Clocks cached by `properties` identity. A snapshot replaces that object, so
 * the identity is the document revision. */
const clocks = new WeakMap<ProjectProperties, ProjectClock>();

/** The index just past the matching segments in an ascending list. */
export function firstAfter<T>(list: readonly T[], key: (item: T) => number, target: number): number {
  let low = 0;
  let high = list.length;
  while (low < high) {
    const middle = low + Math.floor((high - low) / 2);
    if (key(list[middle]) <= target) low = middle + 1;
    else high = middle;
  }
  return low;
}

function lastAtOrBefore<T>(list: readonly T[], key: (item: T) => number, target: number): T {
  const index = firstAfter(list, key, target);
  if (index === 0) throw new Error("Invalid clock position");
  return list[index - 1];
}

const validMeter = (m: TimeSignature) => Number.isInteger(m.numerator) && m.numerator >= 1 && m.numerator <= 32 && [1,2,4,8,16,32,64].includes(m.denominator);
const validTempo = (v: number) => Number.isFinite(v) && v >= PROJECT_TEMPO_MIN_BPM && v <= PROJECT_TEMPO_MAX_BPM;

function localProjection(properties: ProjectProperties): ResolvedClock {
  if (!validMeter(properties.time_signature) || !validTempo(properties.tempo)) throw new Error("Invalid project clock");
  const meters = [{ bar: 1, quarter: 0, signature: properties.time_signature }];
  let previousBar = 0;
  for (const point of properties.time_sig_map ?? []) {
    const bar = point.position.bar;
    if (!Number.isInteger(bar) || bar < 1 || bar <= previousBar || point.position.beat !== 1 || point.position.subdivision !== 0 || !validMeter(point)) throw new Error("Invalid meter map");
    const last = meters[meters.length - 1];
    const segment = { bar, quarter: last.quarter + (bar-last.bar)*last.signature.numerator*4/last.signature.denominator, signature: point };
    if (bar === 1) meters[0] = segment; else meters.push(segment);
    previousBar = bar;
  }
  const quarterAt = quarterConverter(meters);
  const tempos = [{ quarter: 0, seconds: 0, bpm: properties.tempo }];
  let previousQuarter = -1;
  for (const point of properties.tempo_map ?? []) {
    if (point.position.exact) throw new Error("Invalid project clock");
    const offset = point.offset_quarters ?? 0;
    const meter = lastAtOrBefore(meters, (m) => m.bar, point.position.bar);
    if (!Number.isFinite(offset) || offset < 0 || offset >= 1/meter.signature.denominator) throw new Error("Invalid tempo residual");
    const quarter = quarterAt(point.position) + offset;
    if (quarter <= previousQuarter || !validTempo(point.bpm)) throw new Error("Invalid tempo map");
    const last = tempos[tempos.length-1];
    const segment = { quarter, seconds: last.seconds+(quarter-last.quarter)*60/last.bpm, bpm: point.bpm };
    if (quarter === 0) tempos[0] = segment; else tempos.push(segment);
    previousQuarter = quarter;
  }
  return { meters, tempos };
}

function quarterConverter(meters: ResolvedClock["meters"]) {
  return (p: BarBeat, ppq = 0): number => {
    if (!Number.isInteger(p.bar) || p.bar < 1) throw new Error("Invalid bar");
    const m = lastAtOrBefore(meters, (m) => m.bar, p.bar);
    if (!Number.isInteger(ppq) || ppq < 0 || ppq > 96000) throw new Error("Invalid PPQ");
    const validSubdivision = Number.isSafeInteger(p.subdivision) && p.subdivision >= 0
      && (ppq === 0 ? p.subdivision < 4 : p.subdivision * m.signature.denominator < ppq * 4);
    if (!Number.isInteger(p.beat) || p.beat < 1 || p.beat > m.signature.numerator || !validSubdivision) throw new Error("Invalid beat/subdivision");
    const base = m.quarter + ((p.bar-m.bar)*m.signature.numerator + p.beat-1)*4/m.signature.denominator;
    return base + (ppq === 0 ? p.subdivision/m.signature.denominator : p.subdivision/ppq);
  };
}

const projections = new WeakMap<ProjectProperties, ResolvedClock>();

/** Validate the IPC projection before making the document visible. */
export function installProjectClock(properties: ProjectProperties, resolved: ResolvedClock | null | undefined) {
  if (resolved === null) throw new Error("Invalid project clock");
  if (resolved && !projections.has(properties)) {
    const { meters, tempos } = resolved;
    if (meters[0]?.bar !== 1 || meters[0].quarter !== 0 ||
        tempos[0]?.quarter !== 0 || tempos[0].seconds !== 0 ||
        meters.length !== (properties.time_sig_map?.length ?? 0) +
          (properties.time_sig_map?.[0]?.position.bar === 1 ? 0 : 1) ||
        ![properties.tempo_map?.length ?? 0, (properties.tempo_map?.length ?? 0) + 1].includes(tempos.length) ||
        meters.some((m, index) => !Number.isSafeInteger(m.bar) ||
          !Number.isFinite(m.quarter) || !validMeter(m.signature) ||
          (index > 0 && (m.bar <= meters[index - 1].bar || m.quarter <= meters[index - 1].quarter))) ||
        tempos.some((t, index) => !Number.isFinite(t.quarter) || !Number.isFinite(t.seconds) || !validTempo(t.bpm) ||
          (index > 0 && (t.quarter <= tempos[index - 1].quarter || t.seconds < tempos[index - 1].seconds)))) {
      throw new Error("Invalid project clock");
    }
    projections.set(properties, resolved);
    clocks.delete(properties);
  }
  projectClock(properties);
}

export function hasResolvedClock(properties: ProjectProperties): boolean {
  return projections.has(properties);
}

/** Interpret resolved segment origins on the visual quarter and seconds axes. */
function buildProjectClock(properties: ProjectProperties) {
  const { meters, tempos } = projections.get(properties) ?? localProjection(properties);
  const quarterAt = quarterConverter(meters);
  const points = properties.tempo_map ?? [];
  const pointOffset = tempos.length - points.length;
  const tempoPointQuarters = tempos.slice(pointOffset).map(segment => segment.quarter);
  const resolvedPoints = new Map(points.map((point, index) => [point, tempoPointQuarters[index]]));
  const tempoPointQuarter = (point: TempoPoint) =>
    resolvedPoints.get(point) ?? quarterAt(point.position) + (point.offset_quarters ?? 0);
  const nonnegative = (v: number) => { if (!Number.isFinite(v) || v < 0) throw new Error("Invalid clock position"); };
  const secondsAt = (quarter: number): number => {
    nonnegative(quarter);
    const t = lastAtOrBefore(tempos, (t) => t.quarter, quarter);
    return t.seconds+(quarter-t.quarter)*60/t.bpm;
  };
  const quarterAtSeconds = (seconds: number): number => {
    nonnegative(seconds);
    const t = lastAtOrBefore(tempos, (t) => t.seconds, seconds);
    return t.quarter+(seconds-t.seconds)*t.bpm/60;
  };
  const barBeatAt = (quarter: number): BarBeat => {
    nonnegative(quarter);
    const m = lastAtOrBefore(meters, (m) => m.quarter, quarter);
    const ticks = Math.floor((quarter-m.quarter)*m.signature.denominator + 1e-9);
    const ticksPerBar = m.signature.numerator*4;
    return { bar: m.bar+Math.floor(ticks/ticksPerBar), beat: Math.floor((ticks%ticksPerBar)/4)+1, subdivision: ticks%4 };
  };
  const meterAtBar = (bar: number): TimeSignature => {
    if (!Number.isInteger(bar) || bar < 1) throw new Error("Invalid bar");
    const meter = lastAtOrBefore(meters, (m) => m.bar, bar).signature;
    return { numerator: meter.numerator, denominator: meter.denominator };
  };
  const barStartQuarter = (bar: number): number => quarterAt({ bar, beat: 1, subdivision: 0 });
  const tempoAt = (quarter: number): number => {
    nonnegative(quarter);
    return lastAtOrBefore(tempos, (t) => t.quarter, quarter).bpm;
  };
  const firstChangeAfter = (quarter: number) => Math.max(1, firstAfter(tempos, segment => segment.quarter, quarter));
  const tempoChangesBetween = (start: number, end: number) => {
    const first = firstChangeAfter(start);
    return start < end && first < tempos.length && tempos[first].quarter < end;
  };
  const tempoQuartersBetween = (start: number, end: number): readonly number[] => {
    const quarters: number[] = [];
    for (let index = firstChangeAfter(start); index < tempos.length && tempos[index].quarter < end; index++) {
      quarters.push(tempos[index].quarter);
    }
    return quarters;
  };
  builds += 1;
  return { quarterAt, barBeatAt, secondsAt, quarterAtSeconds, meterAtBar, barStartQuarter, tempoAt,
    tempoChangesBetween, tempoQuartersBetween, tempoPointQuarters, tempoPointQuarter };
}

export function createProjectClock(properties: ProjectProperties): ProjectClock {
  return projections.has(properties) ? projectClock(properties) : buildProjectClock(properties);
}

/** The clock for one document revision. Callers share it until the store
 * replaces `properties`, so a paint builds no clock of its own. */
export function projectClock(properties: ProjectProperties): ProjectClock {
  const cached = clocks.get(properties);
  if (cached) return cached;
  const clock = buildProjectClock(properties);
  clocks.set(properties, clock);
  return clock;
}
