import { PROJECT_TEMPO_MAX_BPM } from "../data/deviceCatalog.gen";
import { clipAutomationTiming } from "../utils/clipAutomationTiming";
import { createEffect, createMemo, createSignal, createUniqueId, onCleanup, onMount, For, Show } from "solid-js";
import { Portal } from "solid-js/web";
import { loadPeaks, peakGeneration, peaksFor, peaksMissing } from "../stores/audioPeaks";
import { pitchToMidi, type AutomationPoint, type BarBeat } from "../types/project";
import { prepareLanePolyline, valueToY } from "../utils/automationRow";
import { fixedStep, timedSounds, type Part, type Score, type Step, type TimedSound } from "../utils/clipMusic";
import type { Sample } from "../utils/clipInfo";
import { clipPosition, clipQuarterAtSeconds, clipSeconds, isPitchAutomationTarget, seconds, type ClipRowPlacement, type Decimal } from "../utils/clipRows";
import type { ProjectClock } from "../utils/projectClock";
import { selectPeakLevel, waveformColumns } from "../utils/waveform";

export interface AutomationSeam {
  host: HTMLElement;
  edge: "start" | "end";
  left: string;
  ink: string;
  caption: boolean;
  dimmed: boolean;
}

interface Props {
  /** Immutable snapshot identity for a placement remounted after scrolling. */
  placement?: ClipRowPlacement;
  data: unknown;
  kind: "notes" | "sample" | "automation";
  file?: string;
  pass: number;
  offset: number;
  offsetSeconds?: number;
  duration: number;
  stereoOffset?: number;
  start: number;
  clock: ProjectClock;
  /** Timeline zoom; projects automation in screen pixels. */
  pixelsPerQuarter?: number;
  seam?: AutomationSeam;
}

type Point = Omit<AutomationPoint, "position" | "value"> & {
  position?: BarBeat & { exact?: { has_time: boolean; time: Decimal } };
  value: { Level?: { Db?: number; Percent?: number }; [key: string]: unknown };
};
type Automation = { target?: unknown; step?: Step; points?: Point[] };
const width = 192;
const height = 32;
type Mark = { x: number; end: number; pitch?: number; pad?: number };
type Anchor = { x: number; y: number };
type Stroke = { d: string; color: string };
type AutomationStroke = { d: string; transform?: string };
/** Authored dots closer than this on screen merge into one. */
const DOT_SPACING_PX = 4;
/** Upper bound on drawn dots per pass, whatever the zoom. */
const MAX_DOTS = 128;
const NOTE_MARKS = 512;

type VisibleSound = { sound: TimedSound["sound"]; x: number; end: number };
function* visibleSounds(part: Part, step: Step | undefined, props: Props, span: number): Generator<VisibleSound> {
  const { offset, clock, start: placementStart } = props;
  for (const { sound, start, duration } of timedSounds(part, step, clock, placementStart - offset)) {
    const x = Math.max(0, start - offset);
    const end = Math.min(span, start + duration - offset);
    if (end <= x) continue;
    yield { sound, x, end };
  }
}

function notePaths(data: Score, props: Props, span: number): Stroke[] {
  let low = Infinity, high = -Infinity, padCount = 0;
  type Counted = { index: number; part: Part; count: number; pads: Map<string, number>; visible?: VisibleSound[] };
  const parts: Counted[] = [];
  // Keep only bounded, per-thumbnail scratch. Oversized parts replay the
  // iterator when sampling, without retaining every note or chord member.
  let available = NOTE_MARKS * 2;
  (data.instruments ?? []).forEach((part, index) => {
    const pads = new Map<string, number>();
    let count = 0;
    let visible: VisibleSound[] | undefined = [];
    for (const event of visibleSounds(part, data.step, props, span)) {
      if (visible?.length === available) visible = undefined;
      visible?.push(event);
      const { sound } = event;
      if ("pitches" in sound) {
        for (const p of sound.pitches) {
          const pitch = pitchToMidi(p) + (part.transpose?.semitones ?? 0);
          low = Math.min(low, pitch);
          high = Math.max(high, pitch);
        }
        count += sound.pitches.length;
      } else {
        for (const name of sound.pads) {
          if (!pads.has(name)) pads.set(name, padCount++);
          count += 1;
        }
      }
    }
    if (count) {
      available -= visible?.length ?? 0;
      parts.push({ index, part, count, pads, visible });
    }
  });

  // Give the pads their own rows instead of treating their indices as MIDI 0, 1, ...
  const drums = low === Infinity ? height : Math.min(height * .4, padCount * 5);
  const scale = (height - drums - 5) / Math.max(6, high - low);
  const mark = ({ x, end, pitch, pad }: Mark) => {
    const y = pad !== undefined ? (pad + .5) * drums / padCount
      : (height + drums) / 2 + ((high + low) / 2 - pitch!) * scale;
    return `M${(x * width / span).toFixed(2)} ${y.toFixed(1)}H${(end * width / span).toFixed(2)}`;
  };

  // Sample across the authored parts when even one mark each would exceed
  // the budget. Then allocate sparse parts first and draw them last.
  const sampled = parts.length <= NOTE_MARKS ? parts : Array.from({ length: NOTE_MARKS },
    (_, i) => parts[Math.round(i * (parts.length - 1) / (NOTE_MARKS - 1))]);
  sampled.sort((a, b) => a.count - b.count);
  let remaining = NOTE_MARKS;
  const strokes: Stroke[] = sampled.map(({ part, index, count, pads, visible }, i) => {
    const budget = Math.min(count, Math.floor(remaining / (sampled.length - i)));
    remaining -= budget;
    const chosen = new Set<number>();
    for (let j = 0; j < budget; j++)
      chosen.add(Math.round(j * (count - 1) / Math.max(1, budget - 1)));
    let at = 0;
    let d = "";
    for (const { sound, x, end } of visible ?? visibleSounds(part, data.step, props, span)) {
      if ("pitches" in sound) {
        for (const p of sound.pitches) {
          if (chosen.has(at++)) d += mark({ x, end, pitch: pitchToMidi(p) + (part.transpose?.semitones ?? 0) });
        }
      } else {
        for (const name of sound.pads) {
          if (chosen.has(at++)) d += mark({ x, end, pad: pads.get(name)! });
        }
      }
    }
    const hue = (index * 137 + 196) % 360;
    const color = data.instruments!.length === 1 ? "currentColor"
      : `color-mix(in srgb, currentColor 61%, hsl(${hue} 80% 60%))`;
    return { d, color };
  }).reverse();
  return strokes;
}

type AutomationGeometry = {
  draw: (pixels: number) => string;
  initial: number;
  anchors: Anchor[];
  rendered?: { resolution: number; stroke: AutomationStroke };
};

function prepareAutomation(
  data: Automation, clock: ProjectClock, start: number, offset: number, span: number,
): AutomationGeometry | undefined {
  const step = fixedStep(data.step) ?? 0;
  const pitch = isPitchAutomationTarget(data.target);
  let cursor = 0;
  const points: (AutomationPoint & { value: { Number: number } })[] = [];
  const positions = new Map<BarBeat, number>();
  let min = Infinity, max = -Infinity;
  for (const point of data.points ?? []) {
    const at = point.position == null ? cursor : clipPosition(point.position, clock, start - offset);
    cursor = at + step;
    const value = point.value;
    const raw = value.Level ? Object.values(value.Level)[0] : Object.values(value)[0];
    const amount = pitch && typeof value.Semitones === "number" ? value.Semitones * 100
      : typeof raw === "boolean" ? Number(raw) : raw;
    if (typeof amount !== "number" || !Number.isFinite(amount)) continue;
    min = Math.min(min, amount);
    max = Math.max(max, amount);
    const position = point.position ?? clock.barBeatAt(Math.max(0, at));
    positions.set(position, at - offset);
    points.push({ ...point, position, value: { Number: amount } });
  }
  if (!points.length) return undefined;
  if (min >= 0 && max <= 1) { min = 0; max = 1; }
  const pad = (max - min) * 0.08;
  const domain = { min: min - pad, max: max + pad };
  points.sort((a, b) => positions.get(a.position)! - positions.get(b.position)!);
  const scale = width / span;
  const anchors: Anchor[] = [];
  let first = 0, end = points.length;
  for (const [index, { position, value }] of points.entries()) {
    const at = positions.get(position)!;
    // The neighbouring anchors outside the pass preserve crossing segments.
    if (at < 0) { first = index; continue; }
    if (at > span) { end = index + 1; break; }
    anchors.push({ x: at * scale, y: valueToY(value.Number, domain, height) });
  }
  const visible = first === 0 && end === points.length ? points : points.slice(first, end);
  return {
    draw: prepareLanePolyline({ points: visible }, p => positions.get(p)! / span, domain, height,
      pitch ? clipAutomationTiming(clock, start, 1 / span) : undefined),
    // Hold the outer anchors up to the edges, even for a one-point reset.
    initial: valueToY(visible[0].value.Number, domain, height),
    anchors,
  };
}

type PassRange = { first: number; end: number; varying: boolean };
type EnvelopeRun = { first: number; passes: number; geometry: AutomationGeometry };
type AnchorRun = { first: number; passes: number; anchors: readonly Anchor[] };

function repeatedPitchRanges(data: Automation, props: Props): PassRange[] {
  const { clock, pass, start, offset, offsetSeconds, duration } = props;
  const count = Math.ceil(duration / pass);
  // Bound the full clock dependency of the cropped curve. Outside anchors
  // can influence interpolation, and time terms can move across a tempo seam.
  const fastest = PROJECT_TEMPO_MAX_BPM / 60;
  const back = offsetSeconds === undefined ? offset : offsetSeconds * fastest;
  const front = offsetSeconds === undefined ? offset : 0;
  const step = fixedStep(data.step) ?? 0;
  let low = -back, high = pass, cursorLow = low, cursorHigh = -front;
  for (const { position } of data.points ?? []) {
    if (position) {
      const exact = position.exact;
      const at = clipPosition(exact?.has_time ? { ...position, exact: { ...exact, has_time: false } } : position, clock);
      const time = exact?.has_time ? seconds(exact.time) * fastest : 0;
      cursorLow = at - back + Math.min(0, time);
      cursorHigh = at - front + Math.max(0, time);
      low = Math.min(low, at - back);
      high = Math.max(high, at - front);
    }
    low = Math.min(low, cursorLow);
    high = Math.max(high, cursorHigh);
    cursorLow += step;
    cursorHigh += step;
  }
  const ranges: PassRange[] = [];
  let cursor = 0;
  for (const quarter of clock.tempoQuartersBetween(start + low, start + (count - 1) * pass + high)) {
    const first = Math.max(0, Math.floor((quarter - start - high) / pass) + 1);
    const end = Math.min(count, Math.ceil((quarter - start - low) / pass));
    if (first > cursor) ranges.push({ first: cursor, end: first, varying: false });
    if (end > Math.max(first, cursor)) {
      const previous = ranges.at(-1);
      if (previous?.varying && first <= cursor) previous.end = end;
      else ranges.push({ first: Math.max(first, cursor), end, varying: true });
    }
    cursor = Math.max(cursor, first, end);
  }
  if (cursor < count) ranges.push({ first: cursor, end: count, varying: false });
  return ranges;
}

function prepareEnvelopes(data: Automation, props: Props, span: number): EnvelopeRun[] {
  const { clock, start, pass, offset, offsetSeconds, duration } = props;
  const count = Math.ceil(duration / pass);
  const prepare = (first: number) => {
    const at = start + first * pass;
    const trim = offsetSeconds === undefined ? offset
      : at - clipQuarterAtSeconds(clock, clipSeconds(clock, at) - offsetSeconds);
    return prepareAutomation(data, clock, at, trim, span);
  };
  if (!isPitchAutomationTarget(data.target) || count <= 1) {
    const geometry = prepare(0);
    return geometry ? [{ first: 0, passes: count, geometry }] : [];
  }
  const ranges = repeatedPitchRanges(data, props);
  const timed = offsetSeconds !== undefined || data.points?.some(point => point.position?.exact?.has_time);
  const stable = new Map<number, AutomationGeometry | undefined>();
  // Budget both the paths and the number of anchor visits. Large constant
  // sections need just one tile even when a placement repeats many times.
  const pointBudget = Math.max(4, Math.min(64, Math.floor(262_144 / Math.max(1, data.points?.length ?? 0))));
  const runs: EnvelopeRun[] = [];
  let remaining = pointBudget;
  function add(first: number, passes: number, geometry: AutomationGeometry | undefined) {
    if (geometry) runs.push({ first, passes, geometry });
  }
  for (const range of ranges) {
    if (range.varying || runs.length === 64) continue;
    const key = timed ? clock.tempoAt(start + range.first * pass) : 0;
    if (!stable.has(key) && remaining > 0) {
      stable.set(key, prepare(range.first));
      remaining--;
    }
    add(range.first, range.end - range.first, stable.get(key));
  }
  for (const range of ranges) {
    if (!range.varying) continue;
    // A very long time expression can influence more passes than fit the
    // thumbnail budget. Keep exact individual passes within the budget.
    for (let i = range.first; i < range.end && remaining > 0 && runs.length < 64; i++, remaining--) {
      add(i, 1, prepare(i));
    }
  }
  return runs.sort((a, b) => a.first - b.first);
}

function automationStroke(geometry: AutomationGeometry, pixels?: number): AutomationStroke {
  const { rendered, initial, draw } = geometry;
  // A column remains at most one screen pixel up to its tier's upper bound.
  // Keep some headroom when zooming out so rapid reversals reuse the path.
  if (rendered && (pixels === undefined ? rendered.resolution === width :
    pixels <= rendered.resolution && pixels > rendered.resolution / 4)) return rendered.stroke;
  const resolution = pixels === undefined ? width : 2 ** Math.ceil(Math.log2(pixels));
  const stroke = {
    d: `M0,${initial}L${draw(resolution)}H${resolution}`,
    transform: resolution === width ? undefined : `scale(${width / resolution} 1)`,
  };
  geometry.rendered = { resolution, stroke };
  return stroke;
}

/** In a physical SVG viewport, a zero-length round stroke draws a circle. */
function anchorDots(
  runs: readonly AnchorRun[], repeats: number, pixels: { width: number; height: number }, edge?: AutomationSeam["edge"],
) {
  const end = width * repeats;
  const horizontal = pixels.width / end, vertical = pixels.height / height;
  if (!runs.length || !(horizontal > 0 && vertical > 0 && Number.isFinite(end))) return { path: "", seam: "" };
  const separated = (left: Anchor, right: Anchor) =>
    Math.hypot((left.x - right.x) * horizontal, (left.y - right.y) * vertical) >= DOT_SPACING_PX;
  let path = "", seam = "", last: Anchor | undefined;
  const budget = Math.max(1, Math.floor(MAX_DOTS / runs.length));
  for (const { first, passes, anchors } of runs) {
    const visible: Anchor[] = [];
    for (const anchor of anchors) {
      const previous = visible.at(-1);
      if (!previous || separated(previous, anchor)) visible.push(anchor);
      if (visible.length === budget) break;
    }
    if (!visible.length) continue;
    const ending = anchors.at(-1)!;
    if (visible.length === budget && budget > 1 && separated(visible[budget - 2], ending)) {
      visible[budget - 1] = ending;
    }
    const shown = Math.min(passes, Math.max(1, Math.floor(budget / visible.length)));
    for (let index = 0; index < shown; index++) {
      const pass = first + (shown === 1 ? 0 : Math.round(index * (passes - 1) / (shown - 1)));
      for (const anchor of visible) {
        const at = { x: pass * width + anchor.x, y: anchor.y };
        if (at.x > end) break;
        if (last && !separated(last, at)) continue;
        const seamX = edge === "start" ? 0 : end;
        const y = (at.y * vertical).toFixed(3);
        if (edge && Math.abs(at.x - seamX) * horizontal < 0.001) {
          seam += `M${((at.x - seamX) * horizontal).toFixed(3)},${y}h0`;
        } else {
          path += `M${(at.x * horizontal).toFixed(3)},${y}h0`;
        }
        last = at;
      }
    }
  }
  return { path, seam };
}

const measureAnchors = new WeakMap<Element, (size: DOMRectReadOnly) => void>();
let anchorObserver: ResizeObserver | undefined;

function AutomationAnchors(props: {
  runs: readonly AnchorRun[]; repeats: number; width: number; color: string; seam?: AutomationSeam;
}) {
  let overlay!: SVGSVGElement;
  const [size, setSize] = createSignal<{ width: number; height: number }>();
  onMount(() => {
    if (typeof ResizeObserver === "undefined") return;
    anchorObserver ??= new ResizeObserver(entries => {
      for (const { target, contentRect } of entries) measureAnchors.get(target)?.(contentRect);
    });
    measureAnchors.set(overlay, ({ width, height }) => setSize(previous =>
      previous?.width === width && previous.height === height ? previous : { width, height }));
    anchorObserver.observe(overlay);
    onCleanup(() => {
      anchorObserver?.unobserve(overlay);
      measureAnchors.delete(overlay);
    });
  });
  const dimensions = () => size() ?? (typeof ResizeObserver === "undefined" ? { width: props.width, height } : undefined);
  const dots = createMemo(() => {
    const pixels = dimensions();
    return pixels ? anchorDots(props.runs, props.repeats, pixels, props.seam?.edge) : { path: "", seam: "" };
  });
  const ink = (d: () => string) => <path class="clip-automation-anchors" d={d()} fill="none" stroke={props.color}
    stroke-width="2.8" stroke-linecap="round" />;
  // Keep these viewports in pixels. WebKit stretches a non-scaling cap in
  // the curve's differently scaled or tiled viewport.
  return <>
    <svg ref={overlay} class="clip-automation-anchor-layer" aria-hidden="true" width="100%" height="100%"
      style={{ "pointer-events": "none", overflow: "visible" }}>
      {ink(() => dots().path)}
    </svg>
    <Show when={dots().seam ? props.seam : undefined}>{seam =>
      <Portal mount={seam().host}>
        <svg class="clip-automation-seam" aria-hidden="true" width="1" height={dimensions()?.height}
          data-caption={seam().caption || undefined} data-dimmed={seam().dimmed || undefined}
          style={{ left: seam().edge === "start" ? seam().left : `calc(${seam().left} + ${dimensions()?.width}px)`,
            "--clip-ink": seam().ink }}>
          {ink(() => dots().seam)}
        </svg>
      </Portal>
    }</Show>
  </>;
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

// Scrolling can remount notes for the same immutable placement.
const paths = new WeakMap<ClipRowPlacement, { clock: ProjectClock; strokes: Stroke[] }>();

export function ClipThumbnail(props: Props) {
  const id = "clip-thumb-" + createUniqueId();
  createEffect(() => {
    if (props.kind === "sample" && props.file && canDrawSample(props)) requestPeaks(props.file);
  });
  // Keep dense curves only for mounted thumbnails. Zoom changes the rendered
  // tier without rerunning this memo or keeping geometry after scrolling away.
  const envelopes = createMemo(() => {
    if (props.kind !== "automation") return [];
    const span = Math.min(props.duration, props.pass);
    if (!(span > 0) || !props.data) return [];
    return prepareEnvelopes(props.data as Automation, props, span);
  });
  const strokes = createMemo<Stroke[]>(() => {
    const span = Math.min(props.duration, props.pass);
    if (!(span > 0) || !props.data) return [];
    if (props.kind === "sample") {
      if (!canDrawSample(props)) return [];
      const d = samplePath(props.data as Sample, props, span);
      return d ? [{ d, color: "currentColor" }] : [];
    }
    if (props.kind === "automation") return [];
    const { placement, clock } = props;
    const cached = placement && paths.get(placement);
    if (cached?.clock === clock) return cached.strokes;
    const strokes = notePaths(props.data as Score, props, span);
    if (placement) paths.set(placement, { clock, strokes });
    return strokes;
  });
  const repeats = () => props.pass > 0 && props.duration > props.pass ? props.duration / props.pass : 1;
  const anchorRuns = createMemo(() => envelopes().map(({ first, passes, geometry }) =>
    ({ first, passes, anchors: geometry.anchors })));
  // Blend one translucent stroke per part. Overlapping pitches mix in place,
  // while retriggers within the same path keep the same weight.
  const layered = () => props.kind === "notes" && strokes().length > 1;
  const ink = () => <For each={strokes()}>{stroke => <>
    <path d={stroke.d} fill={props.kind === "sample" ? "currentColor" : "none"}
      stroke={props.kind === "sample" ? "none" : stroke.color}
      stroke-opacity={layered() ? 0.88 : undefined}
      stroke-width={props.kind === "notes" ? 1.65 : 1.35}
      stroke-linecap="round" stroke-linejoin="round"
      vector-effect="non-scaling-stroke" />
  </>}</For>;
  return (<>
    <svg aria-hidden="true" width="100%" height="100%" style={{ display: "block", "pointer-events": "none", overflow: "hidden" }}
      viewBox={`0 0 ${width * repeats()} ${height}`} preserveAspectRatio="none">
      <Show when={props.kind === "automation"} fallback={<Show when={repeats() > 1} fallback={ink()}>
        <defs><pattern id={id} patternUnits="userSpaceOnUse" width={width} height={height}>{ink()}</pattern></defs>
        <rect width="100%" height="100%" fill={`url(#${id})`} />
      </Show>}>
        <For each={envelopes()}>{run => {
          const draw = createMemo(() => {
            const zoom = props.pixelsPerQuarter;
            const span = Math.min(props.duration, props.pass);
            const limit = 4096 / envelopes().length;
            const pixels = zoom ? Math.min(limit, Math.max(1, props.duration * zoom) * (span / props.duration))
              : limit < width ? limit : undefined;
            return automationStroke(run.geometry, pixels);
          });
          const line = () => <Show when={draw()} keyed>{stroke =>
            <path d={stroke.d} transform={stroke.transform} fill="none" stroke="currentColor"
              stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" vector-effect="non-scaling-stroke" />
          }</Show>;
          const pattern = id + "-" + run.first;
          const x = run.first * width;
          return <Show when={repeats() > 1} fallback={line()}>
            <defs><pattern id={pattern} x={x} patternUnits="userSpaceOnUse" width={width} height={height}
                viewBox={`0 0 ${width} ${height}`}>
              {line()}
            </pattern></defs>
            <rect x={x} width={run.passes * width} height={height} fill={`url(#${pattern})`} />
          </Show>;
        }}</For>
      </Show>
    </svg>
    <Show when={anchorRuns().length}>
      <AutomationAnchors runs={anchorRuns()} repeats={repeats()}
        width={props.pixelsPerQuarter ? props.duration * props.pixelsPerQuarter : width * repeats()} color="currentColor" seam={props.seam} />
    </Show>
  </>);
}
