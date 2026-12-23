/**
 * Geometry and labels of one automation lane row in the timeline.
 *
 * A row's x axis is the same beat→pixel mapping the clips use, so a point sits
 * over the audio it drives. Its y axis is the range the lane's target accepts,
 * so a point can be authored anywhere the target can hold, and the row inverts
 * that scale for a point added or dragged from a pointer.
 */
import type {
  AutomationBezier,
  AutomationCurve,
  AutomationLane,
  AutomationPoint,
  AutomationValueMapping,
  BarBeat,
  Effect,
  ParamValue,
} from "../types/project";
import {
  automationLabel,
  automationLaneKey,
  automationTarget,
  effectLaneTarget,
  namedInsertAutomationLabel,
  nativeAutomationLabel,
} from "./automationTarget";
import { devicesCatalog, findDevice, findParam } from "../devices/catalog";
import { effectDeviceId, effectLaneName } from "../devices/effectIds";
import { i18n } from "../stores/i18n";
import { bezierProgress } from "./bezier";

/** Height one lane row occupies under its track lane, in px. */
export const AUTOMATION_ROW_HEIGHT = 38;

/** Samples a curved segment takes; a linear segment needs only its endpoints. */
const CURVE_SEGMENT_SAMPLES = 16;

/** Vertical value range a row draws into. */
export interface LaneDomain {
  min: number;
  max: number;
}

/** What kind of target a lane name addresses. */
export type AutomationTargetKind = "effect" | "patch" | "control";

/** Numeric height of a point, or null when it carries no number. */
export function pointValue(value: ParamValue): number | null {
  const [unit, amount] = Object.entries(value)[0] ?? [];
  if (unit === undefined || typeof amount !== "number" || !Number.isFinite(amount)) return null;
  return amount;
}

/** Effect lanes name an effect (`fx2` or a device id) and a parameter. */
export function automationTargetKind(lane: AutomationLane): AutomationTargetKind {
  if (automationLaneKey(lane.param) !== null) return "patch";
  return lane.param.includes(".") ? "effect" : "control";
}

/**
 * The name a row shows: a patch lane is decoded back to its parameter, and
 * every other lane keeps its written form.
 */
export function automationLaneLabel(lane: AutomationLane): string {
  const key = automationLaneKey(lane.param);
  if (key !== null) return nativeAutomationLabel(key) ?? automationLabel(key);
  const effect = effectLaneTarget(lane.param);
  if (!effect) return lane.param;
  const label = nativeAutomationLabel(effect.parameter) ?? namedInsertAutomationLabel(effect.parameter);
  if (/^detached_fx\d+$/.test(effect.target)) {
    return i18n.t("timeline.automation.detached", { parameter: label ?? effect.parameter });
  }
  return label ? `${effect.target} · ${label}` : lane.param;
}

/**
 * The range the mixer's own `volume` and `pan` control lanes author in: the
 * MIDI volume domain, where 0 dB is the middle of the usable band and +6 dB is
 * its top, and hard left..hard right.
 */
const VOLUME_DOMAIN: LaneDomain = { min: -60, max: 6 };
const PAN_DOMAIN: LaneDomain = { min: -1, max: 1 };

/** The chain entry a lane target names, by `fx<N>` position or by type. */
function effectAt(effects: Effect[], target: string): Effect | null {
  const position = /^fx(\d+)$/.exec(target);
  if (position) return effects[Number(position[1]) - 1] ?? null;
  return effects.find((effect) => effectLaneName(effect.effect_type) === target) ?? null;
}

/**
 * The value range the lane's target accepts, in the lane's own unit.
 *
 * A `pluginparam_` lane reads the patch table's physical domain; an effect lane
 * reads the device schema of the chain entry it names; `volume` and `pan` read
 * the mixer's own ranges. A target that cannot be resolved — an unloaded
 * device, a hosted plugin, any other control — returns null so the row keeps a
 * scale that fits the points it has.
 */
export function laneTargetDomain(
  lane: AutomationLane,
  effects?: Effect[],
): LaneDomain | null {
  const key = automationLaneKey(lane.param);
  if (key !== null) {
    if (nativeAutomationLabel(key) !== null) return { min: 0, max: 1 };
    const target = automationTarget(key);
    return target.available ? { min: target.domain[0], max: target.domain[1] } : null;
  }
  const parts = effectLaneTarget(lane.param);
  if (!parts) {
    const name = lane.param.trim().toLowerCase();
    if (name === "volume" || name === "vol") return VOLUME_DOMAIN;
    return name === "pan" ? PAN_DOMAIN : null;
  }
  if (nativeAutomationLabel(parts.parameter) !== null) return { min: 0, max: 1 };
  if (!effects) return null;
  const effect = effectAt(effects, parts.target);
  if (!effect) return null;
  const id = effectDeviceId(effect.effect_type);
  const device = id === null ? undefined : findDevice(devicesCatalog(), id);
  const param = device ? findParam(device, parts.parameter) : undefined;
  return param && param.max > param.min ? { min: param.min, max: param.max } : null;
}

/**
 * The lane's vertical range: the target's own range when it is known, else the
 * values the lane carries, padded so the outermost points are not glued to the
 * row's edges and a flat lane has a usable scale.
 */
export function laneDomain(lane: AutomationLane, effects?: Effect[]): LaneDomain {
  const target = laneTargetDomain(lane, effects);
  if (target) return target;
  const values = lane.points
    .map((point) => {
      const value = pointValue(point.value);
      return value === null ? null : mappedAutomationValue(value, lane.value_mapping);
    })
    .filter((value): value is number => value !== null);
  if (values.length === 0) return { min: 0, max: 1 };
  const low = Math.min(...values);
  const high = Math.max(...values);
  if (high - low < 1e-9) {
    const pad = Math.max(1e-3, Math.abs(high) * 0.1);
    return { min: low - pad, max: high + pad };
  }
  const pad = (high - low) * 0.08;
  return { min: low - pad, max: high + pad };
}

/** y of a value inside a row; the row's top is the domain's maximum. */
export function valueToY(value: number, domain: LaneDomain, height: number): number {
  const span = domain.max - domain.min;
  const ratio = span > 0 ? (value - domain.min) / span : 0.5;
  return height - Math.min(1, Math.max(0, ratio)) * height;
}

/** Inverse of `valueToY`, for a point added or dragged from a pointer. */
export function yToValue(y: number, domain: LaneDomain, height: number): number {
  const ratio = 1 - Math.min(1, Math.max(0, y / height));
  return domain.min + ratio * (domain.max - domain.min);
}

/** One point's pixel position inside a row. */
export function pointXY(
  point: AutomationPoint,
  quarterAt: (position: BarBeat) => number,
  pxPerBeat: number,
  domain: LaneDomain,
  height: number,
  mapping?: AutomationValueMapping,
): { x: number; y: number } {
  return {
    x: quarterAt(point.position) * pxPerBeat,
    y: valueToY(mappedAutomationValue(pointValue(point.value) ?? domain.min, mapping), domain, height),
  };
}

/** The mathematical coefficient belongs to the authored segment, not its units. */
export function exponentialShape(position: number, curvature: number): number {
  if (curvature === 0 || position === 0 || position === 1) return position;
  // Relative factors preserve the result when the exponent product underflows.
  if (Math.abs(curvature) < Number.MIN_VALUE / Number.EPSILON) {
    const argument = curvature * position;
    const relative = argument === 0 ? 1 : Math.expm1(argument) / argument;
    return position * relative * (curvature / Math.expm1(curvature));
  }
  return Math.expm1(curvature * position) / Math.expm1(curvature);
}

/** A lane transfers the interpolated recipient-domain value, not its anchors. */
export function mappedAutomationValue(value: number, mapping?: AutomationValueMapping): number {
  if (!mapping) return value;
  const input = mapping.input_quantization_steps === undefined ? value : Math.floor(value * mapping.input_quantization_steps) / mapping.input_quantization_steps;
  const shaped = mapping.curve === "exponential" ? exponentialShape(input, mapping.curvature ?? 0) : input;
  return (mapping.offset ?? 0) + (mapping.scale ?? 1) * shaped;
}

/** Invert a displayed mapped height before writing the authored anchor. */
export function unmappedAutomationValue(value: number, mapping?: AutomationValueMapping): number | null {
  if (!mapping) return value;
  if (mapping.input_quantization_steps !== undefined) return null;
  const scale = mapping.scale ?? 1;
  if (scale === 0) return null;
  const shaped = (value - (mapping.offset ?? 0)) / scale;
  const curvature = mapping.curvature ?? 0;
  let result = shaped;
  if (mapping.curve === "exponential" && curvature !== 0 && shaped !== 0 && shaped !== 1) {
    const denominator = Math.expm1(curvature);
    // The inverse uses log1p-relative factors for the same subnormal domain.
    if (Math.abs(curvature) < Number.MIN_VALUE / Number.EPSILON) {
      const argument = shaped * denominator;
      const relative = argument === 0 ? 1 : Math.log1p(argument) / argument;
      result = shaped * relative * (denominator / curvature);
    } else {
      result = Math.log1p(shaped * denominator) / curvature;
    }
  }
  return Number.isFinite(result) ? result : null;
}

/**
 * Segment shape at `position` in 0..1, as playback applies it: a stairs
 * segment holds its value, a half sine is a half-sine ease, and a smooth
 * segment blends towards a smoothstep by `tension` (1 by default).
 */
function segmentShape({ curve, tension, curvature, bezier }: LaneVertex, position: number): number {
  if (bezier) return bezierProgress(position, bezier);
  switch (curve) {
    case "exponential":
      return exponentialShape(position, curvature);
    case "stairs":
      return 0;
    case "half_sine":
      return 0.5 - 0.5 * Math.cos(Math.PI * position);
    case "smooth": {
      const smoothstep = position * position * (3 - 2 * position);
      return position + (smoothstep - position) * tension;
    }
    default:
      return position;
  }
}

/** Authored editor points and lowered score points carry the same curve in different fields. */
export function automationBezier(point: Pick<AutomationPoint, "curve" | "bezier">): AutomationBezier | undefined {
  return point.curve && typeof point.curve === "object" ? point.curve.bezier : point.bezier ?? undefined;
}

export function automationCurveName(point: AutomationPoint): AutomationCurve | "bezier" {
  if (automationBezier(point)) return "bezier";
  return typeof point.curve === "string" ? point.curve : "linear";
}

/** One drawn vertex: its pixel position and the curve leaving it. */
interface LaneVertex {
  x: number;
  y: number;
  /** Numeric height, or null when the point carries no number. */
  value: number | null;
  curve: AutomationCurve;
  tension: number;
  curvature: number;
  bezier?: AutomationPoint["bezier"];
}

/** The lane's points as drawn vertices, ordered by x. */
function laneVertices(
  lane: Pick<AutomationLane, "points" | "value_mapping">,
  quarterAt: (position: BarBeat) => number,
  pxPerBeat: number,
  domain: LaneDomain,
  height: number,
): LaneVertex[] {
  return lane.points
    .map((point) => {
      const value = pointValue(point.value);
      return {
        x: quarterAt(point.position) * pxPerBeat,
        y: valueToY(mappedAutomationValue(value ?? domain.min, lane.value_mapping), domain, height),
        value,
        curve: typeof point.curve === "string" ? point.curve : "linear",
        tension: point.tension ?? 1,
        curvature: point.curvature ?? 0,
        bezier: automationBezier(point),
      };
    })
    .sort((a, b) => a.x - b.x);
}

/** Placement time mapped onto a musical x axis. */
export interface LaneTiming {
  timeAt(x: number): number;
  xAt(time: number): number;
  seams(start: number, end: number): readonly number[];
}

/**
 * The lane's polyline as SVG points, sampled from each segment's curve so the
 * drawing agrees with playback. Vertices are ordered by x: a point dragged past
 * its neighbour keeps its index but is drawn where it sits, so the shape never
 * folds back on itself.
 */
export function lanePolyline(
  lane: Pick<AutomationLane, "points" | "value_mapping">,
  quarterAt: (position: BarBeat) => number,
  pxPerBeat: number,
  domain: LaneDomain,
  height: number,
  compressPixels = false,
  timing?: LaneTiming,
): string {
  const vertices = laneVertices(lane, quarterAt, pxPerBeat, domain, height);
  return writePolyline(push => samplePolyline(vertices, lane.value_mapping, domain, height, push, timing), compressPixels);
}

type VertexWriter = (x: number, y: number) => void;
type PolylineSampler = (push: VertexWriter) => void;

function samplePolyline(
  vertices: readonly LaneVertex[],
  mapping: AutomationLane["value_mapping"],
  domain: LaneDomain,
  height: number,
  push: VertexWriter,
  timing?: LaneTiming,
) {
  for (const [index, point] of vertices.entries()) {
    push(point.x, point.y);
    const next = vertices[index + 1];
    // A missing neighbour or a non-numeric height leaves a straight segment.
    if (!next || point.value === null || next.value === null) continue;
    if (next.x <= point.x) continue;
    if (!point.bezier && point.curve === "stairs") {
      // Hold the value across the segment, then jump at its end.
      push(next.x, point.y);
      continue;
    }
    const linear = !point.bezier && point.curve === "linear" && mapping?.curve !== "exponential" &&
      mapping?.input_quantization_steps === undefined;
    if (linear && !timing) continue;
    const seams = timing?.seams(point.x, next.x) ?? [];
    if (linear && !seams.length) continue;
    const warped = seams.length ? timing : undefined;
    const start = warped?.timeAt(point.x) ?? point.x;
    const end = warped?.timeAt(next.x) ?? next.x;
    const xAt = (progress: number) => {
      const at = start + (end - start) * progress;
      return warped?.xAt(at) ?? at;
    };
    const progressAt = (x: number) => ((warped?.timeAt(x) ?? x) - start) / (end - start);
    if (linear) {
      // A linear segment changes slope exactly at each tempo boundary.
      for (const x of seams) {
        const value = point.value + (next.value - point.value) * progressAt(x);
        push(x, valueToY(mappedAutomationValue(value, mapping), domain, height));
      }
      continue;
    }
    const quantization = mapping?.input_quantization_steps;
    if (quantization !== undefined && next.value !== point.value) {
      const first = Math.floor(Math.min(point.value, next.value) * quantization) + 1;
      const last = Math.floor(Math.max(point.value, next.value) * quantization);
      // Draw resolvable quantizer transitions without persisting sampled knots.
      if (last - first < 512) {
        const thresholds = Array.from({length: Math.max(0, last - first + 1)}, (_,i)=>first+i);
        if (next.value < point.value) thresholds.reverse();
        const unquantized = {...mapping!, input_quantization_steps: undefined};
        const descending = next.value < point.value;
        if (descending && Number.isInteger(point.value * quantization)) {
          push(point.x, valueToY(mappedAutomationValue((point.value * quantization - 1) / quantization, unquantized), domain, height));
        }
        for (const threshold of thresholds) {
          const ratio = (threshold / quantization - point.value) / (next.value - point.value);
          if (!(ratio > 0 && ratio < 1)) continue;
          let lo = 0, hi = 1;
          for (let iteration = 0; iteration < 40; iteration++) {
            const middle = (lo + hi) * .5;
            if (segmentShape(point, middle) < ratio) lo = middle;
            else hi = middle;
          }
          const x = xAt((lo + hi) * .5);
          const before = (threshold - (next.value > point.value ? 1 : 0)) / quantization;
          const after = (threshold - (next.value > point.value ? 0 : 1)) / quantization;
          push(x, valueToY(mappedAutomationValue(before, unquantized), domain, height));
          push(x, valueToY(mappedAutomationValue(after, unquantized), domain, height));
        }
        const endBucket = Math.floor(next.value * quantization) - (!descending && Number.isInteger(next.value * quantization) ? 1 : 0);
        push(next.x, valueToY(mappedAutomationValue(endBucket / quantization, unquantized), domain, height));
        continue;
      }
    }
    const from = point.value, delta = next.value - from;
    const emitSample = (x: number, progress: number) => {
      const value = from + delta * segmentShape(point, progress);
      push(x, valueToY(mappedAutomationValue(value, mapping), domain, height));
    };
    let seam = 0;
    for (let sample = 1; sample < CURVE_SEGMENT_SAMPLES; sample += 1) {
      const progress = sample / CURVE_SEGMENT_SAMPLES, x = xAt(progress);
      while (seam < seams.length && seams[seam] < x) {
        const boundary = seams[seam++];
        emitSample(boundary, progressAt(boundary));
      }
      emitSample(x, progress);
    }
    while (seam < seams.length) {
      const boundary = seams[seam++];
      emitSample(boundary, progressAt(boundary));
    }
  }
}

function writePolyline(emit: PolylineSampler, compressPixels: boolean): string {
  const drawn: string[] = [];
  const write = (x: number, y: number) => drawn.push(`${x.toFixed(2)},${y.toFixed(2)}`);
  type Sample = { x: number; y: number; index: number };
  let bucket: { column: number; first: Sample; last: Sample; low: Sample; high: Sample } | undefined;
  let count = 0;
  const flush = () => {
    if (!bucket) return;
    const { first, last, low, high } = bucket;
    // Retain spikes and vertical jumps in each column in their source order.
    for (const { x, y } of [...new Set([first, low, high, last])].sort((a, b) => a.index - b.index)) write(x, y);
  };
  const push = compressPixels ? (x: number, y: number) => {
    const sample = { x, y, index: count++ }, column = Math.floor(x);
    if (!bucket || bucket.column !== column) {
      flush();
      bucket = { column, first: sample, last: sample, low: sample, high: sample };
    } else {
      bucket.last = sample;
      if (y < bucket.low.y) bucket.low = sample;
      if (y > bucket.high.y) bucket.high = sample;
    }
  } : write;
  emit(push);
  flush();
  return drawn.join(" ");
}

/** Prepare normalized geometry once and use the same pixel compressor at each scale. */
export function prepareLanePolyline(
  lane: Pick<AutomationLane, "points" | "value_mapping">,
  fractionAt: (position: BarBeat) => number,
  domain: LaneDomain,
  height: number,
  timing?: LaneTiming,
): (pixels: number) => string {
  // Keep either normalized vertices or packed samples after the first draw.
  let geometry: { vertices: LaneVertex[]; capture: boolean } | { samples: Float64Array } = {
    vertices: laneVertices(lane, fractionAt, 1, domain, height),
    capture: true,
  };
  const mapping = lane.value_mapping;
  return (pixels) => {
    if ("samples" in geometry) {
      const { samples } = geometry;
      return writePolyline(push => {
        for (let i = 0; i < samples.length; i += 2) push(samples[i] * pixels, samples[i + 1]);
      }, true);
    }
    const { vertices, capture } = geometry;
    const sample: PolylineSampler = push => samplePolyline(vertices, mapping, domain, height, push, timing);
    if (!capture) return writePolyline(push => sample((x, y) => push(x * pixels, y)), true);
    const first = capturePolyline(sample, vertices.length, pixels);
    geometry = first.samples ? { samples: first.samples } : { vertices, capture: false };
    return first.path;
  };
}

function capturePolyline(sample: PolylineSampler, count: number, pixels: number) {
  // Store at most two coordinates per sample. If the buffer overflows, drop
  // it and finish streaming the path without retaining any sampled values.
  const limit = 2 * 262_144;
  let samples: Float64Array | undefined = new Float64Array(Math.min(limit, Math.max(32, count * 2)));
  let used = 0;
  const path = writePolyline(push => sample((x, y) => {
    if (samples) {
      if (used === limit) {
        samples = undefined;
      } else {
        if (used === samples.length) {
          const expanded = new Float64Array(Math.min(limit, used * 2));
          expanded.set(samples);
          samples = expanded;
        }
        samples[used++] = x;
        samples[used++] = y;
      }
    }
    push(x * pixels, y);
  }), true);
  return { path, samples: used === samples?.length ? samples : samples?.slice(0, used) };
}

/** The clip block of a lane, or null for a whole-timeline lane. */
export function laneSpan(
  lane: AutomationLane,
  quarterAt: (position: BarBeat) => number,
  pxPerBeat: number,
): { left: number; width: number } | null {
  if (!lane.time_range) return null;
  const left = quarterAt(lane.time_range.start) * pxPerBeat;
  const right = quarterAt(lane.time_range.end) * pxPerBeat;
  return { left, width: Math.max(right - left, 2) };
}

/** Keep handles on the authored points and reserve screen space between them. */
export function automationHandleSubset<T extends { at: { x: number; y: number }; index: number }>(
  points: readonly T[], selected?: number | null,
): T[] {
  const spacing = 12;
  const sorted = [...points].sort((a, b) => a.at.x - b.at.x);
  const buckets = new Map<number, T[]>();
  const handles: T[] = [];
  const add = (point: T | undefined) => {
    if (!point) return;
    const { x, y } = point.at;
    const cell = Math.floor(x / spacing);
    for (let column = cell - 1; column <= cell + 1; column += 1) {
      if (buckets.get(column)?.some(({ at }) => Math.hypot(at.x - x, at.y - y) < spacing)) return;
    }
    const bucket = buckets.get(cell) ?? [];
    bucket.push(point);
    buckets.set(cell, bucket);
    handles.push(point);
  };
  if (selected != null) add(sorted.find((point) => point.index === selected));
  add(sorted[0]);
  add(sorted.at(-1));
  sorted.forEach(add);
  return handles.sort((a, b) => a.index - b.index);
}
