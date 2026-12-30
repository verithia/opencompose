import { createRulerScrub } from "../utils/rulerScrub";
import { createPlayheadFollow, recordingScale } from "../utils/playheadFollow";
import { musicalGrid } from "../utils/musicalGrid";
import { focusAfterZoom, focusEditorSelection } from "../utils/editorFocus";
import { For, Show, batch, createEffect, createMemo, createRenderEffect, createSelector, createSignal, mapArray, on, onCleanup, onMount, untrack, type JSX } from "solid-js";
import { Portal } from "solid-js/web";
import { createStore } from "solid-js/store";
import { peaksMissing } from "../stores/audioPeaks";
import { store } from "../stores/project";
import { clipCreate, type ClipCreateSource } from "../stores/api";
import { endResourceDrag, openNewClip, placeResource, resourceDrag, showClipEditor } from "../stores/clipResources";
import { terminalEditing } from "../stores/externalProjectChanges";
import { type DraftReader, holdDocumentWrite, useDocumentDraft } from "../stores/documentAdmission";
import { panelStore } from "../stores/panels";
import { registerCommand } from "../stores/commands";
import { beginBlockGesture, endBlockGesture, isSecondaryClick } from "../stores/gesture";
import { gridDivision, GRID_OPTIONS, gridOptionLabel, setGridDivision, snappedQuarterText, snapQuarterToGrid } from "../stores/grid";
import { i18n } from "../stores/i18n";
import { createPlacementSelection, timelineEditError } from "./PlacementSelection";
import { createClipSections } from "./ClipSections";
import { RulerRanges, createRulerMarkers } from "./TimelineRuler";
import { clipPosition, rowInk, type ClipRow, type ClipRowPlacement } from "../utils/clipRows";
import { projectClock } from "../utils/projectClock";
import { beginPointerDrag } from "../utils/pointerDrag";
import { createTimelineViewport } from "../utils/timelineViewport";
import { ClipSpanIndex } from "../utils/clipSpanIndex";
import { changedSlots } from "../utils/retainedSlots";
import { clipInfo, instrumentCount, positionLabel } from "../utils/clipInfo";
import { TextPromptDialog } from "./TextPromptDialog";
import { TempoLane, TempoLaneHeader } from "./TempoLane";
import { createInstrumentPicker } from "./InstrumentPicker";
import { ClipThumbnail, type AutomationSeam } from "./ClipThumbnail";
import { InlineTimelineName, labelActions, type RenameTarget } from "./TimelineLabels";
import { isContextMenuOpen, openContextMenu, type ContextMenuItem } from "./ContextMenu";
import { useTooltip } from "./Tooltip";
import "./ClipTimeline.css";

const t = i18n.t;
const px = (n: number) => n + "px";
const caption = (p: ClipRowPlacement, width: number) => {
  if (p.kind !== "automation" || !p.target) {
    // Preserve the distinguishing number when adjacent numbered clips have
    // only enough room for the same truncated prefix.
    const name = p.label;
    if (width < 32) {
      const suffix = name.match(/(\d+)$/u)?.[1];
      return (suffix ?? Array.from(name)[0] ?? "").slice(-Math.max(1, Math.floor((width - 4) / 6)));
    }
    if (width >= name.length * 6 + 8) return name;
    const sequence = name.match(/^(.+?)\s+(#?\d+)(?:\s+·\s+.+)?$/u);
    if (!sequence) return name;
    const [, prefix, number] = sequence;
    const short = prefix + " " + number;
    return width >= short.length * 6 + 8 ? short : Array.from(prefix)[0] + " " + number;
  }
  const path = p.target.split(".");
  const parameter = path.pop()!.replace(/^"(.+)"#\d+$/, "$1");
  const effect = path.at(-1)?.match(/^fx\(([^)]+)\)$/)?.[1];
  return effect ? effect + " · " + parameter : parameter;
};
const sameItems = <T,>(a: readonly T[], b: readonly T[]) => a.length === b.length && a.every((item, i) => item === b[i]);

function placementLayout(placements: readonly ClipRowPlacement[]) {
  // CSS groups the paint layers by kind and mute. Within each layer shorter
  // placements paint above longer ones so they can still be reached.
  const ordered = [...placements].sort((a, b) => (b.end - b.start) - (a.end - a.start));
  const ids = ordered.map(p => p.id);
  return {
    ids,
    spans: new ClipSpanIndex(ordered),
    positions: new Map(ids.map((id, index) => [id, index])),
    end: ordered.reduce((end, p) => Math.max(end, p.end), 0),
  };
}

type RowLayout = { placements: ClipRowPlacement[]; layout: ReturnType<typeof placementLayout> };
type PlacementPreview = { row: number; start: number; duration: number };

function samePreview(a?: PlacementPreview, b?: PlacementPreview) {
  return a === b || (!!a && !!b && a.row === b.row && a.start === b.start && a.duration === b.duration);
}

function sameSpans(a: readonly ClipRowPlacement[], b: readonly ClipRowPlacement[]) {
  if (a === b) return true;
  const same = (i: number) => {
    const p = a[i], next = b[i];
    return p.id === next.id && p.start === next.start && p.end === next.end;
  };
  const slots = changedSlots(a, b);
  return slots ? slots.every(same) : a.length === b.length && a.every((_, i) => same(i));
}

function sameThumbnail(a: ClipRowPlacement, b: ClipRowPlacement) {
  return a.data === b.data && a.kind === b.kind && a.file === b.file && a.pass === b.pass &&
    a.offset === b.offset && a.offsetSeconds === b.offsetSeconds && a.stereoOffset === b.stereoOffset && a.start === b.start && a.end === b.end;
}

// A keyed For may detach and reinsert a retained button as siblings enter
// on both sides, dropping keyboard focus and pointer capture. The row's paint
// order is immutable for a snapshot, so only newly mounted nodes need inserting.
function PlacementButtons(props: {
  placements: readonly number[];
  width: number;
  children: (id: number, host: HTMLDivElement) => JSX.Element;
}) {
  // Clip percentages are relative to the musical span, independent of the
  // remaining viewport space or the end playhead's trailing wing.
  const host = <div class="clip-placements" style={{ width: px(props.width) }} /> as HTMLDivElement;
  const buttons = mapArray(() => props.placements, p => {
    const button = props.children(p, host) as HTMLButtonElement;
    onCleanup(() => button.remove());
    return button;
  });
  createRenderEffect(() => {
    const next = buttons();
    let cursor = host.firstChild;
    for (const button of next) {
      if (button === cursor) cursor = cursor.nextSibling;
      else host.insertBefore(button, cursor);
    }
  });
  return host;
}

/** The editable timeline only takes identities and grouping from the authored
 * document. A change in synth allocation must never add a UI row. */
export function ClipTimeline(props: { cursorLayer?: HTMLElement; recordingSeconds?: number } = {}) {
  const picker = createInstrumentPicker(showClipEditor);
  let tabOpener: HTMLElement | undefined;
  let viewport!: HTMLDivElement;
  let gutter!: HTMLDivElement;
  const headerHeight = () => gutter.offsetHeight + form.height();
  let ruler!: HTMLDivElement;
  const visibility = createTimelineViewport(() => viewport, !!props.recordingSeconds);
  const clock = createMemo(() => projectClock(store.project.properties));
  const rows = store.authoredRows;
  const rowIds = createMemo(() => rows().map(row => row.id), [], { equals: sameItems });
  const layouts = createMemo((previous: Map<number, RowLayout>) => {
    const next = new Map<number, RowLayout>();
    for (const { id, placements } of rows()) {
      const old = previous.get(id);
      const layout = old && sameSpans(old.placements, placements) ? old.layout : placementLayout(placements);
      next.set(id, { placements, layout });
    }
    return next;
  }, new Map());
  const isolatedTracks = createMemo(() => new Set(store.clipSoloTracks()));
  const hasIsolation = createMemo(() => isolatedTracks().size > 0);
  const isIsolated = createSelector(isolatedTracks, (track: number, tracks) => tracks.has(track));
  const dormant = createMemo(() => new Set(store.authored()?.dormant_hosted_automation));
  const isDormant = createSelector(dormant, (id: number, ids) => ids.has(id));
  const recordingEnd = createMemo(() => props.recordingSeconds ? clock().quarterAtSeconds(props.recordingSeconds) : 0);
  const form = createClipSections({ clock, takeFocus: () => selection.clear(), blocked: () => blocked(), scale: () => scale(), bounds: () => bounds(), at: x => at(x) });
  const authoredMarkers = createMemo(() => {
    const raw = (store.authored()?.project as { markers?: import("../types/project").Marker[] } | undefined)?.markers;
    return raw ?? store.project.markers ?? [];
  });
  const markerEnd = createMemo(() => authoredMarkers().reduce(
    (q, marker) => Math.max(q, clipPosition(marker.position, clock()) + 1), 0,
  ));
  const total = createMemo(() => {
    if (recordingEnd() > 0) return recordingEnd();
    let end = Math.max(16, form.end(), markerEnd());
    for (const { layout } of layouts().values()) end = Math.max(end, layout.end);
    return end;
  });
  const [available, setAvailable] = createSignal(1024);
  const [customZoom, setCustomZoom] = createSignal<number>();
  // Only the trailing wing needs space inside the sheet. At beat zero the
  // leading wing extends over the divider.
  const cursorWing = 6;
  const fitScale = () => Math.max(1, available() - cursorWing) / total();
  const scale = () => props.recordingSeconds
    ? recordingScale(available() - cursorWing, total(), props.recordingSeconds)
    : customZoom() ?? Math.min(28, fitScale());
  const spanWidth = () => total() * scale();
  // Equal-length placements cross these thresholds together. The selectors
  // check one key per subscribed duration and only notify on a crossing.
  const showsPicture = createSelector(scale, (duration: number, zoom) => duration * zoom >= 8);
  const showsCaption = createSelector(scale, (duration: number, zoom) => duration * zoom >= 12);
  const showsInstrumentCount = createSelector(scale, (duration: number, zoom) => duration * zoom > 105);
  const widthAt = (zoom: number) => Math.max(available(), Math.ceil(total() * zoom) + cursorWing);
  const width = () => widthAt(scale());
  const [scrollLeft, setScrollLeft] = createSignal(0);
  const [dragging, setDragging] = createSignal(false);
  const [heldByRow, setHeldByRow] = createStore<Record<number, number | undefined>>({});
  const [bounds, setBounds] = createSignal({ left: 0, right: 0 });

  const [prompt, setPrompt] = createSignal<{ placement: ClipRowPlacement; unique: boolean; track: number }>();
  const [markerPrompt, setMarkerPrompt] = createSignal<{ generation: number; revision: number; position: import("../types/project").BarBeat }>();
  const [tempoLaneOpen, setTempoLaneOpen] = createSignal(false);
  const [rename, setRename] = createSignal<RenameTarget>();
  const [menuRow, setMenuRow] = createSignal<number>();
  const [openByRow, setOpenByRow] = createStore<Record<number, number | undefined>>({});
  const [revealedByRow, setRevealedByRow] = createStore<Record<number, number | undefined>>({});
  let revealRow: number | undefined;
  function retainOpener(row: number, placement: number) {
    batch(() => {
      const previous = menuRow();
      if (previous !== undefined && previous !== row) setOpenByRow(previous, undefined);
      setOpenByRow(row, placement);
      setMenuRow(row);
    });
  }
  function clearReveal() {
    if (revealRow !== undefined) setRevealedByRow(revealRow, undefined);
    revealRow = undefined;
  }
  useDocumentDraft(() => prompt() ?? rename(), "terminal");
  // Menus and their inputs move focus away from the button. On close they clear their
  // state before restoring focus, so keep the opener through that handoff.
  createEffect(() => {
    const row = menuRow();
    const hasDialog = () => isContextMenuOpen() || prompt() || rename() || picker.target();
    if (row === undefined || hasDialog()) return;
    queueMicrotask(() => {
      if (row !== menuRow() || hasDialog()) return;
      batch(() => {
        setOpenByRow(row, undefined);
        setMenuRow(undefined);
      });
    });
  });
  const [ghost, setGhost] = createSignal<PlacementPreview | undefined>(undefined, { equals: samePreview });
  let dragPreview: ((target: PlacementPreview) => Map<number, PlacementPreview[]>) | undefined;
  const ghosts = createMemo(() => {
    const target = ghost();
    return target && dragPreview?.(target);
  });
  const showsGhost = createSelector(ghosts, (id: number, map) => !!map?.has(id));
  const seeking = store.scrubPosition;
  const cursor = () => store.transport().playing ? store.smoothPositionBeats() : store.transport().position_beats;
  // Preview time is visible without moving the arrangement's insertion point.
  const displayedBeat = () => seeking() ?? store.auditionArrangementBeats() ?? cursor();
  const playheadX = () => displayedBeat() * scale();
  const cursorOffset = () => playheadX() - scrollLeft();
  // Only the handle straddling the divider needs to escape the isolated
  // document layer. Keep normal scrolling and dragging local to the ruler.
  const overDivider = () => props.cursorLayer && cursorOffset() >= 0 && cursorOffset() < cursorWing;
  const uses = store.authoredClipUses;
  const selectedSeams = createMemo(() => {
    const selected = store.selectedPlacementId();
    const use = selected === null ? undefined : uses().byPlacement.get(selected);
    const index = use && layouts().get(use.row.id)?.layout.spans;
    if (!use || !index) return;
    // Check at most two seams for the selection, and only when an automation
    // clip touches one. Any third clip in the cue's footprint keeps normal
    // paint order across the overlap.
    const margin = 2 / scale();
    const safe: Partial<Record<"start" | "end", boolean>> = {};
    return { ...use, clear: (edge: "start" | "end") => {
      const at = use.item[edge];
      return safe[edge] ??= index.query(at - margin, at + margin).length === 2;
    } };
  });
  const button = (id: number) => viewport.querySelector<HTMLElement>('[data-placement="' + id + '"]');
  const focus = (id: number) => button(id)?.focus({ preventScroll: true });
  const canSelectPlacement = (id: number) => !terminalEditing() && !store.documentDecisionActive() &&
    !store.documentLoadPending && store.canSelectPlacement(id);
  function reveal(row: ClipRow, p: ClipRowPlacement, takeFocus = true) {
    if (!canSelectPlacement(p.id) || !store.selectPlacement(p.id)) return;
    const x = p.start * scale();
    if (x < viewport.scrollLeft || x >= viewport.scrollLeft + available())
      viewport.scrollLeft = Math.max(0, x - available() / 4);
    const band = viewport.querySelector<HTMLElement>('[data-clip-row="' + row.id + '"]');
    if (band) {
      const top = band.offsetTop - headerHeight();
      if (top < viewport.scrollTop || band.offsetTop + band.offsetHeight > viewport.scrollTop + viewport.clientHeight)
        viewport.scrollTop = Math.max(0, top - band.offsetHeight);
    }
    batch(() => {
      if (revealRow !== row.id) clearReveal();
      revealRow = row.id;
      setRevealedByRow(row.id, p.id);
      measure();
    });
    if (takeFocus) {
      const target = button(p.id);
      if (target) target.focus({ preventScroll: true });
      else queueMicrotask(() => {
        if (viewport.isConnected && store.selectedPlacementId() === p.id) focus(p.id);
      });
    }
  }
  // The bottom editor animates open. A result visible before the split
  // can slide underneath it. Only follow a row that was already visible,
  // so resizing never jumps back to an earlier selection after scrolling.
  let previousHeight = 0;
  function resizeViewport() {
    const height = viewport.clientHeight;
    const selected = store.selectedPlacementId();
    if (selected != null && height && height < previousHeight) {
      const band = viewport.querySelector<HTMLElement>('[data-placement="' + selected + '"]')
        ?.closest<HTMLElement>("[data-clip-row]");
      if (band) {
        const top = band.offsetTop - viewport.scrollTop;
        const bottom = top + band.offsetHeight;
        const header = headerHeight();
        if (top >= header && top < previousHeight && bottom > height)
          viewport.scrollTop += Math.min(top - header, bottom - height);
      }
    }
    previousHeight = height;
    measure();
  }
  function measure() {
    const size = viewport.clientWidth - gutter.offsetWidth;
    const widthChanged = size > 0 && size !== available();
    batch(() => {
      if (widthChanged) setAvailable(size);
      scroll(widthChanged);
    });
  }
  function scroll(resized = false, left = viewport.scrollLeft) {
    if (!resized && left === scrollLeft() && bounds().right) return;
    const size = available();
    batch(() => {
      setScrollLeft(left);
      // The ruler can move in larger steps than the placement windows.
      if (resized || left < bounds().left + size / 3 || left + size * 1.33 > bounds().right)
        setBounds({ left: left - size, right: left + 2 * size });
    });
  }
  function applyZoom(next: number | undefined, left: number) {
    // Publish the final scale and window together so the old window doesn't
    // mount placements just before the scroll position changes.
    batch(() => {
      setCustomZoom(next);
      scroll(false, left);
    });
    viewport.scrollLeft = left;
    scroll();
  }
  function zoom(factor: number, anchor = available() / 2) {
    const previous = scale();
    const next = Math.min(160, Math.max(Math.min(4, fitScale()), previous * factor));
    if (next === previous) return;
    const beat = (viewport.scrollLeft + anchor) / previous;
    applyZoom(next, Math.min(widthAt(next) - available(), Math.max(0, beat * next - anchor)));
  }
  function wheel(e: WheelEvent) {
    if (e.ctrlKey || e.metaKey) setFollow(false);
    if (!e.ctrlKey && !e.metaKey) return;
    e.preventDefault();
    zoom(e.deltaY < 0 ? 1.2 : 1 / 1.2, Math.max(0, e.clientX - ruler.getBoundingClientRect().left - viewport.scrollLeft));
  }
  function fit() {
    applyZoom(undefined, 0);
  }
  const marks = createMemo(() => musicalGrid(clock(), bounds().left / scale(),
    Math.min(width(), bounds().right) / scale(), scale()));
  const beatTicks = () => <For each={marks().beats}>{quarter =>
    <div class="clip-beat-tick" style={{ left: quarter * 100 / total() + "%" }} />
  }</For>;
  // Resize the two grid layers without updating the position of each retained mark.
  const barLeft = (bar: number) => `${clock().barStartQuarter(bar) * 100 / total()}%`;
  createEffect(on(() => store.documentIdentity().generation, () => {
    cancel?.();
    setRename(undefined);
    setPrompt(undefined);
    if (viewport) { viewport.scrollTop = 0; fit(); }
  }, { defer: true }));
  const { follow, setFollow, scrolled: observeScroll } = createPlayheadFollow({
    viewport: () => viewport, width: available, cursor: playheadX,
    recording: props.recordingSeconds ? { end: spanWidth, wing: cursorWing, sync: () => untrack(scroll) } : undefined,
    playing: () => store.transport().playing ||
      (store.auditionArrangementBeats() !== null && store.playbackPlaying()),
    scrubbing: () => seeking() !== null,
  });
  const previewRow = createMemo(() => {
    const target = store.authoredSelection();
    if (target?.kind === "clip") return null;
    return target?.kind === "placement" ? uses().byPlacement.get(target.id)?.row.id : target?.id;
  });
  const blocked = (owner?: DraftReader) => terminalEditing() || store.documentDecisionActive() || store.documentLoadPending ||
    !!store.dslDraft() || store.clipEditBlocked(owner);
  const header = (track: number, control = ".clip-row-button") =>
    viewport.querySelector<HTMLElement>(`[data-clip-row="${track}"] ${control}`);
  const canPreviewPlacement = (placement: ClipRowPlacement) =>
    !placement.muted && placement.kind !== "automation" && Number.isFinite(placement.start);
  const previewBlocked = () => terminalEditing() || store.documentDecisionActive() || store.documentLoadPending;
  function muteOthersAction(row: ClipRow, current: () => boolean): ContextMenuItem {
    const checked = isIsolated(row.id);
    const unavailable = () => previewBlocked() || store.clipSoloPending();
    return {
      label: t("menu.track.muteOthers"), checked, checkType: "checkbox", disabled: unavailable(),
      onSelect: () => {
        if (current() && !unavailable() && checked === isIsolated(row.id))
          return store.setClipTrackSolo(row.id, !checked);
      },
    };
  }
  function muteContext(e: MouseEvent | KeyboardEvent, row: ClipRow) {
    e.preventDefault();
    e.stopPropagation();
    if (previewBlocked()) return;
    const opener = e.currentTarget as HTMLElement;
    opener.focus({ preventScroll: true });
    const { generation } = store.documentIdentity();
    const revision = store.documentRevision();
    const rect = opener.getBoundingClientRect();
    const keyboard = !("clientX" in e) || (!e.clientX && !e.clientY);
    openContextMenu({
      x: keyboard ? rect.left : e.clientX, y: keyboard ? rect.bottom : e.clientY,
      ariaLabel: t("menu.track.muteOptions", { name: row.name }), className: "timeline-label-menu",
      items: [muteOthersAction(row, () => opener.isConnected &&
        generation === store.documentIdentity().generation && revision === store.documentRevision())],
    });
  }
  function previewTrack(row: ClipRow) {
    if (previewBlocked() || row.muted) return;
    const origin = row.placements.reduce((start, placement) =>
      canPreviewPlacement(placement) ? Math.min(start, placement.start) : start, Infinity);
    if (!Number.isFinite(origin)) return;
    viewport.focus({ preventScroll: true });
    void store.previewAuthored({ kind: "track", id: row.id }, origin, row.name);
  }
  async function addTrack(position: Extract<ClipCreateSource, { kind: "track" }>["position"], opener: HTMLElement) {
    let id: number | undefined;
    const generation = store.documentIdentity().generation;
    try {
      if (blocked() || !await store.scopedEdit(store.documentRevision(), async base => {
        const result = await clipCreate({ base, source: { kind: "track", position, label: t("arrangement.newTrackName") } });
        id = result.track_id;
        return result.snapshot;
      })) return;
      if (id === undefined || generation !== store.documentIdentity().generation || !viewport.isConnected ||
        (document.activeElement !== document.body && document.activeElement !== opener)) return;
      header(id)?.focus();
    } catch (error) {
      if (generation === store.documentIdentity().generation) store.setError(timelineEditError(error));
    }
  }
  async function edit(id: number | { track: number; control?: string }, run: () => Promise<boolean>, owner?: DraftReader) {
    if (blocked(owner)) return false;
    const generation = store.documentIdentity().generation;
    const before = typeof id === "number" ? uses().byPlacement.get(id) : undefined;
    const opener = typeof id === "number" ? button(id) : header(id.track, id.control);
    let restore = opener === document.activeElement;
    // A different focused placement can also disappear in the same snapshot.
    const moved = (event: FocusEvent) => {
      if (event.relatedTarget && event.relatedTarget !== document.body) restore = false;
    };
    opener?.addEventListener("focusout", moved);
    try {
      if (!await run()) return false;
      if (!restore || !viewport.isConnected || generation !== store.documentIdentity().generation ||
        store.documentLoadPending) return true;
      const lost = !opener?.isConnected && document.activeElement === document.body;
      if (!lost && document.activeElement !== opener) return true;
      if (typeof id !== "number") {
        if (lost) header(id.track, id.control)?.focus({ preventScroll: true });
        return true;
      }
      if (store.selectedPlacementId() !== id) return true;
      const after = uses().byPlacement.get(id);
      // The focused node can stay mounted while a move shifts it beyond the viewport.
      if (after && (lost || before?.row.id !== after.row.id || before?.item.start !== after.item.start))
        reveal(after.row, after.item);
      return true;
    }
    catch (err) {
      if (generation === store.documentIdentity().generation) store.setError(timelineEditError(err));
      return false;
    }
    finally {
      opener?.removeEventListener("focusout", moved);
    }
  }
  const at = (clientX: number) => Math.max(0, (clientX - ruler.getBoundingClientRect().left) / scale());
  const focusRuler = () => viewport.focus({ preventScroll: true });
  const gridAt = (x: number) => snapQuarterToGrid(at(x), gridDivision());
  const markers = createRulerMarkers({ at: gridAt, scale, focus: focusRuler, blocked, position: q => {
    const point = clock().barBeatAt(q);
    // A legacy subdivision cannot express all divisions of the editing grid.
    if (Math.abs(clock().quarterAt(point) - q) > 1e-9) point.authored = snappedQuarterText(q, gridDivision());
    return point;
  } });
  const scrubAt = (clientX: number) => Math.min(total(), at(clientX));
  function snappedAt(x: number) {
    return snappedQuarterText(at(x), gridDivision());
  }
  const [drop, setDrop] = createSignal<PlacementPreview | undefined>(undefined, { equals: samePreview });
  const showsDrop = createSelector(createMemo(() => drop()?.row));
  createEffect(() => { if (!resourceDrag()) setDrop(undefined); });
  function dropResource(e: DragEvent, row: ClipRow, commit: boolean) {
    const resource = resourceDrag();
    if (!resource) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
    if (!commit) {
      const start = snapQuarterToGrid(at(e.clientX), gridDivision());
      const bar = clock().barBeatAt(start).bar;
      setDrop({ row: row.id, start,
        duration: resource.duration ?? clock().barStartQuarter(bar + 1) - clock().barStartQuarter(bar) });
      return;
    }
    endResourceDrag();
    void placeResource(resource, { trackId: row.id, start: snappedAt(e.clientX) });
  }
  let cancel: (() => void) | undefined;
  createEffect(on(rows, () => {
    cancel?.();
    scrub.cancel();
    clearReveal();
    setRename(undefined);
    setPrompt(undefined);
  }, { defer: true }));
  createEffect(() => { if (terminalEditing() && dragging()) cancel?.(); });
  const selection = createPlacementSelection({
    blocked, cursor, viewport: () => viewport, focus, edit, at, scale,
    intersect(row, left, right) {
      const layout = layouts().get(row)?.layout;
      return layout ? layout.spans.query(left, right).map(i => layout.ids[i]).filter(id => {
        const item = uses().byPlacement.get(id)?.item;
        return item && item.start < right && item.end > left;
      }) : [];
    },
  });
  const scrub = createRulerScrub(scrubAt, focusRuler);
  function gesture(e: PointerEvent & { currentTarget: Element }, row?: ClipRow, p?: ClipRowPlacement) {
    if (e.button !== 0 || isSecondaryClick(e) || store.documentLoadPending) return;
    if (!p || !row) {
      cancel?.();
      const initialScale = scale();
      const revision = store.documentRevision();
      scrub.start(e, ruler, () => initialScale === scale() && revision === store.documentRevision());
      return;
    }
    // Selecting a different placement can drop the active editor fields.
    if (blocked() || !canSelectPlacement(p.id) || !selection.press(e, p.id)) return;
    const revision = store.documentRevision();
    const generation = store.documentIdentity().generation;
    const grip = (e.target as HTMLElement).dataset?.trim;
    const edge = grip === "start" || grip === "end" ? grip : undefined;
    const start = at(e.clientX);
    const zoom = scale();
    const division = gridDivision();
    const current = () => generation === store.documentIdentity().generation &&
      revision === store.documentRevision() && zoom === scale() && division === gridDivision() && !store.documentLoadPending;
    const dropTarget = (x: number, y: number) => {
      const band = document.elementFromPoint(x, y)?.closest(".clip-band");
      const target = band?.closest<HTMLElement>("[data-clip-row]");
      if (!p || !target || !viewport.contains(target)) return;
      const delta = at(x) - start;
      if (row && edge) {
        const point = snapQuarterToGrid(p[edge] + delta, division);
        const left = edge === "start" ? point : p.start;
        const right = edge === "end" ? point : p.end;
        if (right <= left) return;
        return { row: row.id, start: left, duration: right - left };
      }
      const snapped = Math.abs(delta * zoom) < 3 ? p.start : snapQuarterToGrid(p.start + delta, division);
      return { row: Number(target.dataset.clipRow), start: snapped, duration: p.end - p.start };
    };
    let owner: number | undefined;
    cancel?.();
    // Capture once per gesture. Repaint only linked placements, using the
    // same relative row and time deltas as the document operation.
    const preview = () => {
      const members = selection.dragMembers(p.id, !!edge).map(id => uses().byPlacement.get(id)!);
      const origin = uses().byPlacement.get(p.id)!.rowIndex;
      return (target: PlacementPreview) => {
        const map = new Map<number, PlacementPreview[]>();
        const shift = target.row === row.id ? 0 : rowIds().indexOf(target.row) - origin;
        const delta = target.start - p.start;
        const resize = target.duration - (p.end - p.start);
        for (const { item, rowIndex } of members) {
          const dest = rowIds()[rowIndex + shift];
          const start = item.start + delta;
          const duration = item.end - item.start + resize;
          if (dest == null || start < 0 || duration <= 0) return new Map<number, PlacementPreview[]>();
          let entries = map.get(dest);
          if (!entries) map.set(dest, entries = []);
          entries.push({row: dest, start, duration});
        }
        return map;
      };
    };
    batch(() => {
      setHeldByRow(row.id, p.id);
      setDragging(true);
    });
    const releaseDrag = holdDocumentWrite(() => generation === store.documentIdentity().generation);
    cancel = beginPointerDrag({
      element: e.currentTarget, pointerId: e.pointerId, cursor: edge ? "ew-resize" : undefined,
      onMove(x, y) {
        if (!current()) { cancel?.(); return; }
        if (!owner && Math.hypot(x - e.clientX, y - e.clientY) < 5) return;
        if (!owner) {
          dragPreview = preview();
          owner = beginBlockGesture(edge ? "resize" : "move");
        }
        setGhost(dropTarget(x, y));
      },
      onEnd(committed, release) {
        cancel = undefined;
        if (owner !== undefined) endBlockGesture(owner);
        batch(() => {
          if (row) setHeldByRow(row.id, undefined);
          setDragging(false);
        });
        setGhost(undefined);
        dragPreview = undefined;
        try {
          if (!committed || !release || !current()) return;
          if (owner === undefined) return;
          // Pointer capture can deliver a release after scrolling or crossing
          // a row boundary without another move. The ghost is only a preview.
          const end = dropTarget(release.clientX, release.clientY);
          if (!end) return;
          if (edge) {
            const q = edge === "start" ? end.start : end.start + end.duration;
            if (q !== p[edge]) void edit(p.id, () => selection.trim(p.id, edge, snappedQuarterText(q, division), revision));
            return;
          }
          if (row?.id === end.row && p.start === end.start) return;
          // Vertical motion must preserve the source expression, including exact time.
          const text = p.start === end.start ? p.startExpression : snappedQuarterText(end.start, division);
          if (text) void edit(p.id, () => selection.move(p.id, end.row, text, revision));
        } finally { releaseDrag?.(); }
      },
    });
  }

  function context(e: MouseEvent | KeyboardEvent, row: ClipRow, p?: ClipRowPlacement) {
    e.preventDefault();
    if (terminalEditing()) return;
    const opener = e.currentTarget as HTMLElement;
    opener.focus({ preventScroll: true });
    // Opening another menu must not unmount the form before checking its draft.
    if (p && canSelectPlacement(p.id)) selection.press(e, p.id, true);
    const revision = store.documentRevision();
    const generation = store.documentIdentity().generation;
    const current = () => generation === store.documentIdentity().generation &&
      store.documentRevision() === revision && rows().includes(row) && !terminalEditing();
    const keyboard = !("clientX" in e) || (!e.clientX && !e.clientY);
    const rect = opener.getBoundingClientRect();
    const x = keyboard ? rect.left : e.clientX;
    const y = keyboard ? rect.bottom : e.clientY;
    const labels = labelActions({
      row, placement: p, uses: p ? uses().byClip.count(p.clipId) ?? 1 : 0, anchor: opener,
      current: owner => current() && !blocked(owner), disabled: blocked(), rename: setRename,
      edit: (submit, owner) => edit(p?.id ?? { track: row.id }, submit, owner),
    });
    // Normal menu dismissal returns focus to the opener. For a preview,
    // let Space operate the transport instead of clicking that button again.
    const preview = (selection: Parameters<typeof store.previewAuthored>[0], origin: number, label: string) => {
      if (!current()) return;
      viewport.focus({ preventScroll: true });
      void store.previewAuthored(selection, origin, label);
    };
    const menu = { x, y, className: "timeline-label-menu", keepActiveVisible: true };
    if (!p) {
      openContextMenu({ ...menu, items: [
        { type: "heading", label: row.name }, ...labels, muteOthersAction(row, current), { type: "separator" },
        { label: t("resources.newClip"), disabled: blocked() || !Number.isFinite(cursor()), onSelect: () => {
          if (current() && !blocked()) openNewClip({ trackId: row.id, start: snappedQuarterText(cursor(), gridDivision()) });
        } },
        { label: t("arrangement.insertTrackBefore"), disabled: blocked(), onSelect: () => {
          if (current()) void addTrack({ kind: "before", track: row.id }, opener);
        } },
        { label: t("arrangement.insertTrackAfter"), disabled: blocked(), onSelect: () => {
          if (current()) void addTrack({ kind: "after", track: row.id }, opener);
        } },
        { label: t("tooltip.preview"), disabled: row.muted || !row.placements.some(canPreviewPlacement),
          onSelect: () => { if (current()) previewTrack(row); } },
      ] });
      return;
    }
    const sameTime = row.placements.filter(v => keyboard ? v.start < p.end && v.end > p.start
      : v.start <= at(x) && v.end > at(x));
    const items: ContextMenuItem[] = [
      { type: "heading", label: p.label }, ...labels, { type: "separator" },
      { label: t("clipEditor.open"), disabled: !canSelectPlacement(p.id),
        onSelect: () => { if (current() && canSelectPlacement(p.id)) showClipEditor(p.id); } },
      { label: t("menu.clip.previewPlacement"), disabled: row.muted || p.muted || p.kind === "automation",
        onSelect: () => preview({ kind: "placement", id: p.id }, p.start, p.label) },
      { label: t("arrangement.seek"), onSelect: () => { if (current()) void store.seek(p.start); } },
      { label: t("dsl.move"), disabled: blocked(), onSelect: () => {
        if (current()) setPrompt({ placement: p, track: row.id, unique: false });
      } },
    ];
    if (p.kind === "notes") items.splice(items.length - 2, 0, {
      label: t("clipEditor.addInstrument"), disabled: blocked() || picker.blocked(),
      onSelect: () => { if (current() && !blocked() && picker.open(p.id)) tabOpener = opener; },
    });
    if (p.startExpression && rows().length > 1) items.push({
      type: "group", label: t("arrangement.moveTo"), disabled: blocked(),
      items: rows().filter(other => other !== row).map(other => ({
        label: other.name, onSelect: () => {
          if (current()) void edit(p.id, () => selection.move(p.id, other.id, p.startExpression!, revision));
        },
      })),
    });
    if (p.shared) items.push({ label: t("arrangement.unique"), disabled: blocked(), onSelect: () => {
      if (current()) setPrompt({ placement: p, track: row.id, unique: true });
    } });
    items.push(
      { label: t("menu.clip.split"), disabled: !selection.enabled("split"),
        onSelect: () => { if (current()) selection.run("split"); } },
      { label: t("menu.clip.duplicate"), disabled: !selection.enabled("duplicate"),
        onSelect: () => { if (current()) selection.run("duplicate"); } },
      ...selection.menu(current),
    );
    items.push({ label: t("arrangement.editSource"), onSelect: () => { if (current()) showClipSource(); } });
    if (sameTime.length > 1) {
      const overlaps = sameTime.map((v, i) => ({
        label: v.label + " · " + positionLabel(clock(), v.start) + " · " + (i + 1) + "/" + sameTime.length,
        checked: v === p, disabled: !canSelectPlacement(v.id), onSelect: () => { if (current()) reveal(row, v); },
      }));
      items.push({ type: "separator" });
      if (overlaps.length > 3) {
        items.push({ type: "group", label: t("arrangement.overlaps", { n: overlaps.length }), items: overlaps });
      } else items.push(...overlaps);
    }
    items.push({ type: "separator" }, { type: "info", rows: details(row, p) });
    openContextMenu({ ...menu, items });
    retainOpener(row.id, p.id);
  }

  const details = (row: ClipRow, p: ClipRowPlacement) => clipInfo(row, p, clock(), uses().byClip.count(p.clipId) ?? 1);
  onMount(() => {
    resizeViewport();
    // Register after the shared observer so both read scrollLeft before any writes.
    const scrolled = () => { observeScroll(); scroll(); };
    viewport.addEventListener("scroll", scrolled, { passive: true });
    const fromEditor = (event: Event) => {
      const id = (event as CustomEvent<{id: number}>).detail?.id;
      if (id === undefined || id !== store.selectedPlacementId()) return;
      const use = uses().byPlacement.get(id);
      if (use) reveal(use.row, use.item, false);
    };
    window.addEventListener("oc:reveal-placement", fromEditor);
    let resizeFrame: number | undefined;
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(() => {
      // Resizing the sheet can change the viewport's scrollbars. Apply that
      // layout in the next frame, after WebKit delivers this resize batch.
      resizeFrame ??= requestAnimationFrame(() => {
        resizeFrame = undefined;
        resizeViewport();
      });
    }) : null;
    observer?.observe(viewport);
    const commands = [
      ...selection.register(),
      registerCommand("view.toggleClips", () => {
        if (!panelStore.getFloating("clips")) return false;
        panelStore.toggleMinimize("clips");
        panelStore.bringToFront("clips");
      }),
      registerCommand("view.zoomIn", () => zoom(1.5)),
      registerCommand("view.zoomOut", () => zoom(1/1.5)),
      registerCommand("view.zoomToFit", fit),
      registerCommand("view.followPlayhead", () => { setFollow(v => !v); }),
    ];
    onCleanup(() => {
      window.removeEventListener("oc:reveal-placement", fromEditor);
      cancel?.();
      viewport.removeEventListener("scroll", scrolled);
      observer?.disconnect();
      if (resizeFrame !== undefined) cancelAnimationFrame(resizeFrame);
      commands.forEach(dispose => dispose());
    });
  });
  return <div class="timeline-panel clip-arrangement" aria-busy={terminalEditing()} onPointerDown={() => panelStore.setActiveRegion("timeline")}
    onFocusIn={() => panelStore.setActiveRegion("timeline")}>
    <picker.View />
    <div class="clip-scroll" ref={viewport} tabIndex={-1} onWheel={wheel}>
      <div class="clip-sheet" style={{ width: `calc(var(--track-header-width) + ${px(width())})`, "--clip-cursor-wing": px(cursorWing) }}>
        <div class="clip-axis">
          <div ref={gutter} class="clip-gutter" aria-hidden="true" />
          <div ref={ruler} class="clip-bars" role="slider" tabIndex={0}
            aria-label={t("arrangement.seek")} aria-valuemin={0} aria-valuemax={Math.max(total(), displayedBeat())}
            aria-valuenow={displayedBeat()} aria-valuetext={positionLabel(clock(), displayedBeat())}
            onPointerDown={e => { if ((e.target as HTMLElement).closest(".clip-marker-flag")) return; gesture(e); }}
            onContextMenu={e => {
              e.preventDefault();
              if (blocked()) return;
              const q = gridAt(e.clientX);
              const revision = store.documentRevision();
              const generation = store.documentIdentity().generation;
              openContextMenu({
                x: e.clientX,
                y: e.clientY,
                available: () => generation === store.documentIdentity().generation && revision === store.documentRevision(),
                items: [...form.addItems(q), ...(store.loopRegion() ? [
                  { label: t("loop.toggle"), checked: store.loop().enabled, onSelect: () => void store.toggleLoop() },
                  { label: t("loop.clear"), onSelect: () => void store.clearLoopRegion() },
                ] : []), {
                  label: t("marker.add"),
                  onSelect: () => { if (revision === store.documentRevision()) setMarkerPrompt({ generation, revision, position: clock().barBeatAt(cursor()) }); },
                }],
              });
            }}
            onKeyDown={e => {
              const step = 1 / gridDivision();
              const next = e.key === "ArrowLeft" ? Math.max(0, cursor() - step)
                : e.key === "ArrowRight" ? Math.min(total(), cursor() + step)
                : e.key === "Home" ? 0 : e.key === "End" ? total() : null;
              if (next != null) { e.preventDefault(); e.stopPropagation(); void store.seek(next); }
            }}>
            <div class="clip-ticks">
              <div class="clip-grid-span" style={{ width: px(spanWidth()) }}>
                {beatTicks()}
                <For each={marks().bars}>{bar => <span style={{ left: barLeft(bar) }}>{marks().labels.has(bar) ? bar : ""}</span>}</For>
              </div>
            </div>
            <RulerRanges scale={scale()} at={gridAt} focus={focusRuler} />
            <Show when={authoredMarkers().length}>
              <div class="clip-markers-layer" style={{ width: px(spanWidth()) }}>
                <For each={authoredMarkers()}>{marker => {
                  const q = () => markers.preview(marker) ?? markers.quarter(marker);
                  return <button type="button" class="clip-marker-flag" data-marker={marker.name}
                    style={{ left: px(q() * scale()) }}
                    {...useTooltip(() => t("marker.flagHint", { name: marker.name }))}
                    onPointerDown={e => markers.start(e, marker)}
                    onClick={e => { if (!e.detail) void store.seekToMarker(marker.position); }}
                    onDblClick={() => markers.rename(marker)}
                    onContextMenu={e => markers.menu(e, marker)}>{marker.name}</button>;
                }}</For>
              </div>
            </Show>
            <Show when={overDivider()} fallback={
              <i class="clip-cursor-head" aria-hidden="true" hidden={cursorOffset() < 0}
                style={{ left: px(playheadX()) }} />
            }>
              <Portal mount={props.cursorLayer}>
                <i class="clip-cursor-head" aria-hidden="true" onWheel={wheel}
                  style={{ left: px(cursorOffset()), "--clip-cursor-wing": px(cursorWing) }} />
              </Portal>
            </Show>
          </div>
        </div>
        <form.Lane />
        <Show when={tempoLaneOpen()}>
          <div class="clip-tempo-row">
            <div class="clip-gutter clip-tempo-gutter"><TempoLaneHeader /></div>
            <div class="clip-tempo-band"><TempoLane width={spanWidth()} pxPerBeat={scale()} /></div>
          </div>
        </Show>
        <div class="clip-lines">
          <div class="clip-grid-span" style={{ width: px(spanWidth()) }}>
            {beatTicks()}
            <For each={marks().bars}>{bar => <i style={{ left: barLeft(bar) }} />}</For>
          </div>
          <b hidden={cursorOffset() < 0} style={{ left: px(playheadX()) }} />
        </div>
        <Show when={store.documentIdentity().generation + 1} keyed>{_document => <For each={rowIds()}>{(id, index) => {
          const initial = untrack(() => uses().row(id)!);
          const row = createMemo(() => uses().row(id) ?? initial);
          const placements = createMemo(() => row().placements);
          const placement = (placementId: number) => {
            // Only this row's placements drive its buttons. During a transfer
            // a retiring button can still ask for the ID moved to another row.
            const current = placements();
            const use = untrack(() => uses().byPlacement.get(placementId));
            return use?.row.placements === current ? use.item : undefined;
          };
          const layout = createMemo(() => layouts().get(id)?.layout);
          const [nearby, setNearby] = createSignal(false);
          const [focused, setFocused] = createSignal<number>();
          const [muteBase, setMuteBase] = createSignal<ReturnType<typeof store.clockTarget>>();
          const isolationPending = () => store.clipSoloPendingTrack() === id;
          const mutePending = createMemo(() => {
            if (isolationPending()) return true;
            const base = muteBase();
            if (!base || store.documentLoadPending) return false;
            const live = store.clockTarget();
            return base.generation === live.generation && base.revision === live.revision &&
              base.content_epoch === live.content_epoch && base.save_epoch === live.save_epoch;
          });
          const muted = createMemo(() => row().muted);
          const name = createMemo(() => row().name);
          const trackCanPreview = createMemo(() => !muted() && placements().some(canPreviewPlacement));
          const previewAction = createMemo(() => store.authoredPreviewAction({ kind: "track", id }));
          const previewLabel = () => t(previewAction() === "pause" ? "tooltip.previewPause"
            : previewAction() === "resume" ? "tooltip.previewResume" : "tooltip.preview");
          const muteLabel = () => t(muted() ? "menu.track.unmute" : "menu.track.mute");
          const sessionMuted = createMemo(() => previewRow() !== undefined ? previewRow() !== id : hasIsolation() && !isIsolated(id));
          const isolationMuted = () => sessionMuted() ? t("menu.track.isolationMuted") : undefined;
          const isolationStatus = () => isIsolated(id) ? t("menu.track.isolationActive") : isolationMuted();
          const shown = createMemo(() => nearby() || focused() !== undefined || revealedByRow[id] !== undefined ||
            openByRow[id] !== undefined || heldByRow[id] !== undefined);
          createEffect(() => {
            if (nearby() && revealedByRow[id] !== undefined && revealRow === id) clearReveal();
          });
          // Stagger the rows so aligned clip boundaries don't mount every row at
          // once. Even a scrollbar jump gets half a screen of overscan immediately.
          const origin = createMemo(() => {
            if (!shown()) return 0;
            const step = available() / 2;
            const phase = (index() * 3 % 8) / 8;
            return (Math.floor(scrollLeft() / step + phase) - phase) * step;
          });
          const inWindow = createMemo(() => {
            const geometry = layout();
            if (!geometry || !shown()) return;
            const left = (origin() - available() / 2) / scale();
            const right = (origin() + 2 * available()) / scale();
            const indexes = geometry.spans.query(left, right).sort((a, b) => a - b);
            return { geometry, indexes, included: new Set(indexes), ids: indexes.map(at => geometry.ids[at]) };
          });
          const visible = createMemo(() => {
            const range = inWindow();
            if (!range) return [];
            const keep = new Set<number>();
            for (const retained of [focused(), heldByRow[id], openByRow[id], revealedByRow[id]]) {
              const at = retained === undefined ? undefined : range.geometry.positions.get(retained);
              if (at !== undefined && !range.included.has(at)) keep.add(at);
            }
            return keep.size === 0 ? range.ids
              : [...range.indexes, ...keep].sort((a, b) => a - b).map(at => range.geometry.ids[at]);
          }, [], { equals: sameItems });
          async function toggleMute(event: MouseEvent & { currentTarget: HTMLButtonElement }) {
            if (isSecondaryClick(event) || muteBase() || blocked()) return;
            event.currentTarget.focus({ preventScroll: true });
            const captured = store.captureLabelEdit();
            const target = !muted();
            setMuteBase(store.clockTarget());
            try {
              await edit({ track: id, control: '[data-track-action="mute"]' },
                () => captured({ action: "track_mute", id, muted: target }));
            } finally {
              setMuteBase(undefined);
            }
          }
          return <div class="clip-row" data-clip-row={id} data-isolation-muted={sessionMuted() || undefined}
            ref={el => visibility.observe(el, setNearby)}
            style={{ "--row-ink": rowInk(row(), index()) }}>
            <div class="clip-gutter clip-track-header">
              <button type="button" class="clip-row-button" aria-haspopup="menu"
                aria-label={String(index() + 1).padStart(2, "0") + " " + name()}
                aria-description={[muted() && t("tooltip.muted"), isolationStatus()].filter(Boolean).join(" · ") || undefined}
                onContextMenu={e => context(e, row())} onClick={e => context(e, row())}
                onKeyDown={e => {
                  if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) context(e, row());
                }}>
                <small>{String(index() + 1).padStart(2, "0")}</small>
                <span title={name()}>{name()}</span>
              </button>
              <button type="button" aria-label={name() + " · " + previewLabel()}
                aria-pressed={previewAction() === "pause"} disabled={previewBlocked() || !trackCanPreview()}
                onClick={() => previewTrack(row())} {...useTooltip(previewLabel)}>
                {previewAction() === "pause" ? "Ⅱ" : "▸"}
              </button>
              <button type="button" data-track-action="mute" data-isolated={isIsolated(id) || undefined}
                aria-label={name() + " · " + muteLabel()} aria-pressed={muted()} disabled={!muteBase() && blocked()}
                aria-busy={mutePending() || undefined} aria-disabled={!!muteBase() || undefined}
                aria-description={mutePending() ? t("project.waitForEdit") : isolationStatus()}
                aria-haspopup="menu" aria-keyshortcuts="Shift+F10 ContextMenu"
                onContextMenu={e => muteContext(e, row())} onKeyDown={e => {
                  if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) muteContext(e, row());
                }}
                {...useTooltip(() => ({ title: muteLabel(), subtitle: isolationStatus(),
                  rows: [{ value: t("menu.track.muteOptionsHint") }] }))}
                onClick={e => void toggleMute(e)}>M</button>
            </div>
            <div class="clip-band" inert={terminalEditing()}
              onDblClick={e => {
                if (e.target === e.currentTarget) openNewClip({ trackId: id, start: snappedAt(e.clientX) });
              }}
              onDragOver={e => dropResource(e, row(), false)}
              onDrop={e => dropResource(e, row(), true)}
              onDragLeave={e => {
                if (drop()?.row === id && !(e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget)))
                  setDrop(undefined);
              }}
              onFocusOut={e => {
              if (!(e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget))) setFocused(undefined);
            }} onPointerDown={e => { if (e.target === e.currentTarget && !selection.background(e, id)) gesture(e); }}>
              <PlacementButtons placements={visible()} width={spanWidth()}>{(placementId, host) => {
                const initial = untrack(() => placement(placementId)!);
                const p = createMemo(() => placement(placementId) ?? initial);
                const picture = createMemo(p, initial, { equals: sameThumbnail });
                const duration = createMemo(() => p().end - p().start);
                const count = createMemo(() => instrumentCount(p()));
                const badge = () => count() > 1 && showsInstrumentCount(duration());
                const title = () => count() > 1 ? t("timeline.playlistNoteGroup", { name: p().label, count: count() }) : p().label;
                const missing = () => !!p().file && peaksMissing(p().file!);
                const inactive = () => muted() || p().muted || isDormant(p().clipId) ||
                  (store.authoredSelection()?.kind === "placement" && store.authoredSelection()?.id !== placementId);
                const left = () => `${p().start * 100 / total()}%`;
                const ink = () => p().color || "var(--row-ink)";
                const seam = createMemo<AutomationSeam | undefined>(() => {
                  const clip = p();
                  if (clip.kind !== "automation") return;
                  const neighbour = selectedSeams();
                  if (!neighbour || neighbour.row.id !== id || neighbour.item.id === clip.id) return;
                  const joins = clip.start === neighbour.item.end ? "end" :
                    clip.end === neighbour.item.start ? "start" : undefined;
                  if (!joins || !neighbour.clear(joins)) return;
                  const edge = joins === "start" ? "end" : "start";
                  return { host, edge, left: left(), ink: ink(),
                    caption: showsCaption(duration()), dimmed: inactive() || sessionMuted() };
                });
                return <button class="clip-use" classList={{ inactive: inactive() }}
                  data-placement={placementId} data-kind={p().kind} data-muted={p().muted || undefined} aria-haspopup="menu"
                  aria-label={title() + (p().muted || muted() ? " · " + t("tooltip.muted") : "")}
                  aria-description={[selection.belongs(placementId)?.map(g => g.name).join(", "), isDormant(p().clipId) && t("clipEditor.hostedReceiverChanged"), isolationMuted()]
                    .filter(Boolean).join(" · ") || undefined}
                  aria-pressed={selection.marked(placementId)}
                  data-grouped={selection.belongs(placementId)?.length || undefined}
                  style={{ left: left(), width: `${duration() * 100 / total()}%`, "--clip-ink": ink() }}
                  onFocus={() => setFocused(placementId)}
                  onPointerDown={e => gesture(e, row(), p())}
                  onClick={e => {
                    if (!canSelectPlacement(placementId)) return;
                    if ((!e.detail || !e.shiftKey && !e.metaKey && !e.ctrlKey) && !selection.press(e, placementId)) return;
                    tabOpener = undefined;
                    // WebKit leaves pointer-clicked buttons unfocused, so
                    // Tab would otherwise skip the selected placement.
                    focusEditorSelection(e);
                  }}
                  onDblClick={() => { if (canSelectPlacement(placementId)) showClipEditor(placementId); }}
                  onKeyDown={e => {
                    if (terminalEditing()) return;
                    // After Escape restores focus, the next Tab leaves the block.
                    if (e.key === "Tab" && !e.shiftKey && !e.altKey && !e.metaKey && !e.ctrlKey
                      && !e.defaultPrevented && !e.isComposing && !e.repeat && !blocked() && p().kind === "notes") {
                      if (tabOpener === e.currentTarget) tabOpener = undefined;
                      else if (picker.open(placementId)) {
                        retainOpener(id, placementId);
                        tabOpener = e.currentTarget;
                        e.preventDefault();
                        e.stopPropagation();
                      }
                    }
                    if (e.key === "Enter" && !e.isComposing) {
                      e.preventDefault();
                      e.stopPropagation();
                      if (canSelectPlacement(placementId)) showClipEditor(placementId);
                    }
                    if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) context(e, row(), p());
                  }}
                  onContextMenu={e => context(e, row(), p())}
                  {...useTooltip(() => ({ title: title(), subtitle: missing() ? t("arrangement.noWave") : undefined,
                    rows: details(row(), p()) }))}>
                  {/* Grips stay on blocks too short for a caption: they are the only way to trim. */}
                  <i class="clip-trim" data-trim="start" aria-hidden="true" />
                  <i class="clip-trim" data-trim="end" aria-hidden="true" />
                  <Show when={selection.belongs(placementId) && duration() * scale() > 42}>
                    <svg class="clip-link" aria-hidden="true" viewBox="0 0 20 14">
                      <path d="M7 4H5a3 3 0 0 0 0 6h2m6 0h2a3 3 0 0 0 0-6h-2M6 7h8" />
                    </svg>
                  </Show>
                  <Show when={showsCaption(duration())}>
                    <span classList={{ compact: duration() * scale() < 32 }}>{caption(p(), duration() * scale() - (badge() ? 29 : 0))}</span>
                    <Show when={badge()}><small>♪ {count()}</small></Show>
                  </Show>
                  <Show when={nearby() && showsPicture(duration())}>
                    <div class="clip-picture" classList={{ "no-media": missing() }}>
                      <ClipThumbnail placement={picture()} kind={picture().kind} file={picture().file} data={picture().data} start={picture().start}
                        offsetSeconds={picture().offsetSeconds} stereoOffset={picture().stereoOffset} duration={picture().end - picture().start} pass={picture().pass}
                        offset={picture().offset} clock={clock()} pixelsPerQuarter={scale()} seam={seam()} />
                    </div>
                  </Show>
                </button>;
              }}</PlacementButtons>
              <Show when={showsDrop(id)}>
                <div class="clip-drop" style={{ left: px((drop()?.start ?? 0) * scale()), width: px((drop()?.duration ?? 0) * scale()) }}>
                  {resourceDrag()?.label}
                </div>
              </Show>
              <Show when={showsGhost(id)}>
                <For each={ghosts()?.get(id)}>{item =>
                  <div class="clip-drop" style={{ left: px(item.start * scale()), width: px(item.duration * scale()) }} />
                }</For>
              </Show>
            </div>
          </div>;
        }}</For>}</Show>
        <Show when={selection.box()}>{rect =>
          <div class="clip-selection-box" aria-hidden="true" style={{
            left: px(rect().left), top: px(rect().top), width: px(rect().width), height: px(rect().height),
          }} />
        }</Show>
        <Show when={!uses().byClip.size}>
          <div class="clip-empty">{t("arrangement.empty")}
            <button class="toolbar-btn text-btn" onClick={() => openNewClip()} disabled={blocked()}>{t("resources.newClip")}</button>
            <button class="toolbar-btn text-btn" onClick={showClipSource}>{t("arrangement.editSource")}</button>
          </div>
        </Show>
      </div>
    </div>
    {/* Keep the ruler adjacent to the toolbar even when playback is unavailable. */}
    <Show when={store.authored()?.playback_gap}>{gap =>
      <div class="clip-warning" role="status">
        <span class="selectable">{t("dsl.unavailable")} {gap().message}</span>
        <button class="toolbar-btn text-btn" onClick={showClipSource}>{t("arrangement.editSource")}</button>
      </div>
    }</Show>
    <div class="clip-footer">
      <div class="clip-track-tools">
        <button type="button" disabled={blocked()} onClick={e => {
          e.currentTarget.focus({ preventScroll: true });
          void addTrack({ kind: "end" }, e.currentTarget);
        }}>{t("timeline.addTrack")}</button>
        <button type="button" aria-label={t("command.view.followPlayhead")} aria-pressed={follow()}
          title={t("command.view.followPlayhead")} onClick={() => setFollow(v => !v)}>
          <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5"
            stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M2 8h9m-4-4 4 4-4 4M14 2v12" />
          </svg>
        </button>
      </div>
      <div class="timeline-zoom-center" onClick={e => focusAfterZoom(e, viewport)}>
        <button class="zoom-step" aria-label={t("timeline.zoomOut")} onClick={() => zoom(1 / 1.5)}>−</button>
        <span class="zoom-label">{t("arrangement.scale", { px: Number(scale().toPrecision(2)) })}</span>
        <button class="zoom-step" aria-label={t("timeline.zoomIn")} onClick={() => zoom(1.5)}>+</button>
        <button class="zoom-step" aria-label={t("command.view.zoomToFit")} onClick={fit}>↔</button>
      </div>
      <div class="timeline-zoom-bar">
        <button type="button" class="clip-tempo-toggle" aria-pressed={tempoLaneOpen()}
          onClick={() => setTempoLaneOpen(v => !v)}>{t("tempoLane.tempo")}</button>
        <label class="timeline-grid-label">{t("menu.grid.grid")}
          <select class="timeline-grid-select" value={gridDivision()} onChange={e => setGridDivision(Number(e.currentTarget.value))}>
            <For each={GRID_OPTIONS}>{option => <option value={option.value}>{gridOptionLabel(option)}</option>}</For>
          </select>
        </label>
      </div>
    </div>
    <Show when={rename()} keyed>{target => <InlineTimelineName target={target}
      close={() => { if (rename() === target) setRename(undefined); }} />}</Show>
    <form.Dialog />
    <markers.Dialogs />
    <Show when={markerPrompt()} keyed>{mp => (
      <TextPromptDialog
        title={t("marker.add")}
        initial=""
        onCancel={() => setMarkerPrompt(undefined)}
        onConfirm={value => {
          setMarkerPrompt(undefined);
          const trimmed = value.trim();
          if (!trimmed) return;
          if (mp.generation === store.documentIdentity().generation && mp.revision === store.documentRevision()) void store.addMarker(trimmed, mp.position);
        }}
      />
    )}</Show>
    <Show when={prompt()} keyed>{item => {
      const p = item.placement;
      const revision = store.documentRevision();
      const close = () => { setPrompt(undefined); focus(p.id); };
      return <TextPromptDialog title={t(item.unique ? "arrangement.copyName" : "dsl.start")}
        initial={item.unique ? p.clipName : p.startExpression ?? ""} onCancel={close}
        onConfirm={value => {
          if (prompt() !== item) return;
          close();
          void edit(p.id, () => item.unique ? store.makePlacementUnique(p.id, value, revision)
            : selection.move(p.id, item.track, value, revision));
        }} />;
    }}</Show>
  </div>;
}

export function showClipSource() {
  const floating = panelStore.getFloating("dsl");
  if (!floating) return panelStore.openSidebar("dsl");
  if (floating.minimized) panelStore.toggleMinimize("dsl");
  panelStore.bringToFront("dsl");
}
