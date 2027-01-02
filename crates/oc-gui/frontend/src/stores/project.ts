import { installSourceEdit } from "../utils/sourcePublication";
import { captureParameterAdmission, withParameterTarget, type ParameterRequestOwner } from "./parameterAdmission";
/**
 * Global project store — SolidJS signals wrapping the project state.
 */
import { batch, createSignal, createMemo } from "solid-js";
import { associateEditAuthored, expandClipReply, type EditReply } from "./clipReply";
import { isPackedEditReply, unpackEditReply } from "./clipReplyTransport";
import { sourceSplices } from "./editSubtree";
import type { BarBeat, ExportSettings, ProjectSnapshot, Project, ClipGroup, Track, Phrase, Pattern, TempoPoint, TimeSigPoint } from "../types/project";
import type { RenderAudioRequest, RenderAudioResult } from "../types/export";
import type { LibraryListing, LibraryPatch } from "./api";
import * as api from "./api";
import { resetPeaks } from "./audioPeaks";
import { log } from "./log";
import { invalidatePluginPanelCache } from "./pluginParamsCache";
import { clipRows, reusableClips, type ClipRow } from "../utils/clipRows";
import { indexClipUses } from "../utils/clipUses";
import { outputs, portKey, type Score } from "../utils/clipMusic";
import { createProjectClock, installProjectClock, projectClock } from "../utils/projectClock";
import { uniqueName } from "../utils/naming";
import { recoveryStore } from "./recovery";
import { admitWorkspaceView, captureDocumentDrafts, documentWritePending, type DraftReader, hasClipDraft, hasDocumentDraft, hasTerminalDraft, holdDocumentWrite, workspaceEpoch } from "./documentAdmission";
import { i18n } from "./i18n";
import { gainEnvelopeWindow } from "./gainEnvelopeWindow";
import { authoredPresetsToDefs, effectTypeToString, paramValueToRawString, type AuthoredPresetRaw } from "../utils/authoredAdapters";
import { createMixerActions } from "./mixerActions";
import { createNotesActions } from "./notesActions";
import { createPlaybackStore } from "./playbackStore";
import { createStoreScope } from "./storeScope";
import { createTransportRanges } from "./transportRanges";
import { createUndoStore } from "./undoStore";

export { onTransportSnapshot, type AbCandidateInput, type AuditionKind, type TakeSoloState } from "./playbackStore";

// ============================================================================
// State
// ============================================================================

const initialize = createStoreScope(import.meta.hot);
const emptyProject: Required<Project> = {
  name: "Untitled",
  ocp_version: null,
  properties: {
    tempo: 120,
    time_signature: { numerator: 4, denominator: 4 },
    key: null,
    swing: null,
    tempo_map: [],
    time_sig_map: [],
    key_map: [],
  },
  presets: [],
  patterns: [],
  tracks: [],
  buses: [],
  master: null,
  sections: [],
  groups: [],
  markers: [],
};

// The backend replaces score snapshots. Track reads by field without walking
// the immutable arrays and objects retained by a clip edit reply.
const [score, setScore] = createSignal<Project>(emptyProject);
let scoreReplyBase: ProjectSnapshot | undefined;
const scoreReplyGeneration = new WeakMap<ProjectSnapshot, number>();
const project = initialize(() => Object.defineProperties({} as Project, Object.fromEntries(
  (Object.keys(emptyProject) as (keyof Project)[]).map(key => [
    key, { enumerable: true, get: createMemo(() => score()[key]) },
  ]),
)));
const [authored, setAuthored] = createSignal<ProjectSnapshot["authored"]>();
const noRows: ClipRow[] = [];
const clipUseIndex = indexClipUses();
const { authoredClipDefinitions, authoredRows, authoredClipUses } = initialize(() => {
  const authoredClipDefinitions = createMemo(() => reusableClips(authored()?.project));
  const authoredRows = createMemo<ClipRow[]>(previous => {
    const doc = authored();
    return doc ? clipRows(doc.project, projectClock(project.properties), previous) : noRows;
  });
  return {
    authoredClipDefinitions,
    authoredRows,
    authoredClipUses: createMemo(() => clipUseIndex(authoredRows())),
  };
});
const [documentRevision, setDocumentRevision] = createSignal(-1);
const [dslSource, setDslSource] = createSignal("");
const [filePath, setFilePath] = createSignal<string | null>(null);
const [appliedDirty, setDirty] = createSignal(false);

// File and quit actions must see typed text even when the editor is unmounted.
type DslDraft = { base: string; revision: number; generation: number; source: string };
const [dslDraft, setDslDraft] = createSignal<DslDraft | null>(null);
const dirty = () => appliedDirty() || dslDraft() !== null;
let applyingDraft: Promise<void> | null = null;

function staleDraft() {
  const draft = dslDraft();
  return !!draft && (draft.generation !== documentIdentity().generation ||
    draft.revision !== documentRevision() || draft.base !== dslSource());
}

function editDraft(source: string) {
  const draft = dslDraft();
  // Reverting to the current text during Apply is itself a new edit if
  // the in-flight parse succeeds and replaces that text.
  const base = draft ?? { base: dslSource(), revision: documentRevision(), generation: documentIdentity().generation };
  setDslDraft(!applyingDraft && source === dslSource() ? null : { ...base, source });
  if (!!draft !== !!dslDraft()) updateWindowTitle(project.name, filePath(), dirty());
}

const [projectLoading, setLoading] = createSignal(false);
const [rendering, setRendering] = createSignal(false);
const loading = () => projectLoading() || rendering() || playbackLoading();
const [error, setError] = createSignal<string | null>(null);
const [assumedVersion, setAssumedVersion] = createSignal<string>();
const [buildFloor, setBuildFloor] = createSignal(0);

/** Localize known refusals and keep the backend's explanation for other errors. */
function projectError(value: unknown): string {
  if (value && typeof value === "object") {
    const kind = (value as { kind?: unknown }).kind;
    if (kind === "project_in_use") return i18n.t("project.inUse");
    if (kind === "save_changed") return i18n.t("project.saveChanged");
    const message = (value as { message?: unknown }).message;
    if (typeof message === "string") return message;
  }
  return String(value);
}
/** The open document as the history sees it; revisions of one document share it. */
function historyDocument(): string {
  return `${projectLoadEpoch}:${loadingDocument() ? documentLoadPending : "ready"}:${documentIdentity().generation}`;
}

const {
  undoState,
  historyView,
  historyNotice,
  refreshVisibleHistory,
  refreshUndoState,
  refreshHistory,
  refreshAfterPrune,
  loadOlderHistory,
  watchHistory,
  undo,
  redo,
  restoreUndoLevel,
  clearUndoHistory,
} = createUndoStore(applySnapshot, setError,
  () => `${historyDocument()}:${documentRevision()}`,
  () => documentLoadPending === null && appliedRevision >= 0 ? appliedRevision : null,
  reserveHistoryStep, resolveEditReply, historyDocument);

const {
  loop,
  loopPending,
  loopError,
  punch,
  punchPending,
  punchError,
  restoreLoopForProject,
  rekeyStoredLoop,
  setLoopRegion,
  toggleLoop,
  clearLoopRegion,
  loopRegion,
  adoptPunch,
  punchRegion,
  setPunchRegion,
} = createTransportRanges(filePath);

const {
  audition,
  abPair,
  abBusy,
  abError,
  auditionActive,
  auditionKind,
  transport,
  scrubPosition,
  setScrubPosition,
  playbackLoading,
  takeSolo,
  clearDocumentTakes,
  smoothPositionBeats,
  cursorActive,
  previewCursorBeats,
  previewTrackIndex,
  adoptTransport,
  startTransportPoll,
  play,
  pause,
  stop,
  seek,
  seekToMarker,
  togglePlayPause,
  previewDrumPad,
  previewMarketSample,
  stopMarketSample,
  marketSampleAction,
  previewLocalSample,
  stopLocalSample,
  localSampleAction,
  auditionTake,
  previewPreset,
  auditionFactoryPatch,
  compareFactoryPatches,
  switchAb,
  clearAbPair,
  previewPattern,
  toggleAudition,
  auditionAction,
  playbackPlaying,
  authoredSelection,
  auditionPositionSeconds,
  auditionLocalBeats,
  auditionStartBeats,
  auditionArrangementBeats,
  stopAudition,
  playDryKey,
  toggleTrackPreview,
  previewTrack,
  previewBlock,
  previewAuthored: startAuthoredPreview,
  authoredPreviewAction: activeAuthoredPreview,
  endPlaybackForProjectReplacement,
  resetExternalPlayback,
  resetPosition,
  adoptArrangementDuration,
  adoptSettledTransport,
} = initialize(() =>
  createPlaybackStore(project, applyWithUndo, setError, loop, () => documentIdentity().generation),
);

/** User library entries, refreshed after every save and on project load. */
const [libraryPatches, setLibraryPatches] = createSignal<LibraryPatch[]>([]);
const [libraryWarnings, setLibraryWarnings] = createSignal<string[]>([]);
/** Marker edits in flight, and the sentence a refused edit shows. */
const [markerBusy, setMarkerBusy] = createSignal(false);
const [markerError, setMarkerError] = createSignal<string | null>(null);
/** Group edits in flight, and the sentence a refused edit shows. */
const [groupBusy, setGroupBusy] = createSignal(false);
const [groupError, setGroupError] = createSignal<string | null>(null);

/** Newest whole-patch load; an older reply must not restore its own patch. */
let patchLoadSeq = 0;
/** Newest track-preset change; same rule for the pattern and mixer pickers. */
let trackPresetSeq = 0;

const [selectedPlacementId, setSelectedPlacementId] = createSignal<number | null>(null);
type ClipSelection = { clipId: number; placement: number | null };
const [recentClipUses, setRecentClipUses] = createSignal<readonly ClipSelection[]>([]);
const recentPlacements = initialize(() =>
  createMemo(() => new Map(recentClipUses().map(use => [use.clipId, use.placement]))),
);

/** Audition the clip's content from its own start. Inline clips are indexed with their placement. */
function clipPreviewTarget(clipId: number) {
  const clip = authoredClipDefinitions().get(clipId);
  const inline = clip ? undefined : authoredClipUses().byClip.first(clipId)?.item;
  const label = clip?.name ?? inline?.clipName;
  if ((clip?.kind ?? inline?.kind) !== "automation" && label !== undefined)
    return { target: { kind: "clip", id: clipId } as const, start: 0, label };
}

/** A reusable clip inherits color from its most recently selected occurrence. */
function preferredClipUse(clipId: number) {
  const { byClip, byPlacement } = authoredClipUses();
  const last = recentPlacements().get(clipId);
  const use = last != null ? byPlacement.get(last) : undefined;
  return use?.item.clipId === clipId ? use : byClip.first(clipId);
}
const [openedClipState, setOpenedClipState] = createSignal<{
  tabs: readonly ClipSelection[];
  focused: readonly number[];
}>({ tabs: [], focused: [] });
const openedClips = () => openedClipState().tabs;
const activeOpenedClip = () => openedClipState().focused[0];
// The initial timeline pick becomes a tab only if the editor opens first.
let initialOpenedPlacement: number | undefined;
const [clipSoloTracks, setClipSoloTracks] = createSignal<readonly number[]>([]);
/** The track whose temporary isolation is being changed, until the backend answers. */
const [clipSoloPendingTrack, setClipSoloPendingTrack] = createSignal<number | null>(null);
const clipSoloPending = () => clipSoloPendingTrack() !== null;
// A dock change can unmount the editor. Keep only the local identities,
// never a reference to its old document or to a rendered track.
const [selectedClipPart, setSelectedClipPart] = createSignal<{
  clip: number; placement: number | null; part: number; name: string; output?: string;
  reveal?: { event: number; member: number };
}>();
function consumeClipPartReveal(request: NonNullable<NonNullable<ReturnType<typeof selectedClipPart>>["reveal"]>) {
  const current = selectedClipPart();
  if (current?.reveal === request) setSelectedClipPart({ ...current, reveal: undefined });
}
const [selectedTrackIndex, setSelectedTrackIndex] = createSignal<number | null>(null);
const [selectedPresetNameValue, setSelectedPresetName] = createSignal<string | null>(null);
const [presetFocusRequest, setPresetFocusRequest] = createSignal<{ name: string; seq: number } | null>(null);
let presetFocusSeq = 0;
const focusPresetInEditor = (name: string) => {
  setSelectedPresetName(name);
  setPresetFocusRequest({ name, seq: ++presetFocusSeq });
};
const consumePresetFocus = () => {
  const req = presetFocusRequest();
  if (req) setPresetFocusRequest(null);
  return req;
};
const selectedPresetName = () => {
  const name = selectedPresetNameValue();
  if (name === null) return null;
  const authPresets = (authored()?.project as { presets?: { name: string }[] } | undefined)?.presets;
  if (authPresets) return authPresets.some(preset => preset.name === name) ? name : null;
  return project.presets.some(preset => preset.name === name) ? name : null;
};
const [selectedPatternName, setSelectedPatternName] = createSignal<string | null>(null);
/** Timeline clip/phrase the editor was last opened from. */
export interface EditorSelection {
  trackIndex: number;
  startBeat: number;
  patternName: string | null;
}
const [editorSelection, setEditorSelection] = createSignal<EditorSelection | null>(null);
/** Lane blocks picked in the arrange view; lives here so it survives re-renders
 * and a project switch can clear it. */
export interface TimelineBlockRef {
  kind: "clip" | "phrase" | "pattern";
  trackIndex: number;
  index: number;
}
const [blockSelection, setBlockSelection] = createSignal<TimelineBlockRef[]>([]);

/** A copied block keeps its full payload, not a reference to the live block. */
export interface ClipClipboardBase {
  durationBeats: number;
  sourceTrackIndex: number;
  sourceStart: BarBeat;
  /** Playback window the copied pattern clip played, carried to the paste. */
  offsetQuarters?: number;
  loopQuarters?: number;
}
export type ClipClipboard =
  | (ClipClipboardBase & { kind: "clip"; patternName: string })
  | (ClipClipboardBase & { kind: "phrase"; phrase: Phrase })
  | (ClipClipboardBase & { kind: "pattern"; pattern: Pattern });
const [clipClipboard, setClipClipboard] = createSignal<ClipClipboard | null>(null);

/**
 * Identity of the open document.
 *
 * Local picks address clips, lanes and points by index, so a pick made in one
 * document can reach a different clip after another document is loaded. The
 * generation is the identity: it advances once per load and stays put while the
 * same document is edited or saved under another path. Every surface drops its
 * picks when the generation advances, and the path is metadata for that record,
 * never a comparison key.
 */
export interface DocumentIdentity {
  path: string | null;
  generation: number;
}
const [documentIdentity, setDocumentIdentity] = createSignal<DocumentIdentity>({
  path: null,
  generation: 0,
});
/**
 * Epoch of the load whose snapshot may replace the document; null when no load
 * is in flight. The epoch keeps a failed or superseded load from leaving the
 * flag behind for the next ordinary edit.
 */
let documentLoadPending: number | null = null;
const [loadingDocument, setLoadingDocument] = createSignal(false);
/** Every snapshot admitted, so a save can tell whether an edit raced its write. */
let snapshotEpoch = 0;
/**
 * Revision of the snapshot on screen; -1 until the first one arrives.
 *
 * The backend bumps the revision on every edit and once more when a load
 * installs a document, so a reply that carries a lower revision describes a
 * document the store has already left behind. Replies are fire-and-forget, so
 * such a reply can arrive after a newer edit or a newer document.
 */
let appliedRevision = -1;
let appliedSaveEpoch = 0;
const [appliedContentEpoch, setAppliedContentEpoch] = createSignal<number>();
let documentStart: number | undefined;
const [parameterTargetStamp, setParameterTargetStamp] = createSignal<import("../types/project").ParameterTargetStamp | null>(null);

// A cancelled picker or failed load must keep the draft. Discard only the
// exact text covered by the decision, never text typed during the load.
let discardOnLoad: DslDraft | null = null;

/** Announce that the snapshot of `loadEpoch` replaces the whole document. */
function beginDocumentLoad(loadEpoch: number, discard: DslDraft | null = null): void {
  discardOnLoad = discard;
  documentLoadPending = loadEpoch;
  setLoadingDocument(true);
}

// A published save still belongs to this document if an overlapping Open
// fails. Hold the reply until the load either replaces the document or fails.
const pendingSaveReplies: Array<() => void> = [];
// Only the newest edit can own the surviving document after a failed load.
// Keep its origin with that snapshot so a newer rewrite cannot inherit it.
type SnapshotOrigin = "placementEdit" | "clipClock" | "currentDocument";
let editDuringLoad: { snapshot: ProjectSnapshot; origin?: SnapshotOrigin } | null = null;
// An external Save As can follow native installation before the Open reply.
// Only that installation may claim the newer path and any subsequent edits.
const savesDuringLoad = new Map<number, ProjectSnapshot>();

function finishDocumentLoad(): void {
  documentLoadPending = null;
  editDuringLoad = null;
  savesDuringLoad.clear();
  setLoadingDocument(false);
  for (const resume of pendingSaveReplies.splice(0)) resume();
}

/** A failed Open can hide committed edits even before they reach applySnapshot. */
async function cancelDocumentLoad(loadEpoch: number, reconcile = true): Promise<void> {
  if (documentLoadPending !== loadEpoch) return;
  if (reconcile) {
    try {
      const live = await api.getProject();
      if (documentLoadPending !== loadEpoch) return;
      if (documentStart !== undefined && live.document_start !== undefined && live.document_start > documentStart) {
        // A superseded load installed a replacement before the winning load failed.
        applySnapshot(live, loadEpoch);
        void restoreLoopForProject(filePath());
        void refreshUndoState();
        return;
      }
      rememberEdit(live);
    } catch (error) {
      log.warn("project", `Could not refresh the surviving project: ${String(error)}`);
    }
  }
  if (documentLoadPending !== loadEpoch) return;
  const edit = editDuringLoad;
  finishDocumentLoad();
  discardOnLoad = null;
  if (edit) applyWithUndo(edit.snapshot, edit.origin);
  else refreshVisibleHistory();
}

function rememberEdit(snap: ProjectSnapshot, origin?: SnapshotOrigin): void {
  if (documentStart !== undefined && snap.document_start !== undefined && snap.document_start !== documentStart) return;
  const revision = editDuringLoad?.snapshot.revision ?? appliedRevision;
  const epoch = editDuringLoad?.snapshot.save_epoch ?? appliedSaveEpoch;
  if (Number.isFinite(snap.revision) && (snap.revision > revision ||
      (snap.revision === revision && (snap.save_epoch ?? 0) > epoch))) {
    editDuringLoad = { snapshot: snap, origin };
  }
}

/** Record the path the open document lives at; the document itself is unchanged. */
function noteDocumentPath(path: string | null): void {
  const current = documentIdentity();
  // A signal write would notify the surfaces that react to the identity and
  // make them drop their picks, so a path-only change updates the record.
  if (path !== current.path) current.path = path;
}

/** Advance the identity on a document replacement and drop every local pick. */
function noteDocument(snap: ProjectSnapshot): void {
  if (documentLoadPending === null) {
    // An edit or a save keeps the document open, so only its path can change.
    noteDocumentPath(snap.file_path);
    return;
  }
  finishDocumentLoad();
  if (discardOnLoad === dslDraft()) setDslDraft(null);
  discardOnLoad = null;
  setDocumentIdentity({
    path: snap.file_path,
    generation: documentIdentity().generation + 1,
  });
  scoreReplyBase = undefined;
  clearDocumentTakes();
  setRecentClipUses([]);
  setClipSoloPendingTrack(null);
  setSelectedPatternName(null);
  setBlockSelection([]);
  setEditorSelection(null);
  setClipClipboard(null);
  setSelectedPresetName(null);
  // Every editor names the sound it shows through the track pick, so a
  // replacement falls back to the first track instead of to nothing.
  setSelectedTrackIndex(snap.project.tracks.length > 0 ? 0 : null);
}

const [activePanel, setActivePanel] = createSignal<
  "timeline" | "mixer" | "pianoroll" | "dsl" | "ai"
>("timeline");

// ============================================================================
// Apply snapshot from backend
// ============================================================================

/**
 * Adopt `snap` unless it describes a document the store has moved past.
 *
 * `loadEpoch` marks the snapshot of the load that owns the next document: a
 * load may install a document whose revision is lower than the one it replaced,
 * so its snapshot replaces the floor instead of being compared with it.
 * During a load, hold edits for the current document in case the load fails
 * and match external saves to the installation returned by the load.
 *
 * Returns whether the snapshot was adopted.
 */
function applySnapshot(snap: ProjectSnapshot, loadEpoch?: number, origin?: SnapshotOrigin): boolean {
  const originatingGeneration = scoreReplyGeneration.get(snap);
  if (loadEpoch === undefined && originatingGeneration !== undefined &&
      originatingGeneration !== documentIdentity().generation) return false;
  const replacing = documentLoadPending !== null;
  if (replacing && loadEpoch !== documentLoadPending) {
    if (loadEpoch === undefined) rememberEdit(snap, origin);
    log.warn("project", `Snapshot revision ${snap.revision} could not apply during a document load`);
    return false;
  }
  const originalPath = snap.file_path;
  if (replacing && snap.document_start !== undefined) {
    const saved = savesDuringLoad.get(snap.document_start);
    if (saved && saved.revision >= snap.revision && (saved.save_epoch ?? 0) > (snap.save_epoch ?? 0)) {
      snap = saved;
    }
  }
  // A reply without a revision (an old command, a stub) cannot move the floor.
  const revision = Number.isFinite(snap.revision) ? snap.revision : appliedRevision;
  if (!replacing && revision < appliedRevision) {
    log.warn("project", `Ignored snapshot revision ${revision}; the document is at ${appliedRevision}`);
    return false;
  }
  if (!replacing && ((snap.save_epoch !== undefined && snap.save_epoch < appliedSaveEpoch) ||
      (documentStart !== undefined && snap.document_start !== undefined && snap.document_start !== documentStart))) return false;
  if (!replacing && !snap.authored && !authored() && !scorePublicationAtLeast(snap, scorePublication())) return false;
  try {
    installProjectClock(snap.project.properties, snap.resolved_clock);
  } catch (error) {
    log.warn("project", `Invalid snapshot clock: ${String(error)}`);
    throw new Error(i18n.t("project.invalidClock"));
  }
  if (replacing) {
    if (originalPath !== snap.file_path) rekeyStoredLoop(originalPath, snap.file_path);
    documentStart = snap.document_start;
  }
  else if ((snap.save_epoch ?? 0) > appliedSaveEpoch && snap.file_path !== filePath()) {
    rekeyStoredLoop(filePath(), snap.file_path);
  }
  appliedSaveEpoch = snap.save_epoch ?? (replacing ? 0 : appliedSaveEpoch);
  // A late local reply must not discard an inverse edit that has already
  // refreshed the current clip document without changing its revision.
  const sameClip = !replacing && snap.authored && authored() && snap.transaction_id == null
    && revision === appliedRevision && snap.dsl_source === dslSource();
  appliedRevision = replacing ? revision : Math.max(appliedRevision, revision);
  setParameterTargetStamp(typeof snap.parameter_target_stamp === "string" && snap.parameter_target_stamp.length > 0
    ? snap.parameter_target_stamp : null);
  const clipEditor = gainEnvelopeWindow.state();
  if (clipEditor) {
    const index = clipEditor.clipIndex;
    const previous = project.properties.audio_clips?.[index];
    const next = snap.project.properties.audio_clips?.[index];
    if (replacing || previous?.name !== next?.name) gainEnvelopeWindow.close();
  }
  // Publish the clock and authored rows together. A new meter may reject
  // positions that belong to the previous document.
  batch(() => {
    // Mounting a view can re-read the current document during playback.
    // Only an accepted switch to another document resets the cursor.
    if (replacing && origin !== "currentDocument") resetPosition();
    setAppliedContentEpoch(previous => sameClip && previous !== undefined && snap.content_epoch !== undefined
      ? Math.max(previous, snap.content_epoch) : snap.content_epoch);
    setScore({
      ...snap.project,
      groups: snap.project.groups ?? emptyProject.groups,
      markers: snap.project.markers ?? emptyProject.markers,
    });
    const selectedPreset = selectedPresetNameValue();
    const snapAuthoredPresets = (snap.authored?.project as { presets?: { name: string }[] } | undefined)?.presets;
    const presetStillExists = snapAuthoredPresets
      ? snapAuthoredPresets.some(preset => preset.name === selectedPreset)
      : snap.project.presets.some(preset => preset.name === selectedPreset);
    if (selectedPreset !== null && !presetStillExists) {
      setSelectedPresetName(null);
    }
    const hadPlacements = authored()?.project.tracks.some(track => track.placements.length);
    const tracks = snap.authored?.project.tracks ?? [];
    const first = tracks.find(track => track.placements.length)?.placements[0]?.id;
    let rawPlacements: Set<number> | undefined;
    const arranged = (id: number) => {
      if (authoredClipUses().byPlacement.has(id)) return true;
      // Placements without projected content still belong to the source editor.
      if (!rawPlacements) {
        rawPlacements = new Set();
        for (const track of tracks) for (const placement of track.placements) rawPlacements.add(placement.id);
      }
      return rawPlacements.has(id);
    };
    setAuthored(snap.authored);
    if (!sameClip) setClipSoloTracks(snap.clip_solo_tracks ?? []);
    if (replacing) {
      setSelectedClipPart(undefined);
      initialOpenedPlacement = first;
      setOpenedClipState({ tabs: [], focused: [] });
      setSelectedPlacementId(first ?? null);
    } else {
      reconcileOpenedClips(arranged);
      const selected = selectedPlacementId();
      if (selected === null && activeOpenedClip() === undefined && !hadPlacements && first !== undefined) {
        setSelectedClipPart(undefined);
        setSelectedPlacementId(first);
      } else if (selected !== null && !arranged(selected)) {
        setSelectedClipPart(undefined);
        setSelectedPlacementId(null);
      }
    }
    if (!replacing && !origin && snap.authored && snap.dsl_source !== dslSource()) {
      const pick = selectedClipPart();
      if (pick) {
        // Resolve IDs against the new snapshot, where rows and parts can move.
        const use = pick.placement === null ? undefined : authoredClipUses().byPlacement.get(pick.placement)?.item;
        const clip = pick.placement === null ? authoredClipDefinitions().get(pick.clip)
          : use?.clipId === pick.clip ? use : undefined;
        const score = clip?.kind === "notes" ? clip.data as Score : undefined;
        const part = score?.instruments.find(part => part.id === pick.part);
        if (!score || !part || (pick.output !== undefined &&
          !outputs(score, part).some(output => portKey(output.selector) === pick.output))) {
          setSelectedClipPart(undefined);
        } else if (part.name !== pick.name) {
          setSelectedClipPart({ ...pick, name: part.name });
        }
      }
    }
    if (replacing || snap.file_path !== filePath()) resetPeaks();
  });
  setDocumentRevision(appliedRevision);
  installSourceEdit(snap, dslSource(), snap.dsl_source, !!replacing);
  setDslSource(snap.dsl_source);
  if (!replacing && dslDraft()?.generation === documentIdentity().generation &&
      dslDraft()?.source === snap.dsl_source) setDslDraft(null);
  if (snap.workspace_epoch !== undefined) admitWorkspaceView(snap.workspace_epoch);
  setFilePath(snap.file_path);
  setDirty(snap.dirty);
  if (replacing || snap.assumed_version) setAssumedVersion(snap.assumed_version);
  else if (snap.authored ? snap.authored.project.version : snap.project.ocp_version) {
    setAssumedVersion(undefined);
  }
  setError(null);
  snapshotEpoch += 1;
  // A replacement, unlike an edit, invalidates every index-based local pick.
  noteDocument(snap);
  refreshVisibleHistory();
  clampTrackPicks(snap.project.tracks.length);
  adoptArrangementDuration(snap.duration_seconds);
  if (snap.settled_transport) adoptSettledTransport(snap.settled_transport);
  // The backend's generation only grows, so a reply that lost a race cannot
  // lower the floor.
  if (typeof snap.build_generation === "number") {
    setBuildFloor(floor => Math.max(floor, snap.build_generation!));
  }
  // Update window title
  updateWindowTitle(snap.project.name, snap.file_path, dirty());
  return true;
}

/** External events follow backend transaction boundaries and own their history. */
function applyExternalSnapshot(snap: ProjectSnapshot, replacesDocument = false): boolean {
  if (!Number.isFinite(snap.revision) || snap.revision < appliedRevision) return false;
  if (documentLoadPending !== null && !replacesDocument && snap.document_start !== undefined
      && snap.document_start !== documentStart && (snap.save_epoch ?? 0) > appliedSaveEpoch) {
    const pending = savesDuringLoad.get(snap.document_start);
    if (!pending || (snap.save_epoch ?? 0) > (pending.save_epoch ?? 0)
        || (snap.save_epoch === pending.save_epoch && snap.revision > pending.revision)) {
      savesDuringLoad.set(snap.document_start, snap);
    }
    return false;
  }
  const published = !replacesDocument && documentStart !== undefined && snap.document_start === documentStart
    && (snap.save_epoch ?? 0) > appliedSaveEpoch;
  if (!published && snap.revision === appliedRevision) {
    // A committed inverse keeps the document, source, IDs and undo stack.
    // A later Save As can reach the desktop first without a snapshot.
    // Advance only the edit stamp, never restore an old path or dirty flag.
    if (replacesDocument || !authored() || !snap.authored || snap.transaction_id != null
        || documentStart === undefined || snap.document_start !== documentStart
        || snap.save_epoch === undefined || !Number.isSafeInteger(snap.save_epoch) || snap.save_epoch < 0
        || (snap.save_epoch === appliedSaveEpoch && snap.file_path !== filePath())
        || snap.dsl_source !== dslSource() || snap.content_epoch === undefined
        || !Number.isSafeInteger(snap.content_epoch) || snap.content_epoch <= (appliedContentEpoch() ?? -1)) return false;
    setAppliedContentEpoch(snap.content_epoch);
    return true;
  }
  if (!replacesDocument && !published && snap.file_path !== filePath()) return false;
  if (documentLoadPending !== null) {
    if (!replacesDocument) rememberEdit(snap);
    return false;
  }
  let loadEpoch: number | undefined;
  if (replacesDocument) {
    loadEpoch = ++projectLoadEpoch;
    beginDocumentLoad(loadEpoch);
    invalidatePluginPanelCache();
    resetExternalPlayback();
  }
  if (!applySnapshot(snap, loadEpoch)) return false;
  if (replacesDocument) void restoreLoopForProject(snap.file_path);
  void refreshUndoState();
  return true;
}

function agentPublicationAtLeast(candidate: EditReply, floor: EditReply | ClockTarget) {
  return candidate.document_start === floor.document_start
    && (candidate.save_epoch ?? 0) >= (floor.save_epoch ?? 0)
    && (candidate.revision > floor.revision ||
      (candidate.revision === floor.revision && (candidate.content_epoch ?? 0) >= (floor.content_epoch ?? 0)));
}

/** Agent batches and turns can produce consecutive patches while the view catches up. */
function applyAgentEditReply(
  reply: EditReply,
  options: { replacesDocument?: boolean; provisional?: boolean; current?: () => boolean } = {},
): boolean | Promise<boolean> {
  const { replacesDocument = false, provisional = false, current = () => true } = options;
  if (!current() || (!provisional && reply.transaction_id != null)) return false;
  const adopt = (snapshot: ProjectSnapshot) => provisional
    ? snapshot.file_path === filePath() && applyWithUndo(snapshot)
    : applyExternalSnapshot(snapshot, replacesDocument);
  const live = clockTarget();
  if (!isPackedEditReply(reply) && !reply.edit_patch) {
    if (provisional && reply.document_start !== undefined && live.document_start !== undefined &&
        !agentPublicationAtLeast(reply, live)) return false;
    return adopt(reply);
  }

  if (!Number.isSafeInteger(reply.document_start) || !Number.isSafeInteger(reply.revision)) return false;
  if (!replacesDocument && !agentPublicationAtLeast(reply, live)) return false;
  if (provisional && reply.file_path !== filePath()) return false;
  if (!replacesDocument) {
    const expanded = expandClipReply(reply, replacementBase(documentRevision()), authored(), score(), dslSource());
    if (expanded) return adopt(expanded);
  }
  if (replacesDocument && documentLoadPending !== null) return false;

  // A stale base needs a fresh snapshot of this installation, not a replay.
  // A pending Open can retain a read of this document if installation fails.
  return api.getProject().then(snapshot => {
    const now = clockTarget();
    if (!current() || now.generation !== live.generation || (replacesDocument && documentLoadPending !== null)
        || !agentPublicationAtLeast(snapshot, reply)
        || (!replacesDocument && !agentPublicationAtLeast(snapshot, now))
        || (snapshot.workspace_epoch !== undefined && snapshot.workspace_epoch < (workspaceEpoch() ?? 0))
        || (snapshot.transaction_id != null && (!provisional || snapshot.transaction_id !== reply.transaction_id))) return false;
    return adopt(snapshot);
  }, error => {
    if (current() && documentIdentity().generation === live.generation) log.warn("project", String(error));
    return false;
  });
}

/** Apply a snapshot that already carries its own undo entry (a recorded take). */
function applyTakeSnapshot(snap: ProjectSnapshot): boolean {
  return applyWithUndo(snap);
}

/**
 * Keep the track pick inside the document. A snapshot can shrink the track
 * list (a removal, or an undo of an add), and an index past the end names no
 * track while every command built from it fails.
 */
function clampTrackPicks(count: number): void {
  const selected = selectedTrackIndex();
  if (selected !== null && selected >= count) {
    setSelectedTrackIndex(count > 0 ? count - 1 : null);
  }
}

function applyWithUndo(snap: ProjectSnapshot, origin?: SnapshotOrigin): boolean {
  // A refused snapshot changed nothing, so there is no history to repaint.
  if (!applySnapshot(snap, undefined, origin)) return false;
  // Undo is now managed by the backend — no frontend push needed.
  // Refresh undo state for UI display.
  refreshUndoState();
  return true;
}

async function updateWindowTitle(name: string | null, path: string | null, isDirty: boolean) {
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const win = getCurrentWindow();
    const projectName = name || "Untitled";
    const dirtyMark = isDirty ? " *" : "";
    const fileName = path ? ` — ${path.split("/").pop()?.split("\\").pop()}` : "";
    await win.setTitle(`${projectName}${dirtyMark}${fileName} — OpenCompose`);
  } catch (_) {}
}

// ============================================================================
// Actions
// ============================================================================

/** The answer to the unsaved-changes prompt that precedes a destructive load. */
export type UnsavedAnswer = "save" | "discard" | "cancel";

export interface DocumentDecision {
  clean: boolean;
  current(): boolean;
  refreshAfterWrite(): void;
  coversDrafts(): boolean;
  release(): void;
}

type UnsavedPrompt = { answer: (answer: UnsavedAnswer) => void; owner: DocumentDecision };
const [unsavedPrompt, setUnsavedPrompt] = createSignal<UnsavedPrompt | null>(null);
const [savingPrompt, setSavingPrompt] = createSignal<UnsavedPrompt | null>(null);
const [decision, setDecision] = createSignal<DocumentDecision | null>(null);
const unsavedBusy = () => !!unsavedPrompt() && savingPrompt() === unsavedPrompt();
// The first save can rebind editor targets to collected resources or a new path.
const canSaveAlongsideDrafts = () => filePath() !== null || !hasDocumentDraft();
const documentDecisionActive = () => decision() !== null;
const cleanAuthorityActive = () => decision()?.clean === true;
const documentDecisionPending = () => documentDecisionActive() || loadingDocument() || documentWritePending();

function captureDecisionBase() {
  const target = clockTarget();
  const path = filePath();
  const workspace = workspaceEpoch();
  return () => {
    const live = clockTarget();
    return target.generation === live.generation && target.document_start === live.document_start
      && target.revision === live.revision && target.content_epoch === live.content_epoch
      && target.save_epoch === live.save_epoch && path === filePath() && workspace === workspaceEpoch();
  };
}

function holdProjectWrite(scope?: "clip") {
  const generation = documentIdentity().generation;
  return holdDocumentWrite(() => generation === documentIdentity().generation, scope);
}

function beginDocumentDecision({ reportBusy = false, clean = false } = {}): DocumentDecision | null {
  if (documentDecisionPending()) {
    if (reportBusy && documentWritePending()) setError(i18n.t("project.waitForEdit"));
    return null;
  }
  const generation = documentIdentity().generation;
  let matchesBase = captureDecisionBase();
  const matchesFields = captureDocumentDrafts();
  const owner: DocumentDecision = {
    clean,
    current: () => decision() === owner && matchesBase(),
    refreshAfterWrite: () => {
      if (decision() === owner && documentIdentity().generation === generation) matchesBase = captureDecisionBase();
    },
    coversDrafts: matchesFields,
    release: () => {
      if (decision() === owner) {
        discardOnLoad = null;
        if (unsavedPrompt()?.owner === owner) resolveUnsaved("cancel");
        setDecision(null);
      }
    },
  };
  setDecision(owner);
  return owner;
}

function beginCleanAuthority() {
  if (hasDocumentDraft() || dslDraft()) throw new Error(i18n.t("project.finishDraft"));
  const owner = beginDocumentDecision({ clean: true });
  if (!owner) throw new Error(i18n.t("project.waitForEdit"));
  return owner;
}

/** The panel can accept media only while the captured document is clean. */
async function addSample(
  prepare: (base?: api.ClipBase) => Promise<api.SampleAddTicket>,
  panelCurrent: () => boolean,
) {
  const capture = beginCleanAuthority();
  const current = captureDecisionBase();
  const generation = documentIdentity().generation;
  let pending: Promise<api.SampleAddTicket>;
  try {
    pending = prepare(replacementBase(documentRevision()));
  } finally {
    capture.release();
  }
  const { ticket } = await pending;
  let submitted = false;
  try {
    if (!panelCurrent()) return;
    if (!current()) throw new Error(i18n.t("workspace.projectChanged"));
    const publish = beginCleanAuthority();
    const releaseWrite = holdProjectWrite("clip");
    try {
      submitted = true;
      const result = await api.finishSampleAdd(ticket, true);
      // A workspace selection can arrive first even when the Add already
      // committed. Let the snapshot's revision and save epoch order that reply.
      if (result.status !== "ok") return;
      const snapshot = await adoptClipEditReply(result.snapshot, generation, "placementEdit");
      if (snapshot && panelCurrent()) return { ...result, snapshot };
    } finally {
      releaseWrite();
      publish.release();
    }
  } finally {
    if (!submitted) await api.finishSampleAdd(ticket, false).catch(() => undefined);
  }
}

/** Hold the decision through the prompt, picker and replacement. */
async function confirmDiscardChanges(held?: DocumentDecision): Promise<boolean> {
  const owner = held ?? beginDocumentDecision();
  if (!owner?.current()) return false;
  let authorized = false;
  try {
    if (!dirty() && !hasDocumentDraft()) {
      authorized = true;
      return true;
    }
    if (unsavedPrompt()) return false;
    const draft = dslDraft();
    const stillSameInput = captureDocumentDrafts();
    const answer = await new Promise<UnsavedAnswer>(resolve => setUnsavedPrompt({ answer: resolve, owner }));
    if (!owner.current()) return false;
    if (answer === "discard") {
      if ((dslDraft() && draft !== dslDraft()) || !stillSameInput()) return false;
      discardOnLoad = dslDraft();
      authorized = true;
      return true;
    }
    authorized = answer === "save" && !dirty() && !hasDocumentDraft();
    return authorized;
  } finally {
    if (!held) {
      // Direct store callers may confirm, then issue the replacement themselves.
      const approvedSource = authorized ? discardOnLoad : null;
      owner.release();
      discardOnLoad = approvedSource;
    }
  }
}

function resolveUnsaved(answer: UnsavedAnswer) {
  const prompt = unsavedPrompt();
  if (!prompt) return;
  setUnsavedPrompt(null);
  prompt.answer(answer);
}

function answerUnsavedPrompt(answer: UnsavedAnswer) {
  if (!unsavedBusy()) resolveUnsaved(answer);
}

/** Save writes the document. A live field still needs its own explicit answer. */
async function saveForUnsavedPrompt(): Promise<void> {
  const prompt = unsavedPrompt();
  if (!prompt || unsavedBusy() || !dirty() || !canSaveAlongsideDrafts() || !prompt.owner.current()) return;
  setSavingPrompt(prompt);
  try {
    const saved = filePath() ? await saveFile(undefined, prompt.owner)
      : await saveAsFile(() => prompt === unsavedPrompt(), prompt.owner);
    if (saved && prompt.owner.current() && !dirty() && !hasDocumentDraft() && prompt === unsavedPrompt()) {
      resolveUnsaved("save");
    }
  } finally {
    if (savingPrompt() === prompt) setSavingPrompt(null);
  }
}

async function initStartupProject(publishWorkspace?: ProjectOpenScope["publishWorkspace"]): Promise<boolean> {
  let supplied = false;
  await initProject();
  try {
    const path = await api.takeStartupProject();
    supplied = !!path;
    if (path) await openFile(path, undefined, { restoreWorkspace: true, publishWorkspace });
  } catch (e) { setError(String(e)); }
  await recoveryStore.checkOnStartup();
  return supplied;
}

let projectLoadEpoch = 0;

/** End the previous audible owner before a destructive project replacement. */
async function prepareProjectReplacement(owner?: DocumentDecision): Promise<number | null> {
  if (owner && !allowsReplacement(owner)) return null;
  const loadEpoch = ++projectLoadEpoch;
  beginDocumentLoad(loadEpoch, discardOnLoad);
  const stopped = endPlaybackForProjectReplacement();
  if (stopped) await stopped;
  if (loadEpoch !== projectLoadEpoch) return null;
  if (owner && !allowsReplacement(owner)) {
    await cancelDocumentLoad(loadEpoch, false);
    setError(i18n.t("workspace.projectChanged"));
    return null;
  }
  return loadEpoch;
}

async function initProject() {
  const loadEpoch = projectLoadEpoch;
  beginDocumentLoad(loadEpoch, dslDraft());
  setLoading(true);
  invalidatePluginPanelCache();
  try {
    const snap = await api.getProject();
    if (loadEpoch !== projectLoadEpoch) return;
    applySnapshot(snap, loadEpoch, "currentDocument");
    setEditorSelection(null);
    setBlockSelection([]);
    setClipClipboard(null);
    void restoreLoopForProject(filePath());
  } catch (e) {
    // No snapshot arrived, so the previous document is still open and the next
    // edit must count as an edit.
    await cancelDocumentLoad(loadEpoch, false);
    if (loadEpoch === projectLoadEpoch) setError(projectError(e));
  }
  finally { if (loadEpoch === projectLoadEpoch) setLoading(false); }
}

function captureDocumentBase() {
  return replacementBase(appliedRevision);
}

/**
 * Give the open project another file. Its edit history moves with it, so the
 * history the panel shows stays; only the path and the title change.
 */
async function moveProject(to: string, base = captureDocumentBase()): Promise<boolean> {
  if (!base || !canChangeProjectPath()) return false;
  const release = holdProjectWrite(authored() ? "clip" : undefined);
  const epoch = projectLoadEpoch;
  try {
    const reply = await api.moveProject(to, base);
    if (epoch !== projectLoadEpoch) return false;
    const snap = await resolvePathEdit(reply, to);
    if (epoch !== projectLoadEpoch) return false;
    if (!applySnapshot(snap)) return false;
    void refreshUndoState();
    return true;
  } catch (e) {
    if (epoch === projectLoadEpoch) setError(projectError(e));
    return false;
  } finally { release(); }
}

export type ProjectTemplate = "clip" | "starter";

/**
 * Create the named project at `path` in one command.
 *
 * The name and the directory are part of the document before it is written, so
 * the workspace's New has no rename and no second save to sequence.
 */
async function newProjectAt(path: string, template: ProjectTemplate = "clip", owner?: DocumentDecision): Promise<boolean> {
  if (template === "clip") return clipProject(path, true, owner);
  const base = replacementBase(Math.max(0, appliedRevision));
  return installNewProject(() => api.newProjectAt(path, "starter", base), owner);
}

type ProjectOpenScope = { restoreWorkspace: boolean; publishWorkspace?: (scope: NonNullable<ProjectSnapshot["workspace_scope"]>) => void };

function clipProject(path: string, create: boolean, owner?: DocumentDecision, scope?: ProjectOpenScope) {
  const expected = Math.max(0, appliedRevision);
  const base = replacementBase(expected);
  return installNewProject(() => api.clipProject(path, create, expected, base, scope?.restoreWorkspace), owner, scope?.publishWorkspace);
}

function allowsReplacement(owner: DocumentDecision) {
  return owner.current() && owner.coversDrafts() && (dslDraft() === null || discardOnLoad === dslDraft());
}

async function installNewProject(
  create: () => Promise<ProjectSnapshot>, owner?: DocumentDecision, publishWorkspace?: ProjectOpenScope["publishWorkspace"],
): Promise<boolean> {
  const loadEpoch = await prepareProjectReplacement(owner);
  if (loadEpoch === null || loadEpoch !== projectLoadEpoch) return false;
  setLoading(true);
  invalidatePluginPanelCache();
  try {
    const snap = await create();
    if (loadEpoch !== projectLoadEpoch) return false;
    const applied = batch(() => {
      const accepted = applySnapshot(snap, loadEpoch);
      if (accepted && snap.workspace_scope) publishWorkspace?.(snap.workspace_scope);
      return accepted;
    });
    if (!applied) return false;
    void restoreLoopForProject(filePath());
    clearUndoHistory();
    setSelectedTrackIndex(null);
    setEditorSelection(null);
    setBlockSelection([]);
    setClipClipboard(null);
    // A load must offer any copy a previous session left newer than the file.
    void recoveryStore.checkAfterLoad();
    return true;
  } catch (e) {
    // No snapshot arrived, so the previous document is still open.
    await cancelDocumentLoad(loadEpoch);
    if (loadEpoch === projectLoadEpoch) setError(projectError(e));
    return false;
  }
  finally { if (loadEpoch === projectLoadEpoch) setLoading(false); }
}

async function setProjectName(name: string): Promise<boolean> {
  try {
    applyWithUndo(await api.setProjectName(name));
    return true;
  } catch (e) { setError(String(e)); return false; }
}

async function openFile(
  path: string, owner?: DocumentDecision, scope?: ProjectOpenScope,
): Promise<boolean> {
  return clipProject(path, false, owner, scope);
}

let savePicker = 0;
let saveSequence = 0;
let publishedSave = 0;

function canChangeProjectPath() {
  const reason = clipEditRefusal(hasDocumentDraft);
  if (reason) setError(reason);
  return !reason;
}

/** Save As, first save and both unsaved prompts share one native picker guard. */
async function saveAsFile(stillOpen: () => boolean = () => true, owner?: DocumentDecision): Promise<boolean> {
  if (documentLoadPending !== null || (owner ? !owner.current() : documentDecisionActive()) || !canChangeProjectPath()) return false;
  const release = holdProjectWrite();
  const picker = ++savePicker;
  const ownsDocument = documentRequestOwner();
  const revision = appliedRevision;
  const draft = dslDraft();
  const original = filePath();
  const current = () => picker === savePicker && stillOpen() && ownsDocument()
    && revision === appliedRevision && draft === dslDraft() && original === filePath()
    && (owner ? owner.current() && canSaveAlongsideDrafts() : !documentDecisionActive());
  try {
    const { save } = await import("@tauri-apps/plugin-dialog");
    if (!current()) return false;
    const path = await save({
      defaultPath: original ?? undefined,
      filters: [{ name: "OpenCompose", extensions: ["ocp"] }],
    });
    return path && current() ? await saveFile(path, owner) : false;
  } catch (error) {
    if (current()) setError(projectError(error));
    return false;
  } finally { release(); }
}

async function saveFile(path?: string, owner?: DocumentDecision): Promise<boolean> {
  if (documentLoadPending !== null || (owner ? !owner.current() : documentDecisionActive())) return false;
  // The save dialog can return a bare filename; always persist a reopenable .ocp.
  const target = path && !/\.ocp$/i.test(path) ? `${path}.ocp` : path;
  const changesPath = filePath() === null || (target !== undefined && target !== filePath());
  if (changesPath && !canChangeProjectPath()) return false;
  // A same-path save changes only the publication stamp. Relocation can
  // repoint resources and replace the note fields while the write is in flight.
  const release = holdProjectWrite();
  let releasePath: (() => void) | undefined;
  ++savePicker;
  const sequence = ++saveSequence;
  const current = documentRequestOwner();
  const generation = documentIdentity().generation;
  try {
    if (dslDraft()) {
      await applyDraft();
      if (dslDraft() || !current() || sequence !== saveSequence) return false;
      owner?.refreshAfterWrite();
    }
    // Applying source acquires its own clip claim. Check for a competing
    // field again after it settles, before reserving the relocation.
    if (changesPath && authored()) {
      if (!canChangeProjectPath()) return false;
      releasePath = holdProjectWrite("clip");
    }
    const previousPath = filePath();
    const epochAtStart = snapshotEpoch;
    const revision = appliedRevision;
    const expectedSaveEpoch = appliedSaveEpoch;
    const saved = await api.saveFile(target, revision, previousPath, expectedSaveEpoch);
    if (!saved.published) {
      if (current() && sequence === saveSequence) setError(i18n.t("project.saveCopyOnly"));
      return false;
    }
    // Expand against the pre-save epoch. Resolving a missed receipt can
    // await recovery, so perform all publication checks after that read.
    const publication = saved.snapshot && generation === documentIdentity().generation &&
      sequence >= publishedSave && snapshotEpoch === epochAtStart
      ? await resolvePathEdit(saved.snapshot, saved.path) : undefined;
    while (documentLoadPending !== null && generation === documentIdentity().generation) {
      await new Promise<void>(resolve => pendingSaveReplies.push(resolve));
    }
    if (generation !== documentIdentity().generation || sequence < publishedSave) return false;
    // A newer request may fail, so only another publication supersedes an
    // accepted path. A later edit owns its text and dirty flag independently.
    if (saved.revision < revision || saved.save_epoch <= expectedSaveEpoch || saved.save_epoch < appliedSaveEpoch) return false;
    if (publication && (publication.revision < saved.revision || publication.save_epoch !== saved.save_epoch)) return false;
    const currentPath = filePath();
    if (snapshotEpoch !== epochAtStart && currentPath !== previousPath && currentPath !== saved.path) return false;
    const advanceDecision = owner?.current();
    publishedSave = sequence;
    appliedSaveEpoch = saved.save_epoch;
    const retainedError = current() && sequence === saveSequence ? null : error();
    if (snapshotEpoch === epochAtStart) {
      if (publication) applySnapshot(publication);
      else if (saved.revision === appliedRevision) setDirty(false);
    }
    const from = currentPath === saved.path ? previousPath : currentPath;
    if (filePath() !== saved.path) resetPeaks();
    setFilePath(saved.path);
    noteDocumentPath(saved.path);
    rekeyStoredLoop(from, saved.path);
    setError(retainedError);
    if (advanceDecision) owner?.refreshAfterWrite();
    log.info("project", `Saved ${saved.path}`);
    updateWindowTitle(project.name, saved.path, dirty());
    void recoveryStore.refresh();
    return true;
  } catch (e) {
    if (current() && sequence === saveSequence) setError(projectError(e));
    return false;
  } finally { releasePath?.(); release(); }
}

/**
 * The operator answered Don't Save on the quit prompt: the backend drops the
 * document without writing it, so the project file keeps its bytes. The
 * recovery copies are left alone.
 */
async function discardUnsaved(): Promise<boolean> {
  try {
    const draft = dslDraft();
    const generation = documentIdentity().generation;
    const snapshot = await api.discardUnsaved();
    if (generation !== documentIdentity().generation || !applySnapshot(snapshot)) return false;
    if (draft === dslDraft()) setDslDraft(null);
    if (dslDraft()) return false;
    setError(null);
    log.info("project", "Unsaved changes discarded");
    return true;
  } catch (e) { setError(String(e)); return false; }
}

/**
 * Load a recovery copy through the backend's normal project-load path, so undo,
 * previews and caches behave exactly as they do for an opened file. The copy
 * stays on disk; the restored project is dirty until the user saves.
 */
async function restoreFromRecovery(path: string): Promise<boolean> {
  const owner = beginDocumentDecision();
  if (!owner) return false;
  try { return await restoreRecoveryUnderDecision(path, owner); }
  finally { owner.release(); }
}

async function restoreRecoveryUnderDecision(path: string, owner: DocumentDecision): Promise<boolean> {
  const base = replacementBase(appliedRevision);
  const draft = dslDraft();
  const sameFields = captureDocumentDrafts();
  if (draft || hasDocumentDraft()) {
    // The recovery modal already owns focus. Keep its confirmation above it.
    try {
      const { ask } = await import("@tauri-apps/plugin-dialog");
      const message = draft ? i18n.t("dsl.reload") :
        i18n.t("dialog.unsavedOpenBody", { project: project.name || i18n.t("status.untitled") });
      if (!await ask(message, { title: i18n.t("dialog.unsavedTitle"), kind: "warning" })
          || draft !== dslDraft() || !sameFields() || !owner.current()) return false;
    } catch (e) {
      recoveryStore.setError(projectError(e));
      return false;
    }
  }
  discardOnLoad = draft;
  const loadEpoch = await prepareProjectReplacement(owner);
  if (loadEpoch === null || loadEpoch !== projectLoadEpoch) return false;
  recoveryStore.beginRestore();
  setLoading(true);
  invalidatePluginPanelCache();
  try {
    const snap = await api.restoreRecovery(path, base);
    if (loadEpoch !== projectLoadEpoch) return false;
    applySnapshot(snap, loadEpoch);
    void restoreLoopForProject(filePath());
    clearUndoHistory();
    setSelectedTrackIndex(project.tracks.length > 0 ? 0 : null);
    setEditorSelection(null);
    setBlockSelection([]);
    setClipClipboard(null);
    recoveryStore.close();
    // The restored copy is the offer that was just accepted; only a later copy
    // is offered again.
    await recoveryStore.checkAfterLoad(path);
    log.info("project", `Recovered from autosave ${path}`);
    return true;
  } catch (e) {
    // The copy was not applied, so the current document keeps its identity.
    await cancelDocumentLoad(loadEpoch);
    if (loadEpoch === projectLoadEpoch) recoveryStore.setError(String(e));
    return false;
  } finally {
    recoveryStore.endRestore();
    if (loadEpoch === projectLoadEpoch) setLoading(false);
  }
}

function movePlacement(placement: number, track: number, start: string, expected: number, owner?: DraftReader) {
  return placementEdit(expected, () => api.movePlacement(placement, track, start, expected), owner);
}

function trimPlacement(placement: number, edge: "start" | "end", position: string, expected: number) {
  return placementEdit(expected, () => api.trimPlacement(placement, edge, position, expected));
}

function makePlacementUnique(placement: number, name: string, expected: number) {
  return placementEdit(expected, () => api.makePlacementUnique(placement, name, expected));
}
function splitPlacement(placement: number, position: string, expected: number, name?: string) {
  return placementEdit(expected, () => api.splitPlacement(placement, position, expected, name));
}
function duplicatePlacement(placement: number, expected: number, deltaQuarters?: number) {
  return placementEdit(expected, () => api.duplicatePlacement(placement, expected, deltaQuarters));
}

// A published clip edit can rebuild clip forms. Its write claim
// survives navigation and belongs to the document that submitted it.
const clipMenuPending = () => documentWritePending("clip");
const clipEditBlocked = (owner?: DraftReader) => clipMenuPending() || hasClipDraft(owner);

// Keep a live form on its placement until its draft is accepted or cancelled.
// Snapshot adoption still sets the selection directly.
function canSelectPlacement(id?: number) {
  return id === selectedPlacementId() || !hasClipDraft();
}

function activateOpenedClip(clipId: number, placement: number | null, rememberRecent: boolean) {
  initialOpenedPlacement = undefined;
  batch(() => {
    const { tabs, focused } = openedClipState();
    const previous = tabs.find(tab => tab.clipId === clipId);
    if (previous?.placement !== placement || focused[0] !== clipId) {
      const next = { clipId, placement };
      setOpenedClipState({
        tabs: !previous ? [...tabs, next]
          : previous.placement === placement ? tabs : tabs.map(tab => tab === previous ? next : tab),
        focused: focused[0] === clipId ? focused : [clipId, ...focused.filter(id => id !== clipId)],
      });
    }
    setSelectedPlacementId(placement);
    if (!rememberRecent) return;
    const recent = recentClipUses();
    const recentPlacement = placement ?? recentPlacements().get(clipId) ?? null;
    if (recent[0]?.clipId === clipId && recent[0].placement === recentPlacement) return;
    const { byClip } = authoredClipUses();
    const definitions = authoredClipDefinitions();
    setRecentClipUses([{ clipId, placement: recentPlacement }, ...recent.filter(entry =>
      entry.clipId !== clipId && (byClip.has(entry.clipId) || definitions.has(entry.clipId)))]);
  });
}

function initializeOpenedClips() {
  if (initialOpenedPlacement === undefined || documentLoadPending !== null) return;
  const use = authoredClipUses().byPlacement.get(initialOpenedPlacement);
  if (use) activateOpenedClip(use.item.clipId, use.item.id, false);
}

function selectUnprojectedPlacement(id: number) {
  // The source editor can act on arranged IDs even if no roll or timeline
  // preview is available for their content.
  const arranged = authored()?.project.tracks.some(track => track.placements.some(placement => placement.id === id));
  if (!arranged) return false;
  initialOpenedPlacement = undefined;
  setSelectedPlacementId(id);
  return true;
}

function selectPlacement(id: number) {
  if (documentLoadPending !== null || !canSelectPlacement(id)) return false;
  const use = authoredClipUses().byPlacement.get(id);
  if (!use) return selectUnprojectedPlacement(id);
  activateOpenedClip(use.item.clipId, id, true);
  return true;
}

function openClipDefinition(clipId: number) {
  if (documentLoadPending !== null || !authoredClipDefinitions().has(clipId) ||
      ((activeOpenedClip() !== clipId || selectedPlacementId() !== null) && hasClipDraft())) return false;
  activateOpenedClip(clipId, null, true);
  return true;
}

function focusOpenedClip(clipId: number) {
  const tab = openedClips().find(entry => entry.clipId === clipId);
  if (!tab || (clipId !== activeOpenedClip() && clipEditBlocked())) return false;
  return tab.placement === null ? openClipDefinition(clipId) : selectPlacement(tab.placement);
}

function closeOpenedClip(clipId: number) {
  const { tabs, focused } = openedClipState();
  if (documentLoadPending !== null || !tabs.some(tab => tab.clipId === clipId)) return false;
  const active = focused[0] === clipId;
  if (active && clipEditBlocked()) return false;
  const remaining = tabs.filter(tab => tab.clipId !== clipId);
  const next = focused.filter(id => id !== clipId);
  batch(() => {
    setOpenedClipState({ tabs: remaining, focused: next });
    if (active) {
      setSelectedClipPart(undefined);
      setSelectedPlacementId(remaining.find(tab => tab.clipId === next[0])?.placement ?? null);
    }
  });
  return true;
}

function reconcileOpenedClips(arranged: (id: number) => boolean) {
  const { tabs, focused } = openedClipState();
  if (!tabs.length) {
    if (initialOpenedPlacement !== undefined && !arranged(initialOpenedPlacement)) initialOpenedPlacement = undefined;
    return;
  }
  const previousActive = tabs.find(tab => tab.clipId === focused[0]);
  const { byClip, byPlacement } = authoredClipUses();
  const definitions = authoredClipDefinitions();
  const ranks = new Map(focused.map((id, rank) => [id, rank]));
  const remapped = new Map<number, number>();
  const remaining = new Map<number, { tab: ClipSelection; rank: number }>();
  for (const tab of tabs) {
    // Occurrence edits can give a surviving placement a new definition. A tab
    // opened from Resources keeps its definition as placements come and go.
    const projected = tab.placement === null ? undefined : byPlacement.get(tab.placement);
    const survives = projected !== undefined || (tab.placement !== null && arranged(tab.placement));
    const item = (projected ?? (survives || tab.placement === null ? undefined : byClip.first(tab.clipId)))?.item;
    if (!item && !survives && !definitions.has(tab.clipId)) continue;
    const clipId = item?.clipId ?? tab.clipId;
    const placement = item?.id ?? (survives ? tab.placement : null);
    const nextTab = clipId === tab.clipId && placement === tab.placement ? tab : { clipId, placement };
    remapped.set(tab.clipId, nextTab.clipId);
    const rank = ranks.get(tab.clipId) ?? focused.length;
    const existing = remaining.get(nextTab.clipId);
    if (!existing || rank < existing.rank) {
      remaining.set(nextTab.clipId, { rank, tab: nextTab });
    }
  }
  const nextTabs = Array.from(remaining.values(), row => row.tab);
  if (tabs.length !== nextTabs.length || !tabs.every((tab, index) => tab === nextTabs[index])) {
    const next = [...new Set(focused.flatMap(id => {
      const clip = remapped.get(id);
      return clip === undefined ? [] : [clip];
    }))];
    setOpenedClipState({ tabs: nextTabs, focused: next });
    const placement = remaining.get(next[0])?.tab.placement ?? null;
    if (previousActive?.placement === selectedPlacementId() && placement !== selectedPlacementId()) {
      setSelectedClipPart(undefined);
      setSelectedPlacementId(placement);
    }
  }
}

function setPlacementSelection(id: number | null) {
  const use = id === null ? undefined : authoredClipUses().byPlacement.get(id);
  if (use) activateOpenedClip(use.item.clipId, use.item.id, false);
  else if (id !== null) selectUnprojectedPlacement(id);
  else batch(() => {
    initialOpenedPlacement = undefined;
    setOpenedClipState({ tabs: [], focused: [] });
    setSelectedClipPart(undefined);
    setSelectedPlacementId(null);
  });
}

function clipEditRefusal(hasDraft = hasClipDraft): string | null {
  if (clipMenuPending()) return i18n.t("project.waitForEdit");
  return hasDraft() ? i18n.t("project.finishDraft") : null;
}

function reserveHistoryStep() {
  if (documentDecisionActive()) return null;
  if (!authored()) return;
  const reason = clipEditRefusal();
  if (reason) {
    setError(reason);
    return null;
  }
  return holdProjectWrite("clip");
}

// Only an isolated output edit guarantees an identical performance with
// fresh event IDs. A revision number alone can belong to another project.
const outputOccurrences = new WeakMap<NonNullable<ProjectSnapshot["authored"]>, number>();
const [outputAutomationNotice, setOutputAutomationNotice] = createSignal<{
  generation: number; revision: number; placement: number; part: string; targets: string[];
}>();
function outputOccurrence(source: ProjectSnapshot["authored"]) {
  return source && outputOccurrences.get(source);
}

function outputAutomationLoss(placement?: number, part?: string) {
  const notice = outputAutomationNotice();
  if (notice && notice.generation === documentIdentity().generation && notice.revision === documentRevision() &&
    notice.placement === placement && notice.part === part) return notice.targets;
  return [];
}

async function editOutput(expected: number, request: api.OutputEdit, owner?: DraftReader, part?: string) {
  const generation = documentIdentity().generation;
  let notice: ReturnType<typeof outputAutomationNotice> = undefined;
  const committed = await scopedEdit(expected, async base => {
    const snapshot = await api.editOutput(base, request);
    if (request.scope === "occurrence") {
      associateEditAuthored(snapshot, authored => outputOccurrences.set(authored, request.placement_id));
      const targets = snapshot.warnings?.flatMap(warning => warning.code === "clip.preset_automation_lost" && warning.owner
        ? [warning.owner] : []) ?? [];
      if (part !== undefined && targets.length) notice = { generation, revision: snapshot.revision, placement: request.placement_id, part, targets };
    }
    return snapshot;
  }, owner);
  if (committed && notice) setOutputAutomationNotice(notice);
  return committed;
}

async function routeOptions(expected: number, request: api.RouteOptionsRequest) {
  const base = documentBase(expected);
  if (!base || expected !== documentRevision()) return;
  const generation = documentIdentity().generation;
  const options = await api.clipRouteOptions(base, request);
  const current = documentBase(documentRevision());
  if (!current || !options || generation !== documentIdentity().generation ||
    options.base.document_start !== current.document_start || options.base.revision !== current.revision ||
    options.base.content_epoch !== current.content_epoch || options.base.save_epoch !== current.save_epoch) return;
  return options;
}

/** Keep menu actions on the captured publication and inline names on the captured content. */
function captureLabelEdit() {
  const current = documentRequestOwner();
  const revision = documentRevision();
  const content = appliedContentEpoch();
  const saved = appliedSaveEpoch;
  const path = filePath();
  return async (edit: api.LabelEdit, owner?: DraftReader) => {
    if (!current() || content !== appliedContentEpoch() || path !== filePath() ||
        (!owner && saved !== appliedSaveEpoch)) return false;
    return scopedEdit(revision, base => api.clipLabel(base, edit), owner);
  };
}

function documentBase(expected: number): api.ClipBase | undefined {
  const contentEpoch = appliedContentEpoch();
  if (documentStart === undefined || contentEpoch === undefined) return undefined;
  return { document_start: documentStart, revision: expected,
    content_epoch: contentEpoch, save_epoch: appliedSaveEpoch };
}

function previewAuthored(selection: api.AuthoredPreviewSelection, origin: number, label: string) {
  const base = documentBase(documentRevision());
  if (!base || !authored() || documentLoadPending !== null || documentDecisionActive()) return;
  return startAuthoredPreview(selection, base, origin, label);
}

function authoredPreviewAction(selection: api.AuthoredPreviewSelection) {
  const base = documentBase(documentRevision());
  return base ? activeAuthoredPreview(selection, base) : null;
}

const [clipAuditionFocus, setFocusedClipAudition] = createSignal<{ owner: symbol; clipId: number; generation: number }>();
let auditionFocusUpdate = Promise.resolve();
let auditionFocusSequence = 0;

function setClipAuditionFocus(owner: symbol, clipId: number | null) {
  if (clipId === null && clipAuditionFocus()?.owner !== owner) return;
  const generation = documentIdentity().generation;
  setFocusedClipAudition(clipId === null ? undefined : { owner, clipId, generation });
  const sequence = ++auditionFocusSequence;
  // Send only the latest queued focus, and wait for the previous command to apply
  // so that clearing a closed editor cannot overtake a newly mounted one.
  auditionFocusUpdate = auditionFocusUpdate.then(async () => {
    if (sequence !== auditionFocusSequence || generation !== documentIdentity().generation) return;
    const base = replacementBase(documentRevision());
    if (base) await api.setClipAuditionFocus(clipId, base);
  }).catch(() => undefined);
}

function focusedClipPreview() {
  const focus = clipAuditionFocus();
  if (focus?.generation === documentIdentity().generation && !loadingDocument())
    return clipPreviewTarget(focus.clipId);
}

async function setClipTrackSolo(track: number, enabled: boolean) {
  if (clipSoloPending() || documentLoadPending !== null || documentDecisionActive() || !authored()) return;
  const base = documentBase(documentRevision());
  if (!base) return;
  const generation = documentIdentity().generation;
  setClipSoloPendingTrack(track);
  try {
    const tracks = await api.clipTrackSolo(base, track, enabled);
    if (generation === documentIdentity().generation && base.content_epoch === appliedContentEpoch())
      setClipSoloTracks(tracks);
  } catch (error) {
    if (generation === documentIdentity().generation)
      setError((error as { message?: string })?.message ?? String(error));
  } finally {
    if (generation === documentIdentity().generation) setClipSoloPendingTrack(null);
  }
}

function replacementBase(expected: number): api.ClipBase | undefined {
  const base = documentBase(expected);
  const workspace = workspaceEpoch();
  return base && workspace !== undefined ? { ...base, workspace_epoch: workspace } : base;
}

async function scopedEdit(expected: number, submit: (base: api.ClipBase) => Promise<EditReply>, owner?: DraftReader) {
  const base = documentBase(expected);
  return base ? placementEdit(expected, () => submit(base), owner) : false;
}

/** Recover a missed patch by reading the current publication. */
function resolveEditReply(reply: EditReply) {
  return expandClipReply(reply, replacementBase(documentRevision()), authored(), score(), dslSource()) ?? recoverEditReply(reply);
}

type ScorePublication = Pick<ProjectSnapshot,
  "document_start" | "revision" | "content_epoch" | "save_epoch" | "workspace_epoch">;

function scorePublication(): ScorePublication {
  return {
    document_start: documentStart, revision: appliedRevision, content_epoch: appliedContentEpoch(),
    save_epoch: appliedSaveEpoch, workspace_epoch: workspaceEpoch(),
  };
}

function scorePublicationAtLeast(candidate: ScorePublication, floor: ScorePublication) {
  const atLeast = (value: number | undefined, previous: number | undefined) =>
    value === undefined || previous === undefined || value >= previous;
  return (candidate.document_start === undefined || floor.document_start === undefined ||
      candidate.document_start === floor.document_start) &&
    // A rollback restores the pre-turn audio epoch at a newer revision.
    (candidate.revision > floor.revision ||
      (candidate.revision === floor.revision && atLeast(candidate.content_epoch, floor.content_epoch))) &&
    atLeast(candidate.save_epoch, floor.save_epoch) && atLeast(candidate.workspace_epoch, floor.workspace_epoch);
}

function sameEditContent(candidate: ScorePublication, expected: ScorePublication) {
  return candidate.document_start === expected.document_start && candidate.revision === expected.revision &&
    candidate.content_epoch === expected.content_epoch;
}

async function recoverEditReply(reply: EditReply) {
  const snapshot = await api.getProject();
  if (snapshot.transaction_id != null || snapshot.document_start !== reply.document_start ||
      !scorePublicationAtLeast(snapshot, reply) || !scorePublicationAtLeast(snapshot, scorePublication())) {
    throw new StaleScoreEditReply();
  }
  return snapshot;
}

/** A missed move can recover a later committed edit at the same destination. */
async function resolvePathEdit(reply: EditReply, path: string) {
  const snap = await resolveEditReply(reply);
  if (snap.transaction_id != null || snap.file_path !== path || !scorePublicationAtLeast(snap, reply) ||
      snap.document_start !== reply.document_start || snap.save_epoch !== reply.save_epoch) {
    throw new StaleScoreEditReply();
  }
  return snap;
}

export class StaleScoreEditReply extends Error {
  constructor() { super(i18n.t("dsl.stale")); }
}

/** Expand score command results before action code reads the affected tracks or presets. */
export function captureScoreEditReply() {
  const generation = documentIdentity().generation;
  const current = () => generation === documentIdentity().generation;
  const remember = (snapshot: ProjectSnapshot) => {
    scoreReplyGeneration.set(snapshot, generation);
    if (!snapshot.authored && (!scoreReplyBase || scorePublicationAtLeast(snapshot, scoreReplyBase))) {
      scoreReplyBase = snapshot;
    }
    return snapshot;
  };
  return (reply: EditReply): ProjectSnapshot | Promise<ProjectSnapshot> => {
    if (!current() || reply.transaction_id != null || !scorePublicationAtLeast(reply, scorePublication())) {
      throw new StaleScoreEditReply();
    }
    const plain = unpackEditReply(reply);
    if (plain && !plain.edit_patch) return remember(plain);
    // Some automation gestures adopt only the final snapshot. Their
    // intermediate replies still form a chain of exact native publications.
    const prior = scoreReplyBase;
    const base = prior?.document_start !== undefined && prior.content_epoch !== undefined && prior.save_epoch !== undefined
      ? { document_start: prior.document_start, revision: prior.revision, content_epoch: prior.content_epoch,
          save_epoch: prior.save_epoch, workspace_epoch: prior.workspace_epoch } : undefined;
    if (plain) {
      const expanded = (prior && base && !authored()
        ? expandClipReply(plain, base, undefined, prior.project, prior.dsl_source) : undefined) ??
        expandClipReply(plain, replacementBase(documentRevision()), authored(), score(), dslSource());
      if (expanded) return remember(expanded);
    }
    return recoverEditReply(reply).then(snapshot => {
      if (!current() || !scorePublicationAtLeast(snapshot, scorePublication())) throw new StaleScoreEditReply();
      remember(snapshot);
      if (sameEditContent(snapshot, reply)) return snapshot;
      // A newer committed publication can repair the view. Its contents cannot
      // serve as the original command's result or drive that command's selection.
      applyWithUndo(snapshot);
      throw new StaleScoreEditReply();
    });
  };
}

async function adoptClipEditReply(reply: EditReply, generation: number, origin?: SnapshotOrigin) {
  if (reply.transaction_id != null || generation !== documentIdentity().generation) return;
  try {
    const resolved = resolveEditReply(reply);
    const snapshot = resolved instanceof Promise ? await resolved : resolved;
    if (generation !== documentIdentity().generation ||
        (resolved instanceof Promise && !scorePublicationAtLeast(snapshot, scorePublication()))) return;
    const exact = sameEditContent(snapshot, reply);
    if (applyWithUndo(snapshot, exact ? origin : undefined) && exact) return snapshot;
  } catch (error) {
    if (!(error instanceof StaleScoreEditReply)) throw error;
  }
}

async function placementEdit(expected: number, submit: () => Promise<EditReply>, owner?: DraftReader) {
  if (dslDraft() || clipEditBlocked(owner)) return false;
  if (documentLoadPending !== null || documentDecisionActive() || expected !== documentRevision()) return false;
  const release = holdProjectWrite("clip");
  const generation = documentIdentity().generation;
  try {
    return !!await adoptClipEditReply(await submit(), generation, "placementEdit");
  } catch (error) {
    if (documentLoadPending !== null || generation !== documentIdentity().generation) return false;
    throw error;
  } finally { release(); }
}

async function applyDraft() {
  const draft = dslDraft();
  if (!draft) return;
  if (staleDraft() || documentLoadPending !== null) throw new Error(i18n.t("dsl.stale"));
  if (applyingDraft) return applyingDraft;
  const refusal = clipEditRefusal();
  if (refusal) throw new Error(refusal);
  const release = holdProjectWrite(authored() ? "clip" : undefined);
  try {
    applyingDraft = updateDsl(draft.source, draft.revision);
    await applyingDraft;
    // A successful parse can normalize the text. Never clear a newer edit.
    if (dslDraft() === draft) setDslDraft(null);
  } finally {
    applyingDraft = null;
    if (!staleDraft() && dslDraft()?.source === dslSource()) setDslDraft(null);
    release();
  }
}

async function updateDsl(source: string, expected = appliedRevision) {
  const generation = documentIdentity().generation;
  try {
    if (expected !== appliedRevision) throw new Error(i18n.t("dsl.stale"));
    const before = dslSource();
    const base = replacementBase(expected);
    const edit = base ? { base, source_units: before.length, edits: sourceSplices(before, source) } : source;
    const reply = authored() ? await api.updateClipSource(edit, expected) : await api.updateDsl(edit);
    if (!await adoptClipEditReply(reply, generation)) throw new Error(i18n.t("dsl.stale"));
  } catch (e) {
    if (generation === documentIdentity().generation) setError(String(e));
    throw e;
  }
}

/**
 * Rename a pattern in the AST. The backend moves the declaration and every clip
 * that references it in one edit, then regenerates the DSL text from the AST.
 */
async function renamePattern(oldName: string, newName: string): Promise<boolean> {
  const name = newName.trim();
  if (!name) {
    setError("A pattern name must not be empty");
    return false;
  }
  if (name === oldName) return true;
  try {
    const snap = await api.renamePattern(oldName, name);
    if (!applyWithUndo(snap)) return false;
    setSelectedPatternName(name);
    log.info("patterns", `Renamed "${oldName}" -> "${name}"`);
    return true;
  } catch (e) {
    setError(String(e));
    return false;
  }
}

async function addTrack(
  name: string,
  category: string,
  instrument: string,
  preset: string | null = null,
): Promise<number> {
  try {
    const snap = await api.addTrack(name, category, instrument, preset);
    if (!applyWithUndo(snap)) return -1;
    const idx = snap.project.tracks.length - 1;
    setSelectedTrackIndex(idx);
    return idx;
  } catch (e) { setError(String(e)); return -1; }
}

/** Add a plugin preset, its track and the assignment as one edit. */
async function addInstrumentTrack(
  presetName: string,
  source: string,
  plugin: string | null,
  program: number | null,
  trackName: string,
  category: string,
  instrument: string,
): Promise<number> {
  try {
    const snap = await api.addInstrumentTrack(presetName, source, plugin, program, trackName, category, instrument);
    if (!applyWithUndo(snap)) return -1;
    const idx = snap.project.tracks.length - 1;
    setSelectedTrackIndex(idx);
    return idx;
  } catch (e) { setError(String(e)); return -1; }
}

/** Duplicate a track; the backend also forks its preset in the same undo entry. */
async function duplicateTrack(trackIndex: number): Promise<number> {
  const track = project.tracks[trackIndex];
  if (!track) return -1;
  const name = uniqueName(track.name, project.tracks.map((t) => t.name));
  try {
    const snap = await api.duplicateTrack(trackIndex, name);
    if (!applyWithUndo(snap)) return -1;
    const idx = snap.project.tracks.length - 1;
    setSelectedTrackIndex(idx);
    return idx;
  } catch (e) { setError(String(e)); return -1; }
}

/** Save this track's patch as a new preset and point the track at it. */
async function saveTrackPresetAsNew(trackIndex: number): Promise<boolean> {
  try {
    const snap = await api.saveTrackPresetAsNew(trackIndex);
    applyWithUndo(snap);
    return true;
  } catch (e) { setError(String(e)); return false; }
}

function applyMidiImportSnapshot(snapshot: ProjectSnapshot, firstNewTrack: number | null) {
  if (!applyWithUndo(snapshot)) return;
  setSelectedPatternName(null);
  setEditorSelection(null);
  const rows = snapshot.authored?.project.tracks;
  if (firstNewTrack !== null) {
    const first = rows?.[firstNewTrack]?.placements[0];
    if (first) selectPlacement(first.id);
    else if (!rows && firstNewTrack < snapshot.project.tracks.length) setSelectedTrackIndex(firstNewTrack);
  }
  log.info("midi", `Project now has ${rows?.length ?? snapshot.project.tracks.length} tracks`);
}

/**
 * Keep every index-based track pick on the track it names after a removal: a
 * pick on the removed track falls to the neighbour that takes its place, a
 * pick after it shifts down, and a pick on an earlier track is unchanged.
 */
function reindexAfterRemoval(removed: number, selected: number | null, count: number): void {
  if (selected === null) return;
  setSelectedTrackIndex(
    selected === removed
      ? (count > 0 ? Math.min(removed, count - 1) : null)
      : selected > removed
        ? selected - 1
        : selected,
  );
}

async function removeTrack(trackIndex: number) {
  try {
    const snap = await api.removeTrack(trackIndex);
    // The snapshot clamps the pick before the removed row can be reindexed.
    const selected = selectedTrackIndex();
    if (!applyWithUndo(snap)) return;
    const count = snap.project.tracks.length;
    reindexAfterRemoval(trackIndex, selected, count);
    // A block or editor pick on the removed track names nothing now.
    setBlockSelection((picks) => picks.flatMap((pick) => {
      if (pick.trackIndex === trackIndex) return [];
      return pick.trackIndex > trackIndex ? [{ ...pick, trackIndex: pick.trackIndex - 1 }] : [pick];
    }));
    const editor = editorSelection();
    if (editor?.trackIndex === trackIndex) setEditorSelection(null);
    else if (editor && editor.trackIndex > trackIndex) {
      setEditorSelection({ ...editor, trackIndex: editor.trackIndex - 1 });
    }
  } catch (e) { setError(String(e)); }
}

async function renameTrack(trackIndex: number, newName: string) {
  if (documentDecisionActive()) return;
  const generation = documentIdentity().generation;
  const release = holdProjectWrite();
  try {
    const snap = await api.renameTrack(trackIndex, newName);
    if (generation === documentIdentity().generation) applyWithUndo(snap);
  } catch (e) {
    if (generation === documentIdentity().generation) setError(String(e));
  } finally { release(); }
}

async function extendPhraseRange(trackIndex: number, phraseIndex: number, endBar: number, endBeat: number, endSub: number) {
  try {
    const snap = await api.extendPhraseRange(trackIndex, phraseIndex, endBar, endBeat, endSub);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

/** Capture the document when editing starts, before blur or popover submit. */
function clockTarget() {
  return {
    generation: documentIdentity().generation, revision: documentRevision(), clips: !!authored(),
    document_start: documentStart, content_epoch: appliedContentEpoch(), save_epoch: appliedSaveEpoch,
  };
}

type ClockTarget = ReturnType<typeof clockTarget>;

function clockReadOnly(kind: api.ClockEdit["kind"]): string | null {
  if (!authored()) return null;
  if (dslDraft()) return i18n.t("toolbar.clockDraft");
  const refusal = clipEditRefusal();
  if (refusal) return refusal;
  if (documentStart === undefined || appliedContentEpoch() === undefined || projectLoading()) {
    return i18n.t("toolbar.clockStale");
  }
  const p = project.properties;
  const mapped = kind === "meter" ? p.time_sig_map?.[0]?.position.bar === 1
    : projectClock(p).tempoPointQuarters[0] === 0;
  return mapped ? i18n.t("toolbar.clockMapped") : null;
}

async function changeClock(edit: api.ClockEdit, target: ClockTarget) {
  const current = () => target.generation === documentIdentity().generation && documentLoadPending === null;
  const unchanged = () => target.revision === documentRevision() && target.clips === !!authored()
    && target.content_epoch === appliedContentEpoch() && target.save_epoch === appliedSaveEpoch
    && target.document_start === documentStart;
  if (!current() || documentDecisionActive()) return;
  if (!unchanged()) {
    setError(i18n.t("toolbar.clockStale"));
    return;
  }
  const reason = clockReadOnly(edit.kind);
  if (reason) { setError(reason); return; }
  const release = holdProjectWrite(target.clips ? "clip" : undefined);
  try {
    if (target.clips) {
      const { document_start, revision, content_epoch, save_epoch } = target;
      if (document_start === undefined || content_epoch === undefined) return;
      const reply = await api.clipClock({ document_start, revision, content_epoch, save_epoch, edit });
      await adoptClipEditReply(reply, target.generation, "clipClock");
      return;
    }
    const snap = edit.kind === "tempo" ? await api.setTempo(edit.tempo)
      : await api.setTimeSignature(edit.numerator, edit.denominator);
    if (target.generation === documentIdentity().generation) applyWithUndo(snap);
  } catch (error) {
    if (!current() || !unchanged()) return;
    if (!target.clips) { setError(String(error)); return; }
    const issue = error as { code?: string; message?: string } | null;
    setError(issue?.code === "mapped" ? i18n.t("toolbar.clockMapped")
      : issue?.code === "stale" ? i18n.t("toolbar.clockStale")
      : i18n.t("toolbar.clockRefused") + " " + (issue?.message ?? String(error)));
  } finally { release(); }
}

function setTempo(tempo: number, target = clockTarget()) {
  return changeClock({ kind: "tempo", tempo }, target);
}

function setTimeSignature(numerator: number, denominator: number, target = clockTarget()) {
  return changeClock({ kind: "meter", numerator, denominator }, target);
}

/** Persist a whole map as one undo entry; an empty map reverts to project BPM. */
async function setTempoMap(points: TempoPoint[]): Promise<boolean> {
  if (authored()) {
    try {
      return await scopedEdit(documentRevision(), base =>
        api.clipSetClockMap(base, { kind: "tempo_map", points }));
    } catch (e) {
      setError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e));
      return false;
    }
  }
  try {
    const snap = await api.setTempoMap(points);
    applyWithUndo(snap);
    return true;
  } catch (e) {
    setError(String(e));
    return false;
  }
}

async function setTimeSigMap(points: TimeSigPoint[]): Promise<boolean> {
  if (authored()) {
    try {
      return await scopedEdit(documentRevision(), base =>
        api.clipSetClockMap(base, { kind: "time_sig_map", points }));
    } catch (e) {
      setError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e));
      return false;
    }
  }
  try {
    const snap = await api.setTimeSigMap(points);
    applyWithUndo(snap);
    return true;
  } catch (e) {
    setError(String(e));
    return false;
  }
}

// ============================================================================
// Timeline markers
// ============================================================================

function markerNames(): Set<string> {
  const authoredMarkers = (authored()?.project as { markers?: { name: string }[] } | undefined)?.markers;
  return new Set((authoredMarkers ?? project.markers ?? []).map((marker) => marker.name));
}

/** `Marker 1`, `Marker 2`, … — the next name no marker holds yet. */
function nextMarkerName(): string {
  const taken = markerNames();
  let index = 1;
  while (taken.has(`Marker ${index}`)) index++;
  return `Marker ${index}`;
}

async function addMarker(name: string, position: BarBeat): Promise<boolean> {
  setMarkerBusy(true);
  setMarkerError(null);
  try {
    if (authored()) {
      return await scopedEdit(documentRevision(), base =>
        api.clipEditMarkers(base, { kind: "add", name, position }));
    }
    applyWithUndo(await api.addMarker(name, position));
    return true;
  } catch (e) {
    setMarkerError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e));
    return false;
  } finally {
    setMarkerBusy(false);
  }
}

/** Add a marker at the playhead, named so the undo history stays one entry. */
async function addMarkerAtPlayhead(): Promise<boolean> {
  const clock = createProjectClock(project.properties);
  const position = clock.barBeatAt(transport().position_beats);
  return addMarker(nextMarkerName(), position);
}

async function moveMarker(name: string, position: BarBeat): Promise<boolean> {
  setMarkerBusy(true);
  setMarkerError(null);
  try {
    if (authored()) {
      return await scopedEdit(documentRevision(), base =>
        api.clipEditMarkers(base, { kind: "move", name, position }));
    }
    applyWithUndo(await api.moveMarker(name, position));
    return true;
  } catch (e) {
    setMarkerError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e));
    return false;
  } finally {
    setMarkerBusy(false);
  }
}

async function renameMarker(name: string, newName: string): Promise<boolean> {
  setMarkerBusy(true);
  setMarkerError(null);
  try {
    if (authored()) {
      return await scopedEdit(documentRevision(), base =>
        api.clipEditMarkers(base, { kind: "rename", name, new_name: newName }));
    }
    applyWithUndo(await api.renameMarker(name, newName));
    return true;
  } catch (e) {
    setMarkerError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e));
    return false;
  } finally {
    setMarkerBusy(false);
  }
}

async function removeMarker(name: string): Promise<boolean> {
  setMarkerBusy(true);
  setMarkerError(null);
  try {
    if (authored()) {
      return await scopedEdit(documentRevision(), base =>
        api.clipEditMarkers(base, { kind: "remove", name }));
    }
    applyWithUndo(await api.removeMarker(name));
    return true;
  } catch (e) {
    setMarkerError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e));
    return false;
  } finally {
    setMarkerBusy(false);
  }
}

// ============================================================================
// Clip groups
// ============================================================================

/** The group a clip belongs to, or null. Membership is by clip identifier. */
function groupOfClip(trackIndex: number, clipIndex: number): ClipGroup | null {
  const id = project.tracks[trackIndex]?.clips[clipIndex]?.id;
  if (!id) return null;
  return (project.groups ?? []).find((group) => group.members.includes(id)) ?? null;
}

/** Every member of a group, in project order. */
function groupMembers(group: ClipGroup): { trackIndex: number; clipIndex: number }[] {
  const members: { trackIndex: number; clipIndex: number }[] = [];
  project.tracks.forEach((track, trackIndex) => {
    track.clips.forEach((clip, clipIndex) => {
      if (clip.id && group.members.includes(clip.id)) members.push({ trackIndex, clipIndex });
    });
  });
  return members;
}

async function groupClips(clips: api.ClipRefArg[]): Promise<boolean> {
  setGroupBusy(true);
  setGroupError(null);
  try {
    applyWithUndo(await api.groupClips(clips));
    return true;
  } catch (e) {
    const reason = String(e);
    setGroupError(reason);
    setError(i18n.t("clip.groupFailed", { reason }));
    return false;
  } finally {
    setGroupBusy(false);
  }
}

async function ungroupClips(clips: api.ClipRefArg[]): Promise<boolean> {
  setGroupBusy(true);
  setGroupError(null);
  try {
    applyWithUndo(await api.ungroupClips(clips));
    return true;
  } catch (e) {
    const reason = String(e);
    setGroupError(reason);
    setError(i18n.t("clip.ungroupFailed", { reason }));
    return false;
  } finally {
    setGroupBusy(false);
  }
}

/** Move a group by its anchor's delta; returns the refusal reason, or null. */
async function moveClipGroup(
  trackIndex: number,
  clipIndex: number,
  startBar: number,
  startBeat: number,
  startSub: number,
): Promise<string | null> {
  try {
    applyWithUndo(await api.moveClipGroup(trackIndex, clipIndex, startBar, startBeat, startSub));
    return null;
  } catch (e) {
    return String(e);
  }
}

async function setTrackPreset(trackIndex: number, presetName: string | null) {
  const seq = ++trackPresetSeq;
  try {
    const snap = await api.setTrackPreset(trackIndex, presetName);
    // A later change owns the project; this reply predates it.
    if (seq !== trackPresetSeq) return;
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function addPreset(
  name: string, source: string,
  opts?: { program?: number; plugin?: string; patch?: string; file?: string },
) {
  if (authored()) {
    try {
      await scopedEdit(documentRevision(), base => api.managePreset(base, {
        kind: "create",
        name,
        source,
        program: opts?.program,
        plugin: opts?.plugin,
        file: opts?.file,
      }));
    } catch (e) { setError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e)); }
    return;
  }
  try {
    const snap = await api.addPreset(name, source, opts);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function removePreset(name: string) {
  if (authored()) {
    const raw = (authored()?.project as { presets?: AuthoredPresetRaw[] } | undefined)?.presets?.find(p => p.name === name);
    if (raw?.id == null) return;
    try {
      await scopedEdit(documentRevision(), base => api.managePreset(base, { kind: "delete", preset_id: raw.id! }));
    } catch (e) { setError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e)); }
    return;
  }
  try {
    const snap = await api.removePreset(name);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function setPresetProgram(name: string, program: number) {
  if (authored()) {
    try {
      await scopedEdit(documentRevision(), base => api.editClipPreset(base, name, { kind: "set_program", program }));
    } catch (e) { setError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e)); }
    return;
  }
  try {
    const snap = await api.setPresetProgram(name, program);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

/** Admission and completion belong to one document, including pending loads. */
function documentRequestOwner(): () => boolean {
  const generation = documentIdentity().generation;
  const epoch = projectLoadEpoch;
  return () => documentLoadPending === null && projectLoadEpoch === epoch
    && documentIdentity().generation === generation;
}

/** A committed edit survives a failed Open even when its reply arrives after the refresh. */
function captureDocumentEdit() {
  const generation = documentIdentity().generation;
  return (snap: ProjectSnapshot) => generation === documentIdentity().generation && applyWithUndo(snap);
}

function parameterRequestOwner(): ParameterRequestOwner {
  const document = documentRequestOwner();
  const stamp = parameterTargetStamp();
  return captureParameterAdmission(stamp, () => document() && parameterTargetStamp() === stamp);
}

/**
 * Shared target-ownership guard for effect/device controls in both authored
 * clip mode and legacy score mode.
 */
function effectRequestOwner(isCurrent: () => boolean): ParameterRequestOwner {
  if (authored()) {
    const generation = documentIdentity().generation;
    const owns = () => Boolean(authored())
      && documentLoadPending === null
      && documentIdentity().generation === generation
      && isCurrent();
    return Object.assign(owns, {
      expectedStamp: null,
      requireStamp: () => { throw new Error(i18n.t("synth.ui.ownerChanged")); },
    });
  }
  return withParameterTarget(parameterRequestOwner(), isCurrent);
}

/** Parameter-only transactions retain the interaction's original admission. */
async function withParameterGesture<T>(owner: ParameterRequestOwner, token: api.UndoGestureToken | undefined,
  mutate: (token: api.UndoGestureToken) => Promise<T>): Promise<T> {
  if (!owner()) throw new Error(i18n.t("synth.ui.ownerChanged"));
  if (token !== undefined) return mutate(token);
  const opened = await api.beginParameterGesture("preset", owner.requireStamp());
  try {
    if (!owner()) throw new Error(i18n.t("synth.ui.ownerChanged"));
    return await mutate(opened);
  } finally { await api.endOwnedUndoGesture(opened); }
}

async function setPresetParam(name: string, paramName: string, paramValue: string | null, token?: api.UndoGestureToken): Promise<string | null> {
  if (authored()) {
    try {
      await scopedEdit(documentRevision(), base =>
        api.editClipPreset(base, name, { kind: "set_params", params: [[paramName, paramValue]] }));
      return null;
    } catch (e) {
      const message = typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e);
      setError(message);
      return message;
    }
  }
  const ownsRequest = parameterRequestOwner();
  if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
  try {
    const snap = await withParameterGesture(ownsRequest, token, opened => api.setPresetParamOwned(opened, name, paramName, paramValue));
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    applyWithUndo(snap);
    return null;
  } catch (e) {
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    const message = String(e);
    setError(message);
    return message;
  }
}

async function setPresetParams(name: string, params: [string, string | null][], replaceSynth = false, token?: api.UndoGestureToken): Promise<string | null> {
  if (authored()) {
    try {
      await scopedEdit(documentRevision(), base =>
        api.editClipPreset(base, name, { kind: "set_params", params, replace_synth: replaceSynth }));
      return null;
    } catch (e) {
      const message = typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e);
      setError(message);
      return message;
    }
  }
  const ownsRequest = parameterRequestOwner();
  if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
  try {
    const snap = await withParameterGesture(ownsRequest, token, opened => api.setPresetParamsOwned(opened, name, params, replaceSynth));
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    applyWithUndo(snap);
    return null;
  } catch (e) {
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    const message = String(e);
    setError(message);
    return message;
  }
}

/** Toggle one macro-learn route; the backend owns slot choice and the undo step. */
async function macroLearn(
  name: string,
  macroIndex: number,
  control: string,
  token?: api.UndoGestureToken,
): Promise<{ error: string | null; result: api.MacroLearnResult | null }> {
  if (authored()) {
    try {
      let learned: api.MacroLearnResult | null = null;
      await scopedEdit(documentRevision(), async base => {
        const res = await api.clipMacroLearn(base, name, macroIndex, control);
        learned = res.result;
        return res.reply;
      });
      return { error: null, result: learned };
    } catch (e) {
      const message = typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e);
      setError(message);
      return { error: message, result: null };
    }
  }
  const ownsRequest = parameterRequestOwner();
  if (!ownsRequest()) return { error: i18n.t("synth.ui.ownerChanged"), result: null };
  try {
    const response = await withParameterGesture(ownsRequest, token, opened => api.synthMacroLearnOwned(opened, name, macroIndex, control));
    if (!ownsRequest()) return { error: i18n.t("synth.ui.ownerChanged"), result: null };
    applyWithUndo(response.snapshot);
    return { error: null, result: response.result };
  } catch (e) {
    if (!ownsRequest()) return { error: i18n.t("synth.ui.ownerChanged"), result: null };
    const message = String(e);
    setError(message);
    return { error: message, result: null };
  }
}

let librarySeq = 0;

function applyLibraryListing(listing: LibraryListing | null | undefined, seq: number) {
  if (seq !== librarySeq || !listing || !Array.isArray(listing.patches)) return;
  setLibraryPatches(listing.patches);
  setLibraryWarnings(Array.isArray(listing.warnings) ? listing.warnings : []);
}

/** Re-read the user patch library; a corrupt file only shows up as a warning. */
async function refreshLibrary(): Promise<string | null> {
  const seq = ++librarySeq;
  try {
    applyLibraryListing(await api.listLibraryPatches(), seq);
    return null;
  } catch (e) {
    const message = String(e);
    setError(message);
    return message;
  }
}

/** Rename the selected project patch; references follow in the same undo step. */
async function renamePreset(name: string, newName: string): Promise<string | null> {
  if (authored()) {
    const raw = (authored()?.project as { presets?: AuthoredPresetRaw[] } | undefined)?.presets?.find(p => p.name === name);
    if (raw?.id == null) return "Preset not found";
    try {
      await scopedEdit(documentRevision(), base => api.managePreset(base, { kind: "rename", preset_id: raw.id!, name: newName }));
      return null;
    } catch (e) {
      const message = typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e);
      setError(message);
      return message;
    }
  }
  const ownsRequest = documentRequestOwner();
  if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
  const adopt = captureDocumentEdit();
  try {
    const snap = await api.renamePreset(name, newName);
    if (!adopt(snap)) return i18n.t("synth.ui.ownerChanged");
    return null;
  } catch (e) {
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    const message = String(e);
    setError(message);
    return message;
  }
}

/** Copy a patch and point its players at the copy, so edits stay independent. */
async function duplicatePreset(
  name: string,
  newName: string,
  reassign = true,
): Promise<string | null> {
  if (authored()) {
    const raw = (authored()?.project as { presets?: AuthoredPresetRaw[] } | undefined)?.presets?.find(p => p.name === name);
    if (raw?.id == null) return "Preset not found";
    try {
      await scopedEdit(documentRevision(), base => api.managePreset(base, { kind: "duplicate", preset_id: raw.id!, name: newName }));
      return null;
    } catch (e) {
      const message = typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e);
      setError(message);
      return message;
    }
  }
  const ownsRequest = documentRequestOwner();
  if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
  const adopt = captureDocumentEdit();
  try {
    const snap = await api.duplicatePreset(name, newName, reassign);
    if (!adopt(snap)) return i18n.t("synth.ui.ownerChanged");
    return null;
  } catch (e) {
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    const message = String(e);
    setError(message);
    return message;
  }
}

/** Monotonic seed so each GUI press explores a new direction. */
let nextRandomizeSeed = 1;

/** Replace a patch with a safety-bounded variation in one undo step. */
async function randomizePreset(name: string, token?: api.UndoGestureToken): Promise<string | null> {
  const seed = nextRandomizeSeed;
  if (authored()) {
    try {
      await scopedEdit(documentRevision(), base => api.editClipPreset(base, name, { kind: "randomize", seed }));
      nextRandomizeSeed += 1;
      return null;
    } catch (e) {
      const message = typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e);
      setError(message);
      return message;
    }
  }
  const ownsRequest = parameterRequestOwner();
  if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
  try {
    const snap = await withParameterGesture(ownsRequest, token, opened => api.randomizePresetOwned(opened, name, seed));
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    if (!applyWithUndo(snap)) return i18n.t("synth.ui.ownerChanged");
    nextRandomizeSeed += 1;
    return null;
  } catch (e) {
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    const message = String(e);
    setError(message);
    return message;
  }
}

/**
 * Replace the whole patch: parameters, effect chain, and the provenance label.
 * Loading A then B then A reproduces A's parameter set exactly.
 */
async function loadSynthPatch(
  name: string,
  patchLabel: string | null,
  params: [string, string | null][],
  effects: import("../types/project").Effect[] | undefined,
  token?: api.UndoGestureToken,
): Promise<string | null> {
  const seq = ++patchLoadSeq;
  if (authored()) {
    try {
      const fxInputs: api.AuthoredEffectInput[] | undefined = effects?.map(fx => ({
        effect_type: effectTypeToString(fx.effect_type),
        ...(fx.label ? { label: fx.label } : {}),
        bypass: fx.bypass ?? false,
        params: fx.params.map(([k, v]) => [k, paramValueToRawString(v)] as [string, string]),
      }));
      await scopedEdit(documentRevision(), base => api.editClipPreset(base, name, {
        kind: "set_params",
        params,
        replace_synth: true,
        ...(fxInputs ? { effects: fxInputs } : {}),
        patch_label: patchLabel,
      }));
      return null;
    } catch (e) {
      const message = typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e);
      setError(message);
      return message;
    }
  }
  const ownsRequest = parameterRequestOwner();
  if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
  try {
    const snap = await withParameterGesture(ownsRequest, token, opened => api.setPresetParamsOwned(opened, name, params, true, effects, patchLabel));
    // A later click owns the project; this reply predates it.
    if (seq !== patchLoadSeq) return null;
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    applyWithUndo(snap);
    return null;
  } catch (e) {
    if (!ownsRequest()) return i18n.t("synth.ui.ownerChanged");
    if (seq !== patchLoadSeq) return null;
    const message = String(e);
    setError(message);
    return message;
  }
}

/** Persist the current project patch into the user library. */
async function savePatchToLibrary(
  presetName: string,
  name: string,
  category: string | null,
  overwrite = true,
  tags: string[] = [],
): Promise<string | null> {
  const seq = ++librarySeq;
  try {
    applyLibraryListing(await api.savePatchToLibrary(presetName, name, category, tags, overwrite), seq);
    return null;
  } catch (e) {
    const message = String(e);
    setError(message);
    return message;
  }
}

async function removeLibraryPatch(name: string): Promise<string | null> {
  const seq = ++librarySeq;
  try {
    applyLibraryListing(await api.removeLibraryPatch(name), seq);
    return null;
  } catch (e) {
    const message = String(e);
    setError(message);
    return message;
  }
}

async function savePluginStateFile(name: string, path: string) {
  try {
    const snap = await api.savePluginStateFile(name, path);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function savePluginStateEmbedded(name: string) {
  try {
    const snap = await api.savePluginStateEmbedded(name);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function importFfpPreset(name: string, path: string) {
  try {
    const [snap, report] = await api.importFfpPreset(name, path);
    applyWithUndo(snap);
    return report;
  } catch (e) { setError(String(e)); return null; }
}

/** Connect a control input; returns the refusal text when the backend refuses. */
// Pattern property editing

/** A later pattern-preset write owns the project; an earlier reply predates it. */
let patternPresetSeq = 0;

/**
 * Give a pattern its own preset. Returns the failure text so the panel can
 * show it, and `null` when the write landed (or was superseded).
 */
async function setPatternPreset(patternName: string, presetName: string | null): Promise<string | null> {
  const seq = ++patternPresetSeq;
  try {
    const snap = await api.setPatternPreset(patternName, presetName);
    if (seq === patternPresetSeq) applyWithUndo(snap);
    return null;
  } catch (e) {
    const message = String(e);
    if (seq === patternPresetSeq) setError(message);
    return message;
  }
}

async function setPatternTranspose(patternName: string, transpose: number) {
  try {
    const snap = await api.setPatternTranspose(patternName, transpose);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function setPatternSwing(patternName: string, swing: number | null): Promise<string | null> {
  try {
    const snap = await api.setPatternSwing(patternName, swing);
    applyWithUndo(snap);
    return null;
  } catch (e) {
    const message = String(e);
    setError(message);
    return message;
  }
}

async function setProjectSwingSubdivision(subdivision: "8th" | "16th"): Promise<string | null> {
  try {
    const snap = await api.setProjectSwingSubdivision(subdivision);
    applyWithUndo(snap);
    return null;
  } catch (e) {
    const message = String(e);
    setError(message);
    return message;
  }
}

async function setPatternColor(patternName: string, color: string) {
  try {
    const snap = await api.setPatternColor(patternName, color);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

/** Declare a pattern's length; returns the failure so a panel can reset its field. */
async function setPatternBars(patternName: string, bars: number | null): Promise<string | null> {
  try {
    const snap = await api.setPatternBars(patternName, bars);
    applyWithUndo(snap);
    return null;
  } catch (e) {
    const message = String(e);
    setError(message);
    return message;
  }
}

/** Shorten a pattern and cut what it no longer covers, as one undo entry. */
async function trimPatternToBars(patternName: string, bars: number): Promise<string | null> {
  try {
    const snap = await api.trimPatternToBars(patternName, bars);
    applyWithUndo(snap);
    return null;
  } catch (e) {
    const message = String(e);
    setError(message);
    return message;
  }
}

async function addPattern(name: string, instrumentCategory: string, instrumentName: string, preset?: string) {
  try {
    const snap = await api.addPattern(name, instrumentCategory, instrumentName, preset);
    if (!applyWithUndo(snap)) return;
    setSelectedPatternName(name);
  } catch (e) { setError(String(e)); }
}

async function removePattern(patternName: string) {
  try {
    const snap = await api.removePattern(patternName);
    if (!applyWithUndo(snap)) return;
    if (selectedPatternName() === patternName) setSelectedPatternName(null);
  } catch (e) { setError(String(e)); }
}

async function addClip(
  trackIndex: number, patternName: string,
  startBar: number, startBeat: number, startSub: number,
  endBar: number, endBeat: number, endSub: number,
  offsetQuarters?: number, loopQuarters?: number,
) {
  try {
    const snap = await api.addClip(
      trackIndex, patternName,
      startBar, startBeat, startSub, endBar, endBeat, endSub,
      offsetQuarters, loopQuarters,
    );
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function removeClip(trackIndex: number, clipIndex: number) {
  try {
    const snap = await api.removeClip(trackIndex, clipIndex);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

/** Delete a multi-selection in one undo step; the backend applies it atomically. */
async function removeBlocks(blocks: TimelineBlockRef[]) {
  if (blocks.length === 0) return;
  try {
    const snap = await api.removeBlocks(blocks);
    if (!applyWithUndo(snap)) return;
    setBlockSelection([]);
    setEditorSelection(null);
  } catch (e) { setError(String(e)); }
}

async function moveClip(trackIndex: number, clipIndex: number, startBar: number, startBeat: number, startSub: number) {
  try {
    const snap = await api.moveClip(trackIndex, clipIndex, startBar, startBeat, startSub);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function moveClipToTrack(
  fromTrackIndex: number, clipIndex: number, toTrackIndex: number,
  startBar: number, startBeat: number, startSub: number,
) {
  try {
    const snap = await api.moveClipToTrack(
      fromTrackIndex, clipIndex, toTrackIndex, startBar, startBeat, startSub,
    );
    if (applyWithUndo(snap)) setSelectedTrackIndex(toTrackIndex);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function movePhrase(trackIndex: number, phraseIndex: number, startBar: number, startBeat: number, startSub: number) {
  try {
    const snap = await api.movePhrase(trackIndex, phraseIndex, startBar, startBeat, startSub);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function resizeClip(trackIndex: number, clipIndex: number, endBar: number, endBeat: number, endSub: number) {
  try {
    const snap = await api.resizeClip(trackIndex, clipIndex, endBar, endBeat, endSub);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function movePhraseToTrack(
  fromTrackIndex: number, phraseIndex: number, toTrackIndex: number,
  startBar: number, startBeat: number, startSub: number,
) {
  try {
    const snap = await api.movePhraseToTrack(
      fromTrackIndex, phraseIndex, toTrackIndex, startBar, startBeat, startSub,
    );
    if (applyWithUndo(snap)) setSelectedTrackIndex(toTrackIndex);
  } catch (e) { setError(String(e)); }
}

async function moveInlinePattern(trackIndex: number, patternIndex: number, startBar: number, startBeat: number, startSub: number) {
  try {
    const snap = await api.moveInlinePattern(trackIndex, patternIndex, startBar, startBeat, startSub);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function moveInlinePatternToTrack(
  fromTrackIndex: number, patternIndex: number, toTrackIndex: number,
  startBar: number, startBeat: number, startSub: number,
) {
  try {
    const snap = await api.moveInlinePatternToTrack(
      fromTrackIndex, patternIndex, toTrackIndex, startBar, startBeat, startSub,
    );
    if (applyWithUndo(snap)) setSelectedTrackIndex(toTrackIndex);
  } catch (e) { setError(String(e)); }
}

async function moveAudioClip(
  clipIndex: number, startBar: number, startBeat: number, startSub: number, track: string | null,
) {
  try {
    const snap = await api.moveAudioClip(clipIndex, startBar, startBeat, startSub, track);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function trimAudioClip(
  clipIndex: number,
  startBar: number, startBeat: number, startSub: number,
  endBar: number, endBeat: number, endSub: number, edge?: "start" | "end",
) {
  try {
    const snap = await api.trimAudioClip(
      clipIndex, startBar, startBeat, startSub, endBar, endBeat, endSub, edge,
    );
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function setPictureClock(clock: Parameters<typeof api.setPictureClock>[0], expectedRevision: number) {
  try {
    const generation = documentIdentity().generation;
    const snapshot = await api.setPictureClock(clock, expectedRevision);
    if (documentIdentity().generation === generation) applyWithUndo(snapshot);
    return null;
  } catch (error) {
    return String(error);
  }
}

async function setAudioClipPlayback(
  clipIndex: number, playback: api.AudioClipPlayback, expectedRevision = appliedRevision,
) {
  const adopt = captureDocumentEdit();
  try {
    adopt(await api.setAudioClipPlayback(clipIndex, playback, expectedRevision));
    return null;
  } catch (error) {
    return String(error);
  }
}

async function setAudioClipEnvelope(
  clipIndex: number, envelope: api.AudioClipEnvelope, expectedRevision = appliedRevision,
) {
  try {
    return applyWithUndo(await api.setAudioClipEnvelope(clipIndex, envelope, expectedRevision));
  } catch (error) {
    setError(String(error));
    return false;
  }
}

async function setAudioClipPlacement(
  index: number, placement: api.AudioClipPlacement, expectedRevision = appliedRevision,
) {
  try {
    return applyWithUndo(await api.setAudioClipPlacement(index, placement, expectedRevision));
  } catch (error) {
    setError(String(error));
    return false;
  }
}

async function setAudioClipOffset(clipIndex: number, offsetSeconds: number, expectedRevision: number) {
  try {
    applyWithUndo(await api.setAudioClipOffset(clipIndex, offsetSeconds, expectedRevision));
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function setPatternClipOffset(
  trackIndex: number, clipIndex: number, offsetQuarters: number,
) {
  try {
    applyWithUndo(await api.setPatternClipOffset(trackIndex, clipIndex, offsetQuarters));
  } catch (e) { setError(String(e)); }
}

async function setAudioClipLoop(clipIndex: number, loopSeconds: number | null, expectedRevision: number) {
  try {
    applyWithUndo(await api.setAudioClipLoop(clipIndex, loopSeconds, expectedRevision));
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function setPatternClipLoop(
  trackIndex: number, clipIndex: number, loopQuarters: number | null,
) {
  try {
    applyWithUndo(await api.setPatternClipLoop(trackIndex, clipIndex, loopQuarters));
  } catch (e) { setError(String(e)); }
}

async function splitAudioClip(clipIndex: number, atBar: number, atBeat: number, atSub: number) {
  try {
    const snap = await api.splitAudioClip(clipIndex, atBar, atBeat, atSub);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

/** Split a pattern clip in one edit; a refusal leaves the clip in place. */
async function splitClip(
  trackIndex: number, clipIndex: number,
  atBar: number, atBeat: number, atSub: number,
) {
  try {
    const snap = await api.splitClip(trackIndex, clipIndex, atBar, atBeat, atSub);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function removeAudioClip(clipIndex: number) {
  try {
    const snap = await api.removeAudioClip(clipIndex);
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); return String(e); }
  return null;
}

async function compAudioTakes(
  track: string,
  take: number,
  startBar: number, startBeat: number, startSub: number,
  endBar: number, endBeat: number, endSub: number,
) {
  try {
    const snap = await api.compAudioTakes(
      track, take, startBar, startBeat, startSub, endBar, endBeat, endSub,
    );
    applyWithUndo(snap);
  } catch (e) { setError(String(e)); }
}

async function setAudioTakeMute(track: string, take: number, muted: boolean) {
  try {
    applyWithUndo(await api.setAudioTakeMute(track, take, muted));
  } catch (e) { setError(String(e)); }
}

async function openSynthNoteOn(presetName: string, note: number) {
  try {
    const preset = authored()
      ? authoredPresetsToDefs(authored()).find(p => p.name === presetName)
      : project.presets.find(p => p.name === presetName);
    const isOpenSynth = preset?.plugin === "builtin.open_synth"
      || (preset?.source === "builtin" && preset.plugin == null);
    if (isOpenSynth) await playDryKey(presetName, note);
    else await api.openSynthNoteOn(presetName, note);
  } catch (e) { setError(String(e)); }
}

async function openSynthNoteOff(presetName: string, note: number) {
  try { await api.openSynthNoteOff(presetName, note); }
  catch (e) { setError(String(e)); }
}

async function beginPluginParamGesture(presetName: string, trackIndex: number, paramName: string) {
  try {
    await api.beginPluginParamGesture(presetName, trackIndex, paramName);
  } catch (e) {
    setError(String(e));
    throw e;
  }
}

async function updatePluginParamGesture(
  presetName: string,
  paramName: string,
  value: number,
  position: { bar: number; beat: number; subdivision: number },
) {
  try {
    applySnapshot(await api.updatePluginParamGesture(presetName, paramName, value, position));
  } catch (e) {
    setError(String(e));
    throw e;
  }
}

async function endPluginParamGesture(presetName: string, paramName: string) {
  try {
    applyWithUndo(await api.endPluginParamGesture(presetName, paramName));
  } catch (e) {
    setError(String(e));
    throw e;
  }
}

/**
 * Render the mix or the stem set with the dialog's choices. The failure reaches
 * the caller, because the dialog owns the failure text and the retry.
 */
async function renderAudio(request: RenderAudioRequest): Promise<RenderAudioResult> {
  setRendering(true);
  try {
    return await api.renderAudio(request);
  } finally {
    setRendering(false);
  }
}

/** Write the dialog's choices into the project's `export:` block. */
async function setExportSettings(settings: ExportSettings) {
  if (authored()) {
    const applied = await scopedEdit(documentRevision(), base => api.clipSetExportSettings(base, settings));
    if (!applied) throw new Error(i18n.t("dsl.stale"));
    return;
  }
  applyWithUndo(await api.setExportSettings(settings));
}

// ============================================================================
// Derived state
// ============================================================================

const { selectedTrack, selectedPattern } = initialize(() => ({
  selectedTrack: createMemo<Track | null>(() => {
    const idx = selectedTrackIndex();
    if (idx === null) return null;
    return project.tracks[idx] ?? null;
  }),
  selectedPattern: createMemo(() => {
    const name = selectedPatternName();
    if (!name) return null;
    // Check top-level patterns first
    const p = project.patterns.find((pd) => pd.name === name);
    if (p) return p;
    // Also check inline_patterns on all tracks
    for (const track of project.tracks) {
      const ip = track.inline_patterns.find((pd) => pd.name === name);
      if (ip) return ip;
    }
    return null;
  }),
}));

// ============================================================================
// Export
// ============================================================================

export const store = {
  // State
  project,
  authored,
  authoredRows,
  authoredClipUses,
  authoredClipDefinitions,
  documentRevision,
  dslSource,
  dslDraft,
  staleDraft,
  editDraft,
  applyDraft,
  filePath,
  documentIdentity,
  parameterRequestOwner,
  effectRequestOwner,
  parameterTargetStamp,
  get documentLoadPending() { return loadingDocument(); },
  get projectRevision() { return appliedRevision; },
  buildFloor,
  dirty,
  loading,
  rendering,
  playbackLoading,
  audition,
  auditionActive,
  auditionKind,
  abPair,
  abBusy,
  abError,
  error,
  assumedVersion,
  transport,
  smoothPositionBeats,
  previewCursorBeats,
  scrubPosition,
  setScrubPosition,
  cursorActive,
  undoState,
  historyView,
  historyNotice,
  selectedTrackIndex,
  selectedTrack,
  selectedPresetName,
  presetFocusRequest,
  focusPresetInEditor,
  consumePresetFocus,
  selectedPlacementId,
  recentClipUses,
  preferredClipUse,
  clipPreviewTarget,
  focusedClipPreview,
  setClipAuditionFocus,
  openedClips,
  activeOpenedClip,
  selectedClipPart,
  selectedPatternName,
  selectedPattern,
  editorSelection,
  blockSelection,
  clipClipboard,
  setClipClipboard,
  activePanel,

  // Actions
  editPerformanceEvent: async (...args: Parameters<typeof api.editPerformanceEvent>) => {
    applyWithUndo(await api.editPerformanceEvent(...args));
  },
  ...createMixerActions(
    project,
    applyWithUndo,
    setError,
    parameterRequestOwner,
    submit => scopedEdit(documentRevision(), submit),
    () => !!authored(),
  ),
  manageClipBus: async (action: api.ClipBusAction) => {
    try {
      return await scopedEdit(documentRevision(), base => api.manageClipBus(base, action));
    } catch (e) {
      setError(typeof e === "object" && e && "message" in e ? String((e as { message: unknown }).message) : String(e));
      return false;
    }
  },
  ...createNotesActions(applyWithUndo, setError),
  initProject,
  initStartupProject,
  newProjectAt,
  movePlacement,
  trimPlacement,
  makePlacementUnique,
  splitPlacement,
  duplicatePlacement,
  scopedEdit,
  clipMenuPending,
  clipEditBlocked,
  outputOccurrence,
  editOutput,
  outputAutomationLoss,
  documentBase,
  routeOptions,
  captureLabelEdit,
  moveProject,
  moveBase: captureDocumentBase,
  captureDocumentBase,
  setProjectName,
  openFile,
  saveFile,
  saveAsFile,
  unsavedPrompt: () => unsavedPrompt()?.answer ?? null,
  unsavedBusy,
  canSaveAlongsideDrafts,
  hasPendingInput: hasDocumentDraft,
  documentDecisionActive,
  cleanAuthorityActive,
  documentDecisionPending,
  beginDocumentDecision,
  captureDocumentAuthority: captureDecisionBase,
  addSample,
  confirmDiscardChanges,
  answerUnsavedPrompt,
  saveForUnsavedPrompt,
  discardUnsaved,
  updateDsl,
  renamePattern,
  applyAiSnapshot: applyWithUndo,
  /**
   * Publish a document that already came from the backend, without touching
   * history: a preview side swap records no undo entry, and the accept command
   * has already written its own.
   */
  applyPreviewSnapshot: applySnapshot,
  applyExternalSnapshot,
  applyAgentEditReply,
  acceptsTerminalEdit: (revision: number) => documentLoadPending === null
    && appliedRevision === revision && !documentDecisionPending()
    && !dslDraft() && !hasTerminalDraft(),
  /** Repaint the history after the preview's accept wrote its one entry. */
  refreshPreviewHistory: refreshUndoState,
  applyImportedAudioSnapshot: applyWithUndo,
  sampleAddTrack: () => authored()
    ? authoredRows().find(row => row.placements.some(placement => placement.id === selectedPlacementId()))?.name ?? null
    : selectedTrack()?.name ?? null,
  undo,
  redo,
  restoreUndoLevel,
  refreshHistory,
  refreshAfterPrune,
  refreshUndoState,
  loadOlderHistory,
  watchHistory,
  clearUndoHistory,
  addTrack,
  addInstrumentTrack,
  duplicateTrack,
  removeTrack,
  applyMidiImportSnapshot,
  renameTrack,
  extendPhraseRange,
  clockReadOnly,
  clockTarget,
  setTempo,
  setTempoMap,
  setPictureClock,
  setTimeSigMap,
  setTimeSignature,
  setTrackPreset,
  saveTrackPresetAsNew,
  addPreset,
  removePreset,
  setPresetProgram,
  setPresetParam,
  setPresetParams,
  macroLearn,
  renamePreset,
  duplicatePreset,
  randomizePreset,
  loadSynthPatch,
  refreshLibrary,
  savePatchToLibrary,
  removeLibraryPatch,
  libraryPatches,
  libraryWarnings,
  savePluginStateFile,
  savePluginStateEmbedded,
  importFfpPreset,
  setPatternPreset,
  setPatternTranspose,
  setPatternSwing,
  setProjectSwingSubdivision,
  setPatternColor,
  setPatternBars,
  trimPatternToBars,
  addPattern,
  removePattern,
  addClip,
  removeClip,
  splitClip,
  removeBlocks,
  moveClip,
  moveClipToTrack,
  resizeClip,
  movePhrase,
  movePhraseToTrack,
  moveInlinePattern,
  moveInlinePatternToTrack,
  moveAudioClip,
  trimAudioClip,
  setAudioClipEnvelope,
  setAudioClipPlayback,
  setAudioClipOffset,
  setAudioClipPlacement,
  setPatternClipOffset,
  setAudioClipLoop,
  setPatternClipLoop,
  splitAudioClip,
  removeAudioClip,
  compAudioTakes,
  setAudioTakeMute,
  auditionTake,
  takeSolo,
  previewPreset,
  auditionFactoryPatch,
  compareFactoryPatches,
  switchAb,
  clearAbPair,
  previewPattern,
  stopAudition,
  previewDrumPad,
  previewMarketSample,
  stopMarketSample,
  marketSampleAction,
  previewLocalSample,
  stopLocalSample,
  localSampleAction,
  openSynthNoteOn,
  openSynthNoteOff,
  beginPluginParamGesture,
  updatePluginParamGesture,
  endPluginParamGesture,
  previewTrack,
  previewTrackIndex,
  toggleTrackPreview,
  toggleAudition,
  playbackPlaying,
  auditionPositionSeconds,
  auditionLocalBeats,
  auditionStartBeats,
  auditionArrangementBeats,
  auditionAction,
  previewBlock,
  previewAuthored,
  authoredPreviewAction,
  authoredSelection,
  clipSoloTracks,
  clipSoloPending,
  clipSoloPendingTrack,
  setClipTrackSolo,
  play,
  pause,
  stop,
  seek,
  adoptTransport,
  startTransportPoll,
  seekToMarker,
  setLoopRegion,
  toggleLoop,
  clearLoopRegion,
  loop,
  loopRegion,
  loopPending,
  loopError,
  punch,
  punchRegion,
  punchPending,
  punchError,
  adoptPunch,
  setPunchRegion,
  addMarker,
  addMarkerAtPlayhead,
  moveMarker,
  renameMarker,
  removeMarker,
  markerBusy,
  markerError,
  groupClips,
  ungroupClips,
  groupOfClip,
  groupMembers,
  moveClipGroup,
  groupBusy,
  groupError,
  applyTakeSnapshot,
  togglePlayPause,
  renderAudio,
  setExportSettings,
  restoreFromRecovery,
  setSelectedTrackIndex,
  setSelectedPlacementId: setPlacementSelection,
  canSelectPlacement,
  selectPlacement,
  openClipDefinition,
  initializeOpenedClips,
  focusOpenedClip,
  closeOpenedClip,
  setSelectedClipPart,
  consumeClipPartReveal,
  setSelectedPresetName,
  setSelectedPatternName,
  setEditorSelection,
  setBlockSelection,
  setActivePanel,
  setError,
};
