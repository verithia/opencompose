import { batch } from "solid-js";
import { render } from "solid-js/web";
import { Arrangement, ArrangementHeader } from "./components/Arrangement";
import { peaksPending, peaksVersion } from "./stores/audioPeaks";
import { getProject } from "./stores/projectApi";
import { store } from "./stores/project";
import { projectClock } from "./utils/projectClock";
import "./styles/playthrough.css";

interface CapturePlan {
  duration: number;
  content_epoch: number;
  tracks: number;
}

type FrameState = "pending" | "ready" | "changed" | "failed" | {
  surface: {
    width: number; height: number; left: number; top: number; bottom: number;
    scroll: number; cursor: number; revision: number;
  };
};

// Only the clip sheet has a rigid scrolling body. Derive its bounds from the
// mounted editor rather than duplicating zoom, camera, or row layout rules.
function recordingSurface(root: HTMLElement, revision: number): FrameState {
  const viewport = root.querySelector<HTMLElement>(".clip-scroll");
  const gutter = viewport?.querySelector(".clip-axis .clip-gutter")?.getBoundingClientRect();
  const line = viewport?.querySelector(".clip-lines b")?.getBoundingClientRect();
  if (!viewport || !gutter || !line || line.width <= 0 || viewport.scrollTop !== 0) return "ready";
  const box = viewport.getBoundingClientRect();
  if (box.right !== innerWidth || !Number.isInteger(gutter.right) ||
      !Number.isInteger(viewport.scrollLeft)) return "ready";
  return { surface: {
    width: innerWidth, height: innerHeight, left: gutter.right,
    top: Math.ceil(line.top), bottom: Math.floor(Math.min(line.bottom, box.bottom)),
    scroll: viewport.scrollLeft, cursor: Math.round(line.left + line.width / 2), revision,
  } };
}

declare global {
  interface Window {
    __ocPlaythrough?: CapturePlan;
    __ocPresent?: (seconds: number, regions?: boolean) => FrameState;
  }
}

/** The hidden webview has its own store. It never runs the editor's startup,
 * audio device, transport polling, hotkeys or document subscriptions. */
export async function mountPlaythrough(root: HTMLElement, plan: CapturePlan) {
  const snapshot = await getProject();
  if (!snapshot || snapshot.content_epoch !== plan.content_epoch) {
    window.__ocPresent = () => "changed";
    return;
  }
  if (!store.applyPreviewSnapshot(snapshot)) throw new Error("Invalid recording snapshot");
  const clock = projectClock(store.project.properties);
  const end = clock.quarterAtSeconds(plan.duration);
  if (!Number.isFinite(end) || end <= 0) throw new Error("Invalid recording span");
  let layer!: HTMLDivElement;
  const dispose = render(() => <div class="daw-root playthrough">
    <ArrangementHeader layer={el => { layer = el; }} />
    <div class="daw-body"><div class="daw-main">
      <div class="split-top region-active">
        <Arrangement cursorLayer={layer} recordingSeconds={plan.duration} />
      </div>
    </div></div>
  </div>, root);
  try {
    await document.fonts.ready;
    fitRows(root, plan.tracks);
  } catch (error) {
    dispose();
    throw error;
  }
  let fontsChanged = 0;
  window.__ocPresent = (seconds, regions) => {
    if (!Number.isFinite(seconds) || seconds < 0 || seconds > plan.duration) return "failed";
    batch(() => store.adoptTransport({
      ...store.transport(), playing: true, position_seconds: seconds,
      position_beats: clock.quarterAtSeconds(seconds), duration_seconds: plan.duration,
    }));
    // Webviews can suspend animation frames when hidden. Commit layout now,
    // then wait for newly mounted sample thumbnails and any fallback fonts.
    root.getBoundingClientRect();
    if (document.fonts.status === "loading") {
      fontsChanged++;
      return "pending";
    }
    if (peaksPending()) return "pending";
    return regions ? recordingSurface(root, peaksVersion() + fontsChanged) : "ready";
  };
  return () => {
    delete window.__ocPresent;
    dispose();
  };
}

function fitRows(root: HTMLElement, count: number) {
  const viewport = root.querySelector<HTMLElement>(".clip-scroll, .timeline-lanes");
  if (!viewport || !viewport.clientHeight) throw new Error("No recording viewport");
  const sheet = viewport.querySelector<HTMLElement>(".clip-sheet");
  if (sheet && count) {
    const header = sheet.querySelector<HTMLElement>(".clip-axis")!.offsetHeight +
      (sheet.querySelector<HTMLElement>(".clip-tempo-row")?.offsetHeight ?? 0);
    const height = Math.floor((viewport.clientHeight - header) * 10 / count) / 10;
    const defaultHeight = parseFloat(getComputedStyle(sheet).getPropertyValue("--row-height"));
    if (height > 0 && height < defaultHeight) sheet.style.setProperty("--row-height", height + "px");
  }
  // Score projects can have additional controller and audio rows. Scale
  // the shared scroll surface as a whole, keeping its headers aligned.
  const surface = sheet ?? viewport.querySelector<HTMLElement>(".timeline-scroll-content");
  if (surface && viewport.scrollHeight > viewport.clientHeight) {
    surface.style.transformOrigin = "top left";
    surface.style.transform = "scaleY(" + viewport.clientHeight / viewport.scrollHeight + ")";
  }
}
