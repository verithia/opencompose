import { createSignal } from "solid-js";
import { clipCreate, localSampleAdd, type ClipCreateOutcome, type ClipCreateSource } from "./api";
import { dialogOpen } from "./dialog";
import { terminalEditing } from "./externalProjectChanges";
import { gridDivision, snappedQuarterText } from "./grid";
import { i18n } from "./i18n";
import { panelStore } from "./panels";
import { store } from "./project";

export type ClipResource = { label: string; duration?: number } & (
  { kind: "clip"; clipId: number } | { kind: "sample"; path: string }
);

interface PlacementTarget { trackId?: number | null; start: string }

const [drag, setDrag] = createSignal<{ resource: ClipResource; current: () => boolean }>();
const [newClip, setNewClip] = createSignal<{ target: PlacementTarget; current: () => boolean }>();
const [recentSamples, setRecentSamples] = createSignal<readonly string[]>([]);
const [providerSearch, setProviderSearch] = createSignal<{ provider: string; from?: HTMLElement }>();
let defaultedDocument: number | undefined;
// A local import copies the file into project media. Remember its catalogue
// path only while this project is open, using the committed placement.
let importedFor: { generation: number; filePath: string | null; sources: Map<string, string> } | undefined;
const SAMPLE_RECENT_LIMIT = 64;

export function initializeResources(generation: number) {
  // The dock can remount during a document's lifetime. Keep its manual fold.
  if (generation === defaultedDocument) return;
  defaultedDocument = generation;
  const project = store.authored()?.project;
  if (project && store.authoredClipDefinitions().size === 0 &&
      project.tracks.every(track => track.placements.length === 0)) panelStore.openResources();
}

export const newClipRequest = newClip;
export const closeNewClip = () => setNewClip(undefined);
export const recentResourceSamples = recentSamples;
export const providerSearchRequest = providerSearch;
/** Every surface that places a local file reports it here, so one list ranks it. */
export function rememberSampleUse(path: string, placementId?: number | null) {
  setRecentSamples(recent => recent[0] === path ? recent
    : [path, ...recent.filter(item => item !== path)].slice(0, SAMPLE_RECENT_LIMIT));
  const placed = placementId == null ? undefined : store.authoredClipUses().byPlacement.get(placementId)?.item;
  if (placed?.kind !== "sample" || !placed.file) return;
  const { file } = placed;
  const generation = store.documentIdentity().generation, filePath = store.filePath();
  if (!importedFor || importedFor.generation !== generation || importedFor.filePath !== filePath) {
    importedFor = { generation, filePath, sources: new Map() };
  }
  const { sources } = importedFor;
  sources.delete(file);
  sources.set(file, path);
  if (sources.size > SAMPLE_RECENT_LIMIT) sources.delete(sources.keys().next().value!);
}
/** Hand one provider to the sample browser, which owns market search. */
export const openProviderSearch = (provider: string, from?: HTMLElement) => setProviderSearch({ provider, from });
export const closeProviderSearch = () => setProviderSearch(undefined);
export const endResourceDrag = () => setDrag(undefined);

export function captureResourceDocument() {
  const stamp = store.clockTarget();
  return () => {
    const now = store.clockTarget();
    return !store.documentLoadPending && now.generation === stamp.generation && now.revision === stamp.revision
      && now.content_epoch === stamp.content_epoch && now.save_epoch === stamp.save_epoch;
  };
}

export const resourcesBlocked = () => !store.authored() || store.documentLoadPending || store.loading()
  || store.documentDecisionActive() || !!store.dslDraft() || store.clipEditBlocked() || terminalEditing();

export function resourceDrag(): ClipResource | undefined {
  const active = drag();
  return active?.current() && !resourcesBlocked() ? active.resource : undefined;
}

export function dragResource(event: DragEvent, resource: ClipResource) {
  if (!event.dataTransfer || resourcesBlocked()) {
    event.preventDefault();
    return;
  }
  event.dataTransfer.effectAllowed = "copy";
  event.dataTransfer.setData("application/x-opencompose-resource", resource.kind);
  setDrag({ resource, current: captureResourceDocument() });
}

export function defaultResourceTarget(): PlacementTarget {
  const trackId = store.authoredClipUses().byPlacement.get(store.selectedPlacementId() ?? -1)?.row.id
    ?? store.authoredRows()[store.selectedTrackIndex() ?? 0]?.id ?? null;
  return { trackId, start: snappedQuarterText(store.smoothPositionBeats(), gridDivision()) };
}

export function openNewClip(target: Partial<PlacementTarget> = {}) {
  if (resourcesBlocked() || dialogOpen()) return;
  setNewClip({ target: { ...defaultResourceTarget(), ...target }, current: captureResourceDocument() });
}

export function openResourceClip(clipId: number) {
  if (resourcesBlocked()) return;
  if (store.authoredClipDefinitions().has(clipId)) {
    if (store.openClipDefinition(clipId)) revealClipEditor();
    return;
  }
  const placement = store.preferredClipUse(clipId);
  if (placement) showClipEditor(placement.item.id);
}

export function showClipEditor(id: number) {
  if (!store.selectPlacement(id)) return false;
  revealClipEditor();
  return true;
}

function revealClipEditor() {
  const floating = panelStore.getFloating("clips");
  if (floating) {
    if (floating.minimized) panelStore.toggleMinimize("clips");
    panelStore.bringToFront("clips");
  } else panelStore.openBottom("clips");
  const editor = document.querySelector<HTMLElement>(".clip-editor");
  editor?.dispatchEvent(new CustomEvent("oc:show-clip-roll"));
  editor?.focus({ preventScroll: true });
}

export async function createResourceClip(source: ClipCreateSource, target: PlacementTarget) {
  if (resourcesBlocked()) return false;
  const definition = source.kind === "reuse" ? store.authoredClipDefinitions().get(source.clip_id) : undefined;
  const sample = definition?.kind === "sample" && definition.file;
  const imports = importedFor;
  const original = sample && imports?.generation === store.documentIdentity().generation &&
    imports.filePath === store.filePath() ? imports.sources.get(sample) : undefined;
  let outcome: ClipCreateOutcome | undefined;
  const applied = await store.scopedEdit(store.documentRevision(), async base => {
    outcome = await clipCreate({ base, source, track_id: target.trackId, start: target.start });
    return outcome.snapshot;
  });
  if (!applied || !outcome) return false;
  if (original && imports?.generation === store.documentIdentity().generation && imports.filePath === store.filePath()
      && outcome.placement_id !== null) rememberSampleUse(original, outcome.placement_id);
  if (outcome.placement_id !== null) showClipEditor(outcome.placement_id);
  return true;
}

export async function importResourceSample(path: string, target: PlacementTarget, current = () => true) {
  if (resourcesBlocked() || !current()) return false;
  const result = await store.addSample(
    base => localSampleAdd(path, null, base, { track_id: target.trackId, start: target.start }), current,
  );
  if (!result) return false;
  rememberSampleUse(path, result.placement_id);
  // Track names need not be unique, so only the committed placement ID is trusted.
  if (result.placement_id != null) showClipEditor(result.placement_id);
  return true;
}

export async function placeResource(resource: ClipResource, target: PlacementTarget) {
  const generation = store.documentIdentity().generation;
  const current = () => !store.documentLoadPending && store.documentIdentity().generation === generation;
  try {
    if (resource.kind === "sample") return await importResourceSample(resource.path, target, current);
    return await createResourceClip({ kind: "reuse", clip_id: resource.clipId }, target);
  } catch (error) {
    if (current()) store.setError(i18n.t("resources.placeFailed", { message: String(error) }));
    return false;
  }
}
