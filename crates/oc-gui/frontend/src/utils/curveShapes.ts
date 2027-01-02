/**
 * Shared curve mathematics and preset generators for OpenSynth LFOs,
 * envelopes, and Automation Clips.
 *
 * All bent-segment math mirrors `oc-synth-core`'s `curve_ratio` /
 * `curve_shape_value`, and exponential curvature math mirrors
 * `oc-device-schema::automation_curves` / `utils/automationRow.ts`.
 */
import { AUTOMATION_CURVES } from "../data/automationCurves.gen";
import type {
  AuthoredAutomationValue,
  ClipAutomationReplacePoint,
  ClipAutomationShape,
} from "../stores/projectApi";

export type CurvePresetId =
  | "triangle"
  | "sine"
  | "ramp_up"
  | "ramp_down"
  | "square"
  | "pluck"
  | "pulse"
  | "stairs";

export const CURVE_PRESETS: readonly CurvePresetId[] = [
  "triangle",
  "sine",
  "ramp_up",
  "ramp_down",
  "square",
  "pluck",
  "pulse",
  "stairs",
] as const;

export const MAX_AUTOMATION_SHAPE_CYCLES = 16;
export const MAX_LFO_UI_POINTS = 64;
export const MAX_LFO_ENGINE_POINTS = 480;

export interface LfoShapeData {
  x: number[];
  y: number[];
  curve: number[];
}

export interface CurveBreakpoint {
  x: number;
  y: number;
  bend: number;
}

const CURVE_CLAMP = 1 - 18_014 / 9_007_199_254_740_992;

const clamp = (value: number, low: number, high: number) =>
  Math.min(high, Math.max(low, value));

const roundCoord = (value: number) => Number(clamp(value, 0, 1).toFixed(4));

/** Matches `oc_synth_core::synth::curve_ratio` so UI previews match DSP output. */
export function curveRatio(bend: number): number {
  if (Math.abs(bend - 0.5) < 2e-6) return 1;
  const q = clamp(bend, 1e-12, CURVE_CLAMP);
  const x = q <= 0.5 ? 4 * q * q * q : 1 - 4 * (1 - q) ** 3;
  const clamped = clamp(x, 1e-12, CURVE_CLAMP);
  const ratio = clamped / (1 - clamped);
  return ratio * ratio;
}

/** Progress in `[0, 1]` at local position `u` for a segment with bend `q ∈ [0, 1]`. */
export function evaluateBentSegment(u: number, bend: number): number {
  const t = clamp(u, 0, 1);
  if (t <= 0 || t >= 1) return t;
  const ratio = curveRatio(bend);
  if (ratio === 1) return t;
  return (ratio ** t - 1) / (ratio - 1);
}

/**
 * Exact midpoint progress (`u = 0.5`) for a bent segment.
 * Because `ratio = (x / (1 - x))^2`, `(sqrt(ratio) - 1) / (ratio - 1) = 1 - x`.
 */
export function bendToMidRatio(bend: number): number {
  const q = clamp(bend, 0, 1);
  if (Math.abs(q - 0.5) < 2e-6) return 0.5;
  const x = q <= 0.5 ? 4 * q * q * q : 1 - 4 * (1 - q) ** 3;
  return clamp(1 - x, 0, 1);
}

/** Exact closed-form inverse of `bendToMidRatio` for midpoint handle dragging. */
export function midRatioToBend(midRatio: number): number {
  const r = clamp(midRatio, 0.002, 0.998);
  const x = 1 - r;
  const q = x <= 0.5 ? Math.cbrt(x / 4) : 1 - Math.cbrt((1 - x) / 4);
  return clamp(q, 0, 1);
}

/**
 * Exact midpoint progress (`u = 0.5`) of an Automation Clip exponential curve:
 * `(e^(k/2) - 1) / (e^k - 1) = 1 / (e^(k/2) + 1)`.
 */
export function curvatureToMidRatio(curvature: number): number {
  if (!Number.isFinite(curvature) || curvature === 0) return 0.5;
  return 1 / (Math.exp(0.5 * curvature) + 1);
}

/** Exact closed-form inverse of `curvatureToMidRatio`, clamped to schema bounds. */
export function midRatioToCurvature(midRatio: number): number {
  const { min, max } = AUTOMATION_CURVES.curvature;
  const r = clamp(midRatio, 1e-4, 1 - 1e-4);
  const k = 2 * Math.log((1 - r) / r);
  return clamp(k, min, max);
}

function sortedLfoPoints(
  xs: readonly number[],
  ys: readonly number[],
  curves: readonly number[],
  points: number,
): { xs: readonly number[]; ys: readonly number[]; curves: readonly number[] } {
  let sorted = true;
  for (let i = 1; i < points; i += 1) {
    if (xs[i] < xs[i - 1]) {
      sorted = false;
      break;
    }
  }
  if (sorted) return { xs, ys, curves };
  const order = Array.from({ length: points }, (_, i) => i).sort((a, b) => xs[a] - xs[b]);
  return {
    xs: order.map((i) => xs[i]),
    ys: order.map((i) => ys[i]),
    curves: order.map((i) => curves[i] ?? 0.5),
  };
}

/** Sample a drawn OpenSynth LFO curve at `phase ∈ [0, 1)`, matching the engine. */
export function evaluateLfoCurve(
  xs: readonly number[],
  ys: readonly number[],
  curves: readonly number[],
  count: number,
  phase: number,
): number {
  const points = Math.max(2, Math.min(count, xs.length, ys.length));
  const ordered = sortedLfoPoints(xs, ys, curves, points);
  const sxs = ordered.xs;
  const sys = ordered.ys;
  const scurves = ordered.curves;
  const wrapped = ((phase % 1) + 1) % 1;
  const first = sxs[0];
  const last = sxs[points - 1];
  let low: number;
  let high: number;
  let u: number;
  if (wrapped >= last || wrapped < first) {
    const base = wrapped >= last ? last : last - 1;
    const span = first + 1 - last;
    u = span <= 0 ? 0 : clamp((wrapped - base) / span, 0, 1);
    low = points - 1;
    high = 0;
  } else {
    low = 0;
    high = points - 1;
    while (high - low > 1) {
      const mid = (low + high) >> 1;
      if (sxs[mid] <= wrapped) low = mid;
      else high = mid;
    }
    const span = sxs[high] - sxs[low];
    u = span <= 0 ? 0 : clamp((wrapped - sxs[low]) / span, 0, 1);
  }
  const bend = clamp(scurves[low] ?? 0.5, 0, 1);
  const shaped = evaluateBentSegment(u, bend);
  return clamp(sys[low] + (sys[high] - sys[low]) * shaped, 0, 1);
}

/**
 * Resolve the active LFO breakpoint count matching `oc-synth-core`:
 * explicit `shape.points` wins when present; otherwise infer from authored
 * `x`/`y` pair lengths (>= 2) before falling back to the 3-point default.
 */
export function resolveLfoPointCount(
  explicitPoints: number | undefined,
  xs: readonly number[],
  ys: readonly number[],
): number {
  if (explicitPoints !== undefined && Number.isFinite(explicitPoints)) {
    return Math.max(2, Math.min(MAX_LFO_ENGINE_POINTS, Math.round(explicitPoints)));
  }
  const inferred = Math.min(xs.length, ys.length);
  if (inferred >= 2) {
    return Math.min(MAX_LFO_ENGINE_POINTS, inferred);
  }
  return 3;
}

/** Sample a Path-mode (`shapeType === 1`) OpenSynth LFO at `phase ∈ [0, 1)`, matching `path_shape_value_with`. */
export function evaluateLfoPath(
  xs: readonly number[],
  ys: readonly number[],
  count: number,
  phase: number,
): number {
  const points = Math.max(2, Math.min(count, xs.length, ys.length));
  const ordered = sortedLfoPoints(xs, ys, [], points);
  const sxs = ordered.xs;
  const sys = ordered.ys;
  const wrapped = ((phase % 1) + 1) % 1;
  const first = sxs[0];
  const last = sxs[points - 1];
  let low: number;
  let high: number;
  let u: number;
  if (wrapped >= last || wrapped < first) {
    const base = wrapped >= last ? last : last - 1;
    const span = first + 1 - last;
    u = span <= 0 ? 0 : clamp((wrapped - base) / span, 0, 1);
    low = points - 1;
    high = 0;
  } else {
    low = 0;
    high = points - 1;
    while (high - low > 1) {
      const mid = (low + high) >> 1;
      if (sxs[mid] <= wrapped) low = mid;
      else high = mid;
    }
    const span = sxs[high] - sxs[low];
    u = span <= 0 ? 0 : clamp((wrapped - sxs[low]) / span, 0, 1);
  }
  if (points < 4) {
    return clamp(sys[low] + (sys[high] - sys[low]) * u, 0, 1);
  }
  const previous = sys[(low + points - 1) % points];
  const firstY = sys[low];
  const secondY = sys[high];
  const next = sys[(high + 1) % points];
  const u2 = u * u;
  const u3 = u2 * u;
  const value = 0.5 * (
    2 * firstY
    + (secondY - previous) * u
    + (2 * previous - 5 * firstY + 4 * secondY - next) * u2
    + (3 * firstY - previous - 3 * secondY + next) * u3
  );
  return clamp(value, 0, 1);
}

/** Normalize raw stored LFO arrays into clean sorted breakpoints (default triangle). */
export function lfoBreakpointsFromArrays(
  xs: readonly number[],
  ys: readonly number[],
  curves: readonly number[],
  count: number,
): CurveBreakpoint[] {
  const n = Math.min(count, xs.length, ys.length);
  if (n < 2) {
    return [
      { x: 0, y: 0, bend: 0.5 },
      { x: 0.5, y: 1, bend: 0.5 },
      { x: 1, y: 0, bend: 0.5 },
    ];
  }
  const points: CurveBreakpoint[] = [];
  for (let i = 0; i < n; i += 1) {
    points.push({
      x: clamp(xs[i], 0, 1),
      y: clamp(ys[i], 0, 1),
      bend: clamp(curves[i] ?? 0.5, 0, 1),
    });
  }
  points.sort((a, b) => a.x - b.x);
  return points;
}

/** Build SVG stroke and area-fill path strings for normalized breakpoints. */
export function buildBreakpointSvgPaths(
  points: readonly CurveBreakpoint[],
  viewWidth = 100,
  viewHeight = 52,
  padTop = 6,
  padBottom = 6,
  samplesPerSegment = 24,
): { line: string; fill: string } {
  const bottom = viewHeight - padBottom;
  const usableHeight = Math.max(1, bottom - padTop);
  const toX = (x: number) => clamp(x, 0, 1) * viewWidth;
  const toY = (y: number) => bottom - clamp(y, 0, 1) * usableHeight;
  if (points.length === 0) return { line: "", fill: "" };

  const coords: string[] = [];
  const push = (x: number, y: number) => coords.push(`${toX(x).toFixed(2)},${toY(y).toFixed(2)}`);

  // If the first breakpoint starts after 0, sample the wrap-in segment from x=0 to points[0].x.
  if (points[0].x > 1e-4 && points.length >= 2) {
    const first = points[0];
    const last = points[points.length - 1];
    const span = first.x + 1 - last.x;
    const dy = first.y - last.y;
    const steps =
      Math.abs(dy) <= 1e-6 || Math.abs(last.bend - 0.5) < 1e-4
        ? 1
        : Math.max(4, Math.min(samplesPerSegment, Math.ceil(first.x * 80)));
    for (let s = 0; s < steps; s += 1) {
      const x = (first.x * s) / steps;
      const u = span > 0 ? clamp((x - (last.x - 1)) / span, 0, 1) : 0;
      push(x, last.y + dy * evaluateBentSegment(u, last.bend));
    }
  }

  for (let i = 0; i < points.length; i += 1) {
    const a = points[i];
    push(a.x, a.y);
    if (i + 1 >= points.length) break;
    const b = points[i + 1];
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    if (dx <= 1e-6 || Math.abs(dy) <= 1e-6 || Math.abs(a.bend - 0.5) < 1e-4) {
      continue;
    }
    const steps = Math.max(6, Math.min(samplesPerSegment, Math.ceil(dx * 80)));
    for (let s = 1; s < steps; s += 1) {
      const u = s / steps;
      const y = a.y + dy * evaluateBentSegment(u, a.bend);
      push(a.x + dx * u, y);
    }
  }

  // If the last breakpoint ends before 1, sample the wrap-out segment from last.x to x=1.
  const last = points[points.length - 1];
  if (last.x < 1 - 1e-4 && points.length >= 2) {
    const first = points[0];
    const span = first.x + 1 - last.x;
    const dy = first.y - last.y;
    const tail = 1 - last.x;
    const steps =
      Math.abs(dy) <= 1e-6 || Math.abs(last.bend - 0.5) < 1e-4
        ? 1
        : Math.max(4, Math.min(samplesPerSegment, Math.ceil(tail * 80)));
    for (let s = 1; s <= steps; s += 1) {
      const x = last.x + (tail * s) / steps;
      const u = span > 0 ? clamp((x - last.x) / span, 0, 1) : 0;
      push(x, last.y + dy * evaluateBentSegment(u, last.bend));
    }
  }

  const line = coords.length > 1
    ? `M${coords[0]} L${coords.slice(1).join(" L")}`
    : coords.length === 1
      ? `M${coords[0]}`
      : "";
  const firstX = coords[0]?.split(",")[0] ?? "0";
  const lastX = coords[coords.length - 1]?.split(",")[0] ?? String(viewWidth);
  const fill = coords.length > 1 ? `${line} L${lastX},${bottom.toFixed(2)} L${firstX},${bottom.toFixed(2)} Z` : "";
  return { line, fill };
}

/**
 * Build SVG stroke and area-fill path strings for Path-mode (`shapeType === 1`)
 * LFO shapes: linear when `< 4` points and cyclic Catmull-Rom when `>= 4` points,
 * matching `oc-synth-core::path_shape_value_with` (ignoring `shape.curve`).
 */
export function buildPathSvgPaths(
  points: readonly CurveBreakpoint[],
  viewWidth = 100,
  viewHeight = 52,
  padTop = 6,
  padBottom = 6,
  samplesPerSegment = 24,
): { line: string; fill: string } {
  const bottom = viewHeight - padBottom;
  const usableHeight = Math.max(1, bottom - padTop);
  const toX = (x: number) => clamp(x, 0, 1) * viewWidth;
  const toY = (y: number) => bottom - clamp(y, 0, 1) * usableHeight;
  if (points.length === 0) return { line: "", fill: "" };

  const count = points.length;
  const coords: string[] = [];
  const push = (x: number, y: number) => coords.push(`${toX(x).toFixed(2)},${toY(y).toFixed(2)}`);

  const evalSegment = (low: number, high: number, u: number): number => {
    if (count < 4) {
      return clamp(points[low].y + (points[high].y - points[low].y) * u, 0, 1);
    }
    const previous = points[(low + count - 1) % count].y;
    const firstY = points[low].y;
    const secondY = points[high].y;
    const next = points[(high + 1) % count].y;
    const u2 = u * u;
    const u3 = u2 * u;
    const value = 0.5 * (
      2 * firstY
      + (secondY - previous) * u
      + (2 * previous - 5 * firstY + 4 * secondY - next) * u2
      + (3 * firstY - previous - 3 * secondY + next) * u3
    );
    return clamp(value, 0, 1);
  };

  if (points[0].x > 1e-4 && count >= 2) {
    const first = points[0];
    const last = points[count - 1];
    const span = first.x + 1 - last.x;
    const steps = count < 4 ? 1 : Math.max(4, Math.min(samplesPerSegment, Math.ceil(first.x * 80)));
    for (let s = 0; s < steps; s += 1) {
      const x = (first.x * s) / steps;
      const u = span > 0 ? clamp((x - (last.x - 1)) / span, 0, 1) : 0;
      push(x, evalSegment(count - 1, 0, u));
    }
  }

  for (let i = 0; i < count; i += 1) {
    const a = points[i];
    push(a.x, a.y);
    if (i + 1 >= count) break;
    const b = points[i + 1];
    const dx = b.x - a.x;
    if (dx <= 1e-6 || count < 4) continue;
    const steps = Math.max(6, Math.min(samplesPerSegment, Math.ceil(dx * 80)));
    for (let s = 1; s < steps; s += 1) {
      const u = s / steps;
      push(a.x + dx * u, evalSegment(i, i + 1, u));
    }
  }

  const last = points[count - 1];
  if (last.x < 1 - 1e-4 && count >= 2) {
    const first = points[0];
    const span = first.x + 1 - last.x;
    const tail = 1 - last.x;
    const steps = count < 4 ? 1 : Math.max(4, Math.min(samplesPerSegment, Math.ceil(tail * 80)));
    for (let s = 1; s <= steps; s += 1) {
      const x = last.x + (tail * s) / steps;
      const u = span > 0 ? clamp((x - last.x) / span, 0, 1) : 0;
      push(x, evalSegment(count - 1, 0, u));
    }
  }

  const line = coords.length > 1
    ? `M${coords[0]} L${coords.slice(1).join(" L")}`
    : coords.length === 1
      ? `M${coords[0]}`
      : "";
  const firstX = coords[0]?.split(",")[0] ?? "0";
  const lastX = coords[coords.length - 1]?.split(",")[0] ?? String(viewWidth);
  const fill = coords.length > 1 ? `${line} L${lastX},${bottom.toFixed(2)} L${firstX},${bottom.toFixed(2)} Z` : "";
  return { line, fill };
}

/** Format an LFO breakpoint array for `set_preset_params` (`parse_param_value`). */
export function formatLfoArrayParam(values: readonly number[]): string {
  return `[${values.map((v) => String(roundCoord(v))).join(", ")}]`;
}

/**
 * Exact bend for matching `sin(pi/4) = SQRT1_2` at the midpoint of each quarter-wave
 * so the 5-point sine preset is both smooth and immediately editable by hand.
 */
const SINE_RISE_BEND = roundCoord(midRatioToBend(Math.SQRT1_2));
const SINE_FALL_BEND = roundCoord(midRatioToBend(1 - Math.SQRT1_2));

/** Built-in normalized cycle presets for OpenSynth LFOs. */
export function presetLfoShape(preset: CurvePresetId): LfoShapeData {
  switch (preset) {
    case "triangle":
      return { x: [0, 0.5, 1], y: [0, 1, 0], curve: [0.5, 0.5, 0.5] };
    case "sine":
      return {
        x: [0, 0.25, 0.5, 0.75, 1],
        y: [0.5, 1, 0.5, 0, 0.5],
        curve: [SINE_RISE_BEND, SINE_FALL_BEND, SINE_RISE_BEND, SINE_FALL_BEND, 0.5],
      };
    case "ramp_up":
      return { x: [0, 1], y: [0, 1], curve: [0.5, 0.5] };
    case "ramp_down":
      return { x: [0, 1], y: [1, 0], curve: [0.5, 0.5] };
    case "square":
      return { x: [0, 0.5, 0.5, 1], y: [1, 1, 0, 0], curve: [0.5, 0.5, 0.5, 0.5] };
    case "pluck":
      return { x: [0, 1], y: [1, 0], curve: [0.24, 0.5] };
    case "pulse":
      return { x: [0, 0.25, 0.25, 1], y: [1, 1, 0, 0], curve: [0.5, 0.5, 0.5, 0.5] };
    case "stairs":
      return {
        x: [0, 0.25, 0.25, 0.5, 0.5, 0.75, 0.75, 1],
        y: [0, 0, 0.3333, 0.3333, 0.6667, 0.6667, 1, 1],
        curve: [0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5],
      };
  }
}

export interface AutomationShapeOptions {
  preset: CurvePresetId;
  cycles: number;
  lengthQuarters: number;
  min: number;
  max: number;
  invert?: boolean;
  encode: (value: number) => AuthoredAutomationValue;
}

function gcd(a: number, b: number): number {
  let x = Math.abs(a);
  let y = Math.abs(b);
  while (y !== 0) {
    const r = x % y;
    x = y;
    y = r;
  }
  return x || 1;
}

function formatRationalQuarters(num: number, den: number): string {
  if (num <= 0) return "0q";
  const divisor = gcd(num, den);
  const n = num / divisor;
  const d = den / divisor;
  return d === 1 ? `${n}q` : `${n}/${d}q`;
}

/**
 * Generate compact, strictly-increasing, exact-rational automation anchors
 * using native `.ocp` curve primitives (`half_sine`, `linear`, `stairs`, `exponential`).
 */
export function generateAutomationShape(
  options: AutomationShapeOptions,
): ClipAutomationReplacePoint[] {
  const cycles = Math.max(1, Math.min(MAX_AUTOMATION_SHAPE_CYCLES, Math.round(options.cycles)));
  const safeLength = Number.isFinite(options.lengthQuarters) && options.lengthQuarters > 0
    ? options.lengthQuarters
    : 0.25;
  // Keep generated fractions within `.ocp`'s denominator budget (<= 128) while
  // never exceeding `safeLength`, falling back to a smaller power-of-2 grid
  // only for ultra-short clips below 1/128q.
  const ticksPerQuarter = safeLength < 1 / 128
    ? 2 ** Math.ceil(Math.log2(1 / safeLength))
    : 96;
  const lengthTicks = Math.max(1, Math.floor(safeLength * ticksPerQuarter + 1e-9));
  const low = options.invert ? options.max : options.min;
  const high = options.invert ? options.min : options.max;
  const encodeValue = (v: number) => options.encode(Number(v.toPrecision(6)));
  const points: ClipAutomationReplacePoint[] = [];

  const push = (num: number, den: number, value: number, shape?: ClipAutomationShape) => {
    points.push({
      position: formatRationalQuarters(num, den),
      value: encodeValue(value),
      ...(shape ? { shape } : {}),
    });
  };

  switch (options.preset) {
    case "triangle":
    case "sine": {
      const curve = options.preset === "sine" ? "half_sine" : "linear";
      const den = ticksPerQuarter * cycles * 2;
      for (let c = 0; c < cycles; c += 1) {
        push(lengthTicks * (2 * c), den, low, { curve });
        push(lengthTicks * (2 * c + 1), den, high, { curve });
      }
      push(lengthTicks * (2 * cycles), den, low, { curve: "linear" });
      return points;
    }

    case "square": {
      const den = ticksPerQuarter * cycles * 2;
      for (let c = 0; c < cycles; c += 1) {
        push(lengthTicks * (2 * c), den, high, { curve: "stairs" });
        push(lengthTicks * (2 * c + 1), den, low, { curve: "stairs" });
      }
      push(lengthTicks * (2 * cycles), den, low, { curve: "linear" });
      return points;
    }

    case "pulse": {
      const den = ticksPerQuarter * cycles * 4;
      for (let c = 0; c < cycles; c += 1) {
        push(lengthTicks * (4 * c), den, high, { curve: "stairs" });
        push(lengthTicks * (4 * c + 1), den, low, { curve: "stairs" });
      }
      push(lengthTicks * (4 * cycles), den, low, { curve: "linear" });
      return points;
    }

    case "stairs": {
      const steps = 4;
      const den = ticksPerQuarter * cycles * steps;
      for (let c = 0; c < cycles; c += 1) {
        for (let s = 0; s < steps; s += 1) {
          const level = low + ((high - low) * s) / (steps - 1);
          push(lengthTicks * (steps * c + s), den, level, { curve: "stairs" });
        }
      }
      push(lengthTicks * (steps * cycles), den, high, { curve: "linear" });
      return points;
    }

    case "ramp_up":
    case "ramp_down":
    case "pluck": {
      const start = options.preset === "ramp_up" ? low : high;
      const finish = options.preset === "ramp_up" ? high : low;
      const segmentShape: ClipAutomationShape =
        options.preset === "pluck"
          ? { curve: "exponential", curvature: -4 }
          : { curve: "linear" };
      if (cycles === 1) {
        push(0, 1, start, segmentShape);
        push(lengthTicks, ticksPerQuarter, finish, { curve: "linear" });
        return points;
      }
      // Automation clips require strictly increasing timestamps, so repeated
      // saw/pluck cycles place a brief stair-held peak just before the next
      // cycle reset while keeping reduced denominators within the 128 limit.
      let subSteps = 2;
      for (const candidate of [32, 16, 8, 4, 2]) {
        const candidateDen = ticksPerQuarter * cycles * candidate;
        if (candidateDen / gcd(lengthTicks, candidateDen) <= 128) {
          subSteps = candidate;
          break;
        }
      }
      const den = ticksPerQuarter * cycles * subSteps;
      for (let c = 0; c < cycles; c += 1) {
        push(lengthTicks * (subSteps * c), den, start, segmentShape);
        if (c < cycles - 1) {
          push(lengthTicks * (subSteps * (c + 1) - 1), den, finish, { curve: "stairs" });
        }
      }
      push(lengthTicks * (subSteps * cycles), den, finish, { curve: "linear" });
      return points;
    }
  }
}
