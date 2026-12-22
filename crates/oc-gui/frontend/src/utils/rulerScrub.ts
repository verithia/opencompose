import { onCleanup } from "solid-js";
import * as api from "../stores/api";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { recordStore } from "../stores/record";
import { beginPointerDrag } from "./pointerDrag";

/** Keep the drag visible until seek settles. Only the newest gesture can
 * release the shared transport mute, even if an earlier seek finishes late. */
export function createRulerScrub(beatAt: (x: number) => number, focus: () => void) {
  let stop: (() => void) | undefined;
  let epoch = 0;
  function cancel() { stop?.(); }
  onCleanup(cancel);
  function start(e: PointerEvent, element: Element, valid: () => boolean = () => true) {
    if (e.button !== 0) return;
    if (recordStore.recording()) {
      store.setError(i18n.t("toolbar.recordingPlaybackLocked"));
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    focus();
    const owner = ++epoch;
    const generation = store.documentIdentity().generation;
    const muted = store.playbackPlaying() || store.auditionActive() || store.previewTrackIndex() !== null;
    if (muted) void api.transportMute().catch(error => store.setError(String(error)));
    let lastX = e.clientX;
    let beat = beatAt(lastX);
    store.setScrubPosition(beat);
    stop = beginPointerDrag({
      element, pointerId: e.pointerId,
      onMove(x) {
        lastX = x;
        beat = beatAt(x);
        store.setScrubPosition(beat);
      },
      onEnd(committed, release) {
        stop = undefined;
        const settle = () => {
          if (epoch !== owner) return;
          store.setScrubPosition(null);
          if (muted) void api.transportUnmute().catch(error => store.setError(String(error)));
        };
        if (!committed || !valid() || generation !== store.documentIdentity().generation || store.documentLoadPending) return settle();
        // Following the drag can move the ruler under a stationary pointer.
        if (release && release.clientX !== lastX) beat = beatAt(release.clientX);
        store.setScrubPosition(beat);
        void store.seek(beat).then(settle, settle);
      },
    });
  }
  return { start, cancel };
}
