import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { ClipAutomationEditor } from "../../components/ClipAutomationEditor";
import { i18n } from "../../stores/i18n";
import { store } from "../../stores/project";
import type { ClipAutomationEdit, ClipBase, ClipScope } from "../../stores/projectApi";
import { projectClock } from "../../utils/projectClock";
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
    clips: [clip], tracks: [{ id: 1, name: "Fader", placements: [1, 2].map(bar => ({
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
    return <ClipAutomationEditor placement={store.authoredRows()[0].placements[0]} revision={store.documentRevision()}
      scope={scope()} clock={projectClock(store.project.properties)} />;
  });
});
afterEach(cleanup);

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

it("supports keyboard-friendly insertion and deletion in one occurrence", async () => {
  changeScope("occurrence");
  fireEvent.click(button(/Add anchor/));
  expect(input("Clip position")).toHaveValue("9/4q");
  update("Clip position", "1/2q");
  update("Anchor value (dB)", "-8");
  fireEvent.click(button("Apply"));
  await waitFor(() => expect(requests()[0]?.change).toEqual({
    action: "insert", position: "1/2q", value: { Level: { Db: -8 } }, curve: "linear",
  }));
  await waitFor(() => expect(button("Delete anchor")).toBeEnabled());
  fireEvent.click(button("Anchor at 2q"));
  fireEvent.click(button("Delete anchor"));
  await waitFor(() => expect(requests()[1]?.change).toEqual({ action: "delete", point_id: 11 }));
  expect(requests().map(request => request.scope)).toEqual(["occurrence", "occurrence"]);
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

it("drops a source draft when a different document publishes with the same placement numbers", async () => {
  update("Anchor value (dB)", "-2");
  expect(button("Apply")).toBeEnabled();
  project = arrangement(2, 9);
  await store.initProject();
  await waitFor(() => expect(button("Apply")).toBeDisabled());
  expect(input("Anchor value (dB)")).toHaveValue(-12);
  expect(requests()).toEqual([]);
});
