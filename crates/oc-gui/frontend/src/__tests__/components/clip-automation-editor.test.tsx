import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { ClipAutomationEditor } from "../../components/ClipAutomationEditor";
import { i18n } from "../../stores/i18n";
import { store } from "../../stores/project";
import type { ClipAutomationEdit, ClipBase, ClipScope } from "../../stores/projectApi";
import { projectClock } from "../../utils/projectClock";
import * as automationRow from "../../utils/automationRow";
import { applyChange } from "../../stores/editSubtree";
import { synthPointer } from "../helpers/synthRange";
import { invokeMock, makeSnapshot } from "../setup";

const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
const anchorPosition = (quarters: number) => ({
  ...at(1), authored: quarters + "q", exact: {
    anchored: false, has_time: false, musical: { num: quarters * 4, den: 4 }, time: { mantissa: 0, scale: 0 },
  },
});
const lane = {
  target: { MasterMix: { control: "Vol" } },
  step: "Follow",
  points: [
    { id: 10, position: anchorPosition(0), value: { Level: { Db: -12 } }, curve: "stairs" },
    { id: 11, position: anchorPosition(2), value: { Level: { Db: -3 } }, curve: "linear" },
  ],
};
const clip = { id: 3, name: "Fade", content: { Automation: lane } };
const arrangement = (revision = 1, documentStart = 8) => ({
  ...makeSnapshot(),
  document_start: documentStart, content_epoch: revision, revision, save_epoch: 1,
  authored: { playback_gap: null, project: {
    clips: [clip], buses: [], tracks: [{ id: 1, name: "Fader", placements: [1, 2].map(bar => ({
      id: bar + 4, pass: { start: at(bar), end: at(bar + 1) }, content: { Shared: { id: 3, name: clip.name } },
    })) }],
  } },
});
let project: ReturnType<typeof arrangement>;
let answer: () => ReturnType<typeof arrangement> | Promise<ReturnType<typeof arrangement>>;
let changeScope: (scope: ClipScope) => void;
const requests = () => invokeMock.mock.calls.filter(([name]) => name === "clip_automation_points")
  .map(([, args]) => args.request as ClipAutomationEdit & { base: ClipBase });
const button = (name: string | RegExp) => screen.getByRole("button", { name });
const input = (label: string | RegExp) => screen.getByLabelText(label);
const update = (label: string | RegExp, value: string) => fireEvent.input(input(label), { target: { value } });

beforeEach(async () => {
  i18n.setLocale("en");
  invokeMock.mockReset();
  project = arrangement();
  answer = () => arrangement(2);
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return project;
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    if (command === "clip_automation_points") return answer();
    throw new Error("Unexpected command " + command);
  });
  await store.initProject();
  render(() => {
    const [scope, setScope] = createSignal<ClipScope>("linked");
    changeScope = setScope;
    const placement = () => store.authoredRows()[0].placements[0];
    return <ClipAutomationEditor data={placement().data}
      target={{ placement_id: placement().id, clip_id: placement().clipId, scope: scope() }}
      origin={placement().start - placement().offset} length={placement().sourceLength ?? placement().pass + placement().offset}
      revision={store.documentRevision()} clock={projectClock(store.project.properties)} />;
  });
});
afterEach(cleanup);

it("does not rewrite a native number draft when WebKit normalizes the partial decimal", async () => {
  const field = input("Anchor value (dB)") as HTMLInputElement;
  fireEvent.focus(field);
  fireEvent.input(field, { target: { value: "0" } });
  const assign = vi.spyOn(field, "value", "set");
  try {
    // WebKit keeps "0." in its editor while the DOM value remains "0".
    fireEvent.input(field, { inputType: "insertText", data: "." });
    expect(assign).not.toHaveBeenCalled();
  } finally {
    assign.mockRestore();
  }
  fireEvent.input(field, { target: { value: "0.75" } });
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "update", point_id: 10, value: { Level: { Db: .75 } },
  }));
});

it("keeps exact Seconds visible and submits a decimal literal through blur without rounding", async () => {
  const initial = structuredClone(arrangement(2));
  Object.assign(initial.authored.project.clips[0].content.Automation.points[0], {
    value: { Seconds: { exact_mantissa: "1123456789012345678", scale: 18 } },
  });
  store.applyPreviewSnapshot(initial);
  answer = () => {
    const published = structuredClone(initial);
    Object.assign(published, { revision: 3, content_epoch: 3 });
    const change = requests()[0].change;
    if (change.action !== "update" || change.value === undefined) throw new Error("Expected a value update");
    Object.assign(published.authored.project.clips[0].content.Automation.points[0], { value: change.value });
    return published;
  };
  const field = input("Anchor value (s)") as HTMLInputElement;
  expect(field).toHaveValue("1.123456789012345678");
  fireEvent.focus(field);
  fireEvent.input(field, { target: { value: "2." } });
  expect(field).toHaveValue("2.");
  fireEvent.input(field, { target: { value: "2123.456789012345679ms" } });
  fireEvent.blur(field);
  expect(field).toHaveValue("2123.456789012345679ms");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "update", point_id: 10, value: { Seconds: { exact_mantissa: "2123456789012345679", scale: 18 } },
  }));
  await waitFor(() => expect(field).toHaveValue("2.123456789012345679"));
});

it("keeps an unchanged Seconds value out of a position edit and rejects excess precision", async () => {
  const snapshot = structuredClone(arrangement(2));
  Object.assign(snapshot.authored.project.clips[0].content.Automation.points[0], {
    value: { Seconds: { mantissa: 123, scale: 18 } },
  });
  store.applyPreviewSnapshot(snapshot);
  answer = () => ({ ...snapshot, revision: 3, content_epoch: 3 });
  const value = "Anchor value (s)";
  expect(input(value)).toHaveValue("0.000000000000000123");
  update(value, "0.0000000000000001234");
  expect(button("Apply")).toBeDisabled();
  expect(requests()).toEqual([]);
  update(value, "0.000000000000000123");
  update("Clip position", "1q");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({ action: "update", point_id: 10, position: "1q" }));
});

it("inspects graphic anchors and applies position, unit-preserving value and curve as one linked edit", async () => {
  expect(screen.getByRole("group", { name: "Automation curve" })).toBeVisible();
  const first = button("Anchor at 0q");
  first.focus();
  fireEvent.keyDown(first, { key: "ArrowRight" });
  expect(button("Anchor at 2q")).toHaveFocus();
  expect(button("Anchor at 2q")).toHaveAttribute("aria-pressed", "true");
  expect(input("Clip position")).toHaveValue("2q");
  expect(input("Anchor value (dB)")).toHaveValue(-3);
  update("Clip position", "5/2q");
  update("Anchor value (dB)", "-6.5");
  fireEvent.change(input("Curve"), { target: { value: "exponential" } });
  update("Curvature", "-3");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({
    base: { document_start: 8, revision: 1, content_epoch: 1, save_epoch: 1 },
    placement_id: 5, clip_id: 3, scope: "linked", change: {
      action: "update", point_id: 11, position: "5/2q", value: { Level: { Db: -6.5 } },
      shape: { curve: "exponential", curvature: -3 },
    },
  });
});

it("shows compact anchor values and restores exact precision on focus without editing", async () => {
  const snapshot = structuredClone(arrangement(2));
  const point = snapshot.authored.project.clips[0].content.Automation.points[0];
  Object.assign(point, { value: { Number: 0.2368421107530594 } });
  store.applyPreviewSnapshot(snapshot);
  answer = () => snapshot;

  const value = input("Anchor value") as HTMLInputElement;
  expect(value.value).toBe("0.236842");
  value.focus();
  expect(value.value).toBe("0.2368421107530594");
  value.blur();
  expect(value.value).toBe("0.236842");
  expect(button("Apply")).toBeDisabled();
  expect(requests()).toEqual([]);

  update("Clip position", "1/4q");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "update", point_id: 10, position: "1/4q",
  }));
});

it("sends the exact typed anchor value even after the field loses focus", async () => {
  const value = input("Anchor value (dB)") as HTMLInputElement;
  const typed = "-6.123456789";
  value.focus();
  update("Anchor value (dB)", typed);
  expect(value.value).toBe(typed);
  value.blur();
  expect(value.value).toBe("-6.12346");
  value.focus();
  expect(value.value).toBe(typed);
  value.blur();
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "update", point_id: 10, value: { Level: { Db: Number(typed) } },
  }));
});

it("supports keyboard-friendly insertion and deletion in one occurrence", async () => {
  changeScope("occurrence");
  fireEvent.click(button(/Add anchor/));
  expect(input("Clip position")).toHaveValue("9/4q");
  update("Clip position", "1/2q");
  update("Anchor value (dB)", "-8");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "insert", position: "1/2q", value: { Level: { Db: -8 } }, shape: { curve: "linear" },
  }));
  await waitFor(() => expect(button("Delete anchor")).toBeEnabled());
  fireEvent.click(button("Anchor at 2q"));
  fireEvent.click(button("Delete anchor"));
  await waitFor(() => expect(requests()[1]?.change).toEqual({ action: "delete", point_id: 11 }));
  expect(requests().map(request => request.scope)).toEqual(["occurrence", "occurrence"]);
});

it.each([
  { curve: "smooth", field: "Tension", value: "0.25", shape: { curve: "smooth", tension: .25 } },
  { curve: "exponential", field: "Curvature", value: "-3", shape: { curve: "exponential", curvature: -3 } },
])("submits the $field shape of a new anchor", async ({ curve, field, value, shape }) => {
  fireEvent.click(button(/Add anchor/));
  fireEvent.change(input("Curve"), { target: { value: curve } });
  update(field, value);
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "insert", position: "9/4q", value: { Level: { Db: -12 } }, shape,
  }));
});

it("centers visual dots on both endpoints while keeping the buttons as the focusable anchors", () => {
  const snapshot = structuredClone(arrangement(2));
  const [first, last] = snapshot.authored.project.clips[0].content.Automation.points;
  first.value = { Level: { Db: 24 } };
  last.position = anchorPosition(4);
  last.value = { Level: { Db: -60 } };
  store.applyPreviewSnapshot(snapshot);

  const start = button("Anchor at 0q"), end = button("Anchor at 4q");
  const dot = (anchor: HTMLElement) => anchor.querySelector(".ce-envelope-anchor-dot");
  const startDot = dot(start), endDot = dot(end);
  expect(startDot).toHaveAttribute("aria-hidden", "true");
  expect(endDot).toHaveAttribute("aria-hidden", "true");
  expect([start.style.left, start.style.top]).toEqual(["0%", "0%"]);
  expect([end.style.left, end.style.top]).toEqual(["100%", "100%"]);
  start.focus();
  fireEvent.keyDown(start, { key: "End" });
  expect(end).toHaveFocus();
  expect(end).toHaveAttribute("aria-pressed", "true");
  expect(start).toHaveAttribute("aria-pressed", "false");
  expect(dot(start)).toBe(startDot);
  expect(dot(end)).toBe(endDot);
  expect(requests()).toEqual([]);
});

it("draws a dense envelope's off-stride spike without mounting every anchor", () => {
  const snapshot = structuredClone(arrangement(2));
  const points = snapshot.authored.project.clips[0].content.Automation.points;
  points.splice(0, points.length, ...Array.from({ length: 361 }, (_, id) => {
    const position = anchorPosition(id / 90);
    position.exact.musical = { num: id, den: 90 };
    return { id: id + 1000, position, curve: "linear", value: { Level: { Db: id === 1 ? 12 : -12 } } };
  }));
  store.applyPreviewSnapshot(snapshot);
  const graph = screen.getByRole("group", { name: "Automation curve" });
  expect(graph.querySelectorAll("button").length).toBeLessThan(181);
  const path = graph.querySelector(".ce-envelope-line")!.getAttribute("d")!;
  // The master level's range scales the graph, so +12 dB sits 72/84 of the way up.
  expect(path).toMatch(/L2\.22,28\.57/);
});

it("holds from the first resolved time and keeps a later elapsed anchor in view", () => {
  const snapshot = structuredClone(arrangement(2));
  snapshot.project.properties.tempo = 120;
  const [elapsed, musical] = snapshot.authored.project.clips[0].content.Automation.points;
  elapsed.position = { ...anchorPosition(0), authored: "4s", exact: {
    ...anchorPosition(0).exact, has_time: true, time: { mantissa: 4, scale: 0 },
  } };
  elapsed.value = { Level: { Db: 12 } };
  musical.value = { Level: { Db: -12 } };
  store.applyPreviewSnapshot(snapshot);

  const graph = screen.getByRole("group", { name: "Automation curve" });
  vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 100));
  const late = button("Anchor at 4s"), early = button("Anchor at 2q");
  const path = () => graph.querySelector(".ce-envelope-line")!.getAttribute("d");
  const initial = path();
  expect(initial).toMatch(/^M0,85\.71\d*L200\.00,85\.71L800\.00,28\.57H800$/);
  expect(late.style.left).toBe("100%");
  expect(early.style.left).toBe("25%");
  expect(late).toHaveAttribute("aria-pressed", "true");
  fireEvent.keyDown(late, { key: "ArrowRight" });
  expect(early).toHaveFocus(); // Navigation follows the authored order.

  synthPointer(late, "pointerdown", 4, 14, { clientX: 399 });
  synthPointer(window, "pointermove", 4, 14, { clientX: 0 });
  expect(path()).toMatch(/^M0,28\.57\d*L0\.00,28\.57/);
  fireEvent.keyDown(window, { key: "Escape" });
  synthPointer(window, "pointerup", 4, 14, { clientX: 0 });
  expect(path()).toBe(initial);
  expect(requests()).toEqual([]);
});

it("reuses the dense curve on selection and cancellation and redraws only connected chunks during a drag", async () => {
  const snapshot = structuredClone(arrangement(2));
  const points = snapshot.authored.project.clips[0].content.Automation.points;
  points.splice(0, points.length, ...Array.from({ length: 5760 }, (_, i) => {
    const position = anchorPosition(i / 16);
    position.exact.musical = { num: i, den: 16 };
    const db = i === 1023 ? 24 : i === 1026 ? -60 : i % 17 - 30;
    return { id: i + 2000, position, curve: "linear", value: { Level: { Db: db } } };
  }));
  store.applyPreviewSnapshot(snapshot);
  const graph = screen.getByRole("group", { name: "Automation curve" });
  vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 100));
  const draw = vi.spyOn(automationRow, "lanePolyline");
  const anchor = button("Anchor at 32q"); // Index 512 joins two curve chunks.
  const path = () => graph.querySelector(".ce-envelope-line")!.getAttribute("d");
  const base = path();
  // Two off-stride extrema survive even where the curve chunks share a pixel.
  for (const [i, y] of [[1023, "0.00"], [1026, "200.00"]]) {
    const x = (Number(i) / (points.length - 1) * 800).toFixed(2);
    expect(base).toContain(`L${x},${y}`);
  }
  try {
    fireEvent.click(anchor);
    fireEvent.keyDown(anchor, { key: "ArrowLeft" });
    expect(button("Anchor at 31.9375q")).toHaveFocus();
    expect(draw).not.toHaveBeenCalled();
    expect(path()).toBe(base);

    synthPointer(anchor, "pointerdown", 4, 30, { clientX: 100 });
    for (let i = 0; i < 8; i++) synthPointer(window, "pointermove", 4, 38 + i, { clientX: 100 });
    expect(draw).toHaveBeenCalledTimes(16);
    expect(draw.mock.calls.every(([lane]) => lane.points.length <= 513)).toBe(true);
    expect(path()).not.toBe(base);
    fireEvent.keyDown(window, { key: "Escape" });
    synthPointer(window, "pointerup", 4, 45, { clientX: 100 });
    expect(draw).toHaveBeenCalledTimes(16);
    expect(path()).toBe(base);
    expect(requests()).toEqual([]);

    draw.mockClear();
    let finish!: (snapshot: ReturnType<typeof arrangement>) => void;
    answer = () => new Promise(resolve => { finish = resolve; });
    synthPointer(anchor, "pointerdown", 5, 30, { clientX: 100 });
    synthPointer(window, "pointermove", 5, 42, { clientX: 100 });
    synthPointer(window, "pointerup", 5, 42, { clientX: 100 });
    expect(draw).toHaveBeenCalledTimes(2);
    expect(requests()).toHaveLength(1);
    expect(requests()[0].change).toMatchObject({ action: "update", point_id: 2512 });
    finish(arrangement(3));
    await waitFor(() => expect(store.documentRevision()).toBe(3));
  } finally {
    draw.mockRestore();
  }
});

it("reuses only position-stable published chunks and rechecks the axis on wider values", () => {
  const snapshot = structuredClone(arrangement(2));
  const source = snapshot.authored.project.clips[0];
  const lane = source.content.Automation;
  lane.points = Array.from({ length: 1600 }, (_, i) => {
    const position = anchorPosition(i / 16);
    position.exact.musical = { num: i, den: 16 };
    return { id: i + 2000, position, curve: "linear", value: { Level: { Db: -15 } } };
  });
  store.applyPreviewSnapshot(snapshot);
  const graph = screen.getByRole("group", { name: "Automation curve" });
  const path = () => graph.querySelector(".ce-envelope-line")!.getAttribute("d");
  const initial = path();
  const draw = vi.spyOn(automationRow, "lanePolyline");
  try {
    let revision = 2;
    let points = lane.points;
    function publish(i: number, db: number, indexed = true) {
      const updated = { ...points[i], value: { Level: { Db: db } } };
      if (indexed) {
        points = applyChange(points, { Items: { len: points.length, put: [[i, { Set: updated }]] } }) as typeof points;
      } else {
        points = points.map((point, at) => at === i ? updated : point);
      }
      revision++;
      const next = { ...snapshot, revision, content_epoch: revision,
        authored: { ...snapshot.authored, project: { ...snapshot.authored.project,
          clips: [{ ...source, content: { Automation: { ...lane, points } } }],
        } } };
      store.applyPreviewSnapshot(next);
    }

    publish(512, -3); // Seam affects both adjacent chunks.
    expect(draw).toHaveBeenCalledTimes(2);
    expect(path()).not.toBe(initial);
    draw.mockClear();
    publish(513, -4);
    expect(draw).toHaveBeenCalledTimes(1);
    draw.mockClear();

    publish(514, -7, false);
    expect(draw).toHaveBeenCalledTimes(4);
    draw.mockClear();
    publish(515, 30);
    expect(draw).toHaveBeenCalledTimes(4);
    expect(document.querySelector("[data-value-axis]")?.textContent).toContain("30 dB");
  } finally {
    draw.mockRestore();
  }
});

it("labels the value axis with the target's range and clamps drags to it, keeping authored outliers", async () => {
  const axis = () => Array.from(document.querySelectorAll("[data-value-axis] span"), span => span.textContent);
  expect(axis()).toEqual(["24 dB", "-18 dB", "-60 dB"]);
  const snapshot = structuredClone(arrangement(2));
  const [first] = snapshot.authored.project.clips[0].content.Automation.points;
  Object.assign(first, { value: { Level: { Db: 30 } } });
  store.applyPreviewSnapshot(snapshot);
  answer = () => arrangement(3);
  expect(axis()).toEqual(["30 dB", "-15 dB", "-60 dB"]);
  const graph = screen.getByRole("group", { name: "Automation curve" });
  vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 100));
  // Dragging the -3 dB anchor to the top stops at the fader's +24 dB.
  const anchor = button("Anchor at 2q");
  synthPointer(anchor, "pointerdown", 4, 40, { clientX: 200 });
  synthPointer(window, "pointermove", 4, -500, { clientX: 200 });
  synthPointer(window, "pointerup", 4, -500, { clientX: 200 });
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0].change).toEqual({ action: "update", point_id: 11, value: { Level: { Db: 24 } } });
  // The authored 30 dB anchor keeps the room above the fader range it already uses.
  await waitFor(() => expect(button("Anchor at 2q")).toBeEnabled());
  store.applyPreviewSnapshot({ ...snapshot, revision: 4, content_epoch: 4 });
  answer = () => arrangement(5);
  const outlier = button("Anchor at 0q");
  await waitFor(() => expect(outlier).toBeEnabled());
  synthPointer(outlier, "pointerdown", 5, 0, { clientX: 0 });
  synthPointer(window, "pointermove", 5, 5, { clientX: 0 });
  synthPointer(window, "pointerup", 5, 5, { clientX: 0 });
  await waitFor(() => expect(requests()).toHaveLength(2));
  expect(requests()[1].change).toEqual({ action: "update", point_id: 10, value: { Level: { Db: 25.5 } } });
});

it("uses the authored Bézier easing rather than a straight line between its endpoints", () => {
  const snapshot = structuredClone(arrangement(2));
  const [left, right] = snapshot.authored.project.clips[0].content.Automation.points;
  Object.assign(left, { value: { Number: 0 }, curve: null, bezier: [.25, 0, .75, 0] });
  Object.assign(right, { value: { Number: 1 }, position: anchorPosition(4) });
  store.applyPreviewSnapshot(snapshot);
  const graph = screen.getByRole("group", { name: "Automation curve" });
  const path = graph.querySelector(".ce-envelope-line")!.getAttribute("d")!;
  expect(path).toContain("L400.00,175.00");
});

it("creates a Bézier anchor with exact control coordinates and changes its shape without moving it", async () => {
  const snapshot = structuredClone(arrangement(2));
  const points = snapshot.authored.project.clips[0].content.Automation.points;
  points.splice(1, 0, {
    id: 13, position: anchorPosition(1), value: { Level: { Db: -12 } }, curve: "linear",
  });
  Object.assign(points[1], { curve: null, bezier: [.125000000001, .25, .75, .75] });
  answer = () => snapshot;
  fireEvent.click(button(/Add anchor/));
  update("Clip position", "1q");
  fireEvent.change(input("Curve"), { target: { value: "bezier" } });
  update("Handle 1 time", "0.125000000001");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(button("Anchor at 1q")).toHaveAttribute("aria-pressed", "true"));
  expect(requests()[0].change).toEqual({ action: "insert", position: "1q", value: { Level: { Db: -12 } },
    shape: { curve: null, bezier: [.125000000001, .25, .75, .75] } });
  expect(input("Handle 1 time")).toHaveValue(.125000000001);
  const handle = button("Bézier handle 1");
  handle.focus();
  fireEvent.click(handle, { detail: 0 });
  expect(input("Handle 1 time")).toHaveFocus();

  answer = () => arrangement(3);
  update("Handle 2 value", "0.625123456789");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[1]?.change).toEqual({ action: "update", point_id: 13,
    shape: { curve: null, bezier: [.125000000001, .25, .75, .625123456789] } }));
});

it("previews a direct Bézier drag and submits the outgoing shape once on release", async () => {
  const snapshot = structuredClone(arrangement(2));
  const [left, right] = snapshot.authored.project.clips[0].content.Automation.points;
  Object.assign(left, { value: { Number: 0 }, curve: null, bezier: [.25, .25, .75, .75] });
  Object.assign(right, { value: { Number: 1 }, position: anchorPosition(4) });
  store.applyPreviewSnapshot(snapshot);
  answer = () => arrangement(3);
  const graph = screen.getByRole("group", { name: "Automation curve" });
  vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 100));
  const path = () => graph.querySelector(".ce-envelope-line")!.getAttribute("d");
  const original = path();
  const handle = button("Bézier handle 1");
  synthPointer(handle, "pointerdown", 4, 75, { clientX: 100 });
  synthPointer(window, "pointermove", 4, 50, { clientX: 150 });
  expect(path()).not.toEqual(original);
  expect(requests()).toHaveLength(0);
  fireEvent.keyDown(window, { key: "Escape" });
  expect(path()).toEqual(original);
  expect(requests()).toHaveLength(0);

  synthPointer(handle, "pointerdown", 5, 75, { clientX: 100 });
  synthPointer(window, "pointermove", 5, 50, { clientX: 150 });
  synthPointer(window, "pointerup", 5, 50, { clientX: 150 });
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0].change).toEqual({ action: "update", point_id: 10,
    shape: { curve: null, bezier: [.375, .5, .75, .75] } });
});

it("shapes a new Bézier segment by dragging its draft handles before Apply", async () => {
  fireEvent.change(input("Curve"), { target: { value: "bezier" } });
  const graph = screen.getByRole("group", { name: "Automation curve" });
  vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 100));
  const handle = button("Bézier handle 1");
  synthPointer(handle, "pointerdown", 4, 40, { clientX: 50 });
  synthPointer(window, "pointermove", 4, 40, { clientX: 75 });
  synthPointer(window, "pointerup", 4, 40, { clientX: 75 });
  expect(input("Handle 1 time")).toHaveValue(.375);
  expect(requests()).toHaveLength(0);
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({ action: "update", point_id: 10,
    shape: { curve: null, bezier: [.375, .25, .75, .75] } }));
});

it("edits frequency and silent gain while retaining the typed band value", async () => {
  const snapshot = structuredClone(arrangement(2));
  const [first] = snapshot.authored.project.clips[0].content.Automation.points;
  Object.assign(first, { value: { Band: { gain: "Silence", frequency: { Kilohertz: 2 } } } });
  store.applyPreviewSnapshot(snapshot);
  answer = () => arrangement(3);
  expect(input("Silence")).toBeChecked();
  expect(input("Anchor value (dB)")).toBeDisabled();
  expect(input("Frequency (kHz)")).toHaveValue(2);
  update("Frequency (kHz)", "2.5");
  fireEvent.click(input("Silence"));
  update("Anchor value (dB)", "-5.5");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "update", point_id: 10, value: { Band: { gain: { Db: -5.5 }, frequency: { Kilohertz: 2.5 } } },
  }));
});

it("writes the authored silence level instead of a finite dB floor", async () => {
  fireEvent.click(input("Silence"));
  expect(input("Anchor value (dB)")).toBeDisabled();
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "update", point_id: 10, value: { Level: "Silence" },
  }));
});

it("routes an overlapping hit to the closest anchor once and keeps its drag target", async () => {
  const graph = screen.getByRole("group", { name: "Automation curve" });
  const first = button("Anchor at 0q"), neighbor = button("Anchor at 2q");
  vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 100));
  vi.spyOn(first, "getBoundingClientRect").mockReturnValue(new DOMRect(92, 12, 16, 16));
  vi.spyOn(neighbor, "getBoundingClientRect").mockReturnValue(new DOMRect(98.5, 12, 16, 16));
  const original = Object.getOwnPropertyDescriptor(document, "elementsFromPoint");
  const hits = vi.fn(() => [first, neighbor]);
  Object.defineProperty(document, "elementsFromPoint", { configurable: true, value: hits });
  try {
    expect(first).toHaveAttribute("aria-pressed", "true");
    // The topmost hit is still the selected button, but its neighbor owns
    // this center and must receive focus, preview and the submitted edit.
    synthPointer(first, "pointerdown", 4, 20, { clientX: 106.5 });
    expect(neighbor).toHaveFocus();
    expect(neighbor).toHaveAttribute("aria-pressed", "true");
    synthPointer(window, "pointermove", 4, 27, { clientX: 106.5 });
    synthPointer(window, "pointermove", 4, 30, { clientX: 106.5 });
    expect(neighbor).toHaveClass("ce-envelope-dragging");
    synthPointer(window, "pointerup", 4, 30, { clientX: 106.5 });
    fireEvent.click(first, { detail: 1 });
    await waitFor(() => expect(requests()).toHaveLength(1));
    expect(requests()[0].change).toMatchObject({ action: "update", point_id: 11 });
    expect(neighbor).toHaveAttribute("aria-pressed", "true");
    expect(hits).toHaveBeenCalledTimes(1);
  } finally {
    if (original) Object.defineProperty(document, "elementsFromPoint", original);
    else Reflect.deleteProperty(document, "elementsFromPoint");
  }
});

it("cancels a drag on Escape and commits a single edit on pointer release outside the graph", async () => {
  const graph = screen.getByRole("group", { name: "Automation curve" });
  vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 100));
  const anchor = button("Anchor at 2q");
  synthPointer(anchor, "pointerdown", 1, 6, { clientX: 200 });
  synthPointer(window, "pointermove", 1, 25, { clientX: 250 });
  expect(requests()).toHaveLength(0);
  fireEvent.keyDown(window, { key: "Escape" });
  synthPointer(window, "pointerup", 1, 40, { clientX: 450 });
  expect(requests()).toHaveLength(0);

  synthPointer(anchor, "pointerdown", 2, 6, { clientX: 200 });
  synthPointer(window, "pointermove", 2, 24, { clientX: 250 });
  synthPointer(window, "pointerup", 2, 24, { clientX: 450 });
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0].change).toMatchObject({ action: "update", point_id: 11, position: "10/4q" });
  expect((requests()[0].change as { value: { Level: { Db: number } } }).value.Level.Db).toBeLessThan(-3);
});

it.each([true, false])("leaves the anchor and history unchanged after returning to the press point (move event=%s)",
  (returnMove) => {
    const graph = screen.getByRole("group", { name: "Automation curve" });
    vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 100));
    const anchor = button("Anchor at 2q");
    const left = anchor.style.left;
    synthPointer(anchor, "pointerdown", 3, 6, { clientX: 200 });
    synthPointer(window, "pointermove", 3, 24, { clientX: 250 });
    expect(anchor.style.left).not.toBe(left);
    if (returnMove) {
      synthPointer(window, "pointermove", 3, 6, { clientX: 200 });
      expect(anchor.style.left).toBe(left);
    }
    synthPointer(window, "pointerup", 3, 6, { clientX: 200 });
    expect(anchor.style.left).toBe(left);
    expect(requests()).toEqual([]);
    expect(store.documentRevision()).toBe(1);
  });

it("drops a source draft when a different document publishes with the same placement numbers", async () => {
  update("Anchor value (dB)", "-2");
  expect(button("Apply")).toBeEnabled();
  project = arrangement(2, 9);
  await store.initProject();
  await waitFor(() => expect(button("Apply")).toBeDisabled());
  expect(input("Anchor value (dB)")).toHaveValue(-12);
  expect(requests()).toEqual([]);
});

it.each([
  { bar: 1, cents: 200, y: 128.74 },
  { bar: 3, cents: 300, y: 100 },
])("draws and inserts pitch bends in elapsed time at placement bar $bar", async ({ bar, cents, y }) => {
  const snapshot = structuredClone(arrangement(2));
  snapshot.project.properties.tempo = 120;
  snapshot.project.properties.tempo_map = [{ position: { ...at(1), beat: 3 }, bpm: 60 }];
  const placement = snapshot.authored.project.tracks[0].placements[0];
  placement.pass = { start: at(bar), end: at(bar + 1) };
  Object.assign(snapshot.authored.project.clips[0].content.Automation, {
    target: { ClipParameter: { clip: "Line", instrument: "Lead", parameter: { SchemaPath: ["pitch_bend"] } } },
    points: [
      { id: 10, position: anchorPosition(0), value: { Cents: 0 }, curve: "linear" },
      { id: 11, position: anchorPosition(4), value: { Semitones: 6 }, curve: "linear" },
    ],
  });
  store.applyPreviewSnapshot(snapshot);
  answer = () => ({ ...snapshot, revision: 3, content_epoch: 3 });
  const graph = screen.getByRole("group", { name: "Automation curve" });
  graph.getBoundingClientRect = () => new DOMRect(0, 0, 800, 200);
  const path = graph.querySelector(".ce-envelope-line")!.getAttribute("d");
  expect(path).toContain("L800.00,13.79");
  if (bar === 1) expect(path).toContain("L400.00,128.74");
  // The pointer is a pixel from the rendered line and between grid divisions.
  fireEvent.doubleClick(graph, { clientX: 399, clientY: y + 1 });
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toMatchObject({
    action: "insert", position: "2q", value: { Cents: cents },
  }));
});

it("stamps periodic LFO shapes atomically via the shared Shape / LFO generator", async () => {
  fireEvent.click(button("Shape / LFO"));
  fireEvent.click(button("Triangle"));
  fireEvent.input(input("Cycles"), { target: { value: "2" } });
  fireEvent.input(input("Min (dB)"), { target: { value: "-12" } });
  fireEvent.input(input("Max (dB)"), { target: { value: "0" } });
  fireEvent.click(button("Apply shape"));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]?.change).toEqual({
    action: "replace",
    points: [
      { position: "0q", value: { Level: { Db: -12 } }, shape: { curve: "linear" } },
      { position: "1q", value: { Level: { Db: 0 } }, shape: { curve: "linear" } },
      { position: "2q", value: { Level: { Db: -12 } }, shape: { curve: "linear" } },
      { position: "3q", value: { Level: { Db: 0 } }, shape: { curve: "linear" } },
      { position: "4q", value: { Level: { Db: -12 } }, shape: { curve: "linear" } },
    ],
  });
});

it("bends a linear automation segment via the midpoint diamond and resets on double-click", async () => {
  const snapshot = structuredClone(arrangement(2));
  Object.assign(snapshot.authored.project.clips[0].content.Automation.points[0], { curve: "linear" });
  store.applyPreviewSnapshot(snapshot);
  answer = () => ({ ...snapshot, revision: 3, content_epoch: 3 });

  const graph = screen.getByRole("group", { name: "Automation curve" });
  vi.spyOn(graph, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 400, 200));

  const bendHandle = button("Segment curvature");
  // Cancel on Escape produces zero requests.
  synthPointer(bendHandle, "pointerdown", 9, 100, { clientX: 100 });
  synthPointer(window, "pointermove", 9, 60, { clientX: 100 });
  fireEvent.keyDown(window, { key: "Escape" });
  expect(requests()).toEqual([]);

  // Commit upward bend on release => negative exponential curvature.
  synthPointer(bendHandle, "pointerdown", 10, 100, { clientX: 100 });
  synthPointer(window, "pointermove", 10, 50, { clientX: 100 });
  synthPointer(window, "pointerup", 10, 50, { clientX: 100 });
  await waitFor(() => expect(requests()).toHaveLength(1));
  const change = requests()[0]?.change;
  expect(change).toMatchObject({
    action: "update",
    point_id: 10,
    shape: { curve: "exponential" },
  });
  expect((change as { shape?: { curvature?: number } }).shape?.curvature).toBeLessThan(0);

  // Double-click resets the segment back to linear after the prior edit settles.
  await waitFor(() => expect(button("Segment curvature")).not.toBeDisabled());
  fireEvent.dblClick(button("Segment curvature"));
  await waitFor(() => expect(requests()).toHaveLength(2));
  expect(requests()[1]?.change).toEqual({
    action: "update",
    point_id: 10,
    shape: { curve: "linear" },
  });
});

it("defaults Shape / LFO Min and Max to unpadded anchor bounds and shows the lane unit", async () => {
  const snapshot = structuredClone(arrangement(2));
  Object.assign(snapshot.authored.project.clips[0].content.Automation, {
    target: { TrackDevice: { track: "Lead", effect: { Position: 1 }, parameter: { SchemaPath: ["mix"] } } },
    points: [
      { id: 10, position: anchorPosition(0), value: { Level: { Percent: 0 } }, curve: "linear" },
      { id: 11, position: anchorPosition(4), value: { Level: { Percent: 100 } }, curve: "linear" },
    ],
  });
  store.applyPreviewSnapshot(snapshot);
  answer = () => ({ ...snapshot, revision: 3, content_epoch: 3 });

  fireEvent.click(button("Shape / LFO"));
  expect(input("Min (%)")).toHaveValue(0);
  expect(input("Max (%)")).toHaveValue(100);
  fireEvent.click(button("Apply shape"));
  await waitFor(() => expect(requests()).toHaveLength(1));
  const change = requests()[0]?.change;
  expect(change?.action).toBe("replace");
  if (change?.action === "replace") {
    expect(change.points.length).toBeGreaterThanOrEqual(2);
    expect(
      change.points.every(
        (pt) =>
          "Level" in pt.value
          && typeof pt.value.Level === "object"
          && "Percent" in pt.value.Level
          && pt.value.Level.Percent >= 0
          && pt.value.Level.Percent <= 100,
      ),
    ).toBe(true);
  }
});
