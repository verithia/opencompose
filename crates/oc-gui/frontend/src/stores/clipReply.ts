import type { Project, ProjectSnapshot } from "../types/project";
import type { ClipBase } from "./projectApi";

interface Slots { length: number; changed: number[] }
type Columns = Record<"tracks" | "buses" | "presets" | "definitions", Slots>;
type EditPatch = { audio: Slots; audio_clips: NonNullable<Project["properties"]["audio_clips"]>; base: ClipBase; authored: Columns; score: Columns; prefix: number; suffix: number };
export type EditReply = ProjectSnapshot & { edit_patch?: EditPatch };

function expand<T>(before: T[], values: T[], slots: Slots): T[] | undefined {
  const { length, changed } = slots;
  if (values.length !== changed.length || !Number.isSafeInteger(length) ||
      length < 0 || length > before.length + values.length) return;
  if (!changed.length && length === before.length) return before;
  const result = before.slice(0, length);
  let previous = -1;
  for (let i = 0; i < changed.length; i++) {
    const at = changed[i];
    if (!Number.isInteger(at) || at <= previous || at > result.length || at >= length) return;
    result[at] = values[i];
    previous = at;
  }
  if (result.length === length) return result;
}

type Document = NonNullable<ProjectSnapshot["authored"]>;
type Authored = Document["project"] & { clips: unknown[]; presets: unknown[] };

/** Reuse only the exact base of the edit. Never replay an edit to recover a missed reply. */
export function expandClipReply(reply: EditReply, base: ClipBase | undefined, doc: Document | undefined,
  score: Project, text: string): ProjectSnapshot | undefined {
  const p = reply.edit_patch;
  if (!p) return reply;
  if (!base || !doc || !reply.authored || p.base.revision !== base.revision ||
    p.base.document_start !== base.document_start || p.base.content_epoch !== base.content_epoch ||
    p.base.save_epoch !== base.save_epoch || reply.document_start !== base.document_start ||
    !Number.isSafeInteger(p.prefix) || !Number.isSafeInteger(p.suffix) ||
    p.prefix < 0 || p.suffix < 0 || p.prefix + p.suffix > text.length) return;
  const old = doc.project as Authored, next = reply.authored.project as Authored;
  const tracks = expand(old.tracks, next.tracks, p.authored.tracks);
  const clips = expand(old.clips, next.clips, p.authored.definitions);
  const buses = expand(old.buses, next.buses, p.authored.buses);
  const presets = expand(old.presets, next.presets, p.authored.presets);
  const projected = reply.project;
  const audio = expand(score.properties.audio_clips ?? [], p.audio_clips, p.audio);
  const scoreTracks = expand(score.tracks, projected.tracks, p.score.tracks);
  const patterns = expand(score.patterns, projected.patterns, p.score.definitions);
  const scoreBuses = expand(score.buses, projected.buses, p.score.buses);
  const scorePresets = expand(score.presets, projected.presets, p.score.presets);
  if (!audio || !tracks || !clips || !buses || !presets || !scoreTracks || !patterns || !scoreBuses || !scorePresets) return;
  // Preserve the receipt identity used to identify isolated edits.
  Object.assign(next, { tracks, clips, buses, presets });
  if (audio.length) projected.properties.audio_clips = audio;
  else delete projected.properties.audio_clips;
  Object.assign(projected, { tracks: scoreTracks, patterns, buses: scoreBuses, presets: scorePresets });
  reply.dsl_source = text.slice(0, p.prefix) + reply.dsl_source + text.slice(text.length - p.suffix);
  delete reply.edit_patch;
  return reply;
}
