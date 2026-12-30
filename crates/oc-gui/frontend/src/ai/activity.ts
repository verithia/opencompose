/** Short activity labels; raw arguments and results remain in the disclosure. */
import { i18n, type I18nKey } from "../stores/i18n";
import { changeSetText, type ChangeSetOptions } from "../stores/changeText";
import { hasChangeFacts } from "../types/change";
import { humanRange } from "../utils/rangeText";
import type { ToolRow } from "./transcript";
import { oneLine } from "./transcript";

export function readableName(value: string): string {
  return oneLine(value.replace(/[_-]+/g, " "), 72);
}

const ACTIVITY_KEYS: Partial<Record<string, I18nKey>> = {
  sections_list: "ai.activity.sections_list",
  sections_add: "ai.activity.sections_add",
  transaction_begin: "ai.activity.transaction_begin",
  transaction_commit: "ai.activity.transaction_commit",
  transaction_rollback: "ai.activity.transaction_rollback",
  presets_add: "ai.activity.presets_add",
  tracks_preset: "ai.activity.tracks_preset",
  audition_range: "ai.activity.audition_range",
  audition_clip_source: "ai.activity.audition_clip_source",
  audio_clip_transients: "ai.activity.audio_clip_transients",
  audio_clip_set_playback: "ai.activity.audio_clip_set_playback",
  render_range: "ai.activity.render_range",
  midi_import_handoff: "ai.activity.midi_import_handoff",
  midi_export_handoff: "ai.activity.midi_export_handoff",
  devices_catalog: "ai.activity.devices_catalog",
  presets_list: "ai.activity.presets_list",
  plugins_list: "ai.activity.plugins_list",
  trial_prepare: "ai.activity.prepareTrial",
  trial_compare: "ai.activity.compareTrial",
  trial_adopt: "ai.activity.adoptTrial",
  trial_discard: "ai.activity.discardTrial",
  lookup_tools: "ai.activity.lookupTools",
};

function argString(args: Record<string, unknown>, ...keys: string[]): string {
  for (const key of keys) {
    const value = args[key];
    if (typeof value === "string" && value.trim()) return oneLine(value, 64);
  }
  return "";
}

function argNumber(args: Record<string, unknown>, key: string): number | null {
  const value = args[key];
  if (typeof value === "number" && Number.isFinite(value)) return value;
  if (typeof value === "string" && value.trim() && Number.isFinite(Number(value))) return Number(value);
  return null;
}

/** The window a render or audition names, in bars when it uses bars. */
function rangeLabel(args: Record<string, unknown>): string {
  const startBar = argNumber(args, "start_bar");
  const endBar = argNumber(args, "end_bar");
  if (startBar !== null && endBar !== null) {
    return humanRange(`${startBar}:1`, `${endBar}:1`);
  }
  const start = args.start;
  const end = args.end;
  if ((typeof start === "number" || typeof start === "string")
    && (typeof end === "number" || typeof end === "string")) {
    const suffix = typeof start === "number" && typeof end === "number" ? "s" : "";
    return i18n.t("range.span", { start: `${start}${suffix}`, end: `${end}${suffix}` });
  }
  return "";
}

/** A `@track` / `clip:` / `@phrase` range from a subtree replacement. */
function projectEditLabel(args: Record<string, unknown>): string {
  const dsl = typeof args.dsl === "string" ? args.dsl : "";
  const path = argString(args, "path");
  const track = /@track\s+(?:"([^"]+)"|([^\s|]+))/.exec(dsl);
  const trackPath = /^track:(.+)$/.exec(path);
  const name = track
    ? oneLine(track[1] ?? track[2], 48)
    : trackPath ? oneLine(trackPath[1], 48) : "";
  const clip = /clip:\s+(?:"([^"]+)"|([^\s\[]+))\s*\[\s*([^\]]+)\]/.exec(dsl);
  if (name && clip) {
    const [start, end] = splitRange(clip[3]);
    return i18n.t("ai.activity.editTrackClip", {
      track: name, clip: oneLine(clip[1] ?? clip[2], 48),
      range: humanRange(start, end),
    });
  }
  const phrase = /@phrase\s+(?:"([^"]+)"|([^\s\[]+))\s*\[\s*([^\]]+)\]/.exec(dsl);
  if (name && phrase) {
    const [start, end] = splitRange(phrase[3]);
    return i18n.t("ai.activity.editTrackPhrase", {
      track: name, phrase: oneLine(phrase[1] ?? phrase[2], 48),
      range: humanRange(start, end),
    });
  }
  if (name) return i18n.t("ai.activity.editTrack", { name });
  if (path) return i18n.t("ai.activity.editTrack", { name: path });
  return i18n.t("ai.activity.editProject");
}

function splitRange(value: string): [string, string] {
  const match = /^\s*(.*?)\s+-\s+(.*?)\s*$/.exec(value);
  return match ? [match[1], match[2]] : [value.trim(), ""];
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? value as Record<string, unknown>
    : null;
}

function numeric(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

/** The tool's result, when the caller supplied the full payload rather than its preview. */
function resultOf(result: string | undefined): Record<string, unknown> | null {
  if (!result?.trim()) return null;
  try {
    return asRecord(JSON.parse(result));
  } catch {
    return null;
  }
}

/** How many sources actually returned an item, not how many were asked. The
 * user's own sound folders count as one source beside the markets. */
function sampleSites(payload: Record<string, unknown> | null): number {
  if (!payload) return 0;
  const pages = Array.isArray(payload.pages) ? payload.pages : [];
  const local = (numeric(asRecord(payload.local)?.count) ?? 0) > 0 ? 1 : 0;
  const answering = pages.filter((page) => {
    const entry = asRecord(page);
    return entry !== null && (numeric(entry.count) ?? 0) > 0;
  }).length + local;
  if (answering > 0) return answering;
  const items = Array.isArray(payload.items) ? payload.items : [];
  return new Set(items.map((item) => String(asRecord(item)?.provider ?? "")).filter(Boolean)).size;
}

function sampleSearchLabel(args: Record<string, unknown>, payload: Record<string, unknown> | null): string {
  const count = numeric(payload?.count);
  if (count === null) {
    const query = argString(args, "query");
    return query
      ? i18n.t("ai.activity.searchSamples", { query })
      : i18n.t("ai.activity.sample_search");
  }
  const sites = sampleSites(payload);
  if (sites === 1) {
    return i18n.t(count === 1 ? "ai.activity.sampleResultOneSite" : "ai.activity.sampleResultsOneSite", { count });
  }
  return i18n.t(count === 1 ? "ai.activity.sampleResultOne" : "ai.activity.sampleResults", { count, sites });
}

/** The window and the number of notes a transcription reported. */
function analyzeNotesLabel(args: Record<string, unknown>, payload: Record<string, unknown> | null): string {
  const start = numeric(payload?.start_s) ?? argNumber(args, "start");
  const end = numeric(payload?.end_s) ?? argNumber(args, "end");
  const range = start !== null && end !== null
    ? i18n.t("range.span", { start: `${start}s`, end: `${end}s` })
    : rangeLabel(args);
  const notes = payload && Array.isArray(payload.notes) ? payload.notes.length : null;
  if (notes === null || !range) return i18n.t("ai.activity.analyze_notes");
  return i18n.t(notes === 1 ? "ai.activity.analyzeNotesOne" : "ai.activity.analyzeNotes", {
    range,
    count: notes,
  });
}

/** The arrangement window a project snapshot covers, from its section list. */
function projectSectionRange(payload: Record<string, unknown> | null): string {
  const project = asRecord(payload?.project);
  const sections = project && Array.isArray(project.sections) ? project.sections : [];
  let firstBar = Infinity;
  let firstBeat = 1;
  let lastBar = -Infinity;
  let lastBeat = 1;
  for (const item of sections) {
    const section = asRecord(item);
    const time = section && asRecord(section.time_range);
    const start = time && asRecord(time.start);
    const end = time && asRecord(time.end);
    const startBar = numeric(start?.bar);
    const endBar = numeric(end?.bar);
    if (startBar === null || endBar === null) continue;
    const startBeat = numeric(start?.beat) ?? 1;
    const endBeat = numeric(end?.beat) ?? 1;
    if (startBar < firstBar || (startBar === firstBar && startBeat < firstBeat)) {
      firstBar = startBar;
      firstBeat = startBeat;
    }
    if (endBar > lastBar || (endBar === lastBar && endBeat > lastBeat)) {
      lastBar = endBar;
      lastBeat = endBeat;
    }
  }
  return Number.isFinite(firstBar) && Number.isFinite(lastBar)
    ? humanRange(`${firstBar}:${firstBeat}`, `${lastBar}:${lastBeat}`)
    : "";
}

/** A closed step lists kinds of work, never arguments, file paths or provider text. */
export function stepActivity(tool: string): string | null {
  switch (tool) {
    case "read_skill": case "list_skills": return i18n.t("ai.step.skills");
    case "sample_search": return i18n.t("ai.step.samples");
    case "plugin_search": return i18n.t("ai.step.plugins");
    case "devices_catalog": case "device_presets_list": case "presets_list":
    case "content_libraries": case "soundfonts_list": case "plugins_list":
      return i18n.t("ai.step.catalog");
    case "tracks_list": return i18n.t("ai.step.tracks");
    case "query": return i18n.t("ai.step.query");
    case "clip_operation": case "edit": return i18n.t("ai.step.clip");
    case "edit_subtree": case "project_edit": return i18n.t("ai.step.edit");
    case "project_validate": return i18n.t("ai.step.check");
    case "audition_range": return i18n.t("ai.step.audition");
    case "audition_clip_source": return i18n.t("ai.step.source");
    case "render_range": return i18n.t("ai.step.render");
    case "trial_prepare": case "trial_compare": case "trial_adopt": case "trial_discard":
    case "lookup_tools": return i18n.t(ACTIVITY_KEYS[tool]!);
    default: return null;
  }
}

/** Status comes from the receipt. The requested action alone never implies success. */
function projectAction(tool: ToolRow, result: string | undefined): string {
  const receipt = resultOf(result ?? tool.result);
  let label = stepActivity(tool.name)!;
  if (tool.name === "clip_operation") {
    const args = resultOf(tool.args);
    const id = receipt?.placement_id ?? args?.placement_id;
    if (typeof id === "number" && Number.isSafeInteger(id) && id >= 0) {
      if (args?.action === "mute") label = i18n.t("ai.activity.muteClip", { id });
      if (args?.action === "unmute") label = i18n.t("ai.activity.unmuteClip", { id });
      if (args?.action === "move") label = i18n.t("ai.activity.moveClip", { id });
      if (args?.action === "trim") label = i18n.t("ai.activity.trimClip", { id });
      if (args?.action === "make_unique") label = i18n.t("ai.activity.uniqueClip", { id });
    }
  } else if (receipt?.valid === false) {
    label = i18n.t("ai.activity.invalid");
  } else if (receipt?.valid === true && receipt.ok !== false && !("error" in receipt)) {
    label = i18n.t("ai.activity.valid");
  }
  return receipt?.playback_gap ? [label, i18n.t("ai.activity.playbackGap")].join(" · ") : label;
}

function targetLabel(label: string, args: Record<string, unknown>, key = "selector"): string {
  const target = argString(args, key);
  if (!target || target === "project" || target === "[path]" || /^(?:[/\\]|[a-z]:[/\\]|file:\/\/)/i.test(target)) {
    return label;
  }
  return `${label} · ${target}`;
}

const SCOPED_EDITS = new Map<string, I18nKey>([
  ["transform_notes", "ai.activity.editNotes"],
  ["insert", "ai.activity.insertContent"],
  ["remove", "ai.activity.removeSelection"],
  ["replace", "ai.activity.replaceSelection"],
  ["move_range", "ai.activity.moveRange"],
  ["duplicate_range", "ai.activity.duplicateRange"],
  ["insert_bars", "ai.activity.insertBars"],
  ["delete_bars", "ai.activity.deleteBars"],
  ["make_preset_unique", "ai.activity.makePresetUnique"],
  ["copy_preset", "ai.activity.copyPreset"],
  ["bounce", "ai.activity.bouncePlacement"],
]);

function pointEditLabel(changes: unknown): I18nKey {
  if (Array.isArray(changes) && changes.length > 0) {
    if (changes.every(change => asRecord(change)?.op === "move")) return "ai.activity.moveAutomationPoint";
    if (changes.every(change => asRecord(change)?.op === "set_curve")) return "ai.activity.reshapeAutomationCurve";
  }
  return "ai.activity.editAutomationPoints";
}

function scopedEditLabel(args: Record<string, unknown>): string {
  const key = args.op === "transform_points" ? pointEditLabel(args.preview_truncated === true ? null : args.changes)
    : typeof args.op === "string" ? SCOPED_EDITS.get(args.op) : undefined;
  return targetLabel(i18n.t(key ?? "ai.step.clip"), args);
}

function batchEditLabel(args: Record<string, unknown>): string {
  const label = i18n.t(args.dry_run === true ? "ai.activity.checkClipEdit" : "ai.activity.editBatch");
  if (!Array.isArray(args.changes)) return label;
  const actions = args.changes.slice(0, 2).flatMap(item => {
    const change = asRecord(item);
    return change ? [scopedEditLabel(change)] : [];
  });
  const more = args.preview_truncated === true || args.changes.length > 2;
  return [label, ...actions, ...(more ? ["…"] : [])].join(" · ");
}

export function activitySummary(tool: ToolRow, result?: string, options?: ChangeSetOptions & { external?: boolean }): string {
  if (tool.name === "clip_operation" || tool.name === "project_validate") return projectAction(tool, result);
  if (tool.changes && hasChangeFacts(tool.changes)) return changeSetText(tool.changes, options);
  let args: Record<string, unknown> = {};
  try {
    const parsed = JSON.parse(tool.args ?? "{}");
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) args = parsed;
  } catch { /* Malformed arguments stay available in the expanded details. */ }
  const text = (...keys: string[]) => {
    for (const key of keys) if (typeof args[key] === "string" && String(args[key]).trim()) return readableName(String(args[key]));
    return "";
  };
  const name = (...keys: string[]) => argString(args, ...keys);
  const index = argNumber(args, "index");
  const range = rangeLabel(args);
  // The row names the skill itself; the icon says a skill was read.
  if (tool.name === "read_skill") return text("topic", "id", "skill_id", "skill") || i18n.t("ai.activity.skill");
  if (tool.name === "list_skills") return i18n.t("ai.activity.skills");
  if (["content_libraries", "soundfonts_list"].includes(tool.name)) return i18n.t("ai.activity.instruments");
  if (tool.name === "plugin_search") return i18n.t("ai.activity.search", { name: text("query") || i18n.t("ai.activity.instrumentsName") });

  // Mutations name the object they touch, so the row reads without the JSON.
  switch (tool.name) {
    case "query": {
      let label = i18n.t("ai.step.query");
      if (args.op === "overview" || args.op === "placements") label = i18n.t("ai.activity.inspectPlacements");
      if (args.op === "events") label = i18n.t("ai.activity.inspectClipEvents");
      if (args.op === "declaration") label = i18n.t("ai.activity.inspectDeclaration");
      if (args.op === "preset_library") label = i18n.t("ai.activity.presets_list");
      if (args.op === "effective_automation") label = targetLabel(i18n.t("ai.activity.inspectEffectiveAutomation"), args, "at");
      if (args.op === "incoming_routes") label = i18n.t("ai.activity.inspectIncomingRoutes");
      return options?.external ? targetLabel(label, args) : label;
    }
    case "edit":
      if (args.op === "batch") return batchEditLabel(args);
      if (options?.external) return args.dry_run === true
        ? targetLabel(i18n.t("ai.activity.checkClipEdit"), args)
        : scopedEditLabel(args);
      if (args.dry_run === true) return i18n.t("ai.activity.checkClipEdit");
      if (args.op === "transform_notes") return i18n.t("ai.activity.editNotes");
      if (args.op === "transform_points") return i18n.t(pointEditLabel(args.changes));
      return i18n.t("ai.step.clip");
    case "lookup_tools": {
      const operation = name("op");
      return operation
        ? targetLabel(i18n.t("ai.activity.lookupOperation"), args, "op")
        : i18n.t("ai.activity.lookupTools");
    }
    case "trial_compare": {
      const label = i18n.t("ai.activity.compareTrial");
      return targetLabel(range ? `${label} · ${range}` : label, args, "tap");
    }
    case "trial_adopt": {
      const candidate = trialAlternative(args.candidate);
      const label = i18n.t("ai.activity.adoptTrial");
      return candidate ? `${label} · ${candidate}` : label;
    }
    case "sample_search": return sampleSearchLabel(args, resultOf(result ?? tool.result));
    case "sample_pull": return name("id")
      ? i18n.t("ai.activity.pullSample", { id: name("id") })
      : i18n.t("ai.activity.sample_pull");
    case "analyze_notes": return analyzeNotesLabel(args, resultOf(result ?? tool.result));
    case "tracks_add": return i18n.t("ai.activity.addTrack", { name: name("name") || i18n.t("ai.activity.track") });
    case "tracks_create": return i18n.t("ai.activity.createTrack", { name: name("name") || i18n.t("ai.activity.track") });
    case "tracks_remove": return i18n.t("ai.activity.removeTrack", { index: index ?? "?" });
    case "tracks_rename": return i18n.t("ai.activity.renameTrack", { index: index ?? "?", name: name("name") });
    case "tracks_duplicate": return i18n.t("ai.activity.duplicateTrack", { index: index ?? "?", name: name("name") });
    case "tracks_mix": return i18n.t("ai.activity.mixTrack", { index: index ?? "?" });
    case "tracks_mute": return i18n.t("ai.activity.muteTrack", { index: index ?? "?" });
    case "tracks_solo": return i18n.t("ai.activity.soloTrack", { index: index ?? "?" });
    case "tracks_send_add": return i18n.t("ai.activity.sendTrack", { index: index ?? "?", bus: name("bus") });
    case "tracks_preset": return i18n.t("ai.activity.setTrackPreset", { index: index ?? "?", preset: name("preset") });
    case "edit_subtree": return options?.external
      ? targetLabel(i18n.t("ai.activity.editProject"), args, "path")
      : i18n.t("ai.activity.editProject");
    case "project_edit": return options?.external
      ? targetLabel(i18n.t("ai.activity.editProject"), args, "path")
      : projectEditLabel(args);
    case "project_insert": return i18n.t("ai.activity.insertContent");
    case "project_set_name": return i18n.t("ai.activity.renameProject", { name: name("name") });
    case "project_set_tempo": return i18n.t("ai.activity.setTempo", { tempo: argNumber(args, "tempo") ?? "?" });
    case "project_save": return i18n.t("ai.activity.saveProject");
    case "sections_add": return i18n.t("ai.activity.addSection", {
      name: name("name"), range: humanRange(name("start"), name("end")),
    });
    case "effects_add": return i18n.t("ai.activity.addEffect", {
      effect: name("effect_type") || i18n.t("ai.activity.effect"),
      target: name("target") || i18n.t("ai.activity.track"),
    });
    case "effects_set_bypass": {
      if (typeof args.bypass !== "boolean" || index === null) break;
      const payload = resultOf(result ?? tool.result);
      const effect = payload ? argString(payload, "effect") : "";
      return i18n.t(args.bypass ? "ai.activity.bypassEffect" : "ai.activity.enableEffect", {
        effect: effect ? readableName(effect) : i18n.t("ai.activity.effect"),
        slot: index + 1,
      });
    }
    case "buses_add": return i18n.t("ai.activity.addBus", { name: name("name") });
    case "presets_add": return i18n.t("ai.activity.addPreset", { name: name("name") });
    case "midi_import_apply": return i18n.t("ai.activity.importMidi");
    case "transport_seek": return i18n.t("ai.activity.seekBeat", { beat: argNumber(args, "beat") ?? "?" });
    case "render_range": return range ? i18n.t("ai.activity.renderRange", { range }) : i18n.t("ai.activity.render_range");
    case "audition_range": return range ? i18n.t("ai.activity.auditionRange", { range }) : i18n.t("ai.activity.audition_range");
    default: break;
  }

  const semanticKey = ACTIVITY_KEYS[tool.name];
  if (semanticKey) return i18n.t(semanticKey);
  if (tool.name === "project_get") {
    const arrangement = projectSectionRange(resultOf(result ?? tool.result));
    if (arrangement) return i18n.t("ai.activity.inspectProjectRange", { range: arrangement });
  }
  if (["project_get", "project_dsl", "project_extract", "tracks_list"].includes(tool.name)) return i18n.t("ai.activity.inspect", { name: text("path") || i18n.t("ai.activity.project") });
  return i18n.t("ai.activity.run", { name: oneLine(tool.name, 72) });
}

export function trialAlternative(value: unknown): string | null {
  return value === "a" || value === "b" ? i18n.t("ai.activity.trialAlternative", { name: value.toUpperCase() }) : null;
}

/** The one-line preview of a reasoning stream, with Markdown marks removed. */
export function thinkingPreview(text: string): string {
  return oneLine(
    text
      .replace(/```[\s\S]*?```/g, " ")
      .replace(/`([^`]*)`/g, "$1")
      .replace(/\*\*([^*]+)\*\*/g, "$1")
      .replace(/\*([^*]+)\*/g, "$1")
      .replace(/__([^_]+)__/g, "$1")
      .replace(/^\s{0,3}#{1,6}\s*/gm, "")
      .replace(/^\s{0,3}>\s?/gm, "")
      .replace(/^\s{0,3}[-*+]\s+/gm, "")
      .replace(/\[(.*?)\]\((.*?)\)/g, "$1"),
    88,
  );
}

/** Bounds provider text in the UI without interpreting or reconstructing it. */
export const THINKING_DISPLAY_LIMIT = 65_536;
export function appendThinking(previous: string, delta: string): string {
  const text = previous + delta;
  return text.length > THINKING_DISPLAY_LIMIT
    ? `${text.slice(0, THINKING_DISPLAY_LIMIT)}\n[${i18n.t("ai.activity.truncated")}]` : text;
}

/** Partial tool names are progress hints, never executable calls. */
export function preparingActivity(name: string): string {
  const value = name.replace(/^functions\./, "");
  if (value === "query") return i18n.t("ai.preparing.query");
  if (value === "clip_operation" || value === "edit") return i18n.t("ai.preparing.clip");
  if (value === "project_validate") return i18n.t("ai.preparing.check");
  if (value === "audition_range" || value === "audition_clip_source") return i18n.t("ai.preparing.audition");
  if (value === "render_range") return i18n.t("ai.preparing.render");
  if (value === "lookup_tools") return i18n.t("ai.activity.lookupTools");
  if (value === "trial_compare") return i18n.t("ai.preparing.audio");
  if (value === "trial_prepare" || value === "trial_adopt" || value === "trial_discard") {
    return i18n.t(ACTIVITY_KEYS[value]!);
  }
  const key: I18nKey = /^(edit_subtree|replace_project|dsl_|patterns_|notes_|clips_|tracks_add)/.test(value)
    ? "ai.preparing.edit"
    : /^sample_search/.test(value) ? "ai.preparing.samples"
    : /^plugin_search/.test(value) ? "ai.preparing.plugins"
    : /^(read_skill|list_skills)/.test(value) ? "ai.preparing.skills"
    : /^(audio_compare|analyze_)/.test(value) ? "ai.preparing.audio"
    : "ai.preparing.tool";
  return i18n.t(key, { tool: readableName(value) });
}

/** Recognize only a leading text-protocol call, not tool names quoted in prose. */
export function preparingToolFromText(text: string): string | null {
  return /^\s*(?:```(?:json)?\s*)?\{\s*"tool"\s*:\s*"([a-z][a-z0-9_]{0,99})"/.exec(text)?.[1] ?? null;
}
