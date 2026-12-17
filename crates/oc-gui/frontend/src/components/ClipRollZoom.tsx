import { focusAfterZoom } from "../utils/editorFocus";
import { createSignal, onCleanup, onMount } from "solid-js";
import { i18n } from "../stores/i18n";

type Point = { clientX: number; clientY: number };
const clamp = (value: number, low: number, high: number) => Math.min(high, Math.max(low, value));
const maxWidth = 64000;
const minGrid = 96;

// The roll owns its viewport. Neither timeline zoom nor editor scale changes
// a musical position. Percentage-based notes use the measured grid for hits.
export function createRollZoom(
  elements: () => { viewport: HTMLElement; grid: HTMLElement; lanes: HTMLElement },
  end: () => number,
  gutter: () => number,
  cancelDrag: () => void,
) {
  const [scale, setScale] = createSignal<number | "fit">();
  const [height, setHeight] = createSignal<number>();
  const board = () => {
    const px = scale();
    // The lane column and the zoom limits must reserve the same width.
    const inset = gutter();
    const lanes = { "--ce-gutter": inset + "px" };
    if (px === "fit") return { ...lanes, width: "100%" };
    const width = clamp(inset + end() * (px ?? 50), inset + minGrid, maxWidth) + "px";
    return px === undefined ? { ...lanes, "min-width": width } : { ...lanes, width };
  };

  type Pinch = { width: number; scale: number; position?: number };
  function zoom(rows: boolean, factor: number, point?: Point, start?: Pinch) {
    const { viewport, grid, lanes } = elements();
    const rect = viewport.getBoundingClientRect();
    const unit = viewport.offsetWidth && rect.width ? rect.width / viewport.offsetWidth : 1;
    const horizontal = Math.max(0, viewport.clientWidth - grid.offsetLeft);
    const width = grid.offsetWidth;
    if (!width || !Number.isFinite(factor) || factor <= 0) return;
    cancelDrag();
    if (rows) {
      const before = lanes.firstElementChild?.getBoundingClientRect().height;
      if (!before) return;
      const anchor = point ? clamp((point.clientY - rect.top) / unit, 0, viewport.clientHeight) : viewport.clientHeight / 2;
      const y = viewport.scrollTop + anchor;
      const next = clamp(Math.round(before / unit * factor), 12, 64);
      setHeight(next);
      viewport.scrollTop = y * next * unit / before - anchor;
    } else {
      const anchor = point ? clamp((point.clientX - rect.left) / unit - grid.offsetLeft, 0, horizontal) : horizontal / 2;
      const position = start?.position ?? (viewport.scrollLeft + anchor) / width;
      if (start) start.position = position;
      const next = clamp(Math.round((start?.width ?? width) * factor), minGrid, maxWidth - gutter());
      setScale(next / end());
      viewport.scrollLeft = position * next - anchor;
    }
  }

  function fit() {
    cancelDrag();
    setScale("fit");
    elements().viewport.scrollLeft = 0;
  }

  onMount(() => {
    const { viewport, lanes } = elements();
    function wheel(event: WheelEvent) {
      if (!(event.ctrlKey || event.metaKey || event.altKey) || !event.deltaY) return;
      event.preventDefault();
      event.stopPropagation();
      const rows = event.altKey || lanes.contains(event.target as Node);
      const delta = event.deltaY * (event.deltaMode === 0 ? 1 : 32);
      const factor = Math.exp(-Math.sign(delta) * clamp(Math.abs(delta) / 320, rows ? 0.05 : 0.01, 0.24));
      zoom(rows, factor, event);
    }
    // WebKit emits cumulative scale events instead of Ctrl-wheel for pinch.
    let start: Pinch | undefined;
    function pinch(event: Event) {
      const gesture = event as Event & Point & { scale: number };
      if (!Number.isFinite(gesture.scale) || gesture.scale <= 0) return;
      event.preventDefault();
      if (event.type === "gesturestart") {
        start = { width: elements().grid.offsetWidth, scale: gesture.scale };
      } else if (start) {
        // Round only the final size. High-resolution trackpads can emit
        // many updates smaller than one layout pixel.
        zoom(false, gesture.scale / start.scale, Number.isFinite(gesture.clientX) ? gesture : undefined, start);
      }
    }
    viewport.addEventListener("wheel", wheel, { passive: false });
    viewport.addEventListener("gesturestart", pinch, { passive: false });
    viewport.addEventListener("gesturechange", pinch, { passive: false });
    onCleanup(() => {
      viewport.removeEventListener("wheel", wheel);
      viewport.removeEventListener("gesturestart", pinch);
      viewport.removeEventListener("gesturechange", pinch);
    });
  });

  function Controls() {
    const t = i18n.t;
    return <div class="ce-zoom" onClick={e => focusAfterZoom(e, elements().viewport)}>
      <button type="button" data-zoom="time-out" aria-label={t("clipEditor.timeOut")} title={t("clipEditor.timeOut")} onClick={() => zoom(false, 0.8)}>−</button>
      <button type="button" data-zoom="fit" aria-label={t("clipEditor.fit")} title={t("clipEditor.fit")} onClick={fit}>↔</button>
      <button type="button" data-zoom="time-in" aria-label={t("clipEditor.timeIn")} title={t("clipEditor.timeIn")} onClick={() => zoom(false, 1.25)}>+</button>
      <button type="button" data-zoom="row-out" aria-label={t("clipEditor.rowOut")} title={t("clipEditor.rowOut")} onClick={() => zoom(true, 0.8)}>↕−</button>
      <button type="button" data-zoom="row-in" aria-label={t("clipEditor.rowIn")} title={t("clipEditor.rowIn")} onClick={() => zoom(true, 1.25)}>↕+</button>
    </div>;
  }
  return { Controls, board, height: () => height() ? height() + "px" : undefined, compact: () => (height() ?? 20) < 16 };
}
