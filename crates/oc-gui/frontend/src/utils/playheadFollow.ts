import { createEffect, createSignal } from "solid-js";

/** Playback follows until a horizontal user scroll. Scrubbing temporarily owns
 * the viewport without changing the user's follow preference. */
export function createPlayheadFollow(options: {
  viewport: () => HTMLElement | undefined;
  width: () => number;
  cursor: () => number;
  playing: () => boolean;
  scrubbing: () => boolean;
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
    if (Math.abs(left - lastLeft) >= 1 && !options.scrubbing()) setFollow(false);
    lastLeft = left;
  }
  return { follow, setFollow, scrolled };
}
