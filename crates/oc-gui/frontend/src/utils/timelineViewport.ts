import { batch, onCleanup, onMount } from "solid-js";
import { scheduleFrameWork, type FrameWork } from "./frameWorkQueue";

interface Preload {
  onScreen?: (visible: boolean) => void;
}

interface ObservedRow {
  near: boolean;
  onScreen: boolean;
  shown: boolean;
  pointer: boolean;
  focused: boolean;
  preload?: Preload;
  work?: FrameWork;
  update: (shown: boolean) => void;
}

/** Retain row shells and keep a pointer or focus owner mounted through release. */
export function createTimelineViewport(root: () => HTMLElement | undefined, recording = false) {
  // All rows in a recording are visible. Hidden views get no intersection callbacks.
  const supported = !recording && typeof IntersectionObserver !== "undefined";
  const rows = new Map<HTMLElement, ObservedRow>();
  let nearby: IntersectionObserver | undefined;
  let ahead: IntersectionObserver | undefined;
  let screen: IntersectionObserver | undefined;
  let viewport: HTMLElement | undefined;

  const update = (row: ObservedRow, shown: boolean) => {
    if (shown === row.shown) return;
    row.shown = shown;
    row.update(shown);
  };
  const publish = (row: ObservedRow) => {
    const shown = row.near || row.onScreen || row.pointer || row.focused;
    if (shown && !row.shown && row.preload && !row.pointer && !row.focused) {
      row.work ??= scheduleFrameWork(() => {
        row.work = undefined;
        update(row, true);
      }, row.onScreen);
      row.work.setOnScreen(row.onScreen);
      return;
    }
    row.work?.cancel();
    row.work = undefined;
    update(row, shown);
  };
  const reportNear: IntersectionObserverCallback = entries => batch(() => {
    for (const entry of entries) {
      const row = rows.get(entry.target as HTMLElement);
      if (!row) continue;
      row.near = entry.isIntersecting;
      publish(row);
    }
  });
  const reportScreen: IntersectionObserverCallback = entries => batch(() => {
    for (const entry of entries) {
      const row = rows.get(entry.target as HTMLElement);
      if (!row) continue;
      row.onScreen = entry.isIntersecting;
      row.preload?.onScreen?.(row.onScreen);
      publish(row);
    }
  });
  const observe = (element: HTMLElement, row: ObservedRow) => {
    if (!viewport) return;
    if (row.preload) {
      // Prepare in both directions so a reversal within the margin keeps the controls.
      ahead ??= new IntersectionObserver(reportNear, { root: viewport, rootMargin: "256px 1152px" });
      screen ??= new IntersectionObserver(reportScreen, { root: viewport });
      ahead.observe(element);
      screen.observe(element);
    } else {
      nearby ??= new IntersectionObserver(reportNear, { root: viewport, rootMargin: "256px 384px" });
      nearby.observe(element);
    }
  };
  const enclosing = (target: EventTarget | null): ObservedRow[] => {
    const found: ObservedRow[] = [];
    let element = target instanceof Element ? target : null;
    while (element && element !== viewport) {
      const row = rows.get(element as HTMLElement);
      if (row) found.push(row);
      element = element.parentElement;
    }
    return found;
  };
  const down = (event: PointerEvent) => {
    for (const row of enclosing(event.target)) { row.pointer = true; publish(row); }
  };
  const release = () => {
    for (const row of rows.values()) {
      if (row.pointer) { row.pointer = false; publish(row); }
    }
  };
  const focusIn = (event: FocusEvent) => {
    for (const row of enclosing(event.target)) { row.focused = true; publish(row); }
  };
  const focusOut = (event: FocusEvent) => {
    const retained = new Set(enclosing(event.relatedTarget));
    for (const row of enclosing(event.target)) {
      row.focused = retained.has(row); publish(row);
    }
  };

  onMount(() => {
    const element = root();
    if (!supported || !element) return;
    viewport = element;
    for (const [target, row] of rows) observe(target, row);
    element.addEventListener("pointerdown", down, true);
    element.addEventListener("focusin", focusIn);
    element.addEventListener("focusout", focusOut);
    window.addEventListener("pointerup", release);
    window.addEventListener("pointercancel", release);
    window.addEventListener("blur", release);
    onCleanup(() => {
      nearby?.disconnect();
      ahead?.disconnect();
      screen?.disconnect();
      viewport = undefined;
      element.removeEventListener("pointerdown", down, true);
      element.removeEventListener("focusin", focusIn);
      element.removeEventListener("focusout", focusOut);
      window.removeEventListener("pointerup", release);
      window.removeEventListener("pointercancel", release);
      window.removeEventListener("blur", release);
    });
  });
  return {
    supported,
    observe(element: HTMLElement, update: (shown: boolean) => void, preload?: Preload) {
      if (!supported) {
        preload?.onScreen?.(true);
        update(true);
        return;
      }
      const row: ObservedRow = {
        near: false, onScreen: false, shown: false, pointer: false, focused: false, preload, update,
      };
      rows.set(element, row);
      observe(element, row);
      onCleanup(() => {
        if (preload) {
          ahead?.unobserve(element);
          screen?.unobserve(element);
        } else {
          nearby?.unobserve(element);
        }
        row.work?.cancel();
        rows.delete(element);
      });
    },
  };
}

export type TimelineViewport = ReturnType<typeof createTimelineViewport>;
