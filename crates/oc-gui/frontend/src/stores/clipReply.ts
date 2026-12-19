import { prepareSourceEdit } from "../utils/sourcePublication";
import { projectTokens } from "../utils/tokenEstimate";
import { applyChange, expand, type Slots, editText, type Change, type TextEdit } from "./editSubtree";
import type { Project, ProjectProperties, ProjectSnapshot } from "../types/project";
import type { ClipBase } from "./projectApi";
import { isPackedEditReply, unpackEditReply, type PackedEditReply } from "./clipReplyTransport";

type Columns = Record<"tracks" | "buses" | "presets" | "definitions", Slots> & {
  headers?: [key: string, edit: Change | null][];
};
type EditPatch = {
  audio: Slots;
  audio_clips: NonNullable<Project["properties"]["audio_clips"]>;
  base: ClipBase;
  authored: Columns | null;
  reuse_dormant?: boolean;
  placements?: [row: number, slots: Slots][];
  score: Columns;
  text_edits?: TextEdit[];
  prefix: number;
  suffix: number;
};
export type PlainEditReply = ProjectSnapshot & { edit_patch?: EditPatch; packed_edit?: never };
export type EditReply = PlainEditReply | PackedEditReply;

type AuthoredReceipt = NonNullable<ProjectSnapshot["authored"]>;
const packedReceipts = new WeakMap<PackedEditReply, (authored: AuthoredReceipt) => void>();

/** Preserve an edit receipt's authored identity without decoding at the call site. */
export function associateEditAuthored(reply: EditReply, associate: (authored: AuthoredReceipt) => void) {
  if (isPackedEditReply(reply)) packedReceipts.set(reply, associate);
  else if (reply.authored) associate(reply.authored);
}

function sameWireValue(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (!a || !b || typeof a !== "object" || typeof b !== "object" || Array.isArray(a) !== Array.isArray(b)) return false;
  const left = a as Record<string, unknown>, right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  return keys.length === Object.keys(right).length &&
    keys.every(key => Object.hasOwn(right, key) && sameWireValue(left[key], right[key]));
}

function reuseProperties(before: ProjectProperties, after: ProjectProperties): ProjectProperties {
  const keys = Object.keys(after) as (keyof ProjectProperties)[];
  let identical = keys.length === Object.keys(before).length;
  for (const key of keys) {
    const same = Object.hasOwn(before, key) &&
      // Audio slots have already been compared and expanded by the exact-base patch.
      (key === "audio_clips" ? after[key] === before[key] : sameWireValue(after[key], before[key]));
    if (same) Object.assign(after, { [key]: before[key] });
    else identical = false;
  }
  return identical ? before : after;
}

type Document = NonNullable<ProjectSnapshot["authored"]>;
type Authored = Document["project"] & { clips: unknown[]; presets: unknown[] };

// Reconstitute optional metadata before assigning independently patched audio.
function expandHeaders(before: object, after: object, columns: Columns, authored: boolean) {
  const seen = new Set<string>();
  const allowed = authored
    ? ["sections", "markers", "placement_groups", "master", "controls", "clock", "length_spellings"]
    : ["sections", "markers", "groups", "master", "properties"];
  for (const [key, edit] of columns.headers ?? []) {
    if (!allowed.includes(key) || seen.has(key) || !Object.hasOwn(before, key)) return false;
    seen.add(key);
    const value = Reflect.get(before, key);
    const patched = edit === null ? value : applyChange(value, edit);
    // audio_clips belongs to the independent global pool, not the header diff.
    Reflect.set(after, key, key === "properties" ? { ...patched } : patched);
  }
  return true;
}

function expandAuthored(old: Authored, next: Authored, patch: EditPatch) {
  const columns = patch.authored;
  if (!columns || !expandHeaders(old, next, columns, true)) return false;
  const tracks = expand(old.tracks, next.tracks, columns.tracks);
  const clips = expand(old.clips, next.clips, columns.definitions);
  const buses = expand(old.buses, next.buses, columns.buses);
  const presets = expand(old.presets, next.presets, columns.presets);
  if (!tracks || !clips || !buses || !presets) return false;
  let last = -1;
  type Row = typeof old.tracks[number];
  let byId: Map<Row["id"], Row> | undefined;
  for (const [row, slots] of patch.placements ?? []) {
    const track = tracks[row];
    let previous: Row | undefined = old.tracks[row];
    if (track && previous?.id !== track.id) {
      byId ??= new Map(old.tracks.map(t => [t.id, t]));
      previous = byId.get(track.id);
    }
    if (!Number.isInteger(row) || row <= last || !track || !previous || previous.id !== track.id ||
        previous === track) return false;
    const placements = expand(previous.placements, track.placements, slots);
    if (!placements) return false;
    tracks[row] = { ...track, placements };
    last = row;
  }
  Object.assign(next, { tracks, clips, buses, presets });
  return true;
}

/** Reuse only the exact base of the edit. Never replay an edit to recover a missed reply. */
export function expandClipReply(reply: EditReply, base: ClipBase | undefined, doc: Document | undefined,
  score: Project, text: string): ProjectSnapshot | undefined {
  try {
    if (!isPackedEditReply(reply)) return expandPlainReply(reply, base, doc, score, text);
    const plain = unpackEditReply(reply);
    if (!plain) return;
    const snapshot = expandPlainReply(plain, base, doc, score, text);
    if (snapshot?.authored) packedReceipts.get(reply)?.(snapshot.authored);
    packedReceipts.delete(reply);
    return snapshot;
  } catch {
    return undefined;
  }
}

function expandPlainReply(reply: PlainEditReply, base: ClipBase | undefined, doc: Document | undefined,
  score: Project, text: string): ProjectSnapshot | undefined {
  const p = reply.edit_patch;
  if (!p) return reply;
  if (!base || !!p.authored !== !!doc || !!reply.authored !== !!doc || p.base.revision !== base.revision ||
    (base.workspace_epoch !== undefined && p.base.workspace_epoch !== undefined && base.workspace_epoch !== p.base.workspace_epoch) ||
    p.base.document_start !== base.document_start || p.base.content_epoch !== base.content_epoch ||
    p.base.save_epoch !== base.save_epoch || reply.document_start !== base.document_start ||
    !Number.isSafeInteger(p.prefix) || !Number.isSafeInteger(p.suffix) ||
    p.prefix < 0 || p.suffix < 0 || p.prefix + p.suffix > text.length) return;
  const source = editText(text, p.prefix, p.suffix, reply.dsl_source, p.text_edits);
  const projected = reply.project;
  if (!expandHeaders(score, projected, p.score, false)) return;
  const audio = expand(score.properties.audio_clips ?? [], p.audio_clips, p.audio);
  const scoreTracks = expand(score.tracks, projected.tracks, p.score.tracks);
  const patterns = expand(score.patterns, projected.patterns, p.score.definitions);
  const scoreBuses = expand(score.buses, projected.buses, p.score.buses);
  const scorePresets = expand(score.presets, projected.presets, p.score.presets);
  if (!audio || !scoreTracks || !patterns || !scoreBuses || !scorePresets) return;
  // Preserve the receipt identity used to identify isolated edits.
  if (doc && reply.authored && !expandAuthored(doc.project as Authored, reply.authored.project as Authored, p)) return;
  if (p.reuse_dormant) {
    if (!doc?.dormant_hosted_automation?.length || !reply.authored || reply.authored.dormant_hosted_automation) return;
    reply.authored.dormant_hosted_automation = doc.dormant_hosted_automation;
  }
  if (audio.length) projected.properties.audio_clips = audio;
  else delete projected.properties.audio_clips;
  projected.properties = reuseProperties(score.properties, projected.properties);
  Object.assign(projected, { tracks: scoreTracks, patterns, buses: scoreBuses, presets: scorePresets });
  const edits: TextEdit[] = p.text_edits ?? [[p.prefix, text.length - p.prefix - p.suffix, reply.dsl_source]];
  projectTokens.prepare(reply, text, edits);
  prepareSourceEdit(reply, text, source, edits);
  reply.dsl_source = source;
  delete reply.edit_patch;
  return reply;
}
