import { batch, createEffect, createMemo, createSignal, For, on, onCleanup, Show, untrack } from "solid-js";
import { AUTOMATION_CURVES } from "../data/automationCurves.gen";
import { useDocumentDraft } from "../stores/documentAdmission";
import { terminalEditing } from "../stores/externalProjectChanges";
import { isSecondaryClick } from "../stores/gesture";
import { gridDivision } from "../stores/grid";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { editClipAutomation, type AuthoredAutomationValue, type AutomationSeconds, type ClipAutomationChange, type ClipAutomationShape,
  type ClipEditTarget } from "../stores/projectApi";
import type { AutomationCurve, AutomationPoint, BarBeat } from "../types/project";
import { automationValueBounds, clampToBounds } from "../utils/automationBounds";
import { lanePolyline, valueToY, yToValue, type LaneDomain, type LaneTiming } from "../utils/automationRow";
import { bezierControlPoint } from "../utils/bezier";
import { fixedStep, type Level, type Step } from "../utils/clipMusic";
import { clipPosition, decodeExactDecimal, exactDecimalText, isPitchAutomationTarget } from "../utils/clipRows";
import { clipAutomationTiming } from "../utils/clipAutomationTiming";
import { beginPointerDrag } from "../utils/pointerDrag";
import {
  MAX_AUTOMATION_SHAPE_CYCLES,
  curvatureToMidRatio,
  generateAutomationShape,
  midRatioToCurvature,
  type CurvePresetId,
} from "../utils/curveShapes";
import { changedSlots, rememberRetainedSlots } from "../utils/retainedSlots";
import { firstAfter, type ProjectClock } from "../utils/projectClock";
import { CurvePresetStrip } from "./CurvePresetStrip";
import "./ClipAutomationEditor.css";

type Props = { data: unknown; target: ClipEditTarget; origin: number; length: number; timingPlacement?: number;
  revision: number; clock: ProjectClock };
type Position = BarBeat & { authored?: string };
type Anchor = ClipAutomationShape & {
  id: number;
  position?: Position | null;
  value: AuthoredAutomationValue;
};
type Lane = { target?: unknown; points?: Anchor[]; step?: Step };
type TimedAnchor = Anchor & { quarter: number; time: string };
type TimedLane = {
  points: readonly Anchor[]; anchors: TimedAnchor[]; slots: Map<number, number>;
  clock: ProjectClock; origin: number; advance: number; latest: number;
};
type CurveBase = {
  points: TimedAnchor[]; range: LaneDomain; scale: number; timing?: LaneTiming;
  ordered: number[]; order: Uint32Array; strokes: string[];
};
const emptyAnchors: readonly Anchor[] = [];
const handleFields = ["x1", "y1", "x2", "y2"] as const;
const handleIndices = [0, 1] as const;
type HandleField = typeof handleFields[number];
type Bezier = NonNullable<ClipAutomationShape["bezier"]>;
type Fields = { position: string; value: string; frequency: string; silent: boolean; curve: AutomationCurve | "bezier"; shaping: string }
  & Record<HandleField, string>;
type Preview = { id: number; quarter?: number; value?: AuthoredAutomationValue; shape?: ClipAutomationShape };
type Draft = { point?: TimedAnchor; source: AuthoredAutomationValue; initial: Fields; fields: Fields };
type Scalar = { value: number; unit: string; encode: (value: number) => AuthoredAutomationValue };
const t = i18n.t;
const curves: AutomationCurve[] = ["linear", "stairs", "half_sine", "smooth", "exponential"];
const width = 800, height = 200;
const visibleAnchors = 180;
const curveChunk = 512;
const clamp = (n: number, low: number, high: number) => Math.min(high, Math.max(low, n));
const fraction = (n: number, d: number) => n % d ? n + "/" + d + "q" : n / d + "q";
const compact = (n: number) => String(Number(n.toPrecision(6)));
const defaultBezier: Bezier = [.25, .25, .75, .75];

const gainOf = (value: AuthoredAutomationValue) => "Level" in value ? value.Level : "Band" in value ? value.Band.gain : undefined;
const withGain = (value: AuthoredAutomationValue, gain: Level): AuthoredAutomationValue =>
  "Band" in value ? { Band: { ...value.Band, gain } } : { Level: gain };
const frequencyOf = (value: AuthoredAutomationValue) => "Band" in value ? value.Band.frequency : undefined;

function secondsText(seconds: AutomationSeconds): string {
  return exactDecimalText(seconds);
}

function encodeSeconds(text: string): { Seconds: AutomationSeconds } | undefined {
  const match = /^([+-]?)(\d*)(?:\.(\d*))?\s*(ms|s)?$/.exec(text.trim());
  if (!match) return;
  const [, sign, whole, fraction = "", unit] = match;
  if (!whole && !fraction) return;
  let digits = (whole + fraction).replace(/^0+/, "") || "0";
  let scale = fraction.length + (unit === "ms" ? 3 : 0);
  if (digits === "0") return { Seconds: { mantissa: 0, scale: 0 } };
  const trailing = Math.min(scale, digits.length - digits.replace(/0+$/, "").length);
  if (trailing) {
    scale -= trailing;
    digits = digits.slice(0, -trailing);
  }
  if (scale > 18 || digits.length > 39) return;
  const magnitude = BigInt(digits);
  if (magnitude >= (1n << 127n)) return;
  const mantissa = sign === "-" ? "-" + digits : digits;
  return { Seconds: magnitude <= BigInt(Number.MAX_SAFE_INTEGER) ? { mantissa: Number(mantissa), scale }
    : { exact_mantissa: mantissa, scale } };
}

function scalar(value: AuthoredAutomationValue): Scalar | undefined {
  const level = gainOf(value);
  if (level !== undefined) {
    if (level === "Silence" || "Db" in level) return {
      value: level === "Silence" ? -Infinity : level.Db,
      unit: "dB", encode: n => withGain(value, { Db: n }),
    };
    return { value: level.Percent, unit: "%", encode: n => withGain(value, { Percent: n }) };
  }
  if ("Seconds" in value) return {
    value: decodeExactDecimal(value.Seconds) ?? 0, unit: "s",
    encode: n => ({ Seconds: { mantissa: Math.round(n * 1e6), scale: 6 } }),
  };
  const units = { Number: "", Hertz: "Hz", Kilohertz: "kHz", Semitones: "st",
    Cents: "ct", TruePeak: "dBTP", Bool: "" };
  for (const key of Object.keys(units) as (keyof typeof units)[]) {
    if (!(key in value)) continue;
    const n = (value as unknown as Record<typeof key, number | boolean>)[key];
    return {
      value: Number(n), unit: units[key],
      encode: next => ({ [key]: key === "Bool" ? next >= .5 : next }) as AuthoredAutomationValue,
    };
  }
}

function sourceText(value: AuthoredAutomationValue): string {
  if ("Seconds" in value) return secondsText(value.Seconds);
  const numeric = scalar(value);
  if (numeric) return Number.isFinite(numeric.value) ? String(numeric.value) : "0";
  if ("Symbol" in value) return value.Symbol;
  if ("Text" in value) return value.Text;
  if ("Ratio" in value) return value.Ratio.join(":");
  return "";
}

function encode(value: AuthoredAutomationValue, text: string): AuthoredAutomationValue | undefined {
  if ("Seconds" in value) return encodeSeconds(text);
  if ("Symbol" in value) return text.trim() ? { Symbol: text.trim() } : undefined;
  if ("Text" in value) return { Text: text };
  if ("Ratio" in value) {
    const [a, b, ...extra] = text.split(":").map(part => part.trim());
    return a && b && !extra.length && [a, b].every(n => Number.isFinite(Number(n)))
      ? { Ratio: [Number(a), Number(b)] } : undefined;
  }
  const numeric = scalar(value);
  const n = text.trim() === "" ? NaN : Number(text);
  return numeric && Number.isFinite(n) ? numeric.encode(n) : undefined;
}

// WebKit exposes a normalized value while it holds an incomplete decimal
// in its editor. Reassigning that value would discard the decimal separator
// and move the caret. Only synchronize a real external change.
function bindDraftValue(input: HTMLInputElement, value: () => string) {
  createEffect(() => {
    const next = value();
    if (input.value !== next) input.value = next;
  });
}

function fieldsFor(point: TimedAnchor | undefined, source: AuthoredAutomationValue, position: string): Fields {
  const curve = point?.bezier ? "bezier" : point?.curve ?? "linear";
  const frequency = frequencyOf(source);
  const [x1, y1, x2, y2] = point?.bezier ?? defaultBezier;
  return { position, value: sourceText(source), curve, silent: gainOf(source) === "Silence",
    x1: String(x1), y1: String(y1), x2: String(x2), y2: String(y2),
    frequency: frequency ? String("Hertz" in frequency ? frequency.Hertz : frequency.Kilohertz) : "",
    shaping: curve === "smooth" ? String(point?.tension ?? 1)
      : curve === "exponential" ? String(point?.curvature ?? AUTOMATION_CURVES.curvature.default) : "" };
}

function shapeFor(fields: Fields): ClipAutomationShape | undefined {
  if (fields.curve === "bezier") {
    const [x1, y1, x2, y2] = handleFields.map(field => fields[field].trim() ? Number(fields[field]) : NaN);
    if (![x1, y1, x2, y2].every(unitCoordinate)) return;
    return { curve: null, bezier: [x1, y1, x2, y2] };
  }
  if (fields.curve !== "smooth" && fields.curve !== "exponential") return { curve: fields.curve };
  const n = fields.shaping.trim() ? Number(fields.shaping) : NaN;
  if (fields.curve === "smooth") return n >= 0 && n <= 1 ? { curve: fields.curve, tension: n } : undefined;
  const { min, max } = AUTOMATION_CURVES.curvature;
  return n >= min && n <= max ? { curve: fields.curve, curvature: n } : undefined;
}

const unitCoordinate = (value: number) => value >= 0 && value <= 1;

function editedValue({ fields, initial, source }: Draft): AuthoredAutomationValue | undefined {
  let value = source;
  if (fields.value !== initial.value || fields.silent !== initial.silent) {
    const updated = fields.silent ? withGain(source, "Silence") : encode(source, fields.value);
    if (!updated) return;
    value = updated;
  }
  if ("Band" in value && fields.frequency !== initial.frequency) {
    const frequency = fields.frequency.trim() ? Number(fields.frequency) : NaN;
    if (!Number.isFinite(frequency) || frequency <= 0) return;
    return { Band: { ...value.Band, frequency: "Hertz" in value.Band.frequency
      ? { Hertz: frequency } : { Kilohertz: frequency } } };
  }
  return value;
}

function changeFor(draft: Draft): ClipAutomationChange | undefined {
  const { fields, initial, point, source } = draft;
  const position = fields.position.trim();
  const value = editedValue(draft);
  if (!position || value === undefined) return;
  if (!point) {
    const shape = shapeFor(fields);
    return shape && { action: "insert", position, value, shape };
  }
  const change: Extract<ClipAutomationChange, { action: "update" }> = { action: "update", point_id: point.id };
  if (fields.position !== initial.position) change.position = position;
  if (value !== source) change.value = value;
  if (fields.curve !== initial.curve || fields.shaping !== initial.shaping ||
    (fields.curve === "bezier" && handleFields.some(field => fields[field] !== initial[field]))) {
    const shape = shapeFor(fields);
    if (!shape) return;
    change.shape = shape;
  }
  return change.position !== undefined || change.value !== undefined || change.shape !== undefined ? change : undefined;
}

export function ClipAutomationEditor(props: Props) {
  const [selectedId, setSelectedId] = createSignal<number>();
  const [edit, setEdit] = createSignal<Draft>();
  const [ghost, setGhost] = createSignal<Preview>();
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<"failed" | "position" | "stale">();
  const [shapeOpen, setShapeOpen] = createSignal(false);
  const [shapePreset, setShapePreset] = createSignal<CurvePresetId>("sine");
  const [shapeCycles, setShapeCycles] = createSignal("2");
  const [shapeMin, setShapeMin] = createSignal("");
  const [shapeMax, setShapeMax] = createSignal("");
  const [shapeInvert, setShapeInvert] = createSignal(false);
  let stopDrag: (() => void) | undefined;
  let graph!: HTMLDivElement;
  let inspector: HTMLFormElement | undefined;
  let alive = true;
  onCleanup(() => { alive = false; stopDrag?.(); });
  const context = createMemo(() => ({
    generation: store.documentIdentity().generation, path: store.filePath(), revision: props.revision,
    target: props.target, timingPlacement: props.timingPlacement, division: gridDivision(),
  }));
  const sourceIdentity = createMemo(() => {
    const { generation, path, revision, target, timingPlacement } = context();
    return JSON.stringify([generation, path, revision, target.scope, target.placement_id, target.clip_id, timingPlacement]);
  });
  createEffect(on(sourceIdentity, () => {
    setEdit(undefined);
    setError(undefined);
    setShapeOpen(false);
  }, { defer: true }));
  createEffect(on(context, () => stopDrag?.(), { defer: true }));
  createEffect(() => { if (terminalEditing() || store.documentLoadPending) stopDrag?.(); });

  const exactPosition = (quarter: number, division = gridDivision()) => fraction(Math.round(quarter * division), division);
  const lane = () => props.data as Lane;
  const pitch = createMemo(() => isPitchAutomationTarget(lane().target));
  const pitchTiming = createMemo(() => pitch() ? clipAutomationTiming(props.clock, props.origin, 1) : undefined);
  const chartScalar = (value: AuthoredAutomationValue): Scalar | undefined => pitch() && "Semitones" in value
    ? { value: value.Semitones * 100, unit: "ct", encode: n => ({ Semitones: n / 100 }) }
    : scalar(value);
  const timed = createMemo<TimedLane>(previous => {
    const { points = emptyAnchors, step } = lane();
    const origin = props.origin, clock = props.clock;
    const advance = fixedStep(step) ?? 0;
    const edits = previous && previous.clock === clock && Object.is(previous.origin, origin) &&
      previous.advance === advance && changedSlots(previous.points, points);
    if (previous && edits && edits.every(i => previous.points[i].id === points[i].id &&
      previous.points[i].position === points[i].position)) {
      if (previous.points === points) return previous;
      const anchors = previous.anchors.slice();
      for (const i of edits) {
        const { quarter, time } = anchors[i];
        anchors[i] = { ...points[i], quarter, time };
      }
      rememberRetainedSlots(previous.anchors, anchors, edits);
      return { ...previous, points, anchors };
    }
    const slots = new Map<number, number>();
    let cursor = 0, latest = 0;
    const anchors = points.map((point, i) => {
      slots.set(point.id, i);
      const quarter = point.position ? clipPosition(point.position, clock, origin) : cursor;
      cursor = quarter + advance;
      latest = Math.max(latest, quarter);
      return { ...point, quarter, time: point.position?.authored ?? compact(quarter) + "q" };
    });
    return { points, anchors, slots, clock, origin, advance, latest };
  });
  const anchors = () => timed().anchors;
  const slot = (id: number | undefined) => id === undefined ? undefined : timed().slots.get(id);
  const index = createMemo(() => slot(selectedId()) ?? 0);
  const selected = () => anchors()[index()];
  const draft = createMemo(() => {
    if (edit()) return edit();
    const point = selected();
    if (!point) return;
    const initial = fieldsFor(point, point.value, point.time);
    return { point, source: point.value, initial, fields: initial };
  });
  const change = createMemo(() => { const next = draft(); return next && changeFor(next); });
  const [valueFocused, setValueFocused] = createSignal(false);
  function displayedValue(draft: Draft) {
    const { value, silent } = draft.fields;
    if (silent) return "";
    if ("Seconds" in draft.source) return value;
    const numeric = Number(value);
    // Only the unfocused presentation is compact. Editing and submission
    // both use the original field string, including its full precision.
    return !valueFocused() && scalar(draft.source) && value.trim() && Number.isFinite(numeric)
      ? compact(numeric) : value;
  }
  const owner = useDocumentDraft(() => edit() ?? ghost(), "clip");
  const blocked = () => busy() || terminalEditing() || !!store.dslDraft() || store.clipEditBlocked(owner)
    || store.documentLoadPending || store.documentDecisionActive();

  const end = createMemo(() => Math.max(.25, props.length, timed().latest));
  const bounds = (value: AuthoredAutomationValue) => automationValueBounds(lane().target, value);
  // A target with a known finite range draws that whole range, widened to any
  // authored value outside it, so a drag can reach every value it accepts.
  let domainBase: { anchors: TimedAnchor[]; span?: LaneDomain } | undefined;
  const domain = createMemo<LaneDomain>(previous => {
    let min = Infinity, max = -Infinity;
    const points = anchors(), before = domainBase, first = points[0];
    const known = first && bounds(first.value);
    const span = known && Number.isFinite(known.min) && Number.isFinite(known.max) ? known : undefined;
    domainBase = { anchors: points, span };
    // Inside the same fixed target range, these edits cannot add or remove
    // an authored outlier. The range remains valid without another walk.
    if (previous && before && span && before.span?.min === span.min && before.span.max === span.max &&
      changedSlots(before.anchors, points)?.every(i => [before.anchors[i], points[i]].every(point => {
        const n = chartScalar(point.value)?.value ?? NaN;
        return n >= span.min && n <= span.max;
      }))) return previous;
    for (const point of points) {
      const n = chartScalar(point.value)?.value;
      if (n === -Infinity) {
        min = Math.min(min, span?.min ?? -60);
        max = Math.max(max, span ? span.min : 0);
      }
      if (n === undefined || !Number.isFinite(n)) continue;
      min = Math.min(min, n);
      max = Math.max(max, n);
    }
    if (span) return { min: Math.min(min, span.min), max: Math.max(max, span.max) };
    if (!Number.isFinite(min) || (min >= 0 && max <= 1)) return { min: 0, max: 1 };
    const pad = Math.max((max - min) * .08, Math.abs(max) * .025, .001);
    return { min: min - pad, max: max + pad };
  });
  const axisUnit = () => {
    const first = anchors()[0];
    return first ? chartScalar(first.value)?.unit ?? "" : "";
  };
  const axis = createMemo(() => {
    const { min, max } = domain();
    return [max, (min + max) / 2, min].map(n => [compact(n), axisUnit()].filter(Boolean).join(" "));
  });
  const ghostSlot = createMemo(() => {
    const dragged = slot(ghost()?.id);
    return dragged === index() ? undefined : dragged;
  });
  const visible = createMemo(() => {
    const points = anchors();
    const stride = Math.ceil(points.length / visibleAnchors);
    const indices = new Set<number>();
    for (let i = 0; i < points.length; i += stride) indices.add(i);
    if (points.length) {
      indices.add(index());
      indices.add(points.length - 1);
    }
    const dragged = ghostSlot();
    if (dragged !== undefined) indices.add(dragged);
    return new Map([...indices].sort((a, b) => a - b).map(i => [points[i].id, points[i]]));
  });
  const preview = createMemo<Preview | undefined>(() => {
    const move = ghost();
    if (move) return move;
    const patch = change();
    return patch?.action === "update" && (patch.value !== undefined || patch.shape !== undefined)
      ? { shape: patch.shape, id: patch.point_id, value: patch.value }
      : undefined;
  });
  const plotted = (point: TimedAnchor, update = preview()): TimedAnchor => update?.id === point.id
    ? { ...point, ...(update.shape && { tension: null, curvature: null, bezier: null, ...update.shape }),
      quarter: update.quarter ?? point.quarter, value: update.value ?? point.value }
    : point;

  function redrawChunks(strokes: string[], ranks: readonly number[], draw: (chunk: number) => string) {
    const changed = new Set<number>();
    for (const rank of ranks) {
      if (rank < 0) continue;
      const chunk = Math.floor(rank / curveChunk);
      changed.add(chunk);
      if (chunk && rank % curveChunk === 0) changed.add(chunk - 1);
    }
    if (!changed.size) return strokes;
    const next = strokes.slice();
    for (const chunk of changed) next[chunk] = draw(chunk);
    return next;
  }

  function buildCurve(points: TimedAnchor[], range: LaneDomain, scale: number, previous?: CurveBase) {
    const timing = pitchTiming() && clipAutomationTiming(props.clock, props.origin, scale);
    const edits = previous && previous.range === range && previous.scale === scale &&
      previous.timing === pitchTiming() && changedSlots(previous.points, points);
    const reuse = previous && edits && edits.every(i => !!previous.order[i] === !!chartScalar(points[i].value));
    let ordered: number[], order: Uint32Array;
    if (reuse) {
      ({ ordered, order } = previous);
    } else {
      ordered = [];
      let previousQuarter = -Infinity, needsSort = false;
      points.forEach((point, i) => {
        if (!chartScalar(point.value)) return;
        needsSort ||= point.quarter < previousQuarter;
        previousQuarter = point.quarter;
        ordered.push(i);
      });
      if (needsSort) ordered.sort((a, b) => points[a].quarter - points[b].quarter);
      order = new Uint32Array(points.length);
      ordered.forEach((slot, i) => { order[slot] = i + 1; });
    }
    const first = ordered[0];

    function draw(indices: readonly number[], changedSlot?: number, changed?: TimedAnchor,
      start = 0, stop = indices.length) {
      const quarters = new Map<BarBeat, number>();
      const vertices: AutomationPoint[] = [];
      for (let at = start; at < stop; at++) {
        const i = indices[at];
        const current = i === changedSlot && changed ? changed : points[i];
        const n = chartScalar(current.value)?.value;
        if (n === undefined) continue;
        const position = { bar: 1, beat: 1, subdivision: 0 };
        quarters.set(position, current.quarter);
        vertices.push({ position, value: { Number: n === -Infinity ? range.min : n },
          curve: current.curve ?? "linear", tension: current.tension ?? undefined,
          curvature: current.curvature ?? undefined, bezier: current.bezier });
      }
      return lanePolyline({ points: vertices }, p => quarters.get(p) ?? 0, scale, range, height, true, timing).replaceAll(" ", "L");
    }
    const prefix = (point: TimedAnchor) => {
      const n = chartScalar(point.value)?.value;
      return `M0,${valueToY(n === -Infinity ? range.min : n!, range, height)}L`;
    };
    // Each chunk also draws the segment to its following anchor. Splitting
    // compression at these seams retains both sides' extrema, even in the
    // same pixel column. The shared vertex keeps the stroke continuous.
    const drawChunk = (chunk: number, changedSlot?: number, changed?: TimedAnchor) =>
      draw(ordered, changedSlot, changed, chunk * curveChunk, Math.min(ordered.length, (chunk + 1) * curveChunk + 1));
    const strokes = reuse
      ? redrawChunks(previous.strokes, edits.map(i => order[i] - 1), drawChunk)
      : Array.from({ length: Math.ceil(ordered.length / curveChunk) }, (_, chunk) => drawChunk(chunk));
    const base = first === undefined ? "" : prefix(points[first]) + strokes.join("L") + `H${width}`;
    return { points, range, scale, timing: pitchTiming(), first, ordered, order, strokes, base, prefix, draw, drawChunk };
  }

  const curve = createMemo<ReturnType<typeof buildCurve>>(previous => buildCurve(anchors(), domain(), width / end(), previous));
  const path = createMemo(() => {
    const chart = curve(), update = preview();
    const changedSlot = slot(update?.id);
    if (!update || changedSlot === undefined) return chart.base;
    const rank = chart.order[changedSlot] - 1;
    if (rank < 0) return chart.base;
    const changed = plotted(chart.points[changedSlot], update);
    const pointAt = (i: number) => i === changedSlot ? changed : chart.points[i];
    const compare = (i: number) => changed.quarter - chart.points[i].quarter || changedSlot - i;
    if ((rank > 0 && compare(chart.ordered[rank - 1]) < 0) ||
        (rank + 1 < chart.ordered.length && compare(chart.ordered[rank + 1]) > 0)) {
      // A mixed clock can place authored neighbours out of time order.
      // Replay the curve in resolved time order if the point crosses.
      const reordered = chart.ordered.slice().sort((a, b) => pointAt(a).quarter - pointAt(b).quarter || a - b);
      return chart.prefix(pointAt(reordered[0])) + chart.draw(reordered, changedSlot, changed) + `H${width}`;
    }
    const strokes = redrawChunks(chart.strokes, [rank], chunk => chart.drawChunk(chunk, changedSlot, changed));
    return chart.prefix(pointAt(chart.first)) + strokes.join("L") + `H${width}`;
  });

  const handles = createMemo(() => {
    const point = selected();
    if (!point) return;
    const chart = curve(), start = plotted(point);
    const following = chart.ordered[chart.order[index()]];
    const next = chart.points[following];
    if (!start.bezier || !next || start.quarter >= next.quarter) return;
    const a = chartScalar(start.value)?.value, b = chartScalar(next.value)?.value;
    if (a === undefined || b === undefined) return;
    const from = { x: start.quarter / end(), y: valueToY(a, chart.range, 1) };
    const to = { x: next.quarter / end(), y: valueToY(b, chart.range, 1) };
    const [x1, y1, x2, y2] = start.bezier;
    const timing = pitchTiming();
    const startTime = timing?.timeAt(start.quarter) ?? start.quarter;
    const endTime = timing?.timeAt(next.quarter) ?? next.quarter;
    const control = (x: number, y: number) => {
      const point = bezierControlPoint(from, to, x, y);
      return timing ? { ...point, x: timing.xAt(startTime + (endTime - startTime) * x) / end() } : point;
    };
    return { id: start.id, value: start.value, from, to, bezier: start.bezier,
      points: [control(x1, y1), control(x2, y2)],
      progressAt(x: number) {
        return ((timing?.timeAt(x * end()) ?? x * end()) - startTime) / (endTime - startTime);
      },
    };
  });

  const segmentBend = createMemo(() => {
    const point = selected();
    if (!point) return;
    const chart = curve(), start = plotted(point);
    const following = chart.ordered[chart.order[index()]];
    const next = chart.points[following];
    if (!next || start.quarter >= next.quarter || start.bezier) return;
    const activeCurve = start.curve ?? "linear";
    if (activeCurve !== "linear" && activeCurve !== "exponential") return;
    const a = chartScalar(start.value)?.value, b = chartScalar(next.value)?.value;
    if (a === undefined || b === undefined || !Number.isFinite(a) || !Number.isFinite(b) || Math.abs(b - a) < 1e-6) return;
    const timing = pitchTiming();
    const startTime = timing?.timeAt(start.quarter) ?? start.quarter;
    const endTime = timing?.timeAt(next.quarter) ?? next.quarter;
    const midX = timing ? timing.xAt((startTime + endTime) / 2) / end() : (start.quarter + next.quarter) / 2 / end();
    const curvature = activeCurve === "exponential" ? (start.curvature ?? 0) : 0;
    const midValue = a + (b - a) * curvatureToMidRatio(curvature);
    return {
      id: start.id,
      value: start.value,
      a,
      b,
      x: clamp(midX, 0, 1),
      y: clamp(valueToY(midValue, chart.range, 1), 0, 1),
      range: chart.range,
    };
  });

  const shapeSampleValue = () => selected()?.value ?? anchors()[0]?.value;
  const canGenerateShape = createMemo(() => {
    const sample = shapeSampleValue();
    return !!sample && !!chartScalar(sample) && !("Bool" in sample);
  });

  function shapeDefaultRange(sample: AuthoredAutomationValue | undefined): LaneDomain {
    const limits = sample ? bounds(sample) : undefined;
    let min = Infinity;
    let max = -Infinity;
    for (const point of anchors()) {
      const n = chartScalar(point.value)?.value;
      if (n !== undefined && Number.isFinite(n)) {
        min = Math.min(min, n);
        max = Math.max(max, n);
      }
    }
    const anchorMin = Number.isFinite(min) ? min : 0;
    const anchorMax = Number.isFinite(max) ? max : 1;
    const low = limits && Number.isFinite(limits.min)
      ? clampToBounds(Math.min(anchorMin, limits.min), limits)
      : anchorMin;
    const high = limits && Number.isFinite(limits.max)
      ? clampToBounds(Math.max(anchorMax, limits.max), limits)
      : anchorMax;
    return low <= high ? { min: low, max: high } : { min: high, max: low };
  }

  function toggleShapeBar() {
    if (shapeOpen()) {
      setShapeOpen(false);
      return;
    }
    const { min: low, max: high } = shapeDefaultRange(shapeSampleValue());
    batch(() => {
      setShapeMin(compact(low));
      setShapeMax(compact(high));
      setShapeOpen(true);
    });
  }

  function applyGeneratedShape() {
    if (blocked() || edit()) return;
    const sample = shapeSampleValue();
    if (!sample) return;
    const codec = chartScalar(sample);
    if (!codec) return;
    const cycles = Math.max(1, Math.min(MAX_AUTOMATION_SHAPE_CYCLES, Math.round(Number(shapeCycles()) || 1)));
    const parsedMin = shapeMin().trim() === "" ? NaN : Number(shapeMin());
    const parsedMax = shapeMax().trim() === "" ? NaN : Number(shapeMax());
    const fallback = shapeDefaultRange(sample);
    const limits = bounds(sample);
    const min = clampToBounds(Number.isFinite(parsedMin) ? parsedMin : fallback.min, limits);
    const max = clampToBounds(Number.isFinite(parsedMax) ? parsedMax : fallback.max, limits);
    const span = props.length > 0 ? props.length : end();
    const points = generateAutomationShape({
      preset: shapePreset(),
      cycles,
      lengthQuarters: span,
      min,
      max,
      invert: shapeInvert(),
      encode: codec.encode,
    });
    void commit({ action: "replace", points });
  }

  function dragBend(event: PointerEvent & { currentTarget: HTMLButtonElement }) {
    const segment = segmentBend();
    const exact = edit();
    if (!segment || blocked() || (exact && exact.point?.id !== segment.id) || isSecondaryClick(event) || event.button !== 0) return;
    const box = graph.getBoundingClientRect();
    if (!box.width || !box.height) return;
    const { currentTarget: target, pointerId, clientY } = event;
    const before = context();
    target.focus({ preventScroll: true });
    let shape: ClipAutomationShape | undefined;
    const move = (_x: number, y: number) => {
      shape = undefined;
      if (context() === before && Math.abs(y - clientY) >= 3) {
        const dragValue = yToValue(y - box.top, segment.range, box.height);
        const ratio = clamp((dragValue - segment.a) / (segment.b - segment.a), 0.002, 0.998);
        const curvature = Number(midRatioToCurvature(ratio).toFixed(2));
        shape = Math.abs(curvature) < 0.15
          ? { curve: "linear" }
          : { curve: "exponential", curvature };
      }
      setGhost(shape && { id: segment.id, shape, value: segment.value });
    };
    dragGraphPoint(target, pointerId, box, move, () => {
      if (!shape || context() !== before || blocked()) return;
      if (exact && edit() === exact) {
        batch(() => {
          update("curve", shape!.curve ?? "linear");
          if (shape!.curve === "exponential" && shape!.curvature !== undefined) {
            update("shaping", String(shape!.curvature));
          }
        });
      } else if (!edit()) {
        void commit({ action: "update", point_id: segment.id, shape }, before);
      }
    });
  }

  function resetBend() {
    const segment = segmentBend();
    if (!segment || blocked()) return;
    const exact = edit();
    if (exact && exact.point?.id === segment.id) {
      update("curve", "linear");
    } else if (!exact) {
      void commit({ action: "update", point_id: segment.id, shape: { curve: "linear" } });
    }
  }

  function bendKeyDown(event: KeyboardEvent) {
    const segment = segmentBend();
    if (!segment || blocked()) return;
    if (event.key === "Delete" || event.key === "Backspace" || event.key === "0") {
      event.preventDefault();
      event.stopPropagation();
      resetBend();
      return;
    }
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    event.preventDefault();
    event.stopPropagation();
    const point = selected();
    if (!point) return;
    const start = plotted(point);
    const current = start.curve === "exponential" ? (start.curvature ?? 0) : 0;
    const dir = segment.b >= segment.a ? -1 : 1;
    const delta = (event.shiftKey ? 0.25 : 1) * (event.key === "ArrowUp" ? 1 : -1) * dir;
    const { min, max } = AUTOMATION_CURVES.curvature;
    const next = Number(clamp(current + delta, min, max).toFixed(2));
    const shape: ClipAutomationShape = Math.abs(next) < 0.15
      ? { curve: "linear" }
      : { curve: "exponential", curvature: next };
    const exact = edit();
    if (exact && exact.point?.id === segment.id) {
      batch(() => {
        update("curve", shape.curve ?? "linear");
        if (shape.curve === "exponential" && shape.curvature !== undefined) {
          update("shaping", String(shape.curvature));
        }
      });
    } else if (!exact) {
      void commit({ action: "update", point_id: segment.id, shape });
    }
  }

  function dragGraphPoint(target: HTMLButtonElement, pointerId: number, box: DOMRect,
    move: (x: number, y: number) => void, release: () => void) {
    stopDrag = beginPointerDrag({ element: target, pointerId, cursor: "grabbing", onMove: move,
      onEnd(committed, event) {
        stopDrag = undefined;
        // Outside the graph, keep the last preview delivered during the drag.
        if (committed && event && event.clientX >= box.left && event.clientX <= box.right &&
          event.clientY >= box.top && event.clientY <= box.bottom) move(event.clientX, event.clientY);
        if (committed) release();
        setGhost(undefined);
      },
    });
  }

  function dragHandle(event: PointerEvent & { currentTarget: HTMLButtonElement }, index: 0 | 1) {
    const segment = handles();
    const exact = edit();
    if (!segment || blocked() || (exact && exact.point?.id !== segment.id) || isSecondaryClick(event) || event.button !== 0) return;
    const box = graph.getBoundingClientRect();
    if (!box.width || !box.height) return;
    const { currentTarget: target, pointerId, clientX, clientY } = event;
    const { from, to, bezier, id } = segment;
    const before = context();
    const xIndex = index === 0 ? 0 : 2, yIndex = index === 0 ? 1 : 3;
    const dx = (to.x - from.x) * box.width, dy = (to.y - from.y) * box.height;
    if (!dx) return;
    target.focus({ preventScroll: true });
    let shape: ClipAutomationShape | undefined;
    const move = (x: number, y: number) => {
      shape = undefined;
      if (context() === before && Math.hypot(x - clientX, y - clientY) >= 3) {
        const next: Bezier = [...bezier];
        if (x !== clientX) next[xIndex] = clamp(segment.progressAt(segment.points[index].x + (x - clientX) / box.width), 0, 1);
        if (dy && y !== clientY) next[yIndex] = clamp(bezier[yIndex] + (y - clientY) / dy, 0, 1);
        if (next.every(Number.isFinite) && next.some((value, at) => value !== bezier[at])) shape = { curve: null, bezier: next };
      }
      setGhost(shape && { id, shape, value: segment.value });
    };
    dragGraphPoint(target, pointerId, box, move, () => {
      if (!shape?.bezier || !shape.bezier.every(unitCoordinate) || context() !== before || blocked()) return;
      if (exact && edit() === exact) {
        const x = shape.bezier[xIndex], y = shape.bezier[yIndex];
        batch(() => {
          update(handleFields[xIndex], String(x));
          update(handleFields[yIndex], String(y));
        });
      } else if (!edit()) void commit({ action: "update", point_id: id, shape }, before);
    });
  }

  function select(point: TimedAnchor) {
    if (busy() || (edit() && edit()?.point?.id !== point.id)) return;
    setSelectedId(point.id);
    setError(undefined);
  }

  function update<Key extends keyof Fields>(field: Key, value: Fields[Key]) {
    const previous = draft();
    if (!previous) return;
    const fields: Fields = { ...previous.fields, [field]: value };
    if (field === "curve") {
      fields.shaping = value === previous.initial.curve ? previous.initial.shaping
        : value === "smooth" ? "1" : value === "exponential" ? String(AUTOMATION_CURVES.curvature.default) : "";
      for (const handle of handleFields) fields[handle] = previous.initial[handle];
    }
    const original = previous.point && Object.keys(fields).every(key =>
      fields[key as keyof Fields] === previous.initial[key as keyof Fields]);
    setEdit(original ? undefined : { ...previous, fields });
    setError(undefined);
  }

  async function commit(request: ClipAutomationChange, before = context()) {
    if (before !== context() || blocked()) return;
    const oldIndex = index();
    setBusy(true);
    setError(undefined);
    try {
      const timing = request.action === "insert" && before.target.scope === "definition" && before.timingPlacement !== undefined
        ? { timing_placement_id: before.timingPlacement } : {};
      const applied = await store.scopedEdit(before.revision, base => editClipAutomation(base, {
        ...before.target, ...timing, change: request,
      }), owner);
      const after = context();
      if (!alive || after.generation !== before.generation || after.target.placement_id !== before.target.placement_id ||
        (before.target.scope === "definition" && (after.target.clip_id !== before.target.clip_id ||
          after.timingPlacement !== before.timingPlacement))) return;
      if (applied) {
        const next = request.action === "insert" ? anchors().find(point => point.position?.authored === request.position)
          : request.action === "replace" ? anchors()[0]
          : anchors()[slot(selectedId()) ?? -1];
        setSelectedId((next ?? anchors()[Math.min(oldIndex, anchors().length - 1)])?.id);
        setEdit(undefined);
      } else if (after === before) {
        setError("stale");
      }
    } catch (reason) {
      if (alive && context() === before) {
        const code = (reason as { code?: string } | null)?.code;
        setError(code === "clip.stale" ? "stale" : code === "clip.position" || code === "clip.cursor" ? "position" : "failed");
      }
    } finally {
      if (alive) setBusy(false);
    }
  }

  function startInsert(quarter?: number, value?: number) {
    if (blocked() || edit() || ghost()) return;
    const source = selected()?.value ?? { Number: 0 };
    const points = anchors();
    const d = gridDivision();
    if (quarter === undefined) {
      const last = points.at(-1)?.quarter;
      quarter = last === undefined ? 0 : (Math.floor(last * d) + 1) / d;
      if (quarter > end()) {
        const occupied = new Set(points.map(point => point.quarter));
        let step = 0;
        while (occupied.has(step / d)) step++;
        quarter = step / d;
      }
    }
    const input = value === undefined ? source : chartScalar(source)?.encode(value) ?? source;
    const initial = fieldsFor(undefined, input, exactPosition(quarter));
    setEdit({ source: input, initial, fields: initial });
    setError(undefined);
    queueMicrotask(() => {
      if (alive) graph.parentElement?.querySelector<HTMLInputElement>("[data-anchor-time]")?.focus();
    });
  }

  function graphNavigate(event: KeyboardEvent) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || edit() || ghost() || busy() ||
      (event.target instanceof HTMLElement && event.target.closest(".ce-envelope-handle, .ce-envelope-bend"))) return;
    const step = event.key === "ArrowLeft" ? -1 : event.key === "ArrowRight" ? 1 : undefined;
    const next = event.key === "Home" ? 0 : event.key === "End" ? anchors().length - 1
      : step === undefined ? undefined : index() + step;
    const point = next === undefined ? undefined : anchors()[next];
    if (!point) return;
    event.preventDefault();
    event.stopPropagation();
    select(point);
    graph.querySelector<HTMLButtonElement>(`[data-anchor-id="${point.id}"]`)?.focus({ preventScroll: true });
  }

  function graphInsert(event: MouseEvent) {
    if (event.target instanceof HTMLElement && event.target.closest("button")) return;
    const box = graph.getBoundingClientRect();
    if (!box.width || !box.height) return;
    const source = selected()?.value;
    const value = yToValue(event.clientY - box.top, domain(), box.height);
    const quarter = clamp((event.clientX - box.left) / box.width, 0, 1) * end();
    const timing = pitchTiming();
    if (timing) {
      const { ordered, points, range } = curve();
      const snapped = Math.round(quarter * gridDivision()) / gridDivision();
      const at = firstAfter(ordered, i => points[i].quarter, quarter);
      const left = points[ordered[at - 1]], right = points[ordered[at]];
      if (left && right && !left.bezier && (!left.curve || left.curve === "linear") &&
          snapped > left.quarter && snapped < right.quarter) {
        const a = chartScalar(left.value)!.value, b = chartScalar(right.value)!.value;
        const start = timing.timeAt(left.quarter), stop = timing.timeAt(right.quarter);
        const atQuarter = (q: number) => a + (b - a) * (timing.timeAt(q) - start) / (stop - start);
        if (Math.abs(valueToY(atQuarter(quarter), range, box.height) - (event.clientY - box.top)) <= 2) {
          startInsert(snapped, atQuarter(snapped));
          return;
        }
      }
    }
    startInsert(quarter, Number(compact(source ? clampToBounds(value, bounds(source)) : value)));
  }

  function closestAnchor(event: PointerEvent & { currentTarget: HTMLButtonElement }) {
    // The browser reports only overlapping hit areas. Resolve their centers
    // once on press so a selected button cannot steal a neighbor's dot.
    const { clientX, clientY } = event;
    const hits = graph.ownerDocument.elementsFromPoint?.(clientX, clientY) ?? [];
    let nearest = event.currentTarget;
    let distance = Infinity;
    for (const hit of hits) {
      if (!(hit instanceof HTMLButtonElement) || hit.parentElement !== graph || hit.disabled ||
          hit.dataset.anchorId === undefined) continue;
      const box = hit.getBoundingClientRect();
      const next = (box.x + box.width / 2 - clientX) ** 2 + (box.y + box.height / 2 - clientY) ** 2;
      if (next >= distance) continue;
      nearest = hit;
      distance = next;
    }
    return nearest;
  }

  function drag(event: PointerEvent & { currentTarget: HTMLButtonElement }) {
    if (blocked() || edit() || isSecondaryClick(event) || event.button !== 0) return;
    const target = closestAnchor(event);
    const point = visible().get(Number(target.dataset.anchorId));
    if (!point) return;
    if (target !== event.currentTarget) event.preventDefault();
    select(point);
    const codec = chartScalar(point.value);
    const box = graph.getBoundingClientRect();
    if (!box.width || !box.height) return;
    const before = context();
    const at = slot(point.id)!;
    const d = before.division, span = end(), scale = domain();
    const left = anchors()[at - 1]?.quarter ?? -1 / d;
    const right = anchors()[at + 1]?.quarter ?? span + 1 / d;
    const low = Math.floor(left * d) + 1, high = Math.ceil(right * d) - 1;
    const startX = event.clientX, startY = event.clientY;
    const y = codec ? valueToY(codec.value, scale, box.height) : 0;
    const limits = bounds(point.value);
    target.focus({ preventScroll: true });
    let patch: Extract<ClipAutomationChange, { action: "update" }> | undefined;
    let lastX = startX, lastY = startY;
    const updateDrag = (x: number, nextY: number) => {
      const repeated = x === lastX && nextY === lastY;
      lastX = x;
      lastY = nextY;
      if (context() !== before || Math.hypot(x - startX, nextY - startY) < 3) {
        patch = undefined;
        setGhost(undefined);
        return;
      }
      if (repeated) return;
      const snapped = Math.round((point.quarter + (x - startX) * span / box.width) * d);
      const quarter = low <= high && Math.abs(x - startX) >= 3 ? clamp(snapped, low, high) / d : point.quarter;
      const amount = clampToBounds(yToValue(y + nextY - startY, scale, box.height), limits, codec?.value);
      const value = codec && Math.abs(nextY - startY) >= 3 ? codec.encode(Number(compact(amount))) : point.value;
      const position = quarter === point.quarter ? undefined : exactPosition(quarter, d);
      const adjustedValue = value !== point.value ? value : undefined;
      patch = position !== undefined || adjustedValue !== undefined
        ? { action: "update", point_id: point.id, position, value: adjustedValue } : undefined;
      setGhost(patch && { id: point.id, quarter, value });
    };
    dragGraphPoint(target, event.pointerId, box, updateDrag, () => {
      if (patch) void commit(patch, before);
    });
  }

  return <div class="ce-envelope" role="region" aria-label={t("clipEditor.automationEditor")} aria-busy={busy()}
    onKeyDown={event => {
      if (event.key !== "Escape" || event.isComposing || !edit() || busy()) return;
      event.preventDefault();
      event.stopPropagation();
      batch(() => { setEdit(undefined); setError(undefined); });
    }}>
    <div class="ce-envelope-chart">
      <div ref={graph} class="ce-envelope-graph" role="group" aria-label={t("clipEditor.automationGraph")} onDblClick={graphInsert} onKeyDown={graphNavigate}>
        <svg viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none" aria-hidden="true">
          <path class="ce-envelope-grid" d={`M0 ${height / 2}H${width} M${width / 4} 0V${height} M${width / 2} 0V${height} M${width * .75} 0V${height}`} />
          <path class="ce-envelope-line" d={path()} />
          <Show when={handles()}>{segment => <path class="ce-envelope-handle-arms" d={segment().points.map((point, i) => {
            const anchor = i === 0 ? segment().from : segment().to;
            return `M${anchor.x * width},${anchor.y * height}L${clamp(point.x, 0, 1) * width},${clamp(point.y, 0, 1) * height}`;
          }).join("")} />}</Show>
        </svg>
        <For each={[...visible().keys()]}>{id => {
          const initial = untrack(() => visible().get(id)!);
          const anchor = () => visible().get(id) ?? initial;
          const shown = () => plotted(anchor());
          return <button type="button" class="ce-envelope-anchor" data-anchor-id={id} tabIndex={selected()?.id === id ? 0 : -1}
            classList={{ "ce-envelope-dragging": ghost()?.id === id }}
            style={{ left: shown().quarter / end() * 100 + "%",
              top: valueToY(chartScalar(shown().value)?.value ?? (domain().max + domain().min) / 2, domain(), 100) + "%" }}
            aria-label={t("clipEditor.automationAnchor", { position: anchor().time })} aria-pressed={selected()?.id === id}
            disabled={busy() || !!edit()} onPointerDown={drag}
            onClick={event => { if (!event.detail) select(anchor()); }}>
            <span class="ce-envelope-anchor-dot" aria-hidden="true" />
          </button>;
        }}</For>
        <Show when={segmentBend()}>{segment => <button type="button" class="ce-envelope-bend"
          style={{ left: segment().x * 100 + "%", top: segment().y * 100 + "%" }}
          aria-label={t("clipEditor.automationSegmentBend")}
          disabled={blocked() || (!!edit() && edit()?.point?.id !== segment().id)}
          onPointerDown={dragBend}
          onKeyDown={bendKeyDown}
          onDblClick={event => { event.preventDefault(); event.stopPropagation(); resetBend(); }}>
          <span class="ce-envelope-bend-dot" aria-hidden="true" />
        </button>}</Show>
        <Show when={handles()}>{segment => <For each={handleIndices}>{index => {
          const point = () => segment().points[index];
          return <button type="button" class="ce-envelope-handle"
            style={{ left: clamp(point().x, 0, 1) * 100 + "%", top: clamp(point().y, 0, 1) * 100 + "%" }}
            aria-label={t("clipEditor.automationBezierHandle", { n: index + 1 })}
            disabled={blocked() || (!!edit() && edit()?.point?.id !== segment().id)}
            onPointerDown={event => dragHandle(event, index)}
            onClick={event => {
              if (!event.detail) inspector?.querySelector<HTMLInputElement>(`[data-bezier-coordinate="x${index + 1}"]`)?.focus();
            }}>
            <span class="ce-envelope-handle-dot" aria-hidden="true" />
          </button>;
        }}</For>}</Show>
      </div>
      <div class="ce-envelope-axis" data-value-axis aria-hidden="true">
        <For each={axis()}>{label => <span>{label}</span>}</For>
      </div>
      <div class="ce-envelope-scale" aria-hidden="true"><span>0q</span><span>{compact(end())}q</span></div>
    </div>
    <div class="ce-envelope-tools">
      <div class="ce-envelope-tool-group">
        <button type="button" disabled={blocked() || !!edit()} onClick={() => startInsert()}>
          + {t("clipEditor.automationInsert")}
        </button>
        <Show when={canGenerateShape()}>
          <button type="button" aria-expanded={shapeOpen()} disabled={blocked() || !!edit()} onClick={toggleShapeBar}>
            {t("clipEditor.automationShapeGenerator")}
          </button>
        </Show>
      </div>
      <Show when={selected()}>
        <div class="ce-envelope-nav">
          <button type="button" aria-label={t("clipEditor.automationPrevious")}
            disabled={busy() || !!edit() || index() === 0} onClick={() => select(anchors()[index() - 1])}>‹</button>
          <span>{index() + 1} / {anchors().length}</span>
          <button type="button" aria-label={t("clipEditor.automationNext")}
            disabled={busy() || !!edit() || index() + 1 >= anchors().length} onClick={() => select(anchors()[index() + 1])}>›</button>
        </div>
      </Show>
    </div>
    <Show when={shapeOpen() && canGenerateShape()}>
      <div class="ce-shape-bar" role="group" aria-label={t("clipEditor.automationShapeGenerator")}>
        <CurvePresetStrip active={shapePreset()} disabled={blocked() || !!edit()} onSelect={setShapePreset} />
        <div class="ce-shape-fields">
          <label>
            <span>{t("clipEditor.automationShapeCycles")}</span>
            <input type="number" min={1} max={MAX_AUTOMATION_SHAPE_CYCLES} step={1}
              value={shapeCycles()} disabled={blocked() || !!edit()}
              onInput={e => setShapeCycles(e.currentTarget.value)} />
          </label>
          <label>
            <span>{t("clipEditor.automationShapeMin")}{axisUnit() ? ` (${axisUnit()})` : ""}</span>
            <input type="number" step="any"
              value={shapeMin()} disabled={blocked() || !!edit()}
              onInput={e => setShapeMin(e.currentTarget.value)} />
          </label>
          <label>
            <span>{t("clipEditor.automationShapeMax")}{axisUnit() ? ` (${axisUnit()})` : ""}</span>
            <input type="number" step="any"
              value={shapeMax()} disabled={blocked() || !!edit()}
              onInput={e => setShapeMax(e.currentTarget.value)} />
          </label>
          <label class="ce-shape-invert">
            <input type="checkbox" checked={shapeInvert()} disabled={blocked() || !!edit()}
              onChange={e => setShapeInvert(e.currentTarget.checked)} />
            <span>{t("clipEditor.automationShapeInvert")}</span>
          </label>
          <button type="button" class="ce-shape-apply" disabled={blocked() || !!edit()} onClick={applyGeneratedShape}>
            {t("clipEditor.automationShapeApply")}
          </button>
        </div>
      </div>
    </Show>
    <Show when={draft()}>{current => <form ref={inspector} class="ce-envelope-inspector" onSubmit={event => {
      event.preventDefault();
      const next = change();
      if (next) void commit(next);
    }}>
      <fieldset disabled={blocked()}>
        <label>{t("clipEditor.localStart")}
          <input data-anchor-time type="text" value={current().fields.position} onInput={e => update("position", e.currentTarget.value)} required />
        </label>
        <Show when={scalar(current().source) || "Symbol" in current().source || "Text" in current().source || "Ratio" in current().source}>
          <label>{t("clipEditor.automationValue")}{scalar(current().source)?.unit ? ` (${scalar(current().source)?.unit})` : ""}
            <Show when={"Bool" in current().source} fallback={<input ref={input => bindDraftValue(input, () => displayedValue(current()))}
              disabled={current().fields.silent}
              onFocus={() => setValueFocused(true)} onBlur={() => setValueFocused(false)}
              type={"Seconds" in current().source || !scalar(current().source) ? "text" : "number"}
              inputmode={"Seconds" in current().source ? "decimal" : undefined}
              step="any" onInput={e => update("value", e.currentTarget.value)} />}>
              <select value={current().fields.value} onChange={e => update("value", e.currentTarget.value)}>
                <option value="0">0</option><option value="1">1</option>
              </select>
            </Show>
          </label>
        </Show>
        <Show when={gainOf(current().source) !== undefined}>
          <label class="ce-envelope-silence"><input type="checkbox" checked={current().fields.silent}
            onChange={e => update("silent", e.currentTarget.checked)} />{t("clipEditor.automationSilence")}</label>
        </Show>
        <Show when={frequencyOf(current().source)}>{frequency =>
          <label>{t("clipEditor.automationFrequency")} ({"Hertz" in frequency() ? "Hz" : "kHz"})
            <input type="number" min={0} step="any"
              ref={input => bindDraftValue(input, () => current().fields.frequency)} onInput={e => update("frequency", e.currentTarget.value)} />
          </label>
        }</Show>
        <label>{t("device.automation.curve")}
          <select value={current().fields.curve} onChange={e => update("curve", e.currentTarget.value as Fields["curve"])}>
            <For each={curves}>{curve => <option value={curve}>{t(`device.automation.curve.${curve}`)}</option>}</For>
            <option value="bezier">{t("clipEditor.automationBezier")}</option>
          </select>
        </label>
        <Show when={current().fields.curve === "bezier"}>
          <For each={handleFields}>{(field, index) => <label>
            {t(index() % 2 === 0 ? "clipEditor.automationBezierTime" : "clipEditor.automationBezierValue",
              { n: Math.floor(index() / 2) + 1 })}
            <input type="number" step="any" required min={0} max={1} data-bezier-coordinate={field}
              ref={input => bindDraftValue(input, () => current().fields[field])}
              onInput={e => update(field, e.currentTarget.value)} />
          </label>}</For>
        </Show>
        <Show when={current().fields.curve === "smooth" || current().fields.curve === "exponential"}>
          <label>{t(current().fields.curve === "smooth" ? "device.automation.tension" : "device.automation.curvature")}
            <input type="number" step="any" ref={input => bindDraftValue(input, () => current().fields.shaping)}
              min={current().fields.curve === "smooth" ? 0 : AUTOMATION_CURVES.curvature.min}
              max={current().fields.curve === "smooth" ? 1 : AUTOMATION_CURVES.curvature.max}
              aria-invalid={!shapeFor(current().fields)} onInput={e => update("shaping", e.currentTarget.value)} />
          </label>
        </Show>
      </fieldset>
      <div class="ce-envelope-actions">
        <button type="submit" disabled={blocked() || !change()}>{t("clipPlayback.apply")}</button>
        <button type="button" disabled={busy() || !edit()} onClick={() => setEdit(undefined)}>{t("dialog.cancel")}</button>
        <Show when={current().point}>{point => <button type="button" disabled={blocked() || !!edit()}
          onClick={() => void commit({ action: "delete", point_id: point().id })}>{t("clipEditor.automationDelete")}</button>}</Show>
      </div>
    </form>}</Show>
    <Show when={error()}>{reason => <span role="status">{t(reason() === "position" ? "clipEditor.automationPositionError"
      : reason() === "stale" ? "dsl.stale" : "clipEditor.automationEditFailed")}</span>}</Show>
  </div>;
}
