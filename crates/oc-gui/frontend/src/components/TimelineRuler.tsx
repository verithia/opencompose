import { createEffect, on, Show, createSignal, onCleanup } from "solid-js";
import { store } from "../stores/project";
import { i18n } from "../stores/i18n";
import type { BarBeat, Marker } from "../types/project";
import { projectClock } from "../utils/projectClock";
import { clipPosition } from "../utils/clipRows";
import { openContextMenu } from "./ContextMenu";
import { TextPromptDialog } from "./TextPromptDialog";
import { isSecondaryClick } from "../stores/gesture";
import { beginPointerDrag } from "../utils/pointerDrag";
import type { ClipSpan } from "../utils/clipSpanIndex";
import { useTooltip } from "./Tooltip";

interface Ruler {
  at: (x: number) => number;
  focus: () => void;
}

export function RulerRanges(props: Ruler & { scale: number; onContextMenu?: (e: MouseEvent) => void }) {
  const [preview, setPreview] = createSignal<ClipSpan>();
  let stop: (() => void) | undefined;
  onCleanup(() => stop?.());
  function drag(e: PointerEvent & { currentTarget: HTMLElement }) {
    if (e.button !== 0 || isSecondaryClick(e) || store.loopPending() || store.documentLoadPending) return;
    e.preventDefault();
    e.stopPropagation();
    props.focus();
    const point = props.at;
    const generation = store.documentIdentity().generation;
    const start = point(e.clientX), scale = props.scale, revision = store.documentRevision();
    stop = beginPointerDrag({
      element: e.currentTarget, pointerId: e.pointerId,
      onMove(x) {
        const end = point(x);
        setPreview({ start: Math.min(start, end), end: Math.max(start, end) });
      },
      onEnd(committed) {
        const span = preview();
        stop = undefined;
        setPreview(undefined);
        if (committed && span && span.end > span.start && scale === props.scale &&
            generation === store.documentIdentity().generation && revision === store.documentRevision())
          void store.setLoopRegion(span.start, span.end);
      },
    });
  }
  const style = ({start, end}: ClipSpan) => ({
    left: start * props.scale + "px", width: Math.max(2, (end - start) * props.scale) + "px",
  });
  return <>
    <Show when={preview() ?? store.loopRegion()}>{region =>
      <div class="timeline-loop-band" data-loop-band classList={{ "loop-armed": store.loop().enabled }} style={style(region())} />
    }</Show>
    <Show when={store.punchRegion()}>{region =>
      <div class="timeline-punch-band" data-punch-band classList={{ "punch-armed": store.punch().enabled }} style={style(region())} />
    }</Show>
    <Show when={store.markerBusy() || store.markerError() || store.loopPending() || store.loopError() || store.loop().clamped}>
      <div class="timeline-marker-status" role="status">
        <Show when={store.markerBusy()}>
          <span>{i18n.t("marker.saving")}</span>
        </Show>
        <Show when={!store.markerBusy() && store.markerError()}>
          <span>{i18n.t("marker.failed", { message: store.markerError() ?? "" })}</span>
        </Show>
        <Show when={!store.markerError() && store.loopPending()}>
          <span>{i18n.t("loop.pending")}</span>
        </Show>
        <Show when={!store.markerError() && !store.loopPending() && store.loopError()}>
          <span>{i18n.t("loop.failed", { message: store.loopError() ?? "" })}</span>
        </Show>
        <Show when={!store.markerError() && !store.loopPending() && !store.loopError() && store.loop().clamped}>
          <span>{i18n.t("loop.clamped")}</span>
        </Show>
      </div>
    </Show>
    <div class="timeline-loop-strip" data-loop-strip onPointerDown={drag} onContextMenu={props.onContextMenu}
      aria-label={i18n.t("loop.stripLabel")} {...useTooltip(() => i18n.t("loop.stripHint"))} />
  </>;
}

/** Both project views use the same pointer lifecycle, confirmation and stale-edit guards. */
export function createRulerMarkers(options: Ruler & {
  scale: () => number;
  blocked?: () => boolean;
  position?: (quarter: number) => BarBeat;
}) {
  const [markerRename, setMarkerRename] = createSignal<Marker | null>(null);
  const [markerDelete, setMarkerDelete] = createSignal<Marker | null>(null);
  const [drag, setDrag] = createSignal<{ marker: Marker; beat: number }>();
  let stop: (() => void) | undefined;
  onCleanup(() => stop?.());
  createEffect(on([store.documentRevision, () => store.documentIdentity().generation], () => {
    setMarkerRename(null);
    setMarkerDelete(null);
    stop?.();
  }, { defer: true }));
  const blocked = () => store.markerBusy() || options.blocked?.();
  const quarter = (marker: Marker) => clipPosition(marker.position, projectClock(store.project.properties));
  const preview = (marker: Marker) => drag()?.marker === marker ? drag()!.beat : null;
  const rename = (marker: Marker) => { if (!blocked()) setMarkerRename(marker); };
  function start(event: PointerEvent, marker: Marker) {
    if (event.button !== 0 || isSecondaryClick(event) || store.documentLoadPending) return;
    event.preventDefault();
    event.stopPropagation();
    options.focus();
    const origin = event.clientX, revision = store.documentRevision(), scale = options.scale();
    stop = beginPointerDrag({
      element: event.currentTarget as HTMLElement, pointerId: event.pointerId,
      onMove(x) {
        if (!drag() && Math.abs(x - origin) < 4) return;
        if (!blocked()) setDrag({ marker, beat: Math.max(0, options.at(x)) });
      },
      onEnd(committed) {
        const moved = drag();
        stop = undefined;
        setDrag(undefined);
        if (!committed || revision !== store.documentRevision() || scale !== options.scale()) return;
        if (!moved) { void store.seekToMarker(marker.position); return; }
        if (!blocked()) {
          const point = options.position?.(moved.beat) ?? projectClock(store.project.properties).barBeatAt(moved.beat);
          void store.moveMarker(marker.name, point);
        }
      },
    });
  }
  const openMarkerMenu = (event: MouseEvent, marker: Marker) => {
    event.preventDefault();
    event.stopPropagation();
    if (blocked()) return;
    const revision = store.documentRevision(), generation = store.documentIdentity().generation;
    openContextMenu({
      available: () => generation === store.documentIdentity().generation && revision === store.documentRevision(),
      x: event.clientX,
      y: event.clientY,
      className: "clip-context-menu",
      ariaLabel: i18n.t("menu.actions"),
      items: [
        { type: "heading", label: marker.name },
        {
          label: i18n.t("marker.rename"),
          onSelect: () => { if (revision === store.documentRevision()) rename(marker); },
        },
        {
          label: i18n.t("marker.delete"),
          danger: true,
          disabled: store.markerBusy(),
          hint: store.markerBusy() ? i18n.t("marker.saving") : undefined,
          onSelect: () => { if (revision === store.documentRevision()) setMarkerDelete(marker); },
        },
      ],
    });
  };

  function Dialogs() {
    return <>
      {/* Marker rename: the webview has no prompt, so the app owns the dialog. */}
      <Show when={markerRename()}>
        {(marker) => (
          <TextPromptDialog
            title={i18n.t("marker.renameTitle")}
            initial={marker().name}
            onCancel={() => setMarkerRename(null)}
            onConfirm={(name) => {
              const target = marker();
              setMarkerRename(null);
              void store.renameMarker(target.name, name);
            }}
          />
        )}
      </Show>

      {/* Marker delete: a confirmation, because the undo entry is not obvious. */}
      <Show when={markerDelete()}>
        {(marker) => (
          <div
            class="text-prompt-overlay"
            onPointerDown={(event) => {
              if (event.target === event.currentTarget) setMarkerDelete(null);
            }}
          >
            <div
              class="text-prompt"
              role="alertdialog"
              aria-modal="true"
              aria-label={i18n.t("marker.deleteTitle")}
              onKeyDown={(event) => {
                if (event.key === "Escape") {
                  event.preventDefault();
                  event.stopPropagation();
                  setMarkerDelete(null);
                }
              }}
            >
              <div class="text-prompt-label">
                <span>{i18n.t("marker.deleteTitle")}</span>
                <p>{i18n.t("marker.deleteBody", { name: marker().name })}</p>
              </div>
              <div class="text-prompt-actions">
                <button
                  type="button"
                  class="text-prompt-btn"
                  onClick={() => setMarkerDelete(null)}
                >{i18n.t("dialog.cancel")}</button>
                <button
                  type="button"
                  class="text-prompt-btn primary"
                  onClick={() => {
                    const target = marker();
                    setMarkerDelete(null);
                    void store.removeMarker(target.name);
                  }}
                >{i18n.t("marker.delete")}</button>
              </div>
            </div>
          </div>
        )}
      </Show>
    </>;
  }
  return { quarter, preview, start, rename, menu: openMarkerMenu, Dialogs };
}
