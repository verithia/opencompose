import { namedInsertAutomationLabel } from "./automationTarget";
import type { BarBeat, ProjectSnapshot } from "../types/project";
import type { ProjectClock } from "./projectClock";
import { changedSlots, rememberRetainedSlots, slotKey, slotReceipt } from "./retainedSlots";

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
  offsetSeconds?: number;
  /** Length of one pass in quarters, independent of the total playback length. */
  pass: number;
  data: unknown;
}

type Project = NonNullable<ProjectSnapshot["authored"]>["project"];
type Rational = { num: number; den: number };
export type Decimal = { mantissa: number; scale: number };
export type WireDecimal = Decimal | { exact_mantissa: string; scale: number };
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

export function exactDecimalText(value: WireDecimal): string {
  const signed = "exact_mantissa" in value ? value.exact_mantissa : String(value.mantissa);
  const { scale } = value;
  if (!scale) return signed;
  const sign = signed.startsWith("-") ? "-" : "";
  const digits = signed.slice(sign.length).padStart(scale + 1, "0");
  return sign + digits.slice(0, -scale) + "." + digits.slice(-scale);
}

/** Decode a Rust `ExactDecimal` wire payload (or plain number/string) to seconds. */
export function decodeExactDecimal(value: unknown): number | undefined {
  if (typeof value === "number") return Number.isFinite(value) ? value : undefined;
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (!trimmed) return undefined;
    const num = Number(trimmed);
    return Number.isFinite(num) ? num : undefined;
  }
  if (!value || typeof value !== "object") return undefined;
  const candidate = value as Record<string, unknown>;
  const scale = candidate.scale;
  if (typeof scale !== "number" || !Number.isInteger(scale) || scale < 0) return undefined;
  let signed: string;
  if (typeof candidate.exact_mantissa === "string") {
    if (!/^[+-]?\d+$/.test(candidate.exact_mantissa.trim())) return undefined;
    signed = candidate.exact_mantissa.trim();
  } else if (typeof candidate.mantissa === "number" && Number.isFinite(candidate.mantissa)) {
    signed = String(candidate.mantissa);
  } else {
    return undefined;
  }
  if (scale === 0) {
    const num = Number(signed);
    return Number.isFinite(num) ? num : undefined;
  }
  const sign = signed.startsWith("-") ? "-" : "";
  const digits = signed.slice(sign.length).replace(/^\+/, "").padStart(scale + 1, "0");
  const num = Number(`${sign}${digits.slice(0, -scale)}.${digits.slice(-scale)}`);
  return Number.isFinite(num) ? num : undefined;
}

export function seconds(value: WireDecimal) {
  return decodeExactDecimal(value) ?? 0;
}

/** A slip can put the source origin before zero. The first tempo extends
 * backwards there, as in the native placement clock. */
export function clipSeconds(clock: ProjectClock, from: number) {
  return from < 0 ? from * 60 / clock.tempoAt(0) : clock.secondsAt(from);
}

export function clipQuarterAtSeconds(clock: ProjectClock, seconds: number) {
  return seconds < 0 ? seconds * clock.tempoAt(0) / 60 : clock.quarterAtSeconds(seconds);
}

function shift(clock: ProjectClock, from: number, elapsed: number) {
  return clipQuarterAtSeconds(clock, clipSeconds(clock, from) + elapsed);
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

/** Continuous pitch controls interpolate in elapsed time. */
export function isPitchAutomationTarget(target: unknown): boolean {
  const address = target as Address | undefined;
  const parameter = (address?.ClipParameter ?? address?.PresetParameter)?.parameter;
  if (!parameter || !("SchemaPath" in parameter) || parameter.SchemaPath.length !== 1) return false;
  const key = parameter.SchemaPath[0].toLowerCase().replace(/[_-]/g, "");
  return key === "pitchbend" || key === "bend";
}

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

type DefinitionKey = number | string;
type AuthoredTrack = TimelineProject["tracks"][number];

function describeReusable(clip: Definition) {
  return {
    id: clip.id,
    name: clip.name,
    ...describe(clip.content),
    color: clip.color ?? undefined,
    duration: clip.authored_length && clip.authored_length.num / clip.authored_length.den,
  };
}

const noDefinitions: Definition[] = [];
const reusable = new WeakMap<Definition, ReturnType<typeof describeReusable>>();
type CatalogueKeys = { byKey: Map<DefinitionKey, number>; byId: Map<number, number> };
const catalogueKeys = new WeakMap<object, CatalogueKeys>();
type Catalogue = ReturnType<typeof makeCatalogue>;
const catalogues = new WeakMap<Definition[], Catalogue>();

function definitionView(clip: Definition) {
  let item = reusable.get(clip);
  if (!item) {
    item = describeReusable(clip);
    reusable.set(clip, item);
  }
  return item;
}

function makeCatalogue(clips: Definition[], keys: CatalogueKeys) {
  return {
    clips,
    keys,
    get(key: DefinitionKey) {
      const index = keys.byKey.get(key);
      return index === undefined ? undefined : clips[index];
    },
    definitions: {
      size: keys.byId.size,
      has: (id: number) => keys.byId.has(id),
      get(id: number) {
        const index = keys.byId.get(id);
        return index === undefined ? undefined : definitionView(clips[index]);
      },
      *values() {
        for (const index of keys.byId.values()) yield definitionView(clips[index]);
      },
    },
  };
}

function indexDefinitions(clips: Definition[]): CatalogueKeys {
  const byKey = new Map<DefinitionKey, number>();
  const byId = new Map<number, number>();
  clips.forEach((clip, index) => {
    byKey.set(clip.id, index);
    byKey.set(clip.name, index);
    byId.set(clip.id, index);
  });
  return { byKey, byId };
}

function clipCatalogue(project: Project | undefined): Catalogue {
  const clips = (project as TimelineProject | undefined)?.clips ?? noDefinitions;
  const cached = catalogues.get(clips);
  if (cached) return cached;
  const receipt = slotReceipt(clips);
  const prior = receipt && catalogueKeys.get(receipt.base);
  const keepKeys = prior && receipt.slots.every(index => {
    const clip = clips[index];
    return prior.byId.get(clip.id) === index && prior.byKey.get(clip.name) === index;
  });
  const keys = keepKeys ? prior : indexDefinitions(clips);
  const catalogue = makeCatalogue(clips, keys);
  catalogueKeys.set(slotKey(clips), keys);
  catalogues.set(clips, catalogue);
  return catalogue;
}

export function reusableClips(project: Project | undefined) {
  return clipCatalogue(project).definitions;
}

type ProjectedTrack = { source: AuthoredTrack; row: ClipRow; dependencies: ReadonlySet<DefinitionKey> };
type Projection = {
  clock: ProjectClock;
  catalogue: Catalogue;
  source: AuthoredTrack[];
  tracks: ProjectedTrack[];
  users?: Map<DefinitionKey, number[]>;
};
const projections = new WeakMap<ClipRow[], Projection>();

// A clip edit only invalidates its users. Reuse the reverse index across
// revisions until a placement changes which definitions its track uses.
function definitionUsers(projection: Projection) {
  if (projection.users) return projection.users;
  const users = new Map<DefinitionKey, number[]>();
  projection.tracks.forEach(({ dependencies }, index) => {
    for (const key of dependencies) {
      const rows = users.get(key);
      if (rows) rows.push(index);
      else users.set(key, [index]);
    }
  });
  return projection.users = users;
}

function sameBindings(a: ProjectedTrack, b: ProjectedTrack) {
  if (a.source === b.source || a.dependencies === b.dependencies) return true;
  if (a.dependencies.size !== b.dependencies.size) return false;
  for (const key of a.dependencies) if (!b.dependencies.has(key)) return false;
  return true;
}

function changedDefinitions(before: Catalogue, after: Catalogue) {
  const changes = new Set<DefinitionKey>();
  const slots = changedSlots(before.clips, after.clips);
  if (slots) {
    for (const slot of slots) {
      const a = before.clips[slot], b = after.clips[slot];
      if (a === b) continue;
      changes.add(a.id);
      changes.add(a.name);
      changes.add(b.id);
      changes.add(b.name);
    }
    return changes;
  }
  for (const key of before.keys.byKey.keys()) if (after.get(key) !== before.get(key)) changes.add(key);
  for (const key of after.keys.byKey.keys()) if (!before.keys.byKey.has(key)) changes.add(key);
  return changes;
}

function affected(dependencies: ReadonlySet<DefinitionKey>, changed: ReadonlySet<DefinitionKey>) {
  const [smaller, larger] = dependencies.size < changed.size ? [dependencies, changed] : [changed, dependencies];
  for (const key of smaller) if (larger.has(key)) return true;
  return false;
}

function sharedKey(content: Placement["content"] | undefined): DefinitionKey | undefined {
  return content && "Shared" in content ? content.Shared.id ?? content.Shared.name : undefined;
}

function projectPlacement(placement: Placement, clock: ProjectClock, catalogue: Catalogue,
  dependencies?: Set<DefinitionKey>): ClipRowPlacement | undefined {
  const { content, pass, offset, loop_length: loop } = placement;
  if (!content || !pass) return;
  const key = sharedKey(content);
  // A missing clip can become available on a later publication.
  if (key !== undefined) dependencies?.add(key);
  const definition = "Inline" in content ? content.Inline : key === undefined ? undefined : catalogue.get(key);
  if (!definition) return;
  const start = clipPosition(pass.start, clock);
  const stop = clipPosition(pass.end, clock);
  const end = !loop ? stop : "Quarters" in loop ? start + loop.Quarters.num / loop.Quarters.den
    : shift(clock, start, seconds(loop.Seconds));
  const skipped = !offset ? 0 : "Quarters" in offset ? offset.Quarters.num / offset.Quarters.den
    : start - shift(clock, start, -seconds(offset.Seconds));
  return {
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
    offsetSeconds: offset && "Seconds" in offset ? seconds(offset.Seconds) : undefined,
    startExpression: pass.start.authored ?? (pass.start.exact || pass.start.subdivision ? undefined
      : [pass.start.bar, pass.start.beat].join(":")),
    ...describe(definition.content),
  };
}

function projectedTrack(track: AuthoredTrack, placements: ClipRowPlacement[],
  dependencies: ReadonlySet<DefinitionKey>, old?: ClipRow): ProjectedTrack {
  const color = track.color ?? undefined, muted = track.muted ?? false;
  const row = old?.placements === placements && old.name === track.name && old.color === color && old.muted === muted
    ? old : { id: track.id, name: track.name, color, muted, placements };
  return { row, source: track, dependencies };
}

function projectTrack(track: AuthoredTrack, clock: ProjectClock, catalogue: Catalogue, old?: ClipRow): ProjectedTrack {
  const placements: ClipRowPlacement[] = [];
  const dependencies = new Set<DefinitionKey>();
  const prior = new Map(old?.placements.map(item => [item.id, item]));
  for (const placement of track.placements) {
    const item = projectPlacement(placement, clock, catalogue, dependencies);
    if (!item) continue;
    const before = prior.get(item.id);
    placements.push(before && samePlacement(before, item) ? before : item);
  }
  const samePlacements = old?.placements.length === placements.length &&
    placements.every((item, i) => item === old.placements[i]);
  return projectedTrack(track, samePlacements ? old.placements : placements, dependencies, old);
}

function retainedPlacements(track: AuthoredTrack, clock: ProjectClock, catalogue: Catalogue,
  old: ProjectedTrack): ClipRowPlacement[] | undefined {
  const before = old.source.placements, after = track.placements;
  const retained = old.row.placements;
  if (before === after) return retained;
  const slots = changedSlots(before, after);
  // A missing binding suppresses its raw placement in the projected row.
  if (!slots || before.length !== retained.length) return;
  let placements: ClipRowPlacement[] | undefined;
  const replaced: number[] = [];
  for (const slot of slots) {
    const placement = after[slot];
    const previous = retained[slot];
    if (placement.id !== previous.id || sharedKey(placement.content) !== sharedKey(before[slot].content)) return;
    const next = projectPlacement(placement, clock, catalogue);
    if (!next) return;
    if (samePlacement(previous, next)) continue;
    placements ??= retained.slice();
    placements[slot] = next;
    replaced.push(slot);
  }
  if (placements) rememberRetainedSlots(retained, placements, replaced);
  return placements ?? retained;
}

/** Reuse immutable rows unless their source, shared clip bindings or clock changes. */
export function clipRows(project: Project, clock: ProjectClock, previous?: ClipRow[]): ClipRow[] {
  const prior = previous && projections.get(previous);
  const catalogue = clipCatalogue(project);
  const source = (project as TimelineProject).tracks;
  if (previous && prior?.source === source && prior.catalogue === catalogue && prior.clock === clock) return previous;
  const changes = prior && prior.catalogue !== catalogue ? changedDefinitions(prior.catalogue, catalogue) : undefined;
  const projectRow = (track: AuthoredTrack, old?: ProjectedTrack) => {
    if (old && prior?.clock === clock && (!changes || !affected(old.dependencies, changes))) {
      if (old.source === track) return old;
      const placements = retainedPlacements(track, clock, catalogue, old);
      if (placements) return projectedTrack(track, placements, old.dependencies, old.row);
    }
    return projectTrack(track, clock, catalogue, old?.row);
  };
  const retained = prior?.clock === clock && changedSlots(prior.source, source);
  if (previous && retained && retained.every(index => source[index].id === prior.source[index].id)) {
    const dirty = new Set(retained);
    if (changes?.size) {
      const users = definitionUsers(prior);
      for (const key of changes) {
        for (const index of users.get(key) ?? []) dirty.add(index);
      }
    }
    const tracks = dirty.size ? prior.tracks.slice() : prior.tracks;
    const next = dirty.size ? previous.slice() : previous;
    let users = prior.users;
    const replaced: number[] = [];
    for (const index of dirty) {
      const old = prior.tracks[index];
      const projected = projectRow(source[index], old);
      if (users && !sameBindings(old, projected)) users = undefined;
      tracks[index] = projected;
      next[index] = projected.row;
      if (projected.row !== old.row) replaced.push(index);
    }
    const rows = replaced.length ? next : previous;
    if (replaced.length) rememberRetainedSlots(previous, rows, replaced);
    projections.set(rows, { clock, catalogue, source, tracks, users });
    return rows;
  }
  const byId = new Map(prior?.tracks.map(track => [track.row.id, track] as const));
  const tracks = source.map(track => projectRow(track, byId.get(track.id)));
  const next = tracks.map(track => track.row);
  const rows = previous?.length === next.length && next.every((row, index) => row === previous[index]) ? previous : next;
  projections.set(rows, { clock, catalogue, source, tracks });
  return rows;
}

// All fields are scalar except the definition payload, whose identity is
// retained by the edit reply only when its authored content is unchanged.
function samePlacement(a: ClipRowPlacement, b: ClipRowPlacement) {
  const keys = Object.keys(a) as (keyof ClipRowPlacement)[];
  return keys.length === Object.keys(b).length && keys.every(key => a[key] === b[key]);
}
