import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { createClipRollGrid } from "../../components/ClipRollGrid";
import { setGridDivision } from "../../stores/grid";
import { store } from "../../stores/project";
import { createProjectClock } from "../../utils/projectClock";
import { invokeMock } from "../setup";

// jsdom has no layout. The harness reports the widths a laid-out roll would.
const sizes = new WeakMap<Element, { client?: number; offset?: number }>();
const restore: (() => void)[] = [];
beforeEach(() => {
  for (const name of ["clientWidth", "offsetWidth"] as const) {
    const own = Object.getOwnPropertyDescriptor(HTMLElement.prototype, name);
    Object.defineProperty(HTMLElement.prototype, name, { configurable: true, get(this: HTMLElement) {
      const size = sizes.get(this);
      return (name === "clientWidth" ? size?.client : size?.offset) ?? 0;
    } });
    restore.push(() => own ? Object.defineProperty(HTMLElement.prototype, name, own)
      : delete (HTMLElement.prototype as unknown as Record<string, unknown>)[name]);
  }
  setGridDivision(4);
  invokeMock.mockClear();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  for (const undo of restore.splice(0)) undo();
});

// Three quarters per bar in 3/4, then 6/8 from bar 3: bars start at 0, 3, 6, 9 and 12.
const clock = createProjectClock({ tempo: 120, time_signature: { numerator: 3, denominator: 4 }, key: null, swing: null,
  tempo_map: [], key_map: [], time_sig_map: [{ position: { bar: 3, beat: 1, subdivision: 0 }, numerator: 6, denominator: 8 }] } as never);
const origin = 1.5, length = 12;

type End = { id: number; end: number; min: number; trim: (end: number, revision: number) => void };

function mount(width = 1200, placement: () => End | undefined = () => undefined, clipId?: number) {
  const [grid, setGrid] = createSignal<HTMLDivElement>();
  let viewport!: HTMLDivElement;
  const result = render(() => {
    const timeline = createClipRollGrid(() => ({ viewport, grid: grid()! }), () => clock, () => origin, () => length, placement, () => clipId);
    return <div class="ce-roll" ref={el => { viewport = el; sizes.set(el, { client: 1200 }); }}>
      <timeline.Ruler />
      <div class="ce-grid" ref={el => { sizes.set(el, { offset: width }); setGrid(el); }}><timeline.Grid /></div>
    </div>;
  });
  const ruler = result.container.querySelector<HTMLElement>(".ce-ruler")!;
  const gridElement = result.container.querySelector<HTMLElement>(".ce-grid")!;
  ruler.getBoundingClientRect = () => new DOMRect(0, 0, sizes.get(gridElement)!.offset!, 20);
  const bars = () => Array.from(ruler.querySelectorAll<HTMLElement>(".ce-bar"), bar => [bar.textContent ?? "", parseFloat(bar.style.left)] as const);
  const beats = () => Array.from(gridElement.querySelectorAll<HTMLElement>(".ce-beat"), beat => parseFloat(beat.style.left));
  const resize = (next: number, scroll: number) => {
    sizes.set(gridElement, { offset: next });
    viewport.scrollLeft = scroll;
    fireEvent.scroll(viewport);
  };
  return { ruler, viewport, grid: gridElement, bars, beats, resize };
}

const local = (q: number) => (q - origin) * 100 / length;

it("draws an isolated clip audition from the roll's local origin", () => {
  const [selection, setSelection] = createSignal<{ kind: "clip"; id: number }>({ kind: "clip", id: 42 });
  vi.spyOn(store, "authoredSelection").mockImplementation(selection);
  vi.spyOn(store, "auditionLocalBeats").mockReturnValue(2);
  store.adoptTransport({ playing: false, position_beats: 5, position_seconds: 0, duration_seconds: 30 });
  const { ruler } = mount(1200, undefined, 42);
  const head = () => parseFloat(ruler.querySelector<HTMLElement>(".ce-play-head")!.style.left);
  expect(head()).toBeCloseTo(2 * 100 / length, 6);
  setSelection({ kind: "clip", id: 43 });
  expect(head()).toBeCloseTo(local(5), 6);
});

it("aligns bars and beats to the clip-local clock across a 3/4 to 6/8 change and a 1.5 quarter offset", () => {
  const { bars, beats } = mount();
  for (const [bar, q] of [["2", 3], ["3", 6], ["4", 9], ["5", 12]] as const) {
    const found = bars().find(([label]) => label === bar);
    expect(found?.[1]).toBeCloseTo(local(q), 6);
  }
  // Bar 1 starts before the placement's local zero and stays off the visible ruler.
  expect(bars()[0][1]).toBeLessThan(0);
  // 3/4 beats fall on quarters, 6/8 beats on eighths.
  const visible = beats();
  expect(visible).toContainEqual(expect.closeTo(local(2), 6));
  expect(visible).toContainEqual(expect.closeTo(local(4), 6));
  expect(visible).toContainEqual(expect.closeTo(local(6.5), 6));
  expect(visible).toContainEqual(expect.closeTo(local(9.5), 6));
  expect(visible.some(left => Math.abs(left - local(3.5)) < 1e-6)).toBe(false);
});

it("keeps every line in place through zoom and scroll and bounds work to the visible window", () => {
  const { bars, beats, resize } = mount();
  const before = new Map(bars().map(([label, left]) => [label, left]));
  // Four times the width, scrolled to the middle: the window covers local quarters 3 to 12.
  resize(4800, 2400);
  const after = bars();
  expect(after.map(([label]) => label)).toEqual(["2", "3", "4", "5"]);
  for (const [label, left] of after) expect(left).toBeCloseTo(before.get(label)!, 6);
  expect(Math.min(...beats())).toBeGreaterThanOrEqual(local(4.5) - 1e-6);
  // Narrow zoom keeps every bar line, thins crowded labels and drops beats.
  resize(120, 0);
  expect(bars().map(([label]) => label)).toEqual(["1", "", "3", "", "5"]);
  expect(beats()).toEqual([]);
});

it("drags the play head silently and seeks once on release", async () => {
  const seek = vi.spyOn(store, "seek").mockResolvedValue(true);
  store.adoptTransport({ playing: false, position_beats: 4.5, position_seconds: 0, duration_seconds: 30 });
  const { ruler } = mount();
  const head = () => ruler.querySelector<HTMLElement>(".ce-play-head")!;
  expect(parseFloat(head().style.left)).toBeCloseTo(local(4.5), 6);
  expect(head()).not.toHaveClass("ce-seeking");
  invokeMock.mockClear();
  fireEvent.pointerDown(head(), { button: 0, pointerId: 9, clientX: 300 });
  fireEvent.pointerMove(window, { pointerId: 9, clientX: 600 });
  fireEvent.pointerMove(window, { pointerId: 9, clientX: 905 });
  expect(head()).toHaveClass("ce-seeking");
  expect(parseFloat(head().style.left)).toBeCloseTo(local(origin + 9), 6);
  expect(seek).not.toHaveBeenCalled();
  expect(invokeMock).not.toHaveBeenCalled();
  fireEvent.pointerUp(window, { pointerId: 9, clientX: 905 });
  expect(seek).toHaveBeenCalledTimes(1);
  expect(seek).toHaveBeenCalledWith(origin + 9);
  expect(head()).toHaveClass("ce-seeking");
  await Promise.resolve();
  expect(head()).not.toHaveClass("ce-seeking");
  // A cancelled scrub seeks nothing.
  fireEvent.pointerDown(head(), { button: 0, pointerId: 10, clientX: 300 });
  fireEvent.pointerMove(window, { pointerId: 10, clientX: 400 });
  fireEvent.pointerCancel(window, { pointerId: 10 });
  expect(seek).toHaveBeenCalledTimes(1);
  expect(invokeMock).not.toHaveBeenCalled();
});

it.each([{ button: 0, ctrlKey: true }, { button: 2 }])(
  "ignores a macOS secondary gesture on the ruler and trim handle (%j)", press => {
    vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Macintosh) AppleWebKit/605.1.15");
    const seek = vi.spyOn(store, "seek").mockResolvedValue(true);
    const trim = vi.fn();
    store.adoptTransport({ playing: false, position_beats: 4.5, position_seconds: 0, duration_seconds: 30 });
    const { ruler } = mount(1200, () => ({ id: 7, end: 9.5, min: 1.75, trim }));
    const handle = ruler.querySelector<HTMLElement>(".ce-clip-end")!;
    const original = handle.style.left;
    for (const target of [ruler, handle]) {
      fireEvent.pointerDown(target, { ...press, pointerId: 5, clientX: 800 });
      fireEvent.pointerMove(window, { pointerId: 5, clientX: 1010 });
      expect(handle.style.left).toBe(original);
      expect(ruler.querySelector(".ce-play-head")).not.toHaveClass("ce-seeking");
      fireEvent.pointerUp(window, { pointerId: 5, clientX: 1010 });
    }
    expect(seek).not.toHaveBeenCalled();
    expect(trim).not.toHaveBeenCalled();
  },
);

it("trims the placement end from the ruler handle without seeking", () => {
  const seek = vi.spyOn(store, "seek").mockResolvedValue(true);
  const trim = vi.fn();
  const { ruler } = mount(1200, () => ({ id: 7, end: 9.5, min: 1.75, trim }));
  const handle = ruler.querySelector<HTMLElement>(".ce-clip-end")!;
  expect(handle).toHaveAccessibleName("Clip end");
  expect(parseFloat(handle.style.left)).toBeCloseTo(local(9.5), 6);
  // A press without movement is not a trim.
  fireEvent.pointerDown(handle, { button: 0, pointerId: 4, clientX: 800 });
  fireEvent.pointerUp(window, { pointerId: 4, clientX: 801 });
  fireEvent.pointerDown(handle, { button: 0, pointerId: 5, clientX: 800 });
  fireEvent.pointerMove(window, { pointerId: 5, clientX: 1010 });
  expect(parseFloat(handle.style.left)).toBeCloseTo(local(origin + 10), 6);
  fireEvent.pointerUp(window, { pointerId: 5, clientX: 1010 });
  fireEvent.pointerDown(handle, { button: 0, pointerId: 6, clientX: 800 });
  fireEvent.pointerMove(window, { pointerId: 6, clientX: 0 });
  fireEvent.pointerUp(window, { pointerId: 6, clientX: 0 });
  const revision = store.documentRevision();
  expect(trim.mock.calls).toEqual([[origin + 10, revision], [1.75, revision]]);
  expect(parseFloat(handle.style.left)).toBeCloseTo(local(9.5), 6);
  expect(seek).not.toHaveBeenCalled();
});


it("discards a held trim when a newer resize leaves the placement origin unchanged", () => {
  const before = store.clockTarget();
  let live = before;
  vi.spyOn(store, "clockTarget").mockImplementation(() => live);
  const trim = vi.fn();
  const [end, setEnd] = createSignal(9.5);
  const { ruler } = mount(1200, () => ({ id: 7, end: end(), min: 1.75, trim }));
  const handle = ruler.querySelector<HTMLElement>(".ce-clip-end")!;
  fireEvent.pointerDown(handle, { button: 0, pointerId: 7, clientX: 800 });
  fireEvent.pointerMove(window, { pointerId: 7, clientX: 1010 });
  expect(parseFloat(handle.style.left)).toBeCloseTo(local(origin + 10), 6);
  live = { ...before, revision: before.revision + 1 };
  setEnd(10);
  fireEvent.pointerUp(window, { pointerId: 7, clientX: 1010 });
  expect(trim).not.toHaveBeenCalled();
  expect(parseFloat(handle.style.left)).toBeCloseTo(local(10), 6);

  fireEvent.pointerDown(handle, { button: 0, pointerId: 8, clientX: 850 });
  fireEvent.pointerMove(window, { pointerId: 8, clientX: 1010 });
  fireEvent.pointerUp(window, { pointerId: 8, clientX: 1010 });
  expect(trim).toHaveBeenCalledExactlyOnceWith(origin + 10, live.revision);
});

it("shares the timeline scrub cursor and keeps it visible across both roll edges", () => {
  const { viewport, ruler } = mount(4800);
  try {
    store.setScrubPosition(origin + 10);
    expect(viewport.scrollLeft).toBeGreaterThan(0);
    expect(ruler.querySelector(".ce-play-head")).toHaveClass("ce-seeking");
    store.setScrubPosition(origin);
    expect(viewport.scrollLeft).toBe(0);
    store.setScrubPosition(origin - 1);
    expect(ruler.querySelector(".ce-play-head")).toBeNull();
  } finally {
    store.setScrubPosition(null);
  }
});
