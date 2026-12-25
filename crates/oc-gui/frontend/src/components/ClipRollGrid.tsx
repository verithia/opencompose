import { createPlayheadFollow } from "../utils/playheadFollow";
import { createRulerScrub } from "../utils/rulerScrub";
import { createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import type { ProjectClock } from "../utils/projectClock";
import { musicalGrid } from "../utils/musicalGrid";
import { gridDivision, snapQuarterToGrid } from "../stores/grid";
import { isSecondaryClick } from "../stores/gesture";
import { store } from "../stores/project";
import { i18n } from "../stores/i18n";
import { beginPointerDrag } from "../utils/pointerDrag";

// A placement can start part way through a definition. Keep the edit axis
// local, and map ruler hits and the transport back to project quarters.
type PlacementEnd = { id: number; end: number; min: number; trim: (end: number, revision: number) => void };

export function createClipRollGrid(elements: () => { viewport: HTMLElement; grid: HTMLElement },
  clock: () => ProjectClock, origin: () => number, length: () => number,
  placement: () => PlacementEnd | undefined = () => undefined,
  clipId: () => number | undefined = () => undefined) {
  const [windowSize, setWindowSize] = createSignal({ width: 0, left: 0, right: 0 });
  const [usableWidth, setUsableWidth] = createSignal(0);
  let cancel: (() => void) | undefined;
  onCleanup(() => cancel?.());
  onMount(() => {
    const { viewport, grid } = elements();
    const scrolled = () => { follow.scrolled(); measure(); };
    const follow = createPlayheadFollow({
      viewport: () => viewport,
      width: usableWidth,
      cursor: () => visible(cursor()) ? (cursor() - origin()) * scale() : -1,
      playing: () => store.transport().playing || (store.auditionLocalBeats() !== null && store.playbackPlaying()),
      scrubbing: () => seeking() !== null,
    });
    function measure() {
      const size = viewport.clientWidth;
      setUsableWidth(size - grid.offsetLeft);
      const x = viewport.scrollLeft;
      const width = grid.offsetWidth;
      const current = windowSize();
      if (width === current.width && x >= current.left && x + size <= current.right) return;
      setWindowSize({ width, left: x - size, right: x + 2 * size });
    }
    const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(measure);
    observer?.observe(grid);
    observer?.observe(viewport);
    viewport.addEventListener("scroll", scrolled, { passive: true });
    measure();
    onCleanup(() => { observer?.disconnect(); viewport.removeEventListener("scroll", scrolled); });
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
  const seeking = store.scrubPosition;
  const [trimming, setTrimming] = createSignal<number>();
  const cursor = () => {
    const seek = seeking();
    if (seek !== null) return seek;
    const selection = store.authoredSelection();
    if (selection?.kind === "clip" && selection.id === clipId())
      return origin() + (store.auditionLocalBeats() ?? 0);
    return store.auditionArrangementBeats() ??
      (store.transport().playing ? store.smoothPositionBeats() : store.transport().position_beats);
  };
  const visible = (q: number) => q >= origin() && q <= origin() + length();
  // Scrubbing previews only the head. The transport seeks once on release,
  // so a drag never renders or plays anything on the way.
  function Ruler() {
    let ruler!: HTMLDivElement;
    const local = (x: number) => {
      const rect = ruler.getBoundingClientRect();
      return snapQuarterToGrid((x - rect.left) * length() / rect.width, gridDivision());
    };
    const scrub = createRulerScrub(
      x => Math.max(0, origin() + Math.min(local(x), length())),
      () => elements().viewport.focus({ preventScroll: true }),
    );
    function trim(e: PointerEvent) {
      const edge = placement();
      if (e.button !== 0 || isSecondaryClick(e) || !edge || store.documentLoadPending) return;
      e.preventDefault();
      e.stopPropagation();
      const base = store.clockTarget();
      const start = origin();
      const division = gridDivision();
      const originalLength = length();
      const at = (x: number) => Math.max(edge.min, start + local(x));
      cancel?.();
      let moved = false;
      cancel = beginPointerDrag({ element: e.currentTarget as Element, pointerId: e.pointerId, cursor: "ew-resize",
        onMove(x) {
          moved ||= Math.abs(x - e.clientX) > 3;
          if (moved) setTrimming(at(x));
        },
        onEnd(ok, release) {
          cancel = undefined;
          setTrimming(undefined);
          if (!ok || !release || !moved || store.documentLoadPending) return;
          const live = store.clockTarget();
          const active = placement();
          // A held drag belongs to the placement, document and grid it started on.
          if (base.generation !== live.generation || base.revision !== live.revision ||
              base.content_epoch !== live.content_epoch || base.save_epoch !== live.save_epoch ||
              start !== origin() || originalLength !== length() || division !== gridDivision() ||
              active?.id !== edge.id || active.end !== edge.end) return;
          const end = at(release.clientX);
          if (end !== edge.end) edge.trim(end, base.revision);
        },
      });
    }
    return <div class="ce-ruler" ref={ruler} title={i18n.t("arrangement.seek")}
      onContextMenu={event => event.preventDefault()} onPointerDown={e => {
      if (e.button !== 0 || isSecondaryClick(e) || store.documentLoadPending) return;
      const start = origin();
      cancel?.();
      scrub.start(e, ruler, () => origin() === start);
    }}>
      <Lines label />
      <Show when={visible(cursor())}>
        <span class="ce-play-head" classList={{ "ce-seeking": seeking() !== null }} style={{ left: left(cursor()) }} />
      </Show>
      <Show when={placement()}>{edge =>
        <span class="ce-clip-end" role="separator" aria-orientation="vertical" aria-label={i18n.t("pianoroll.resizeEnd")}
          title={i18n.t("pianoroll.resizeEndHint")} style={{ left: left(trimming() ?? edge().end) }} onPointerDown={trim} />}
      </Show>
    </div>;
  }
  function Grid() {
    return <div class="ce-grid-lines" aria-hidden="true">
      <Lines />
      <Show when={visible(cursor())}>
        <span class="ce-play-position" style={{ left: left(cursor()) }} />
      </Show>
    </div>;
  }
  return { Ruler, Grid, subdivision: () => scale() / gridDivision() >= 8 ? 100 / length() / gridDivision() + "%" : undefined };
}
