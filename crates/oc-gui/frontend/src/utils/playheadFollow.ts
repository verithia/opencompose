import { createEffect, createSignal } from "solid-js";

/** A recording samples absolute positions, including a seek or the last frame.
 * The trailing half of the cursor handle stays inside the viewport. */
export function recordingOrigin(cursor: number, length: number, visible: number) {
  return Math.max(0, Math.min(cursor - visible * 2 / 3, length - visible));
}

/** Use one view for short arrangements and about thirty seconds for long
 * ones. The editor's musical axis stays in quarters across tempo changes. */
export function recordingScale(visible: number, quarters: number, seconds: number) {
  return Math.max(1, visible) / quarters * (seconds > 60 ? seconds / 30 : 1);
}

/** Playback follows until a horizontal user scroll. Scrubbing temporarily owns
 * the viewport without changing the user's follow preference. */
export function createPlayheadFollow(options: {
  viewport: () => HTMLElement | undefined;
  width: () => number;
  cursor: () => number;
  playing: () => boolean;
  scrubbing: () => boolean;
  recording?: { end: () => number; wing: number; sync?: () => void };
}) {
  const [follow, setFollow] = createSignal(true);
  let playing = false;
  let lastLeft = 0;
  createEffect(() => {
    const active = options.playing();
    if (active && !playing) setFollow(true);
    playing = active;
    const scrubbing = options.scrubbing();
    if (!scrubbing && (!active || !follow())) return;
    const x = options.cursor();
    const view = options.viewport();
    if (!view || x < 0) return;
    const width = options.width();
    if (width <= 0) return;
    if (options.recording) {
      const { end, wing, sync } = options.recording;
      view.scrollLeft = recordingOrigin(x, end(), width - wing);
      lastLeft = view.scrollLeft;
      // A hidden webview may defer scroll events until after a snapshot.
      sync?.();
      return;
    }
    const margin = Math.min(40, width / 4);
    const offset = x - view.scrollLeft;
    if (offset > width - margin) view.scrollLeft = x - width * 0.7;
    else if (offset < margin / 2) view.scrollLeft = Math.max(0, x - margin);
    else return;
    // Read back the browser's clamped position before the async scroll event.
    lastLeft = view.scrollLeft;
  });
  function scrolled() {
    const left = options.viewport()?.scrollLeft ?? 0;
    if (!options.recording && Math.abs(left - lastLeft) >= 1 && !options.scrubbing()) setFollow(false);
    lastLeft = left;
  }
  return { follow, setFollow, scrolled };
}
