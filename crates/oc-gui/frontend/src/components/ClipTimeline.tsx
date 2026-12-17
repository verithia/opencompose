import { musicalGrid } from "../utils/musicalGrid";
import { focusAfterZoom, focusEditorSelection } from "../utils/editorFocus";
import { For, Show, batch, createEffect, createMemo, createRenderEffect, createSelector, createSignal, mapArray, on, onCleanup, onMount, type JSX } from "solid-js";
import { Portal } from "solid-js/web";
import { createStore } from "solid-js/store";
import { peaksMissing } from "../stores/audioPeaks";
import { store } from "../stores/project";
import { clipCreate, type ClipCreateSource } from "../stores/api";
import { endResourceDrag, openNewClip, placeResource, resourceDrag, showClipEditor } from "../stores/clipResources";
import { terminalEditing } from "../stores/externalProjectChanges";
import { type DraftReader, hasClipDraft, holdDocumentWrite, useDocumentDraft } from "../stores/documentAdmission";
import { panelStore } from "../stores/panels";
import { registerCommand } from "../stores/commands";
import { beginBlockGesture, endBlockGesture, isSecondaryClick } from "../stores/gesture";
import { gridDivision, GRID_OPTIONS, gridOptionLabel, setGridDivision, snapQuarterToGrid } from "../stores/grid";
import { i18n } from "../stores/i18n";
import type { ClipRow, ClipRowPlacement } from "../utils/clipRows";
import { projectClock } from "../utils/projectClock";
import { beginPointerDrag } from "../utils/pointerDrag";
import { createTimelineViewport } from "../utils/timelineViewport";
import { ClipSpanIndex } from "../utils/clipSpanIndex";
import { clipInfo, instrumentCount, positionLabel } from "../utils/clipInfo";
import { TextPromptDialog } from "./TextPromptDialog";
import { createInstrumentPicker } from "./InstrumentPicker";
import { ClipThumbnail } from "./ClipThumbnail";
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
const rank = (p: ClipRowPlacement) => p.muted ? -1 : p.kind === "automation" ? 0 : 1;

// A keyed For may detach and reinsert a retained button as siblings enter
// on both sides, dropping keyboard focus and pointer capture. The row's paint
// order is immutable for a snapshot, so only newly mounted nodes need inserting.
function PlacementButtons(props: {
  placements: ClipRowPlacement[];
  width: number;
  children: (p: ClipRowPlacement) => JSX.Element;
}) {
  // Clip percentages are relative to the musical span, independent of the
  // remaining viewport space or the end playhead's trailing wing.
  const host = <div class="clip-placements" style={{ width: px(props.width) }} /> as HTMLDivElement;
  const buttons = mapArray(() => props.placements, p => {
    const button = props.children(p) as HTMLButtonElement;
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
export function ClipTimeline(props: { cursorLayer?: HTMLElement } = {}) {
  const picker = createInstrumentPicker(showClipEditor);
  let tabOpener: HTMLElement | undefined;
  let viewport!: HTMLDivElement;
  let gutter!: HTMLDivElement;
  const headerHeight = () => gutter.offsetHeight;
  let ruler!: HTMLDivElement;
  const visibility = createTimelineViewport(() => viewport);
  const clock = createMemo(() => projectClock(store.project.properties));
  const rows = store.authoredRows;
  const isSelected = createSelector(store.selectedPlacementId);
  const dormant = createMemo(() => new Set(store.authored()?.dormant_hosted_automation));
  const total = createMemo(() => rows().reduce((end, row) =>
    row.placements.reduce((v, p) => Math.max(v, p.end), end), 16));
  const [available, setAvailable] = createSignal(1024);
  const [customZoom, setCustomZoom] = createSignal<number>();
  // Only the trailing wing needs space inside the sheet. At beat zero the
  // leading wing extends over the divider.
  const cursorWing = 6;
  const fitScale = () => Math.max(1, available() - cursorWing) / total();
  const scale = () => customZoom() ?? Math.min(28, fitScale());
  const spanWidth = () => total() * scale();
  // Equal-length placements cross these thresholds together. The selectors
  // check one key per subscribed duration and only notify on a crossing.
  const showsPicture = createSelector(scale, (duration: number, zoom) => duration * zoom >= 8);
  const showsCaption = createSelector(scale, (duration: number, zoom) => duration * zoom >= 24);
  const showsInstrumentCount = createSelector(scale, (duration: number, zoom) => duration * zoom > 105);
  const widthAt = (zoom: number) => Math.max(available(), Math.ceil(total() * zoom) + cursorWing);
  const width = () => widthAt(scale());
  const [scrollLeft, setScrollLeft] = createSignal(0);
  const [dragging, setDragging] = createSignal(false);
  const [heldByRow, setHeldByRow] = createStore<Record<number, number | undefined>>({});
  const [bounds, setBounds] = createSignal({ left: 0, right: 0 });
  const [follow, setFollow] = createSignal(true);
  const [prompt, setPrompt] = createSignal<{ placement: ClipRowPlacement; unique: boolean; track: number }>();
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
  const [ghost, setGhost] = createSignal<{ row: number; start: number; duration: number }>();
  const [seeking, setSeeking] = createSignal<number>();
  const cursor = () => store.transport().playing ? store.smoothPositionBeats() : store.transport().position_beats;
  const playheadX = () => (seeking() ?? cursor()) * scale();
  const cursorOffset = () => playheadX() - scrollLeft();
  // Only the handle straddling the divider needs to escape the isolated
  // document layer. Keep normal scrolling and dragging local to the ruler.
  const overDivider = () => props.cursorLayer && !panelStore.resourcesOpen() && cursorOffset() >= 0 && cursorOffset() < cursorWing;
  const uses = createMemo(() => {
    const counts = new Map<number, number>();
    for (const row of rows()) for (const p of row.placements) counts.set(p.clipId, (counts.get(p.clipId) ?? 0) + 1);
    return counts;
  });
  const button = (id: number) => viewport.querySelector<HTMLElement>('[data-placement="' + id + '"]');
  const focus = (id: number) => button(id)?.focus({ preventScroll: true });
  const canSelectPlacement = (id: number) => !terminalEditing() && !store.documentDecisionActive() &&
    !store.documentLoadPending && store.canSelectPlacement(id) &&
    (store.selectedPlacementId() === id || store.clipMenuPending() || !hasClipDraft());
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
  createEffect(() => {
    if (!viewport || !follow() || !store.transport().playing) return;
    const x = cursor() * scale() - viewport.scrollLeft;
    if (x < 0 || x > available()) viewport.scrollLeft += x - available() / 6;
  });
  const blocked = (owner?: DraftReader) => terminalEditing() || store.documentDecisionActive() || store.documentLoadPending ||
    !!store.dslDraft() || store.clipEditBlocked(owner);
  const header = (track: number, control = ".clip-row-button") =>
    viewport.querySelector<HTMLElement>(`[data-clip-row="${track}"] ${control}`);
  const previewOrigin = (row: ClipRow) => row.placements.reduce((start, placement) =>
    placement.muted || placement.kind === "automation" ? start : Math.min(start, placement.start), Infinity);
  const previewBlocked = () => terminalEditing() || store.documentDecisionActive() || store.documentLoadPending;
  function previewTrack(row: ClipRow, origin: number) {
    if (previewBlocked() || row.muted || !Number.isFinite(origin)) return;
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
      if (generation === store.documentIdentity().generation) store.setError(String(error));
    }
  }
  async function edit(id: number | { track: number; control?: string }, run: () => Promise<boolean>, owner?: DraftReader) {
    if (blocked(owner)) return false;
    const generation = store.documentIdentity().generation;
    const opener = typeof id === "number" ? button(id) : header(id.track, id.control);
    let restore = opener === document.activeElement;
    // A different focused placement can also disappear in the same snapshot.
    const moved = (event: FocusEvent) => {
      if (event.relatedTarget && event.relatedTarget !== document.body) restore = false;
    };
    opener?.addEventListener("focusout", moved);
    try {
      if (!await run()) return false;
      if (!restore || opener?.isConnected || !viewport.isConnected ||
        document.activeElement !== document.body || generation !== store.documentIdentity().generation ||
        store.documentLoadPending) return true;
      if (typeof id !== "number") {
        header(id.track, id.control)?.focus({ preventScroll: true });
        return true;
      }
      if (store.selectedPlacementId() !== id) return true;
      // A move can land outside the mounted range. Reveal the replacement
      // using its committed position, never the stale prompt coordinates.
      for (const row of rows()) {
        const placement = row.placements.find(p => p.id === id);
        if (placement) { reveal(row, placement); break; }
      }
      return true;
    }
    catch (err) {
      if (generation === store.documentIdentity().generation) store.setError(String(err));
      return false;
    }
    finally {
      opener?.removeEventListener("focusout", moved);
    }
  }
  const at = (clientX: number) => Math.max(0, (clientX - ruler.getBoundingClientRect().left) / scale());
  function snappedAt(x: number) {
    const division = gridDivision();
    return Math.round(at(x) * division) + "/" + division + "q";
  }
  const [drop, setDrop] = createSignal<{ track: number; start: number; duration: number }>();
  createEffect(() => { if (!resourceDrag()) setDrop(undefined); });
  function dropResource(e: DragEvent, row: ClipRow, commit: boolean) {
    const resource = resourceDrag();
    if (!resource) return;
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = "copy";
    if (!commit) {
      const start = snapQuarterToGrid(at(e.clientX), gridDivision());
      const bar = clock().barBeatAt(start).bar;
      setDrop({ track: row.id, start,
        duration: resource.duration ?? clock().barStartQuarter(bar + 1) - clock().barStartQuarter(bar) });
      return;
    }
    endResourceDrag();
    void placeResource(resource, { trackId: row.id, start: snappedAt(e.clientX) });
  }
  let cancel: (() => void) | undefined;
  createEffect(on(rows, () => {
    cancel?.();
    clearReveal();
    setRename(undefined);
    setPrompt(undefined);
  }, { defer: true }));
  createEffect(() => { if (terminalEditing() && dragging()) cancel?.(); });
  function gesture(e: PointerEvent & { currentTarget: Element }, row?: ClipRow, p?: ClipRowPlacement) {
    if (e.button !== 0 || isSecondaryClick(e) || store.documentLoadPending) return;
    // Selecting a different placement can drop the active editor fields.
    if (p && (blocked() || !store.selectPlacement(p.id))) return;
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
    if (!p) {
      e.preventDefault();
      viewport.focus({ preventScroll: true });
      setSeeking(start);
    } else if (row) batch(() => {
      setHeldByRow(row.id, p.id);
      setDragging(true);
    });
    const releaseDrag = p ? holdDocumentWrite(() => generation === store.documentIdentity().generation) : undefined;
    cancel = beginPointerDrag({
      // The handle changes layers when a drag crosses the divider.
      element: row ? e.currentTarget : ruler, pointerId: e.pointerId, cursor: edge ? "ew-resize" : undefined,
      onMove(x, y) {
        if (!current()) { cancel?.(); return; }
        if (!p) { setSeeking(at(x)); return; }
        if (!owner && Math.hypot(x - e.clientX, y - e.clientY) < 5) return;
        owner ??= beginBlockGesture(edge ? "resize" : "move");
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
        setSeeking(undefined);
        try {
          if (!committed || !release || !current()) return;
          if (!p) { void store.seek(at(release.clientX)); return; }
          if (owner === undefined) return;
          // Pointer capture can deliver a release after scrolling or crossing
          // a row boundary without another move. The ghost is only a preview.
          const end = dropTarget(release.clientX, release.clientY);
          if (!end) return;
          if (edge) {
            const q = edge === "start" ? end.start : end.start + end.duration;
            if (q !== p[edge]) void edit(p.id, () => store.trimPlacement(p.id, edge,
              Math.round(q * division) + "/" + division + "q", revision));
            return;
          }
          if (row?.id === end.row && p.start === end.start) return;
          // Vertical motion must preserve the source expression, including exact time.
          const text = p.start === end.start ? p.startExpression : Math.round(end.start * division) + "/" + division + "q";
          if (text) void edit(p.id, () => store.movePlacement(p.id, end.row, text, revision));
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
    if (p && canSelectPlacement(p.id)) store.selectPlacement(p.id);
    const revision = store.documentRevision();
    const generation = store.documentIdentity().generation;
    const current = () => generation === store.documentIdentity().generation &&
      store.documentRevision() === revision && rows().includes(row) && !terminalEditing();
    const keyboard = !("clientX" in e) || (!e.clientX && !e.clientY);
    const rect = opener.getBoundingClientRect();
    const x = keyboard ? rect.left : e.clientX;
    const y = keyboard ? rect.bottom : e.clientY;
    const labels = labelActions({
      row, placement: p, uses: p ? uses().get(p.clipId) ?? 1 : 0, anchor: opener,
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
      const origin = previewOrigin(row);
      openContextMenu({ ...menu, items: [
        { type: "heading", label: row.name }, ...labels, { type: "separator" },
        { label: t("resources.newClip"), disabled: blocked() || !Number.isFinite(cursor()), onSelect: () => {
          if (current() && !blocked()) openNewClip({ trackId: row.id, start: cursor() + "q" });
        } },
        { label: t("arrangement.insertTrackBefore"), disabled: blocked(), onSelect: () => {
          if (current()) void addTrack({ kind: "before", track: row.id }, opener);
        } },
        { label: t("arrangement.insertTrackAfter"), disabled: blocked(), onSelect: () => {
          if (current()) void addTrack({ kind: "after", track: row.id }, opener);
        } },
        { label: t("tooltip.preview"), disabled: row.muted || !Number.isFinite(origin),
          onSelect: () => preview({ kind: "track", id: row.id }, origin, row.name) },
      ] });
      return;
    }
    const sameTime = row.placements.filter(v => keyboard ? v.start < p.end && v.end > p.start
      : v.start <= at(x) && v.end > at(x));
    const items: ContextMenuItem[] = [
      { type: "heading", label: p.label }, ...labels, { type: "separator" },
      { label: t("clipEditor.open"), disabled: !canSelectPlacement(p.id),
        onSelect: () => { if (current() && canSelectPlacement(p.id)) showClipEditor(p.id); } },
      { label: t("menu.clip.preview"), disabled: row.muted || p.muted || p.kind === "automation",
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
          if (current()) void edit(p.id, () => store.movePlacement(p.id, other.id, p.startExpression!, revision));
        },
      })),
    });
    if (p.shared) items.push({ label: t("arrangement.unique"), disabled: blocked(), onSelect: () => {
      if (current()) setPrompt({ placement: p, track: row.id, unique: true });
    } });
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

  const details = (row: ClipRow, p: ClipRowPlacement) => clipInfo(row, p, clock(), uses().get(p.clipId)!);
  onMount(() => {
    resizeViewport();
    // Register after the shared observer so both read scrollLeft before any writes.
    const scrolled = () => scroll();
    viewport.addEventListener("scroll", scrolled, { passive: true });
    const fromEditor = (event: Event) => {
      const id = (event as CustomEvent<{id: number}>).detail?.id;
      if (id !== store.selectedPlacementId()) return;
      for (const row of rows()) {
        const p = row.placements.find(p => p.id === id);
        if (p) { reveal(row, p, false); break; }
      }
    };
    window.addEventListener("oc:reveal-placement", fromEditor);
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(resizeViewport) : null;
    observer?.observe(viewport);
    const commands = [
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
      commands.forEach(dispose => dispose());
    });
  });
  return <div class="timeline-panel clip-arrangement" aria-busy={terminalEditing()} onPointerDown={() => panelStore.setActiveRegion("timeline")}>
    <picker.View />
    <div class="clip-scroll" ref={viewport} tabIndex={-1} onWheel={wheel}>
      <div class="clip-sheet" style={{ width: `calc(var(--track-header-width) + ${px(width())})`, "--clip-cursor-wing": px(cursorWing) }}>
        <div class="clip-axis">
          <div ref={gutter} class="clip-gutter" aria-hidden="true" />
          <div ref={ruler} class="clip-bars" role="slider" tabIndex={0}
            aria-label={t("arrangement.seek")} aria-valuemin={0} aria-valuemax={Math.max(total(), cursor())}
            aria-valuenow={seeking() ?? cursor()} aria-valuetext={positionLabel(clock(), seeking() ?? cursor())}
            onPointerDown={e => gesture(e)}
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
        <div class="clip-lines">
          <div class="clip-grid-span" style={{ width: px(spanWidth()) }}>
            {beatTicks()}
            <For each={marks().bars}>{bar => <i style={{ left: barLeft(bar) }} />}</For>
          </div>
          <b hidden={cursorOffset() < 0} style={{ left: px(playheadX()) }} />
        </div>
        <For each={rows()}>{(row, index) => {
          const [nearby, setNearby] = createSignal(false);
          const [focused, setFocused] = createSignal<ClipRowPlacement>();
          const trackPreviewStart = previewOrigin(row);
          const previewAction = createMemo(() => store.authoredPreviewAction({ kind: "track", id: row.id }));
          const previewLabel = () => t(previewAction() === "pause" ? "tooltip.previewPause"
            : previewAction() === "resume" ? "tooltip.previewResume" : "tooltip.preview");
          const muteLabel = () => t(row.muted ? "menu.track.unmute" : "menu.track.mute");
          const solo = () => store.clipSoloTracks().includes(row.id);
          const soloLabel = () => t(solo() ? "menu.track.unsolo" : "menu.track.solo");
          const ordered = [...row.placements].sort((a, b) => rank(a) - rank(b) || (b.end - b.start) - (a.end - a.start));
          const spanIndex = new ClipSpanIndex(ordered);
          const positions = new Map(ordered.map((p, i) => [p.id, i]));
          const shown = () => nearby() || !!focused() || revealedByRow[row.id] !== undefined ||
            openByRow[row.id] !== undefined || heldByRow[row.id] !== undefined;
          createEffect(() => {
            if (nearby() && revealedByRow[row.id] !== undefined && revealRow === row.id) clearReveal();
          });
          // Stagger the rows so aligned clip boundaries don't mount every row at
          // once. Even a scrollbar jump gets half a screen of overscan immediately.
          const origin = createMemo(() => {
            if (!shown()) return 0;
            const step = available() / 2;
            const phase = (index() * 3 % 8) / 8;
            return (Math.floor(scrollLeft() / step + phase) - phase) * step;
          });
          const visible = createMemo(() => {
            if (!shown()) return [];
            const left = (origin() - available() / 2) / scale();
            const right = (origin() + 2 * available()) / scale();
            const keep = new Set(spanIndex.query(left, right));
            for (const id of [focused()?.id, heldByRow[row.id], openByRow[row.id], revealedByRow[row.id]]) {
              const at = id === undefined ? undefined : positions.get(id);
              if (at !== undefined) keep.add(at);
            }
            return [...keep].sort((a, b) => a - b).map(at => ordered[at]);
          }, [], { equals: (a, b) => a.length === b.length && a.every((p, i) => p === b[i]) });
          return <div class="clip-row" data-clip-row={row.id} ref={el => visibility.observe(el, setNearby)}
            style={{ "--row-ink": row.color || "var(--track-color-" + (index() % 8) + ")" }}>
            <div class="clip-gutter clip-track-header">
              <button type="button" class="clip-row-button" aria-haspopup="menu"
                aria-label={String(index() + 1).padStart(2, "0") + " " + row.name}
                aria-description={row.muted ? t("tooltip.muted") : undefined}
                onContextMenu={e => context(e, row)} onClick={e => context(e, row)}
                onKeyDown={e => {
                  if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) context(e, row);
                }}>
                <small>{String(index() + 1).padStart(2, "0")}</small>
                <span title={row.name}>{row.name}</span>
              </button>
              <button type="button" aria-label={row.name + " · " + previewLabel()}
                aria-pressed={previewAction() === "pause"} disabled={previewBlocked() || row.muted || !Number.isFinite(trackPreviewStart)}
                onClick={() => previewTrack(row, trackPreviewStart)} {...useTooltip(previewLabel)}>
                {previewAction() === "pause" ? "Ⅱ" : "▸"}
              </button>
              <button type="button" data-track-action="mute" aria-label={row.name + " · " + muteLabel()}
                aria-pressed={row.muted} disabled={blocked()} {...useTooltip(muteLabel)} onClick={e => {
                  e.currentTarget.focus({ preventScroll: true });
                  const captured = store.captureLabelEdit();
                  void edit({ track: row.id, control: '[data-track-action="mute"]' },
                    () => captured({ action: "track_mute", id: row.id, muted: !row.muted }));
                }}>M</button>
              <button type="button" aria-label={row.name + " · " + soloLabel()} aria-pressed={solo()}
                disabled={previewBlocked()} aria-disabled={store.clipSoloPending()} {...useTooltip(soloLabel)}
                onClick={() => { void store.setClipTrackSolo(row.id, !solo()); }}>S</button>
            </div>
            <div class="clip-band" inert={terminalEditing()}
              onDblClick={e => {
                if (e.target === e.currentTarget) openNewClip({ trackId: row.id, start: snappedAt(e.clientX) });
              }}
              onDragOver={e => dropResource(e, row, false)}
              onDrop={e => dropResource(e, row, true)}
              onDragLeave={e => {
                if (!(e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget))) setDrop(undefined);
              }}
              onFocusOut={e => {
              if (!(e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget))) setFocused(undefined);
            }} onPointerDown={e => { if (e.target === e.currentTarget) gesture(e); }}>
              <PlacementButtons placements={visible()} width={spanWidth()}>{p => {
                const duration = p.end - p.start;
                const count = instrumentCount(p);
                const badge = () => count > 1 && showsInstrumentCount(duration);
                const title = () => count > 1 ? t("timeline.playlistNoteGroup", { name: p.label, count }) : p.label;
                const missing = () => !!p.file && peaksMissing(p.file);
                return <button class="clip-use" classList={{ inactive: row.muted || p.muted || dormant().has(p.clipId) }}
                  data-placement={p.id} data-kind={p.kind} aria-haspopup="menu"
                  aria-label={title() + (p.muted || row.muted ? " · " + t("tooltip.muted") : "")}
                  aria-description={dormant().has(p.clipId) ? t("clipEditor.hostedReceiverChanged") : undefined}
                  aria-pressed={isSelected(p.id)}
                  style={{ left: `${p.start * 100 / total()}%`, width: `${(p.end - p.start) * 100 / total()}%`, "--clip-ink": p.color || "var(--row-ink)" }}
                  onFocus={() => setFocused(p)}
                  onPointerDown={e => gesture(e, row, p)}
                  onClick={e => {
                    if (!canSelectPlacement(p.id) || !store.selectPlacement(p.id)) return;
                    tabOpener = undefined;
                    // WebKit leaves pointer-clicked buttons unfocused, so
                    // Tab would otherwise skip the selected placement.
                    focusEditorSelection(e);
                  }}
                  onDblClick={() => { if (canSelectPlacement(p.id)) showClipEditor(p.id); }}
                  onKeyDown={e => {
                    if (terminalEditing()) return;
                    // After Escape restores focus, the next Tab leaves the block.
                    if (e.key === "Tab" && !e.shiftKey && !e.altKey && !e.metaKey && !e.ctrlKey
                      && !e.defaultPrevented && !e.isComposing && !e.repeat && !blocked() && p.kind === "notes") {
                      if (tabOpener === e.currentTarget) tabOpener = undefined;
                      else if (picker.open(p.id)) {
                        retainOpener(row.id, p.id);
                        tabOpener = e.currentTarget;
                        e.preventDefault();
                        e.stopPropagation();
                      }
                    }
                    if (e.key === "Enter" && !e.isComposing) {
                      e.preventDefault();
                      e.stopPropagation();
                      if (canSelectPlacement(p.id)) showClipEditor(p.id);
                    }
                    if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) context(e, row, p);
                  }}
                  onContextMenu={e => context(e, row, p)}
                  {...useTooltip(() => ({ title: title(), subtitle: missing() ? t("arrangement.noWave") : undefined,
                    rows: details(row, p) }))}>
                  <Show when={showsCaption(duration)}>
                    <i class="clip-trim" data-trim="start" aria-hidden="true" />
                    <i class="clip-trim" data-trim="end" aria-hidden="true" />
                    <span>{caption(p, duration * scale() - (badge() ? 29 : 0))}</span>
                    <Show when={badge()}><small>♪ {count}</small></Show>
                  </Show>
                  <Show when={nearby() && showsPicture(duration)}>
                    <div class="clip-picture" classList={{ "no-media": missing() }}>
                      <ClipThumbnail placement={p} kind={p.kind} file={p.file} data={p.data} start={p.start}
                        stereoOffset={p.stereoOffset} duration={duration} pass={p.pass} offset={p.offset} clock={clock()} />
                    </div>
                  </Show>
                </button>;
              }}</PlacementButtons>
              <Show when={drop()?.track === row.id}>
                <div class="clip-drop" style={{ left: px(drop()!.start * scale()), width: px(drop()!.duration * scale()) }}>
                  {resourceDrag()?.label}
                </div>
              </Show>
              <Show when={ghost()?.row === row.id}>
                <div class="clip-drop" style={{ left: px(ghost()!.start * scale()), width: px(ghost()!.duration * scale()) }} />
              </Show>
            </div>
          </div>;
        }}</For>
        <Show when={!uses().size}>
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
      <div class="timeline-zoom-bar"><label class="timeline-grid-label">{t("menu.grid.grid")}
        <select class="timeline-grid-select" value={gridDivision()} onChange={e => setGridDivision(Number(e.currentTarget.value))}>
          <For each={GRID_OPTIONS}>{option => <option value={option.value}>{gridOptionLabel(option)}</option>}</For>
        </select>
      </label></div>
    </div>
    <Show when={rename()} keyed>{target => <InlineTimelineName target={target}
      close={() => { if (rename() === target) setRename(undefined); }} />}</Show>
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
            : store.movePlacement(p.id, item.track, value, revision));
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
