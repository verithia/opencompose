import { namedInsertAutomationLabel } from "./automationTarget";
import type { BarBeat, ProjectSnapshot } from "../types/project";
import type { ProjectClock } from "./projectClock";

export interface ClipRow {
  id: number;
  name: string;
  color?: string;
  muted: boolean;
  placements: ClipRowPlacement[];
}

export function rowInk(row: ClipRow, index: number) {
  return row.color || `var(--track-color-${index % 8})`;
}

export function clipInk(use?: { item: ClipRowPlacement; row: ClipRow; rowIndex: number }, color?: string | null) {
  return use?.item.color || color || (use && rowInk(use.row, use.rowIndex));
}

export interface ClipRowPlacement {
  clipId: number;
  sourceLength?: number;
  shared: boolean;
  id: number;
  label: string;
  kind: "notes" | "sample" | "automation";
  start: number;
  startExpression?: string;
  end: number;
  muted: boolean;
  color?: string;
  clipName: string;
  file?: string;
  stereoOffset?: number;
  target?: string;
  /** Quarters skipped inside each pass. The source origin is start - offset. */
  offset: number;
  /** Length of one pass in quarters, independent of the total playback length. */
  pass: number;
  data: unknown;
}

type Project = NonNullable<ProjectSnapshot["authored"]>["project"];
type Rational = { num: number; den: number };
export type Decimal = { mantissa: number; scale: number };
type Length = { Quarters: Rational } | { Seconds: Decimal };
type Position = BarBeat & {
  authored?: string;
  exact?: { anchored: boolean; musical: Rational; time: Decimal; has_time: boolean };
};
type Definition = {
  id: number;
  name: string;
  authored_length?: Rational;
  color?: string | null;
  content: { Instrument: unknown } | { Sample: { sample: string } } | { Automation: { target: Address } };
};
type Placement = {
  id: number;
  name?: string | null;
  muted: boolean;
  content: { Shared: { id: number | null; name: string } } | { Inline: Definition };
  pass: { start: Position; end: Position };
  offset?: Length | null;
  stereo_offset?: Decimal | null;
  loop_length?: Length | null;
};

// The project store exposes just the fields needed for selection. Read the
// additional authored fields at the boundary with the timeline.
interface TimelineProject extends Project {
  clips?: Definition[];
  tracks: { id: number; name: string; muted: boolean; color?: string | null; placements: Placement[] }[];
}

export function seconds(value: Decimal) {
  return value.mantissa / 10 ** value.scale;
}

/** A slip can put the source origin before zero. The first tempo extends
 * backwards there, as in the native placement clock. */
export function clipSeconds(clock: ProjectClock, from: number) {
  return from < 0 ? from * 60 / clock.tempoAt(0) : clock.secondsAt(from);
}

function shift(clock: ProjectClock, from: number, elapsed: number) {
  const start = clipSeconds(clock, from);
  const end = start + elapsed;
  return end < 0 ? end * clock.tempoAt(0) / 60 : clock.quarterAtSeconds(end);
}

/** Resolve a project point or a clip-local point, measured from its origin. */
export function clipPosition(value: unknown, clock: ProjectClock, origin = 0): number {
  const point = value as Position;
  const exact = point.exact;
  if (!exact) return clock.quarterAt(point);
  const anchor = exact.anchored ? clock.quarterAt({ bar: point.bar, beat: point.beat, subdivision: 0 }) : 0;
  const musical = anchor + exact.musical.num / exact.musical.den;
  return exact.has_time ? shift(clock, origin + musical, seconds(exact.time)) - origin : musical;
}

type Address = Record<string, {
  preset?: string;
  bus?: string;
  clip?: string;
  instrument?: string;
  output?: "Main" | { Output: number } | { Port: string };
  effect?: { Position: number } | { Label: string };
  parameter?: { SchemaPath: string[] } | { Hosted: { label: string; id: number } };
  control?: "Vol" | "Pan" | { To: { destination: string } };
}>;

function addressName(name: string) {
  return /^[A-Za-z_/][A-Za-z0-9_/-]*$/.test(name) && !name.includes("//") ? name : JSON.stringify(name);
}

function automationAddress(target: Address): string {
  const [kind, fields] = Object.entries(target)[0];
  const { preset, bus, clip, instrument, output, effect, parameter, control } = fields;
  const parts = [preset ? `preset(${addressName(preset)})` : bus ? `bus(${addressName(bus)})`
    : clip ? `clip(${addressName(clip)})` : "master"];
  if (instrument) parts.push(/^(mix|fx\d+)$/.test(instrument) ? JSON.stringify(instrument) : addressName(instrument));
  if (output) {
    const port = output === "Main" ? "main" : "Output" in output ? `out${output.Output}`
      : /^(main|out\d+)$/.test(output.Port) ? JSON.stringify(output.Port) : addressName(output.Port);
    parts.push(`out(${port})`);
  }
  if (effect) parts.push("Position" in effect ? `fx${effect.Position}` : `fx(${addressName(effect.Label)})`);
  if (kind === "ClipMix") parts.push("mix");
  if (control) parts.push(typeof control === "string" ? control.toLowerCase() : `to(${addressName(control.To.destination)})`);
  if (parameter && "SchemaPath" in parameter) {
    const key = parameter.SchemaPath.join(".");
    parts.push(namedInsertAutomationLabel(key) ?? key);
  } else if (parameter) {
    parts.push(`${JSON.stringify(parameter.Hosted.label)}#${parameter.Hosted.id}`);
  }
  return parts.join(".");
}

function describe(content: Definition["content"]): Pick<ClipRowPlacement, "kind" | "data" | "target" | "file"> {
  if ("Instrument" in content) return { kind: "notes", data: content.Instrument };
  if ("Sample" in content) return { kind: "sample", data: content.Sample, file: content.Sample.sample };
  return { kind: "automation", data: content.Automation, target: automationAddress(content.Automation.target) };
}

export function reusableClips(project: Project) {
  return ((project as TimelineProject).clips ?? []).map(clip => ({
    id: clip.id,
    name: clip.name,
    ...describe(clip.content),
    color: clip.color ?? undefined,
    duration: clip.authored_length && clip.authored_length.num / clip.authored_length.den,
  }));
}

/** A placement stays on its authored row even when its clip drives many instruments. */
export function clipRows(project: Project, clock: ProjectClock, previous?: ClipRow[]): ClipRow[] {
  const { clips = [], tracks } = project as TimelineProject;
  const byId = new Map(clips.map(clip => [clip.id, clip]));
  const byName = new Map(clips.map(clip => [clip.name, clip]));
  const prior = new Map(previous?.map(row => [row.id, row]));
  return tracks.map(track => {
    const old = prior.get(track.id);
    const placements: ClipRowPlacement[] = [];
    for (const placement of track.placements) {
      const { content, pass, offset, loop_length: loop } = placement;
      if (!content || !pass) continue;
      const definition = "Inline" in content ? content.Inline
        : content.Shared.id == null ? byName.get(content.Shared.name) : byId.get(content.Shared.id);
      if (!definition) continue;
      const start = clipPosition(pass.start, clock);
      const stop = clipPosition(pass.end, clock);
      const end = !loop ? stop : "Quarters" in loop ? start + loop.Quarters.num / loop.Quarters.den
        : shift(clock, start, seconds(loop.Seconds));
      const skipped = !offset ? 0 : "Quarters" in offset ? offset.Quarters.num / offset.Quarters.den
        : start - shift(clock, start, -seconds(offset.Seconds));
      const item: ClipRowPlacement = {
        id: placement.id,
        clipId: definition.id,
        sourceLength: definition.authored_length ? definition.authored_length.num / definition.authored_length.den : undefined,
        shared: "Shared" in content,
        label: placement.name ?? definition.name,
        clipName: definition.name,
        color: definition.color ?? undefined,
        muted: placement.muted ?? false,
        stereoOffset: placement.stereo_offset ? seconds(placement.stereo_offset) : undefined,
        start, end, pass: stop - start, offset: skipped,
        startExpression: pass.start.authored ?? (pass.start.exact ? undefined
          : [pass.start.bar, pass.start.beat, pass.start.subdivision].join(":")),
        ...describe(definition.content),
      };
      const before = old?.placements[placements.length];
      placements.push(before && samePlacement(before, item) ? before : item);
    }
    if (old && old.name === track.name && old.color === (track.color ?? undefined) &&
        old.muted === (track.muted ?? false) && old.placements.length === placements.length &&
        placements.every((item, i) => item === old.placements[i])) return old;
    return { id: track.id, name: track.name, color: track.color ?? undefined, muted: track.muted ?? false, placements };
  });
}

// All fields are scalar except the definition payload, whose identity is
// retained by the edit reply only when its authored content is unchanged.
function samePlacement(a: ClipRowPlacement, b: ClipRowPlacement) {
  const keys = Object.keys(a) as (keyof ClipRowPlacement)[];
  return keys.length === Object.keys(b).length && keys.every(key => a[key] === b[key]);
}
