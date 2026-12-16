/** Slice passive timeline work across frames. Pointer gestures stay immediate. */
const FRAME_BUDGET_MS = 3;
const prefetch = new Set<() => void>();
const onScreen = new Set<() => void>();
let frame: number | undefined;
let painting = false;

function pending() {
  return onScreen.size > 0 || prefetch.size > 0;
}

function requestPaintFrame() {
  if (painting || frame !== undefined || !pending()) return;
  frame = requestAnimationFrame(() => {
    frame = undefined;
    painting = true;
    try {
      const deadline = performance.now() + FRAME_BUDGET_MS;
      while (pending()) {
        const queue = onScreen.size ? onScreen : prefetch;
        const paint = queue.values().next().value!;
        queue.delete(paint);
        paint();
        if (performance.now() >= deadline) break;
      }
    } finally {
      painting = false;
      requestPaintFrame();
    }
  });
}

export interface FrameWork {
  cancel(): void;
  setOnScreen(visible: boolean): void;
}

export function scheduleFrameWork(paint: () => void, visible = false): FrameWork {
  let queue = visible ? onScreen : prefetch;
  queue.add(paint);
  requestPaintFrame();
  return {
    cancel() {
      queue.delete(paint);
      if (!pending() && frame !== undefined) {
        cancelAnimationFrame(frame);
        frame = undefined;
      }
    },
    setOnScreen(visible) {
      const next = visible ? onScreen : prefetch;
      if (queue === next || !queue.delete(paint)) return;
      next.add(paint);
      queue = next;
    },
  };
}
