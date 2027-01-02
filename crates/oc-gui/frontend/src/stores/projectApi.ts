import { scoreEdit, scoreEditPreview, scoreEditTransport } from "./scoreEditApi";
import type { EditReply } from "./clipReply";
import { packSourceEdits } from "./clipReplyTransport";
import type { TextEdit } from "./editSubtree";
/**
 * Undo history, project open/save, edit preview and DSL commands.
 *
 * `api.ts` re-exports this module; shared project and transport types come from
 * their owners.
 */
import { invoke } from "@tauri-apps/api/core";
import type { AutomationCurve, ParameterTargetStamp, Project, ProjectSnapshot, RecoveryEntry } from "../types/project";
import type { Destination, Level, Port } from "../utils/clipMusic";
import type { Decimal } from "../utils/clipRows";
import type { InstrumentSource } from "./clipInstruments";
import { startNativeAudio } from "./webAudioFocus";

import type {
  HistoryClearOutcome, HistoryInfo, HistoryPage, HistoryStep, HistoryUpdate, UndoGestureToken, UndoScope, UndoState,
} from "../types/undo";
export type {
  HistoryAuthor, HistoryBrief, HistoryClearOutcome, HistoryFailure, HistoryInfo, HistoryPage, HistoryRefusal,
  HistoryStep, HistoryUpdate,
  UndoHistoryEntry, UndoScope, UndoState,
} from "../types/undo";

// ============================================================================
// Edit history (backend-managed, kept in the app data folder)
// ============================================================================

export const historyUndo = (expectedRevision: number) =>
  invoke<HistoryStep<EditReply>>("history_undo", { expectedRevision });
export const historyRedo = (expectedRevision: number) =>
  invoke<HistoryStep<EditReply>>("history_redo", { expectedRevision });
/** Move the cursor so `level` entries are applied; 0 is before the oldest kept one. */
export const historyJump = (level: number, expectedRevision: number, expectedTotal: number) =>
  invoke<HistoryStep<EditReply>>("history_jump", { level, expectedRevision, expectedTotal });
/** Up to `limit` (at most 64) entries older than level `before`, newest first. */
export const historyPage = (expectedRevision: number, before?: number, limit?: number) =>
  invoke<HistoryPage>("history_page", { expectedRevision, before: before ?? null, limit: limit ?? null });
/** The levels newer than those a view holds unchanged; `known` lists its ids from level `from` up. */
export const historySince = (expectedRevision: number, from: number, known: number[]) =>
  invoke<HistoryUpdate>("history_since", { expectedRevision, from, known });
export const historyInfo = (expectedRevision: number) => invoke<HistoryInfo>("history_info", { expectedRevision });
export const historyClearOlder = (
  keep: number, expectedRevision: number, expectedTotal: number, expectedApplied: number,
) => invoke<HistoryClearOutcome>("history_clear_older", { keep, expectedRevision, expectedTotal, expectedApplied });
export const getUndoState = () => invoke<UndoState>("get_undo_state");
export const beginUndoGesture = (scope: UndoScope) =>
  invoke<void>("begin_undo_gesture", { scope });
export const endUndoGesture = () => invoke<void>("end_undo_gesture");
export type { UndoGestureToken } from "../types/undo";
export const beginGuardedSynthParamGesture = (presetName: string, trackIndex: number, paramKey: string, expectedStamp: ParameterTargetStamp) =>
  invoke<UndoGestureToken>("begin_guarded_synth_param_gesture", { presetName, trackIndex, paramKey, expectedStamp });
export const beginParameterGesture = (scope: UndoScope, expectedStamp: ParameterTargetStamp) =>
  invoke<UndoGestureToken>("begin_parameter_gesture", { scope, expectedStamp });
export const beginOwnedUndoGesture = (scope: UndoScope) =>
  invoke<UndoGestureToken>("begin_owned_undo_gesture", { scope });
export const endOwnedUndoGesture = (token: UndoGestureToken) =>
  invoke<boolean>("end_owned_undo_gesture", { token });

// ============================================================================
// Project / DSL
// ============================================================================

export type ClipBase = { document_start: number; revision: number; content_epoch: number; save_epoch: number; workspace_epoch?: number };
export type SourcePatch = { base: ClipBase; source_units: number; edits: TextEdit[] };

const sourceArgs = (edit: string | SourcePatch) =>
  typeof edit === "string" ? { source: edit } : { sourcePatch: { ...edit, edits: packSourceEdits(edit.edits) } };
export type ClipScope = "linked" | "occurrence";
export type ClipEditTarget =
  | { placement_id: number; clip_id: number; scope: ClipScope }
  | { placement_id?: never; clip_id: number; scope: "definition" };

export function clipEditTarget(clip: number, placement: number | null, scope: ClipScope): ClipEditTarget {
  return placement === null ? { clip_id: clip, scope: "definition" }
    : { placement_id: placement, clip_id: clip, scope };
}

export type ClipCreateSource =
  | { kind: "track"; position: { kind: "end" } | { kind: "before" | "after"; track: number }; label: string }
  | { kind: "blank" }
  | { kind: "reuse"; clip_id: number }
  | { kind: "instrument"; source: InstrumentSource }
  | { kind: "automation";
      target: { MasterMix: { control: "Vol" } } | { BusMix: { bus: string; control: "Vol" } };
      value: { Level: Level } };
export interface ClipCreateRequest {
  base: ClipBase;
  track_id?: number | null;
  start?: string;
  duration?: string;
  source: ClipCreateSource;
}
export interface ClipCreateOutcome {
  snapshot: EditReply;
  track_id: number;
  placement_id: number | null;
}
export const clipCreate = (request: ClipCreateRequest) => invoke<ClipCreateOutcome>("clip_create", { request });

/** Create, name and write a project in one command. */
export const newProjectAt = (path: string, template?: "starter", base?: ClipBase) =>
  invoke<ProjectSnapshot>("new_project_at", { path, template, base });

// ============================================================================
// Edit preview
// ============================================================================

import type { PreviewState } from "../types/preview";
export type {
  PreviewClipRef,
  PreviewEffectRef,
  PreviewHighlight,
  PreviewNoteSpan,
  PreviewSnapshot,
  PreviewState,
} from "../types/preview";

export const previewBegin = (newDsl: string, targetPath: string, expectedDsl: string) =>
  scoreEditPreview("preview_begin", { newDsl, targetPath, expectedDsl });
export const previewShow = (side: "base" | "proposal") =>
  scoreEditPreview("preview_show", { side });
export const previewAccept = () => scoreEdit("preview_accept");
export const previewCancel = () => scoreEdit("preview_cancel");
export const previewState = () => invoke<PreviewState | null>("preview_state");
export const openFile = (path: string, expectedRevision: number, base?: ClipBase) =>
  invoke<ProjectSnapshot>("open_file", { path, expectedRevision, ...(base && { base }) });
/** Give the project another file; its history and backup move with it. */
export const moveProject = (to: string, base: ClipBase) => invoke<EditReply>("move_project", { to, base });
export interface SavedFile {
  path: string;
  /** False when the write succeeded but the open document did not accept it. */
  published: boolean;
  save_epoch: number;
  revision: number;
  snapshot: EditReply | null;
}
export const saveFile = (path: string | undefined, expectedRevision: number, expectedPath: string | null, expectedSaveEpoch: number) =>
  invoke<SavedFile>("save_file", { path: path ?? null, expectedRevision, expectedPath, expectedSaveEpoch });
/** The operator answered Don't Save: the document must not reach the file. */
export const discardUnsaved = () => invoke<ProjectSnapshot>("discard_unsaved");
/** Check whether quitting needs a save decision or an active take. */
export const prepareQuit = () => invoke<{
  dirty: boolean;
  recording: boolean;
}>("prepare_quit");
export const stopRecording = () => scoreEditTransport("stop_recording");
/** Leave the application after the quit prompt was answered. */
export const quitNow = () => invoke<void>("quit_now");
export const setTimeSignature = (numerator: number, denominator: number) =>
  scoreEdit("set_time_signature", { numerator, denominator });
export const getProject = () => invoke<ProjectSnapshot>("get_project");
export type TerminalEditStamp = Pick<ClipBase, "document_start" | "revision" | "content_epoch">;
export const terminalEditAnswer = (reply: string, accept: boolean) =>
  invoke<TerminalEditStamp | null>("terminal_edit_answer", { reply, accept });
export const takeStartupProject = () => invoke<string | null>("take_startup_project");
export const listRecoveries = () => invoke<RecoveryEntry[]>("list_recoveries");
export const restoreRecovery = (path: string, base?: ClipBase) =>
  invoke<ProjectSnapshot>("restore_recovery", { path, ...(base && { base }) });
export const discardRecovery = (path: string) =>
  invoke<void>("discard_recovery", { path });
export const getDslSource = () => invoke<string>("get_dsl_source");
export const parseDsl = (source: string) => invoke<Project>("parse_dsl", { source });
export const clipProject = (path: string, create: boolean, expectedRevision: number, base?: ClipBase, restoreWorkspace = false) =>
  invoke<ProjectSnapshot>("clip_project", {
    path, create, expectedRevision, ...(base && { base }), ...(restoreWorkspace && { restoreWorkspace }),
  });
export const updateClipSource = (edit: string | SourcePatch, expectedRevision: number) =>
  invoke<EditReply>("update_clip_source", { ...sourceArgs(edit), expectedRevision });
export type ClockEdit =
  | { kind: "tempo"; tempo: number }
  | { kind: "meter"; numerator: number; denominator: number };

export const clipClock = (request: {
  document_start: number; revision: number; content_epoch: number; save_epoch: number; edit: ClockEdit;
}) => invoke<EditReply>("clip_clock", { request });

export type DetectorReceiver =
  | { kind: "master"; effect_id: number }
  | { kind: "bus"; bus_id: number; effect_id: number }
  | { kind: "clip"; clip_id: number; instrument_id: number; output_id?: number | null; preset_id: number; effect_id: number };
export type BusTarget = { kind: "master" } | { kind: "bus"; bus_id: number } | { kind: "new_bus"; name: string }
  | { kind: "detector"; receiver: DetectorReceiver; input: number; port_label: string };
export type EffectSetting = { kind: "bypass"; value: boolean } | { kind: "factor"; value: number };
export type EffectAction =
  | { kind: "append_effect"; preset_id: number; device: "gain" | "compression"; copy_automation?: boolean }
  | { kind: "effect"; preset_id: number; effect_id: number; setting: EffectSetting; copy_automation?: boolean };
export type OutputAction = EffectAction | { kind: "add"; to: BusTarget } | { kind: "retarget"; index: number; to: BusTarget }
  | { kind: "remove"; index: number } | { kind: "level"; index: number; db: number } | { kind: "gain"; db: number };
type OutputTarget = ClipEditTarget & { instrument_id?: number; output_id?: number };
export type OutputEdit = OutputTarget & {
  action: OutputAction;
};

export type SampleSettingNumber = "gain_db" | "speed" | "stretch" | "pitch_st" | "source_tempo" | "formant";
export type SampleSettingFlag = "reverse" | "keep_pitch" | "preserve_formants" | "tempo_follow" | "invert" | "bypass_processing";
/** `source_tempo: null` clears a set tempo back to unset. */
export type SampleSettingChanges = Partial<Record<Exclude<SampleSettingNumber, "source_tempo">, number>
  & { source_tempo: number | null } & Record<SampleSettingFlag, boolean>>;
export type SampleSettingsEdit = ClipEditTarget & { changes: SampleSettingChanges };

export const editSampleSettings = (base: ClipBase, request: SampleSettingsEdit) =>
  invoke<EditReply>("clip_sample_settings", { request: { base, ...request } });

export type AutomationSeconds = Decimal | { exact_mantissa: string; scale: number };
export type AuthoredAutomationValue =
  | { Number: number }
  | { Level: Level }
  | { Hertz: number }
  | { Kilohertz: number }
  | { Seconds: AutomationSeconds }
  | { Semitones: number }
  | { Cents: number }
  | { TruePeak: number }
  | { Bool: boolean }
  | { Symbol: string }
  | { Text: string }
  | { Ratio: [number, number] }
  | { Band: { gain: Level; frequency: { Hertz: number } | { Kilohertz: number } } };

export type ClipAutomationShape = {
  curve: AutomationCurve | null;
  curvature?: number | null;
  tension?: number | null;
  bezier?: [number, number, number, number] | null;
};
export type ClipAutomationReplacePoint = {
  position: string;
  value: AuthoredAutomationValue;
  shape?: ClipAutomationShape;
};
export type ClipAutomationChange =
  | { action: "insert"; position: string; value: AuthoredAutomationValue; shape?: ClipAutomationShape }
  | { action: "update"; point_id: number; position?: string; value?: AuthoredAutomationValue; shape?: ClipAutomationShape }
  | { action: "delete"; point_id: number }
  | { action: "replace"; points: ClipAutomationReplacePoint[] };
export type ClipAutomationEdit = ClipEditTarget & { change: ClipAutomationChange; timing_placement_id?: number };

export const editClipAutomation = (base: ClipBase, request: ClipAutomationEdit) =>
  invoke<EditReply>("clip_automation_points", { request: { base, ...request } });

export const editOutput = (base: ClipBase, request: OutputEdit) =>
  invoke<EditReply>("clip_edit_output", { request: { base, ...request } });

/** One instrument output, addressed by its definition. */
export type MixerOutput = { clip_id: number; instrument_id: number; output_id: number | null };
export type MixerInputSource = { kind: "bus"; bus_id: number } | { kind: "sample"; clip_id: number }
  | ({ kind: "instrument" } & MixerOutput);
/** Every mixer fader edits one of these nodes: its own gain or one incoming send. */
export type MixerNode = { kind: "master" } | MixerInputSource;
export type MixerNodeEdit = {
  node: MixerNode;
  change: { kind: "gain"; db: number } | { kind: "input"; source: MixerInputSource; index: number; db: number };
};
export const editMixerNode = (base: ClipBase, request: MixerNodeEdit) =>
  invoke<EditReply>("clip_edit_mixer_node", { request: { base, ...request } });

type RouteRefusal = "duplicate" | "feedback" | "needs_output_facts" | null;
export type BusRouteOption = { to: Extract<BusTarget, { kind: "master" | "bus" }>; refusal: RouteRefusal };
export type DetectorRouteOption = {
  receiver: DetectorReceiver; owner: Extract<Destination, { Sidechain: unknown }>["Sidechain"]["owner"];
  slot: number; label: string; refusal: RouteRefusal;
};
export type RouteOptions = { choices: BusRouteOption[]; detectors: DetectorRouteOption[] };
export type RouteOptionsRequest = OutputTarget & { replace?: number };
export const clipRouteOptions = (base: ClipBase, request: RouteOptionsRequest) =>
  invoke<{ base: ClipBase } & RouteOptions>("clip_route_options", { request: { base, ...request } });

export type OutputPortRequest = { slot: number; preset_id: number; selectors: Port[] };
export type OutputPortFacts = { base: ClipBase; presets: { preset_id: number; ports: { selector: Port; number: number }[] }[] };
export const readOutputPorts = (base: ClipBase, presets: OutputPortRequest[]) =>
  invoke<OutputPortFacts>("clip_read_output_ports", { request: { base, presets } });

export const clipDetectorPorts = (base: ClipBase, receiver: DetectorReceiver) =>
  invoke<string[]>("clip_detector_ports", { request: { base, receiver } });

type ClipNoteKey = { pitch: number } | { pad: string };
export type ClipNoteUpdate = { pitch?: number; pad?: string; start?: string; duration?: string; velocity?: number };
type ClipNoteMemberUpdate = { action: "update"; event_id: number; member: number } & ClipNoteUpdate;
type ClipNoteInsert = { action: "insert"; start: string; duration: string; velocity: number } & ClipNoteKey;
// A batch appends its inserts after the edited events, in request order.
export type ClipNoteMemberChange = ClipNoteMemberUpdate | { action: "delete"; event_id: number; member: number } | ClipNoteInsert;
export type ClipNoteChange =
  | { action: "channel"; channel: number | null }
  | { action: "delete"; event_id: number }
  | ClipNoteInsert
  | ClipNoteMemberUpdate
  | { action: "batch"; changes: ClipNoteMemberChange[] };

export type LabelEdit =
  | { action: "track_name" | "placement_name" | "clip_name"; id: number; name: string }
  | { action: "track_color" | "clip_color"; id: number; color: string }
  | { action: "track_mute" | "placement_mute"; id: number; muted: boolean };

export const clipLabel = (base: ClipBase, edit: LabelEdit) =>
  invoke<EditReply>("clip_label", { base, edit });
export const clipTrackSolo = (base: ClipBase, track: number, enabled: boolean) =>
  invoke<number[]>("clip_track_solo", { base, track, enabled });

export const editClipNote = (base: ClipBase, target: ClipEditTarget, instrument_id: number, change: ClipNoteChange) => {
  const address = target.scope === "definition" ? target : { placement_id: target.placement_id, scope: target.scope };
  return invoke<EditReply & {
    /** Sorted pre-edit slots of events physically removed from this instrument. */
    retired_event_slots?: number[];
  }>("clip_notes", { base, request: { ...address, instrument_id, change } });
};

export const movePlacement = (placement: number, track: number, start: string, expectedRevision: number) =>
  invoke<EditReply>("clip_operation", {
    request: { action: "move", placement_id: placement, track_id: track, start, expected_revision: expectedRevision },
  });
export const trimPlacement = (placement: number, edge: "start" | "end", position: string, expectedRevision: number) =>
  invoke<EditReply>("clip_operation", {
    request: { action: "trim", placement_id: placement, edge, position, expected_revision: expectedRevision },
  });
export const makePlacementUnique = (placement: number, name: string, expectedRevision: number) =>
  invoke<EditReply>("clip_operation", {
    request: { action: "make_unique", placement_id: placement, name, expected_revision: expectedRevision },
  });
export const splitPlacement = (placement: number, position: string, expectedRevision: number, name?: string) =>
  invoke<EditReply>("clip_operation", {
    request: { action: "split", placement_id: placement, position, ...(name ? { name } : {}), expected_revision: expectedRevision },
  });
export const duplicatePlacement = (placement: number, expectedRevision: number, deltaQuarters?: number) =>
  invoke<EditReply>("clip_operation", {
    request: {
      action: "duplicate",
      placement_id: placement,
      ...(deltaQuarters !== undefined ? { delta_quarters: deltaQuarters } : {}),
      expected_revision: expectedRevision,
    },
  });
export const clipSetExportSettings = (base: ClipBase, settings: import("../types/project").ExportSettings) =>
  invoke<EditReply>("clip_set_export_settings", { base, settings });

export const clipSetClockMap = (
  base: ClipBase,
  change: { kind: "tempo_map"; points: import("../types/project").TempoPoint[] }
    | { kind: "time_sig_map"; points: import("../types/project").TimeSigPoint[] },
) => invoke<EditReply>("clip_set_clock_map", { request: { base, change } });

export type ClipSectionAction =
  | { kind: "add"; name: string; start: string; end: string }
  | { kind: "resize"; index: number; edge: "start" | "end"; position: string }
  | { kind: "rename"; index: number; name: string }
  | { kind: "remove"; index: number };
export const clipEditSections = (base: ClipBase, action: ClipSectionAction) =>
  invoke<EditReply>("clip_edit_sections", { request: { base, action } });

export type ClipMarkerAction =
  | { kind: "add"; name: string; position: import("../types/project").BarBeat }
  | { kind: "move"; name: string; position: import("../types/project").BarBeat }
  | { kind: "rename"; name: string; new_name: string }
  | { kind: "remove"; name: string };
export const clipEditMarkers = (base: ClipBase, action: ClipMarkerAction) =>
  invoke<EditReply>("clip_edit_markers", { request: { base, action } });
export const updateDsl = (edit: string | SourcePatch) => invoke<EditReply>("update_dsl", sourceArgs(edit));
export const previewDrumPad = (presetName: string, note: number, velocity: number | undefined, startPaused: boolean) =>
  startNativeAudio(() => invoke<void>("preview_drum_pad", { presetName, note, velocity: velocity ?? null, startPaused }));

export type AuthoredEffectInput = {
  effect_type: string;
  label?: string;
  bypass?: boolean;
  params?: [string, string][];
};

export type ClipPresetAction =
  | { kind: "set_params"; params: [string, string | null][]; replace_synth?: boolean; effects?: AuthoredEffectInput[]; patch_label?: string | null }
  | { kind: "set_program"; program: number }
  | { kind: "set_file"; file: string | null }
  | { kind: "randomize"; seed: number };

export const editClipPreset = (base: ClipBase, preset_name: string, action: ClipPresetAction) =>
  invoke<EditReply>("clip_edit_preset", { request: { base, preset_name, action } });

export const clipMacroLearn = (base: ClipBase, presetName: string, macroIndex: number, control: string) =>
  invoke<{ reply: EditReply; result: import("./trackApi").MacroLearnResult }>("clip_macro_learn", {
    base,
    presetName,
    macroIndex,
    control,
  });

export type ClipEffectAction =
  | { kind: "append"; effect_type: string }
  | { kind: "remove"; index: number }
  | { kind: "move"; from: number; to: number }
  | { kind: "set_bypass"; index: number; bypass: boolean }
  | { kind: "set_params"; index: number; params: [string, string][] }
  | { kind: "apply_device_preset"; index: number; preset_id: string; device: string; lock_mix?: boolean };

export const editClipEffect = (base: ClipBase, target: string, action: ClipEffectAction, output?: Port) =>
  invoke<EditReply>("clip_edit_effect", { request: { base, target, output, action } });

export type ClipBusAction =
  | { kind: "create"; name: string }
  | { kind: "delete"; bus_id: number }
  | { kind: "set_mute"; bus_id: number; muted: boolean };

export const manageClipBus = (base: ClipBase, action: ClipBusAction) =>
  invoke<EditReply>("clip_manage_bus", { request: { base, action } });

export type PlacementAction =
  | { kind: "group" | "ungroup" | "delete" | "copy" | "cut" | "duplicate" }
  | { kind: "move"; anchor: number; track: number; start?: string }
  | { kind: "trim"; anchor: number; edge: "start" | "end"; position: string }
  | { kind: "paste"; track?: number; start: string }
  | { kind: "split"; position: string };

export function editPlacementSelection(base: ClipBase, ids: number[], action: PlacementAction, single: boolean) {
  return invoke<{ edit: EditReply | null; selected: number[] }>("clip_edit_selection", {request: { base, ids, action, single }});
}
