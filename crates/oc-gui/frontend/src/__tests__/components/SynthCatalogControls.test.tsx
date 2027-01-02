import { store } from "../../stores/project";
import { makeSnapshot } from "../setup";
import { openSynthRange, synthRangeInput, synthKnobTrigger, synthPointer } from "../helpers/synthRange";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createSignal } from "solid-js";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { OpenSynthEditor } from "../../components/OpenSynthEditor";
import { SynthFxEditor } from "../../components/SynthFxEditor";
import { SynthFxModEditor } from "../../components/SynthFxModEditor";
import { i18n } from "../../stores/i18n";
import { enumOptions, fxModParamsForType, paramLabel, specForConcreteKey } from "../../data/synthCatalog";
import { synthOptionLabel } from "../../utils/synthOptionLabel";
import { openDialogMock } from "../setup";
import { uiScaleStore } from "../../stores/uiScale";
import type { PresetDef } from "../../types/project";

const PRESET: PresetDef = {
  name: "Catalog Test",
  source: "builtin",
  plugin: "builtin.open_synth",
  program: null,
  patch: null,
  file: null,
  root_note: null,
  extends: null,
  params: [],
  effects: [],
};

function setupWithBatch(refreshPreset = false, initialParams: PresetDef["params"] = []) {
  store.applyAiSnapshot(makeSnapshot());
  const calls: [string, string][] = [];
  const batchCalls: [string, string | null][][] = [];
  const [preset, setPreset] = createSignal({ ...PRESET, params: initialParams });
  render(() => (
    <OpenSynthEditor
      preset={preset()}
      setParam={async (name, value) => {
        calls.push([name, value]);
        if (refreshPreset) setPreset(current => ({
          ...current,
          params: [...current.params.filter(([key]) => key !== name), [name, { Number: Number(value) }]],
        }));
        return null;
      }}
      setParams={async (params) => {
        batchCalls.push(params);
        if (refreshPreset) {
          setPreset(current => {
            let next = [...current.params];
            for (const [key, raw] of params) {
              next = next.filter(([existing]) => existing !== key);
              if (raw === null) continue;
              if (raw.startsWith("\"")) {
                try { next.push([key, { String: JSON.parse(raw) }]); continue; } catch {}
              }
              const parsed = Number(raw);
              next.push([key, Number.isFinite(parsed) ? { Number: parsed } : { String: raw }]);
            }
            return { ...current, params: next };
          });
        }
        return null;
      }}
      macroLearn={async () => ({ error: null, result: null })}
      loadPatch={async () => null}
      noteOn={async () => {}}
      noteOff={async () => {}}
      auditionPatch={async () => {}}
      stopAudition={async () => {}}
      auditioning={() => null}
      auditionStatus={() => null}
      libraryPatches={() => []}
      libraryWarnings={() => []}
      refreshLibrary={async () => null}
      patchActions={{
        rename: async () => null,
        duplicate: async () => null,
        saveAs: async () => null,
        saveToLibrary: async () => null,
        randomize: async () => null,
      }}
    />
  ));
  return { calls, batchCalls };
}

function setup(refreshPreset = false, initialParams: PresetDef["params"] = []) {
  return setupWithBatch(refreshPreset, initialParams).calls;
}

function control(key: string): HTMLElement | null {
  return document.querySelector(`[data-param="${key}"]`);
}

/** The filter controls live on the FILTER sub-page of the sound view. */
function openFilterPage() {
  const label = i18n.t("synth.ui.filter").toUpperCase();
  const tab = Array.from(document.querySelectorAll(".synth-subtabs button"))
    .find((button) => button.textContent === label);
  expect(tab, `${label} subtab`).toBeTruthy();
  fireEvent.click(tab!);
}

afterEach(() => { cleanup(); i18n.setLocale("en"); uiScaleStore.set(1); openDialogMock.mockReset(); });

describe("catalog-driven synth controls", () => {
  it("commits a relative knob drag released outside the control", async () => {
    const calls = setup(true);
    const row = control("osc.a.level")!;
    const knob = synthKnobTrigger(row);
    synthPointer(knob, "pointerdown", 41, 200);
    expect(knob.getAttribute("aria-expanded")).toBe("true");
    synthPointer(window, "pointermove", 41, 184);
    synthPointer(window, "pointerup", 41, 184);
    await waitFor(() => expect(calls).toContainEqual(["osc.a.level", "0.88"]));
    expect(knob.getAttribute("aria-expanded")).toBe("false");
    expect(Number(row.dataset.automationValue)).toBeCloseTo(0.88);
  });

  it("accepts fresh accessibility input after pointer and keyboard edits on the same mounted range", async () => {
    const calls = setup(true);
    const input = openSynthRange(control("osc.a.level")!);
    fireEvent.pointerDown(input);
    fireEvent.input(input, { target: { value: "0.3" } });
    fireEvent.pointerUp(input);
    await waitFor(() => expect(calls).toContainEqual(["osc.a.level", "0.3"]));
    fireEvent.input(input, { target: { value: "0.4" } });
    fireEvent.change(input, { target: { value: "0.4" } });
    await waitFor(() => expect(calls).toContainEqual(["osc.a.level", "0.4"]));
    fireEvent.keyDown(input, { key: "ArrowRight" });
    await waitFor(() => {
      expect(calls.at(-1)?.[0]).toBe("osc.a.level");
      expect(Number(calls.at(-1)?.[1])).toBeCloseTo(0.41, 12);
    });
    fireEvent.input(input, { target: { value: "0.5" } });
    fireEvent.change(input, { target: { value: "0.5" } });
    await waitFor(() => expect(calls).toContainEqual(["osc.a.level", "0.5"]));
    expect(synthRangeInput(control("osc.a.level")!)).toBe(input);
  });

  it("reverts an interrupted draft and ignores its late change event", async () => {
    const calls = setup(true);
    const row = control("osc.a.level")!;
    const input = openSynthRange(row);
    const before = Number(row.dataset.automationValue);
    fireEvent.input(input, { target: { value: "1" } });
    expect(Number(row.dataset.automationValue)).not.toBe(before);
    fireEvent.pointerCancel(input);
    fireEvent.change(input, { target: { value: "1" } });
    await Promise.resolve();
    expect(Number(row.dataset.automationValue)).toBe(before);
    expect(calls).toEqual([]);
  });

  it("clears an uncommitted draft on window blur", () => {
    const calls = setup();
    const row = control("osc.a.level")!;
    const before = Number(row.dataset.automationValue);
    fireEvent.input(openSynthRange(row), { target: { value: "1" } });
    fireEvent.blur(window);
    expect(Number(row.dataset.automationValue)).toBe(before);
    expect(calls).toEqual([]);
  });

  it("recovers step-slider focus after native compatibility blur and uses canonical key steps", async () => {
    const calls = setup();
    fireEvent.click(screen.getByRole("button", { name: "MOD" }));
    const input = control("step.1")!.querySelector<HTMLInputElement>("input")!;
    fireEvent.pointerDown(input);
    input.blur();
    fireEvent.pointerUp(input);
    fireEvent.click(input);
    expect(input).toHaveFocus();
    fireEvent.keyDown(input, { key: "End" });
    await waitFor(() => expect(calls).toContainEqual(["step.1", String(specForConcreteKey("step.1")!.max)]));
  });

  it("restores range focus after the native mouse compatibility phase", async () => {
    const calls = setup();
    const input = openSynthRange(control("osc.a.level")!);
    fireEvent.pointerDown(input);
    fireEvent.mouseDown(input);
    // A WebKit native range gesture can clear programmatic pointerdown focus
    // during its mouse compatibility phase. Keyboard input follows release.
    input.blur();
    fireEvent.pointerUp(input);
    fireEvent.mouseUp(input);
    fireEvent.click(input);
    expect(input).toHaveFocus();
    fireEvent.keyDown(input, { key: "ArrowDown" });
    await waitFor(() => expect(calls).toContainEqual(["osc.a.level", "0.77"]));
  });

  it("keeps the focused control mounted across committed preset snapshots", async () => {
    const calls = setup(true);
    const input = openSynthRange(control("osc.a.level")!);
    fireEvent.pointerDown(input);
    fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" });
    await waitFor(() => expect(calls).toContainEqual(["osc.a.level", "0.79"]));
    expect(synthRangeInput(control("osc.a.level")!)).toBe(input);
    expect(input).toHaveFocus();
    fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" });
    await waitFor(() => expect(calls).toContainEqual(["osc.a.level", "0.8"]));
  });

  it("focuses a touched range so keyboard edits reach the same control", async () => {
    const calls = setup();
    const input = openSynthRange(control("osc.a.level")!);
    fireEvent.pointerDown(input);
    expect(input).toHaveFocus();
    fireEvent.keyDown(document.activeElement!, { key: "End" });
    await waitFor(() => expect(calls).toContainEqual([
      "osc.a.level", String(specForConcreteKey("osc.a.level")!.max),
    ]));
  });

  it.each([["en", 0.7], ["zh-Hans", 1.5], ["zh-Hant", 1]] as const)(
    "uses canonical envelope endpoints and resets at locale %s and UI scale %s", async (locale, scale) => {
    i18n.setLocale(locale);
    uiScaleStore.set(scale);
    const calls = setup();
    const tab = Array.from(document.querySelectorAll(".synth-subtabs button"))
      .find((button) => button.textContent === i18n.t("synth.ui.ampTab").toUpperCase())!;
    fireEvent.click(tab);
    for (const key of ["amp.attack", "amp.release", "filter_env.attack", "filter_env.release", "lfo.rate"]) {
      const spec = specForConcreteKey(key)!;
      const row = control(key)!;
      const input = openSynthRange(row);
      expect(synthKnobTrigger(row)).toHaveAccessibleName(paramLabel(key));
      expect(Number(row.dataset.paramMin)).toBe(spec.min);
      expect(Number(row.dataset.paramMax)).toBe(spec.max);
      expect(Number(row.dataset.paramStep)).toBe(spec.step);
      fireEvent.input(input, { target: { value: "1" } });
      fireEvent.change(input, { target: { value: "1" } });
      await waitFor(() => expect(calls).toContainEqual([key, String(spec.max)]));
      fireEvent.keyDown(input, { key: "Home" });
      await waitFor(() => expect(calls).toContainEqual([key, String(spec.min)]));
      fireEvent.dblClick(input);
      await waitFor(() => expect(calls).toContainEqual([key, String(spec.default)]));
    }
  });

  it("keeps draft pointer updates separate from the committed schema value", async () => {
    const calls = setup();
    const input = openSynthRange(control("osc.a.level")!);
    const spec = specForConcreteKey("osc.a.level")!;
    fireEvent.input(input, { target: { value: "1" } });
    expect(calls).toEqual([]);
    fireEvent.change(input, { target: { value: "1" } });
    await waitFor(() => expect(calls).toContainEqual(["osc.a.level", String(spec.max)]));
  });

  it("shows concrete oscillator defaults and uses the step-family metadata", async () => {
    const calls = setup();
    for (const key of ["osc.a.level", "osc.b.level", "osc.c.level"]) {
      expect(Number(control(key)!.dataset.automationValue)).toBe(specForConcreteKey(key)!.default);
    }
    fireEvent.click(screen.getByRole("button", { name: i18n.t("synth.ui.mod").toUpperCase() }));
    const tab = Array.from(document.querySelectorAll(".synth-module-tabs button"))
      .find((button) => button.textContent === i18n.t("synth.ui.steps").toUpperCase())!;
    fireEvent.click(tab);
    const spec = specForConcreteKey("step.16")!;
    const input = control("step.16")!.querySelector<HTMLInputElement>('input[type="range"]')!;
    expect(Number(input.min)).toBe(spec.min);
    expect(Number(input.max)).toBe(spec.max);
    expect(Number(input.step)).toBe(spec.step);
    fireEvent.input(input, { target: { value: String(spec.max) } });
    fireEvent.change(input, { target: { value: String(spec.max) } });
    await waitFor(() => expect(calls).toContainEqual(["step.16", String(spec.max)]));
    fireEvent.dblClick(input);
    await waitFor(() => expect(calls).toContainEqual(["step.16", String(spec.default)]));
  });

  it("renders the previously missing controls", () => {
    setup();
    for (const key of [
      "osc.a.warp_var",
      "osc.b.warp_var",
      "osc.c.warp_var",
      "osc.a.warp2_mode",
      "osc.a.warp2_amount",
      "osc.a.warp2_var",
      "osc.a.pan",
    ]) {
      expect(control(key), key).not.toBeNull();
    }
    openFilterPage();
    for (const key of ["filter.wet", "filter2.wet"]) {
      expect(control(key), key).not.toBeNull();
    }
  });

  it("commits a warp variation from the catalog range", async () => {
    const calls = setup();
    const input = openSynthRange(control("osc.a.warp_var")!);
    expect(input).toBeTruthy();
    fireEvent.input(input!, { target: { value: "0.5" } });
    fireEvent.change(input!, { target: { value: "0.5" } });
    await waitFor(() => expect(calls).toContainEqual(["osc.a.warp_var", "0.5"]));
  });

  it("toggles pitch tracking independently for wavetable oscillators", async () => {
    const calls = setup(true, [
      ["osc.a.waveform", { Number: 4 }],
      ["osc.c.waveform", { Number: 4 }],
    ]);
    const a = control("osc.a.pitch_track")!.querySelector("input")!;
    const c = control("osc.c.pitch_track")!.querySelector("input")!;
    expect(a.checked).toBe(true);
    expect(c.checked).toBe(true);
    expect(control("osc.b.pitch_track")).toBeNull();
    fireEvent.click(a);
    await waitFor(() => expect(calls).toEqual([["osc.a.pitch_track", "0"]]));
    expect(a.checked).toBe(false);
    expect(c.checked).toBe(true);
  });

  it("commits each filter output level from the catalog range", async () => {
    const calls = setup();
    openFilterPage();
    for (const key of ["filter.level_out", "filter2.level_out"]) {
      const input = openSynthRange(control(key)!);
      expect(input).toBeTruthy();
      fireEvent.input(input!, { target: { value: "0.25" } });
      fireEvent.change(input!, { target: { value: "0.25" } });
      await waitFor(() => expect(calls).toContainEqual([key, "0.5"]));
    }
  });

  it("selects phase filter models and previews their complementary responses", async () => {
    const cutoff = 40 * Math.sqrt(1000);
    const calls = setup(true, [
      ["filter.cutoff", { Number: cutoff }],
      ["filter2.cutoff", { Number: cutoff }],
      ["filter.resonance", { Number: 0 }],
      ["filter2.resonance", { Number: 0 }],
    ]);
    openFilterPage();

    for (const [prefix, id, centerY, edgeY] of [["filter", 12, 10, 10], ["filter2", 13, 44, 40]] as const) {
      const model = enumOptions("filterModel").find(({ value }) => value === id)!;
      const trigger = control(`${prefix}.model`)!.querySelector("button")!;
      fireEvent.click(trigger);
      expect(await screen.findAllByRole("option")).toHaveLength(enumOptions("filterModel").length);
      fireEvent.click(screen.getByRole("option", { name: model.label }));
      await waitFor(() => expect(calls).toContainEqual([`${prefix}.model`, String(id)]));

      const preview = screen.getByRole("img", {
        name: i18n.t("synth.ui.modelFilterResponse", {
          name: prefix === "filter2" ? i18n.t("synth.ui.secondFilter") : "",
          model: model.label,
        }).trim(),
      });
      const curve = preview.querySelector(".synth-graph-line")!;
      const points = curve.getAttribute("d")!;
      expect(points).toContain(`L50 ${centerY.toFixed(2)}`);
      expect(Number(/^M0 ([\d.]+)/.exec(points)?.[1])).toBeCloseTo(edgeY, 0);

      fireEvent.click(control(`${prefix}.mode`)!.querySelector("button")!);
      fireEvent.click(await screen.findByRole("option", { name: enumOptions("filterMode")[1].label }));
      await waitFor(() => expect(calls).toContainEqual([`${prefix}.mode`, "1"]));
      expect(curve.getAttribute("d")).toBe(points);
    }
  });
});

describe("localized OpenSynth controls", () => {
  it("switches visible tabs and effects labels in all supported languages", () => {
    setup();
    const workbench = document.querySelector(".synth-workbench")!;
    for (const locale of i18n.locales) {
      i18n.setLocale(locale);
      fireEvent.click(screen.getByRole("button", { name: i18n.t("synth.ui.voice").toUpperCase() }));
      expect(within(workbench.querySelector(".synth-voice-readout") as HTMLElement).getByText(i18n.t("synth.ui.voicePolyphony").toUpperCase())).toBeVisible();
      expect(workbench).not.toHaveTextContent(/deterministic release|POLYBLEP|PER-VOICE SVF/);
      fireEvent.click(screen.getByRole("button", { name: i18n.t("synth.ui.fx").toUpperCase() }));
      expect(screen.getByRole("button", { name: i18n.t("synth.ui.fxAdd") })).toBeVisible();
      expect(workbench).not.toHaveTextContent(/voice sum|output clip/);
    }
  });

  it("uses localized choices without changing the oscillator value written", async () => {
    i18n.setLocale("zh-Hans");
    const calls = setup();
    fireEvent.click(control("osc.a.waveform")!.querySelector("button")!);
    fireEvent.click(await screen.findByRole("option", { name: "正弦波" }));
    await waitFor(() => expect(calls).toContainEqual(["osc.a.waveform", "0"]));
    expect(screen.getByText("Catalog Test")).toBeVisible();
  });

  it("translates the patch menu and empty-name validation", async () => {
    i18n.setLocale("zh-Hans");
    setup();
    fireEvent.click(screen.getByRole("button", { name: "音色操作" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "重命名…" }));
    const dialog = screen.getByRole("dialog", { name: "重命名音色" });
    fireEvent.input(within(dialog).getByRole("textbox"), { target: { value: "" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "重命名" }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent("请输入名称");
  });

  it("shows one localized import error when the file picker is unavailable", async () => {
    i18n.setLocale("zh-Hans");
    openDialogMock.mockRejectedValueOnce(new Error("Test picker failure"));
    setup();
    fireEvent.click(screen.getByText("加载", { selector: ".synth-load-button" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("无法导入预设：");
    expect(screen.getAllByRole("alert")).toHaveLength(1);
  });

  it("does not show internal write targets in the LFO bank", () => {
    i18n.setLocale("zh-Hans");
    setup();
    fireEvent.click(screen.getByRole("button", { name: "调制" }));
    fireEvent.click(screen.getByRole("button", { name: "低频振荡器" }));
    const bank = screen.getByLabelText("低频振荡器编辑器");
    expect(bank).not.toHaveTextContent(/writes lfo|retrigger mirror/);
    expect(within(bank).getByText("低频振荡器组")).toBeVisible();
  });

  it("distinguishes polyphony, unison layers, and each Drive meaning across language switches", () => {
    i18n.setLocale("zh-Hans");
    setup(false, [
      ["voice.polyphony", { Number: 16 }],
      ["unison.voices", { Number: 4 }],
      ["fx.count", { Number: 2 }],
      ["fx.1.type", { String: "drive" }],
      ["fx.1.enabled", { Number: 1 }],
      ["fx.1.drive", { Number: 0.4 }],
      ["fx.2.type", { String: "distortion" }],
      ["fx.2.enabled", { Number: 1 }],
      ["fx.2.drive", { Number: 0.6 }],
    ]);

    fireEvent.click(screen.getByRole("button", { name: "发声" }));
    expect(control("voice.polyphony")?.textContent).toContain("最大复音数");
    expect(control("voice.polyphony")?.textContent).toContain("16 复音");
    expect(control("unison.voices")?.textContent).toContain("齐奏层数");
    expect(control("unison.voices")?.textContent).toContain("4 层");

    fireEvent.click(screen.getByRole("button", { name: "音色" }));
    openFilterPage();
    expect(control("filter.drive")?.textContent).toContain("饱和度");
    expect(control("filter2.drive")?.textContent).toContain("饱和度");
    expect(synthOptionLabel("Filter Drive")).toBe("滤波器 · 饱和度");
    expect(synthOptionLabel("Filter 2 Drive")).toBe("滤波器 2 · 饱和度");

    fireEvent.click(screen.getByRole("button", { name: "效果" }));
    const fxRack = document.querySelector(".synth-fx-rack") as HTMLElement;
    expect(fxRack.textContent).toContain("过载失真");
    expect(fxRack.textContent).toContain("驱动量");
    expect(fxRack.textContent).toContain("失真强度");

    // Switching languages while open updates controls without losing parameter identity.
    i18n.setLocale("en");
    expect(fxRack.textContent).toContain("Drive");
    fireEvent.click(screen.getByRole("button", { name: "VOICE" }));
    expect(control("voice.polyphony")?.textContent).toContain("16 voices");
    expect(control("unison.voices")?.textContent).toContain("4 layers");
  });

  it("renders FX toggle controls as checkboxes and scales ms Time values", async () => {
    const writes: [string, string | null][][] = [];
    const preset: PresetDef = {
      ...PRESET,
      params: [
        ["fx.count", { Number: 2 }],
        ["fx.1.type", { String: "compressor" }],
        ["fx.1.attack", { Time: 0.015 }],
        ["fx.1.limiter", { Number: 1 }],
        ["fx.2.type", { String: "utils" }],
        ["fx.2.lf_mono", { Number: 0 }],
      ],
    };
    render(() => (
      <SynthFxEditor
        preset={preset}
        setParams={async (params) => {
          writes.push(params);
          return null;
        }}
      />
    ));
    const attackRange = document.querySelector(
      '[data-param="fx.1.attack"] input[type="range"]',
    ) as HTMLInputElement;
    expect(Number(attackRange.value)).toBeCloseTo(15, 6);
    const limiterToggle = document.querySelector(
      '[data-param="fx.1.limiter"] input[type="checkbox"]',
    ) as HTMLInputElement;
    expect(limiterToggle.checked).toBe(true);
    fireEvent.click(limiterToggle);
    await waitFor(() => expect(writes).toContainEqual([["fx.1.limiter", "0"]]));

    const lfMonoToggle = document.querySelector(
      '[data-param="fx.2.lf_mono"] input[type="checkbox"]',
    ) as HTMLInputElement;
    expect(lfMonoToggle.checked).toBe(false);
    fireEvent.click(lfMonoToggle);
    await waitFor(() => expect(writes).toContainEqual([["fx.2.lf_mono", "1"]]));
  });

  it("preserves quoted ir_file string paths when reordering Conv modules", async () => {
    const writes: [string, string | null][][] = [];
    const preset: PresetDef = {
      ...PRESET,
      params: [
        ["fx.count", { Number: 2 }],
        ["fx.1.type", { String: "drive" }],
        ["fx.2.type", { String: "conv" }],
        ["fx.2.ir_file", { String: "assets/hall.wav" }],
        ["fx.2.mix", { Number: 0.5 }],
      ],
    };
    render(() => (
      <SynthFxEditor
        preset={preset}
        setParams={async (params) => {
          writes.push(params);
          return null;
        }}
      />
    ));
    const moveUpButtons = screen.getAllByRole("button", { name: "Move effect up" });
    fireEvent.click(moveUpButtons[1]);
    await waitFor(() => expect(writes.length).toBeGreaterThan(0));
    expect(writes[0]).toContainEqual(["fx.1.ir_file", "\"assets/hall.wav\""]);
  });

  it("browses and clears Conv impulse response files in SynthFxEditor", async () => {
    const writes: [string, string | null][][] = [];
    const [preset, setPreset] = createSignal<PresetDef>({
      ...PRESET,
      params: [
        ["fx.count", { Number: 1 }],
        ["fx.1.type", { String: "conv" }],
      ],
    });
    render(() => (
      <SynthFxEditor
        preset={preset()}
        setParams={async (params) => {
          writes.push(params);
          setPreset((current) => {
            let next = [...current.params];
            for (const [key, raw] of params) {
              next = next.filter(([existing]) => existing !== key);
              if (raw !== null) next.push([key, { String: JSON.parse(raw) }]);
            }
            return { ...current, params: next };
          });
          return null;
        }}
      />
    ));
    expect(screen.getByText("Built-in impulse")).toBeVisible();
    openDialogMock.mockResolvedValueOnce("/irs/hall_plate.wav");
    fireEvent.click(screen.getByRole("button", { name: "Conv · Impulse response file" }));
    await waitFor(() => expect(writes).toContainEqual([["fx.1.ir_file", "\"/irs/hall_plate.wav\""]]));
    expect(screen.getByText("hall_plate.wav")).toBeVisible();

    fireEvent.click(screen.getByRole("button", { name: "Clear impulse response" }));
    await waitFor(() => expect(writes).toContainEqual([["fx.1.ir_file", null]]));
    expect(screen.getByText("Built-in impulse")).toBeVisible();
  });

  it("renders Granular and Spectral oscillator modes with sample pickers and per-osc wavetable pickers", async () => {
    const { calls, batchCalls } = setupWithBatch(true, [
      ["osc.a.waveform", { Number: 4 }],
      ["osc.b.waveform", { Number: 5 }],
      ["osc.c.waveform", { Number: 6 }],
    ]);

    expect(control("osc.b.granular.sample")).toBeTruthy();
    expect(control("osc.b.granular.density")).toBeTruthy();
    expect(control("osc.b.granular.grain_length")).toBeTruthy();
    expect(control("osc.b.granular.random_offset")).toBeTruthy();
    expect(control("osc.c.spectral.sample")).toBeTruthy();
    expect(control("osc.c.spectral.warp")).toBeTruthy();
    expect(control("osc.c.spectral.morph")).toBeTruthy();
    expect(control("osc.c.spectral.phase_lock")).toBeTruthy();

    openDialogMock.mockResolvedValueOnce("/samples/choir.wav");
    fireEvent.click(within(control("osc.b.granular.sample")!).getByRole("button", { name: "Load sample" }));
    await waitFor(() =>
      expect(batchCalls).toContainEqual([["osc.b.granular.sample", "\"/samples/choir.wav\""]]),
    );
    expect(within(control("osc.b.granular.sample")!).getByText("choir.wav")).toBeVisible();
    fireEvent.click(within(control("osc.b.granular.sample")!).getByRole("button", { name: "Clear sample file" }));
    await waitFor(() =>
      expect(batchCalls).toContainEqual([["osc.b.granular.sample", null]]),
    );

    openDialogMock.mockResolvedValueOnce("/samples/cello.flac");
    fireEvent.click(within(control("osc.c.spectral.sample")!).getByRole("button", { name: "Load sample" }));
    await waitFor(() =>
      expect(batchCalls).toContainEqual([["osc.c.spectral.sample", "\"/samples/cello.flac\""]]),
    );

    // Switch Osc B to Wavetable and load an independent wavetable file.
    fireEvent.click(control("osc.b.waveform")!.querySelector("button")!);
    fireEvent.click(await screen.findByRole("option", { name: "Wavetable" }));
    await waitFor(() => expect(calls).toContainEqual(["osc.b.waveform", "4"]));
    openDialogMock.mockResolvedValueOnce("/tables/glass.wav");
    fireEvent.click(within(control("osc.b.wavetable_file")!).getByRole("button", { name: "Load wavetable" }));
    await waitFor(() => expect(batchCalls).toContainEqual([
      ["osc.b.wavetable_file", "\"/tables/glass.wav\""],
      ["osc.b.waveform", "4"],
    ]));
  });

  it("shows filter variation for catalog-supported models, Reverse serial routing, and noise color", async () => {
    const calls = setup(true, [
      ["filter.model", { Number: 0 }], // SVF supports variation
      ["filter2.model", { Number: 12 }], // Phaser does not support variation
    ]);
    openFilterPage();
    expect(control("filter.variation")).not.toBeNull();
    expect(control("filter2.variation")).toBeNull();

    // Switch Filter 2 to Scream (27), which supports variation.
    fireEvent.click(control("filter2.model")!.querySelector("button")!);
    fireEvent.click(await screen.findByRole("option", { name: "Scream" }));
    await waitFor(() => expect(calls).toContainEqual(["filter2.model", "27"]));
    expect(control("filter2.variation")).not.toBeNull();

    // Select Reverse serial routing (2).
    fireEvent.click(control("filter.routing")!.querySelector("button")!);
    fireEvent.click(await screen.findByRole("option", { name: "Reverse serial" }));
    await waitFor(() => expect(calls).toContainEqual(["filter.routing", "2"]));

    // Check Noise color and Sub shape on AMP page.
    const ampTab = Array.from(document.querySelectorAll(".synth-subtabs button"))
      .find((button) => button.textContent === i18n.t("synth.ui.ampTab").toUpperCase())!;
    fireEvent.click(ampTab);
    expect(control("noise.color")).not.toBeNull();
    expect(control("sub.waveform")).not.toBeNull();
  });

  it("adds, filters, updates, localizes, and removes FX modulation routes in SynthFxModEditor", async () => {
    const writes: [string, string | null][][] = [];
    const [preset, setPreset] = createSignal<PresetDef>({
      ...PRESET,
      params: [
        ["fx.count", { Number: 2 }],
        ["fx.1.type", { String: "distortion" }],
        ["fx.2.type", { String: "reverb" }],
      ],
    });
    render(() => (
      <SynthFxModEditor
        preset={preset()}
        setParams={async (params) => {
          writes.push(params);
          setPreset((current) => {
            let next = [...current.params];
            for (const [key, raw] of params) {
              next = next.filter(([existing]) => existing !== key);
              if (raw !== null) next.push([key, { Number: Number(raw) }]);
            }
            return { ...current, params: next };
          });
          return null;
        }}
      />
    ));

    // Add route: targets first FX slot (Distortion, fx_index 0).
    fireEvent.click(screen.getByRole("button", { name: "+ Add FX route" }));
    await waitFor(() => expect(writes.length).toBe(1));
    expect(writes[0]).toContainEqual(["fxmod.1.fx_index", "0"]);
    expect(writes[0]).toContainEqual(["fxmod.1.amount", "0.5"]);

    // Parameter dropdown only lists parameters supported by Distortion.
    const paramTrigger = document.querySelector('[data-param="fxmod.1.parameter"] button')!;
    fireEvent.click(paramTrigger);
    const distOptions = await screen.findAllByRole("option");
    expect(distOptions).toHaveLength(fxModParamsForType("distortion").length);
    fireEvent.click(screen.getByRole("option", { name: "Drive" }));
    await waitFor(() => expect(writes.at(-1)).toEqual([["fxmod.1.parameter", "5"]]));

    // Drive parameter in Chinese must be "驱动量", not the Drive processor name "过载失真".
    i18n.setLocale("zh-Hans");
    expect(paramTrigger.textContent).toContain("驱动量");
    expect(paramTrigger.textContent).not.toContain("过载失真");
    i18n.setLocale("en");

    // Switching target FX to Reverb (index 1) atomically replaces Drive (5) with Reverb's first valid param (0 = Mix).
    const fxTrigger = document.querySelector('[data-param="fxmod.1.fx_index"] button')!;
    fireEvent.click(fxTrigger);
    fireEvent.click(await screen.findByRole("option", { name: "02 · Reverb" }));
    await waitFor(() => expect(writes.at(-1)).toEqual([
      ["fxmod.1.fx_index", "1"],
      ["fxmod.1.parameter", String(fxModParamsForType("reverb")[0])],
    ]));

    // Toggle bipolar and remove route cleanly.
    fireEvent.click(document.querySelector('[data-param="fxmod.1.bipolar"] input')!);
    await waitFor(() => expect(writes.at(-1)).toEqual([["fxmod.1.bipolar", "1"]]));

    fireEvent.click(screen.getByRole("button", { name: "Remove FX route 1" }));
    await waitFor(() => expect(writes.at(-1)).toEqual([
      ["fxmod.1.source", null],
      ["fxmod.1.fx_index", null],
      ["fxmod.1.parameter", null],
      ["fxmod.1.amount", null],
      ["fxmod.1.bipolar", null],
    ]));
  });

  it("edits OpenSynth LFO shapes interactively and stamps presets atomically", async () => {
    const { batchCalls } = setupWithBatch();
    fireEvent.click(screen.getByRole("button", { name: i18n.t("synth.ui.mod").toUpperCase() }));
    fireEvent.click(screen.getByRole("button", { name: i18n.t("synth.ui.lfos").toUpperCase() }));

    // Stamp Pluck preset atomically across all four LFO shape keys.
    const pluckBtn = screen.getByRole("button", { name: "Pluck" });
    fireEvent.click(pluckBtn);
    await waitFor(() => expect(batchCalls.length).toBe(1));
    expect(batchCalls[0]).toEqual([
      ["lfo.shape.x", "[0, 1]"],
      ["lfo.shape.y", "[1, 0]"],
      ["lfo.shape.curve", "[0.24, 0.5]"],
      ["lfo.shape.points", "2"],
    ]);

    // Double-click empty LFO canvas inserts a 4th breakpoint into default 3-point triangle.
    const lfoCanvas = document.querySelector(".synth-lfo-card .curve-canvas") as HTMLDivElement;
    vi.spyOn(lfoCanvas, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 200, 100));
    fireEvent.dblClick(lfoCanvas, { clientX: 50, clientY: 25 });
    await waitFor(() => expect(batchCalls.length).toBe(2));
    expect(batchCalls[1]).toContainEqual(["lfo.shape.points", "4"]);

    // Dragging Breakpoint 2 and cancelling with Escape makes no commit.
    const bp2 = within(lfoCanvas).getByRole("button", { name: "Breakpoint 2" });
    synthPointer(bp2, "pointerdown", 5, 10, { clientX: 100 });
    synthPointer(window, "pointermove", 5, 60, { clientX: 120 });
    fireEvent.keyDown(window, { key: "Escape" });
    expect(batchCalls.length).toBe(2);
  });

  it("edits OpenSynth ADSR envelopes directly on the curve canvas", async () => {
    const { batchCalls } = setupWithBatch();
    const ampTab = Array.from(document.querySelectorAll(".synth-subtabs button"))
      .find((b) => b.textContent === i18n.t("synth.ui.ampTab").toUpperCase())!;
    fireEvent.click(ampTab);

    const ampCanvas = document.querySelector(".synth-amp-module .synth-envelope-display") as HTMLDivElement;
    vi.spyOn(ampCanvas, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 200, 100));

    // Dragging Decay & Sustain handle commits both amp.decay and amp.sustain in one atomic batch.
    const dsHandle = within(ampCanvas).getByRole("button", { name: "Amplitude decay & sustain" });
    synthPointer(dsHandle, "pointerdown", 7, 30, { clientX: 70 });
    synthPointer(window, "pointermove", 7, 70, { clientX: 110 });
    synthPointer(window, "pointerup", 7, 70, { clientX: 110 });
    await waitFor(() => expect(batchCalls.length).toBe(1));
    const keys = batchCalls[0].map(([k]) => k);
    expect(keys).toContain("amp.decay");
    expect(keys).toContain("amp.sustain");

    // Double-clicking the curve bend diamond resets amp.curve to 0.
    const bendHandle = within(ampCanvas).getByRole("button", { name: "Amplitude curve" });
    fireEvent.dblClick(bendHandle);
    await waitFor(() => expect(batchCalls.at(-1)).toEqual([["amp.curve", "0"]]));
  });
});
