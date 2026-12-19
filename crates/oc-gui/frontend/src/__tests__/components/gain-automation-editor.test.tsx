import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@solidjs/testing-library";
import { GainAutomationEditor } from "../../components/GainAutomationEditor";
import { Timeline } from "../../components/Timeline";
import { Mixer } from "../../components/Mixer";
import { gainAutomationUi } from "../../stores/gainAutomationUi";
import { panelStore } from "../../stores/panels";
import { store } from "../../stores/project";
import { i18n } from "../../stores/i18n";
import { gainAutomationView } from "../../utils/gainAutomationView";
import {
  lanePolyline,
  mappedAutomationValue,
  prepareLanePolyline,
  unmappedAutomationValue,
} from "../../utils/automationRow";
import { AUTOMATION_CURVES } from "../../data/automationCurves.gen";
import type { GainAutomation } from "../../types/project";
import { getLastCallArgs, invokeMock, makeSnapshot } from "../setup";
const curve = (overrides: Partial<GainAutomation> = {}): GainAutomation => ({
  interpolation: "Segments",
  ppq: 96000,
  time_range: {
    start: { bar: 1, beat: 1, subdivision: 0 },
    end: { bar: 2, beat: 1, subdivision: 0 },
  },
  points: [
    {
      position: { bar: 1, beat: 1, subdivision: 0 },
      value: { Number: 0 },
      curve: "exponential",
      curvature: -2,
    },
    { position: { bar: 2, beat: 1, subdivision: 0 }, value: { Number: 1 } },
  ],
  ...overrides,
});
const fixture = (envelope = curve()) =>
  makeSnapshot({
    buses: [
      {
        name: "gain owner",
        routes: ["master"],
        effects: [],
        gain_automation: [envelope],
      },
    ],
  });
beforeEach(() => {
  gainAutomationUi.clear();
  i18n.setLocale("en");
  store.applyAiSnapshot(fixture());
});
afterEach(() => cleanup());

it("keeps literal legacy Step/Linear geometry and opts into segment curves only explicitly", () => {
  const p = (position: { bar: number; beat: number; subdivision: number }) =>
    (position.bar - 1) * 4 + position.beat - 1;
  const bounds = { min: 0, max: 1 };
  expect(
    lanePolyline(
      gainAutomationView(curve({ interpolation: "Linear" })),
      p,
      10,
      bounds,
      38,
    ).split(" "),
  ).toHaveLength(2);
  const held = lanePolyline(
    gainAutomationView(curve({ interpolation: "Step" })),
    p,
    10,
    bounds,
    38,
  ).split(" ");
  expect(held).toHaveLength(3);
  expect(held[0].split(",")[1]).toBe(held[1].split(",")[1]);
  expect(
    lanePolyline(gainAutomationView(curve()), p, 10, bounds, 38).split(" "),
  ).toHaveLength(17);
});

it("applies quantization before the value mapping and refuses a fictitious inverse", () => {
  const map = {
    curve: "exponential" as const,
    curvature: 2,
    scale: 2,
    input_quantization_steps: 4,
  };
  expect(mappedAutomationValue(0.49, map)).toBe(
    mappedAutomationValue(0.25, {
      ...map,
      input_quantization_steps: undefined,
    }),
  );
  expect(unmappedAutomationValue(0.5, map)).toBeNull();
  expect(
    mappedAutomationValue(-0.01, {
      curve: "linear",
      input_quantization_steps: 4,
    }),
  ).toBe(-0.25);
  for (const pair of [
    [0, 1],
    [1, 0],
  ]) {
    const c = curve({
      points: [
        {
          position: { bar: 1, beat: 1, subdivision: 0 },
          value: { Number: pair[0] },
        },
        {
          position: { bar: 2, beat: 1, subdivision: 0 },
          value: { Number: pair[1] },
        },
      ],
      value_mapping: { curve: "linear", input_quantization_steps: 4 },
    });
    const path = lanePolyline(
      gainAutomationView(c),
      (p) => (p.bar - 1) * 4 + p.beat - 1,
      25,
      { min: 0, max: 1 },
      38,
    )
      .split(" ")
      .map((v) => v.split(",").map(Number));
    for (let i = 1; i < path.length; i++)
      expect(
        path[i][0] === path[i - 1][0] || path[i][1] === path[i - 1][1],
      ).toBe(true);
    expect(c.points).toHaveLength(2);
  }
});

it("prepared lane geometry matches pixel compression with and without retained samples", () => {
  const domain = { min: 0, max: 1 };
  const fraction = (position: { subdivision: number }) => position.subdivision / 32_768;
  for (const count of [32, 18_000]) {
    // Smooth segments in the larger case exceed the retained sample cap.
    const lane = { points: Array.from({ length: count }, (_, i) => ({
      position: { bar: 1, beat: 1, subdivision: i },
      value: { Number: (i % 11) / 10 },
      curve: "smooth" as const,
    })) };
    const prepared = prepareLanePolyline(lane, fraction, domain, 38);
    for (const pixels of [128, 512, 128]) {
      expect(prepared(pixels)).toBe(lanePolyline(lane, fraction, pixels, domain, 38, true));
    }
  }
});

it("retains the exact sample limit and streams only after an overflow", () => {
  const cosine = vi.spyOn(Math, "cos");
  const domain = { min: 0, max: 1 };
  const fraction = (position: { subdivision: number }) => position.subdivision / 32_768;
  for (const overflow of [0, 1]) {
    const lane = { points: Array.from({ length: 16_399 + overflow }, (_, i) => ({
      position: { bar: 1, beat: 1, subdivision: i },
      value: { Number: (i % 11) / 10 },
      // One cosine-sampled segment, 16,382 other curved segments, then
      // straight segments. Together they hit the cap, or exceed it by one.
      curve: i === 0 ? "half_sine" as const : i < 16_383 ? "smooth" as const : "linear" as const,
    })) };
    const prepared = prepareLanePolyline(lane, fraction, domain, 38);
    cosine.mockClear();
    prepared(128);
    expect(cosine).toHaveBeenCalledTimes(15);
    cosine.mockClear();
    prepared(256);
    expect(cosine).toHaveBeenCalledTimes(15 * overflow);
  }
  cosine.mockRestore();
});

it("exposes quantized raw anchor editing and sends owner/stamp/revision guarded replacement", async () => {
  const c = curve({
    value_mapping: {
      curve: "exponential",
      curvature: 2,
      input_quantization_steps: 4,
    },
  });
  const snapshot = fixture(c);
  store.applyAiSnapshot(snapshot);
  const base = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) =>
    command === "replace_gain_automation" ? snapshot : base?.(command, args),
  );
  invokeMock.mockClear();
  gainAutomationUi.open("bus:gain owner", 0);
  const view = render(() => <GainAutomationEditor target="bus:gain owner" />);
  expect(view.container.textContent).toContain(
    "Quantized output has no unique inverse",
  );
  const input = view.getByRole("spinbutton", { name: "Raw anchor 1" });
  fireEvent.change(input, { target: { value: "0.5" } });
  expect(
    invokeMock.mock.calls.some(
      ([command]) => command === "replace_gain_automation",
    ),
  ).toBe(false);
  fireEvent.click(view.getByRole("button", { name: "Apply" }));
  await vi.waitFor(() =>
    expect(getLastCallArgs("replace_gain_automation")).toMatchObject({
      request: {
        target: "bus:gain owner",
        index: 0,
        expected_stamp: snapshot.parameter_target_stamp,
        expected_revision: snapshot.revision,
        expected: c,
        replacement: {
          points: [{ value: { Number: 0.5 } }, { value: { Number: 1 } }],
          value_mapping: c.value_mapping,
        },
      },
    }),
  );
  expect(c.points[0].value).toEqual({ Number: 0 });
  expect(
    view.getByLabelText("Quantization steps (blank: off)"),
  ).toHaveAttribute(
    "max",
    String(AUTOMATION_CURVES.inputQuantizationSteps.max),
  );
});

it("shows gain envelopes in the actual Timeline and Edit selects the correct rack owner", () => {
  const snapshot = fixture();
  store.applyAiSnapshot(snapshot);
  const view = render(() => (
    <>
      <Timeline />
      <Mixer />
    </>
  ));
  expect(
    view.container.querySelector('[data-mixer-node="bus:gain owner"]'),
  ).toBeNull();
  const preview = view.container.querySelector<HTMLElement>(
    '.gain-automation-preview[data-gain-owner="bus:gain owner"]',
  )!;
  expect(preview).not.toBeNull();
  expect(preview.querySelectorAll(".gain-envelope-anchor")).toHaveLength(2);
  expect(preview.querySelector(".gain-envelope-anchor")).toHaveAttribute("title", "Gain −∞ dB");
  expect(preview.querySelectorAll(".gain-envelope-anchor")[1]).toHaveAttribute("title", "Gain 0 dB");
  fireEvent.click(preview.querySelector(".gain-envelope-edit")!);
  expect(gainAutomationUi.request()).toMatchObject({
    target: "bus:gain owner",
    index: 0,
  });
  expect(panelStore.bottomMode()).toBe("mixer");
  expect(
    view.container.querySelector('[data-mixer-node="bus:gain owner"]'),
  ).not.toBeNull();
  const editor = view.container.querySelector(
    '[data-gain-editor-owner="bus:gain owner"]',
  )!;
  expect(editor.querySelector(".gain-envelope-summary")).toHaveAttribute(
    "aria-expanded",
    "true",
  );
});

it("keeps outside bracket anchors visible as context instead of dropping them", () => {
  const c = curve({
    time_range: {
      start: { bar: 1, beat: 2, subdivision: 0 },
      end: { bar: 1, beat: 3, subdivision: 0 },
    },
  });
  store.applyAiSnapshot(fixture(c));
  const view = render(() => <Timeline />);
  const preview = view.container.querySelector(".gain-automation-preview")!;
  expect(preview.querySelectorAll(".gain-envelope-context")).toHaveLength(2);
  expect(preview.querySelectorAll(".gain-envelope-anchor")).toHaveLength(2);
  expect(preview.querySelector("clipPath rect")?.getAttribute("width")).toBe(
    "24",
  );
});

it("keeps Bézier handles when applying other gain anchor edits", async () => {
  const c = curve();
  const bezier = { bezier: [0.15, 0, 0.6, 1] as const };
  c.points[0].curve = bezier;
  delete c.points[0].curvature;
  const snapshot = fixture(c);
  store.applyAiSnapshot(snapshot);
  const previous = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) =>
    command === "replace_gain_automation" ? snapshot : previous?.(command, args),
  );
  invokeMock.mockClear();
  gainAutomationUi.open("bus:gain owner", 0);
  const view = render(() => <GainAutomationEditor target="bus:gain owner" />);
  const shape = view.getByRole("combobox", { name: "Curve for anchor 1" });
  expect(shape).toHaveValue("bezier");
  expect(shape).toBeDisabled();
  const mode = view.getByRole("combobox", { name: "Interpolation" });
  expect(mode).toHaveValue("Segments");
  expect(mode).toBeDisabled();
  fireEvent.change(shape, { target: { value: "linear" } });
  fireEvent.change(mode, { target: { value: "Linear" } });
  fireEvent.change(view.getByRole("spinbutton", { name: "Raw anchor 1" }), { target: { value: "0.5" } });
  fireEvent.click(view.getByRole("button", { name: "Apply" }));
  await vi.waitFor(() => expect(getLastCallArgs("replace_gain_automation")).toMatchObject({
    request: { replacement: { interpolation: "Segments", points: [{ curve: bezier, value: { Number: 0.5 } }, c.points[1]] } },
  }));
});

it("clears exponential-only mapping curvature when switching to linear", async () => {
  const c = curve({
      value_mapping: { curve: "exponential", curvature: 2, scale: 2 },
    }),
    snapshot = fixture(c);
  store.applyAiSnapshot(snapshot);
  const base = invokeMock.getMockImplementation();
  invokeMock.mockImplementation(async (command, args) =>
    command === "replace_gain_automation" ? snapshot : base?.(command, args),
  );
  invokeMock.mockClear();
  gainAutomationUi.open("bus:gain owner", 0);
  const view = render(() => <GainAutomationEditor target="bus:gain owner" />);
  expect(
    view.getByRole("spinbutton", { name: "Curvature" }),
  ).toBeInTheDocument();
  fireEvent.change(view.getByRole("combobox", { name: "Mapped values" }), {
    target: { value: "linear" },
  });
  expect(view.queryByRole("spinbutton", { name: "Curvature" })).toBeNull();
  fireEvent.click(view.getByRole("button", { name: "Apply" }));
  await vi.waitFor(() =>
    expect(getLastCallArgs("replace_gain_automation")).toMatchObject({
      request: {
        replacement: { value_mapping: { curve: "linear", scale: 2 } },
      },
    }),
  );
  expect(
    (
      getLastCallArgs("replace_gain_automation") as {
        request: { replacement: GainAutomation };
      }
    ).request.replacement.value_mapping,
  ).not.toHaveProperty("curvature");
});

it("does not mark a newer draft saved when an earlier Apply finishes", async () => {
  const snapshot = fixture(),
    posted = fixture();
  posted.project.buses[0].gain_automation![0].points[0].value = {
    Number: 0.25,
  };
  posted.revision = snapshot.revision + 1;
  store.applyAiSnapshot(snapshot);
  let finish!: (value: typeof snapshot) => void;
  const pending = new Promise<typeof snapshot>((resolve) => {
    finish = resolve;
  });
  const base = invokeMock.getMockImplementation();
  invokeMock.mockImplementation((command, args) =>
    command === "replace_gain_automation" ? pending : base?.(command, args),
  );
  gainAutomationUi.open("bus:gain owner", 0);
  const view = render(() => <GainAutomationEditor target="bus:gain owner" />);
  fireEvent.change(view.getByRole("spinbutton", { name: "Raw anchor 1" }), {
    target: { value: "0.25" },
  });
  fireEvent.click(view.getByRole("button", { name: "Apply" }));
  fireEvent.change(view.getByRole("spinbutton", { name: "Raw anchor 1" }), {
    target: { value: "0.5" },
  });
  finish(posted);
  await vi.waitFor(() =>
    expect(view.getByRole("button", { name: "Apply" })).not.toBeDisabled(),
  );
  expect(view.getByRole("spinbutton", { name: "Raw anchor 1" })).toHaveValue(
    0.5,
  );
  fireEvent.click(view.getByRole("button", { name: "Reload" }));
  expect(view.getByRole("spinbutton", { name: "Raw anchor 1" })).toHaveValue(
    0.25,
  );
  expect(view.getByRole("button", { name: "Apply" })).toBeDisabled();
});
