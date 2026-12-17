import { createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import type { ProjectClock } from "../utils/projectClock";
import { musicalGrid } from "../utils/musicalGrid";
import { gridDivision, snapQuarterToGrid } from "../stores/grid";
import { store } from "../stores/project";
import { i18n } from "../stores/i18n";
import { beginPointerDrag } from "../utils/pointerDrag";

// A placement can start part way through a definition. Keep the edit axis
// local, and map ruler hits and the transport back to project quarters.
export function createClipRollGrid(elements: () => { viewport: HTMLElement; grid: HTMLElement },
  clock: () => ProjectClock, origin: () => number, length: () => number) {
  const [windowSize, setWindowSize] = createSignal({ width: 0, left: 0, right: 0 });
  let cancel: (() => void) | undefined;
  onCleanup(() => cancel?.());
  onMount(() => {
    const { viewport, grid } = elements();
    function measure() {
      const size = viewport.clientWidth;
      const x = viewport.scrollLeft;
      const width = grid.offsetWidth;
      const current = windowSize();
      if (width === current.width && x >= current.left && x + size <= current.right) return;
      setWindowSize({ width, left: x - size, right: x + 2 * size });
    }
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(measure);
    observer?.observe(grid);
    observer?.observe(viewport);
    viewport.addEventListener("scroll", measure, { passive: true });
    measure();
    onCleanup(() => { observer?.disconnect(); viewport.removeEventListener("scroll", measure); });
  });
  const scale = () => windowSize().width / length();
  const marks = createMemo(() => {
    const { left, right } = windowSize();
    const px = scale() || 50;
    return musicalGrid(clock(), origin() + Math.max(0, left / px),
      origin() + Math.min(length(), right ? right / px : 1024 / px), px);
  });
  const left = (q: number) => (q - origin()) * 100 / length() + "%";
  function Lines(props: { label?: boolean }) {
    return <>
      <For each={marks().bars}>{bar =>
        <span class="ce-bar" style={{ left: left(clock().barStartQuarter(bar)) }}>
          {props.label && marks().labels.has(bar) ? bar : ""}
        </span>}
      </For>
      <For each={marks().beats}>{q => <span class="ce-beat" style={{ left: left(q) }} />}</For>
    </>;
  }
  const [seeking, setSeeking] = createSignal<number>();
  const cursor = () => seeking() ?? (store.transport().playing ? store.smoothPositionBeats() : store.transport().position_beats);
  function Ruler() {
    return <div class="ce-ruler" title={i18n.t("arrangement.seek")} onPointerDown={e => {
      if (e.button !== 0 || store.documentLoadPending) return;
      const ruler = e.currentTarget;
      const generation = store.documentIdentity().generation;
      const start = origin();
      const at = (x: number) => {
        const rect = ruler.getBoundingClientRect();
        const local = snapQuarterToGrid((x - rect.left) * length() / rect.width, gridDivision());
        return Math.max(0, start + Math.min(local, length()));
      };
      cancel?.();
      setSeeking(at(e.clientX));
      cancel = beginPointerDrag({ element: ruler, pointerId: e.pointerId, onMove: x => setSeeking(at(x)),
        onEnd(ok, release) {
          cancel = undefined;
          setSeeking(undefined);
          if (ok && release && generation === store.documentIdentity().generation && start === origin())
            void store.seek(at(release.clientX));
        },
      });
    }}><Lines label /></div>;
  }
  function Grid() {
    return <div class="ce-grid-lines" aria-hidden="true">
      <Lines />
      <Show when={cursor() >= origin() && cursor() <= origin() + length()}>
        <span class="ce-play-position" style={{ left: left(cursor()) }} />
      </Show>
    </div>;
  }
  return { Ruler, Grid, subdivision: () => scale() / gridDivision() >= 8 ? 100 / length() / gridDivision() + "%" : undefined };
}
