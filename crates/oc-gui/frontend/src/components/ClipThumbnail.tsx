import { createEffect, createMemo, createUniqueId, onCleanup, For, Show } from "solid-js";
import { loadPeaks, peakGeneration, peaksFor, peaksMissing } from "../stores/audioPeaks";
import { pitchToMidi, type AutomationPoint, type BarBeat, type Pitch } from "../types/project";
import { lanePolyline, valueToY } from "../utils/automationRow";
import type { Sample } from "../utils/clipInfo";
import { clipPosition, clipSeconds, seconds, type ClipRowPlacement, type Decimal } from "../utils/clipRows";
import type { ProjectClock } from "../utils/projectClock";
import { selectPeakLevel, waveformColumns } from "../utils/waveform";

interface Props {
  /** Immutable snapshot identity for a placement remounted after scrolling. */
  placement?: ClipRowPlacement;
  data: unknown;
  kind: "notes" | "sample" | "automation";
  file?: string;
  pass: number;
  offset: number;
  duration: number;
  stereoOffset?: number;
  start: number;
  clock: ProjectClock;
}

type Fraction = { num: number; den: number };
type Step = "Follow" | { Fixed: Fraction };
type Event = {
  position?: unknown;
  kind: {
    Notes?: { pitches: Pitch[]; performance: { duration?: Fraction } };
    Hits?: { pads: string[]; performance: { duration?: Fraction } };
    Rest?: { duration?: Fraction };
  };
};
type Instrument = { step?: Step; instruments?: { events: Event[]; transpose?: { semitones: number } }[] };
type Point = Omit<AutomationPoint, "value"> & { value: { Level?: { Db?: number; Percent?: number }; [key: string]: unknown } };
type Automation = { step?: Step; points?: Point[] };
const width = 192;
const height = 32;
const quarters = (q?: Fraction) => q?.den ? q.num / q.den : 1;
const fixedStep = (step?: Step) => step && step !== "Follow" ? quarters(step.Fixed) : undefined;

type Mark = { x: number; end: number; pitch?: number; pad?: number };
type Stroke = { d: string; color: string; unison?: boolean };
type Edge = { at: number; part: number; delta: number };

// Count parts, not events: a held note and a retrigger on the same instrument
// do not make a unison. Merge all shared spans into one dashed overlay, even
// if a third part joins or one instrument plays several notes at once.
function unisonPath(edges: Map<number, Edge[]>, mark: (note: Mark) => string) {
  let path = "";
  for (const [pitch, line] of edges) {
    if (line.length < 4) continue;
    const active = new Map<number, number>();
    let start: number | undefined;
    line.sort((a, b) => a.at - b.at);
    for (let i = 0; i < line.length; i++) {
      const { at, part, delta } = line[i];
      const count = (active.get(part) ?? 0) + delta;
      if (count) active.set(part, count);
      else active.delete(part);
      // Resolve all changes at the same instant together. Touching endpoints
      // alone never count, and a handoff cannot split a continuous unison.
      if (line[i + 1]?.at === at) continue;
      if (active.size > 1) start ??= at;
      else if (start !== undefined) {
        path += mark({ x: start, end: at, pitch });
        start = undefined;
      }
    }
  }
  return path;
}

function notePaths(data: Instrument, props: Props, span: number): Stroke[] {
  const step = fixedStep(data.step);
  let low = Infinity, high = -Infinity, padCount = 0;
  const parts = (data.instruments ?? []).map((instrument, index) => {
    const notes: Mark[] = [];
    const pads = new Map<string, number>();
    let cursor = 0;
    for (const { position, kind } of instrument.events) {
      const sound = kind.Notes ?? kind.Hits;
      const start = position == null ? cursor : clipPosition(position, props.clock, props.start - props.offset);
      const duration = sound || kind.Rest ? quarters(sound?.performance.duration ?? kind.Rest?.duration) : 0;
      cursor = start + (step ?? duration);
      const x = Math.max(0, start - props.offset);
      const end = Math.min(span, start + duration - props.offset);
      if (!sound || end <= x) continue;
      if ("pitches" in sound) {
        for (const p of sound.pitches) {
          const pitch = pitchToMidi(p) + (instrument.transpose?.semitones ?? 0);
          low = Math.min(low, pitch);
          high = Math.max(high, pitch);
          notes.push({ x, end, pitch });
        }
      } else {
        for (const name of sound.pads) {
          if (!pads.has(name)) pads.set(name, padCount++);
          notes.push({ x, end, pad: pads.get(name) });
        }
      }
    }
    return { index, notes };
  }).filter(part => part.notes.length);

  // Give the pads their own rows instead of treating their indices as MIDI 0, 1, ...
  const drums = low === Infinity ? height : Math.min(height * .4, padCount * 5);
  const scale = (height - drums - 5) / Math.max(6, high - low);
  const mark = ({ x, end, pitch, pad }: Mark) => {
    const y = pad !== undefined ? (pad + .5) * drums / padCount
      : (height + drums) / 2 + ((high + low) / 2 - pitch!) * scale;
    return `M${(x * width / span).toFixed(2)} ${y.toFixed(1)}H${(end * width / span).toFixed(2)}`;
  };

  // Allocate sparse parts first, then spread the remaining budget over dense
  // parts. Draw sparse parts last so a sustained backing chord cannot hide them.
  let remaining = 512;
  // Only compare marks that survive sampling. Keep the existing one-mark
  // minimum for oversized ensembles without growing the overlay's work.
  const edges = parts.length > 1 && parts.length <= remaining ? new Map<number, Edge[]>() : undefined;
  parts.sort((a, b) => a.notes.length - b.notes.length);
  const strokes: Stroke[] = parts.map(({ notes, index }, i) => {
    const count = Math.min(notes.length, Math.max(1, Math.floor(remaining / (parts.length - i))));
    remaining -= count;
    const paths = Array.from({ length: count }, (_, j) => {
      const note = notes[Math.round(j * (notes.length - 1) / Math.max(1, count - 1))];
      if (edges && note.pitch !== undefined) {
        let line = edges.get(note.pitch);
        if (!line) edges.set(note.pitch, line = []);
        line.push({ at: note.x, part: index, delta: 1 }, { at: note.end, part: index, delta: -1 });
      }
      return mark(note);
    });
    const hue = (index * 137 + 196) % 360;
    const color = data.instruments!.length === 1 ? "currentColor"
      : `color-mix(in srgb, currentColor 61%, hsl(${hue} 80% 60%))`;
    return { d: paths.join(""), color };
  }).reverse();
  const shared = edges && unisonPath(edges, mark);
  if (shared) strokes.push({ d: shared, color: "var(--bg-primary, currentColor)", unison: true });
  return strokes;
}

function automationPath(data: Automation, props: Props, span: number) {
  const step = fixedStep(data.step) ?? 0;
  let cursor = 0;
  const points: (AutomationPoint & { value: { Number: number } })[] = [];
  const positions = new Map<BarBeat, number>();
  let min = Infinity, max = -Infinity;
  for (const point of data.points ?? []) {
    const at = point.position == null ? cursor : clipPosition(point.position, props.clock, props.start - props.offset);
    cursor = at + step;
    const value = point.value;
    const raw = value.Level ? Object.values(value.Level)[0] : Object.values(value)[0];
    const amount = typeof raw === "boolean" ? Number(raw) : raw;
    if (typeof amount !== "number" || !Number.isFinite(amount)) continue;
    min = Math.min(min, amount);
    max = Math.max(max, amount);
    const position = point.position ?? props.clock.barBeatAt(Math.max(0, at));
    positions.set(position, at - props.offset);
    points.push({ ...point, position, value: { Number: amount } });
  }
  if (!points.length) return "";
  if (min >= 0 && max <= 1) { min = 0; max = 1; }
  const pad = (max - min) * 0.08;
  const domain = { min: min - pad, max: max + pad };
  points.sort((a, b) => positions.get(a.position)! - positions.get(b.position)!);
  const line = lanePolyline({ points }, p => positions.get(p)!, width / span, domain, height);
  // Hold the outer anchors up to the edges, even for a one-point reset.
  const first = valueToY(points[0].value.Number, domain, height);
  return `M0,${first}L${line}H${width}`;
}

// Visible placements often share media. Drop requests that scroll away before
// dispatch, and leave decoded buffers and in-flight deduplication to audioPeaks.
const waiting = new Map<string, Set<symbol>>();
const active = new Map<string, number>();
let requests = 0;
function drain() {
  while (requests < 4 && waiting.size) {
    const file = waiting.keys().next().value!;
    waiting.delete(file);
    requests++;
    const version = peakGeneration();
    active.set(file, version);
    void loadPeaks(file).finally(() => {
      if (active.get(file) === version) active.delete(file);
      requests--;
      drain();
    });
  }
}

function requestPeaks(file: string) {
  if (peaksFor(file) || peaksMissing(file) || active.get(file) === peakGeneration()) return;
  const viewers = waiting.get(file) ?? new Set<symbol>();
  const viewer = Symbol();
  viewers.add(viewer);
  waiting.set(file, viewers);
  onCleanup(() => {
    viewers.delete(viewer);
    if (!viewers.size && waiting.get(file) === viewers) waiting.delete(file);
  });
  drain();
}

// A single set of source peaks cannot represent a split stereo window or
// repeated passes with different clocks. Leave those previews unpainted.
function canDrawSample(props: Props) {
  const sample = props.data as Sample;
  if (!sample || props.stereoOffset || (props.duration > props.pass &&
      props.clock.tempoChangesBetween(props.start - props.offset, props.start + props.duration))) return false;
  return sample.bypass_processing || !(sample.warp?.length || sample.tempo_follow || sample.tune ||
    sample.harmonies?.length || sample.gain_envelope?.length);
}

function samplePath(data: Sample, props: Props, span: number) {
  const peaks = props.file && peaksFor(props.file);
  if (!peaks) return "";
  const { clock, start, offset } = props;
  const origin = start - offset;
  const sourceStart = clipSeconds(clock, origin);
  // Crop in raw media time before reversing or stretching. Bypass retains
  // that crop, and a placement longer than the processed slice ends in silence.
  const sourceFrame = (t: Decimal) => seconds(t) * peaks.sample_rate;
  const left = data.source_range ? sourceFrame(data.source_range.start) : 0;
  const right = data.source_range ? sourceFrame(data.source_range.end) : peaks.frames;
  if (!(right > left)) return "";
  const rate = data.bypass_processing ? 1 : (data.speed ?? 1) / (data.stretch ?? 1);
  const reverse = !data.bypass_processing && data.reverse;
  const frame = (t: number) => {
    const n = (clock.secondsAt(start + span * t) - sourceStart) * peaks.sample_rate * rate;
    return reverse ? right - n : left + n;
  };
  const frames = Math.abs(frame(1) - frame(0));
  const level = selectPeakLevel(peaks, frames / width);
  const { min, max } = waveformColumns(level, 0, frames, width, (a, b) => {
    const from = Math.max(left, frame(reverse ? b : a));
    const to = Math.min(right, frame(reverse ? a : b));
    return from < to ? [[from, to]] : [];
  });
  // One continuous outline keeps subpixel columns from leaving hairline gaps.
  const y = (v: number) => Math.round((1 - v) * height * 5) / 10;
  let path = `M0 ${y(max[0])}`;
  for (let i = 1; i < width; i++) {
    if (max[i] !== max[i - 1]) path += `H${i}V${y(max[i])}`;
  }
  path += `H${width}V${y(min[width - 1])}`;
  for (let i = width - 1; i > 0; i--) {
    if (min[i] !== min[i - 1]) path += `H${i}V${y(min[i - 1])}`;
  }
  return path + "H0Z";
}

// A new snapshot replaces the placement objects. Cache only pure, unscaled
// geometry; media peaks have their own reactive invalidation and request queue.
const paths = new WeakMap<ClipRowPlacement, { clock: ProjectClock; strokes: Stroke[] }>();

export function ClipThumbnail(props: Props) {
  const id = "clip-thumb-" + createUniqueId();
  createEffect(() => {
    if (props.kind === "sample" && props.file && canDrawSample(props)) requestPeaks(props.file);
  });
  const strokes = createMemo<Stroke[]>(() => {
    const span = Math.min(props.duration, props.pass);
    if (!(span > 0) || !props.data) return [];
    if (props.kind === "sample") {
      if (!canDrawSample(props)) return [];
      const d = samplePath(props.data as Sample, props, span);
      return d ? [{ d, color: "currentColor" }] : [];
    }
    const { placement, clock } = props;
    const cached = placement && paths.get(placement);
    if (cached?.clock === clock) return cached.strokes;
    const strokes = props.kind === "notes" ? notePaths(props.data as Instrument, props, span)
      : [{ d: automationPath(props.data as Automation, props, span), color: "currentColor" }].filter(s => s.d);
    if (placement) paths.set(placement, { clock, strokes });
    return strokes;
  });
  const repeats = () => props.pass > 0 && props.duration > props.pass ? props.duration / props.pass : 1;
  const ink = () => <For each={strokes()}>{stroke =>
    <path d={stroke.d} fill={props.kind === "sample" ? "currentColor" : "none"}
      stroke={props.kind === "sample" ? "none" : stroke.color}
      stroke-width={stroke.unison ? 1 : props.kind === "notes" ? 2 : 1.35}
      stroke-dasharray={stroke.unison ? "2 2" : undefined}
      stroke-linecap={stroke.unison ? "butt" : "round"} stroke-linejoin="round"
      vector-effect="non-scaling-stroke" />}</For>;
  return (
    <svg aria-hidden="true" width="100%" height="100%" style={{ display: "block", "pointer-events": "none", overflow: "hidden" }}
      viewBox={`0 0 ${width * repeats()} ${height}`} preserveAspectRatio="none">
      <Show when={repeats() > 1} fallback={ink()}>
        <defs><pattern id={id} patternUnits="userSpaceOnUse" width={width} height={height}>{ink()}</pattern></defs>
        <rect width="100%" height="100%" fill={`url(#${id})`} />
      </Show>
    </svg>
  );
}
