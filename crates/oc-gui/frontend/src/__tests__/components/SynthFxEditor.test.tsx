import { describe, expect, it, vi } from "vitest";
import { fireEvent, render } from "@solidjs/testing-library";
import { SynthFxEditor } from "../../components/SynthFxEditor";
import { chooseDropdown } from "../setup";
import type { PresetDef } from "../../types/project";

function makeSynthPreset(params: PresetDef["params"]): PresetDef {
  return {
    name: "lead",
    source: "builtin",
    plugin: "builtin.open_synth",
    program: null,
    file: null,
    patch: null,
    extends: null,
    root_note: null,
    bend_range: null,
    params,
    effects: [],
  };
}

describe("SynthFxEditor UX", () => {
  it("uses logarithmic slider travel for wide-range Hz controls such as filter cutoff", () => {
    const setParams = vi.fn(async () => null);
    const preset = makeSynthPreset([
      ["fx.count", { Number: 1 }],
      ["fx.1.type", { String: "filter" }],
      ["fx.1.enabled", { Number: 1 }],
      ["fx.1.cutoff", { Number: 2000 }],
    ]);

    const { container } = render(() => (
      <SynthFxEditor preset={preset} setParams={setParams} />
    ));

    const slider = container.querySelector<HTMLInputElement>(
      '[data-param="fx.1.cutoff"] input[type="range"]',
    )!;
    expect(slider.min).toBe("0");
    expect(slider.max).toBe("1");

    // Midpoint (0.5) of a log 20..20000 Hz slider lands near geometric mean ~632.5 Hz,
    // not linear midpoint ~10010 Hz.
    fireEvent.change(slider, { target: { value: "0.5" } });
    expect(setParams).toHaveBeenCalledTimes(1);
    const [[key, written]] = (setParams.mock.calls[0] as unknown as [[string, string | null][]])[0];
    expect(key).toBe("fx.1.cutoff");
    const hz = Number(written);
    expect(hz).toBeGreaterThan(500);
    expect(hz).toBeLessThan(800);
  });

  it("applies a single-module preset only to fx.<slot>.* without touching oscillators or sibling slots", async () => {
    const setParams = vi.fn(async () => null);
    const preset = makeSynthPreset([
      ["osc.a.level", { Number: 0.85 }],
      ["fx.count", { Number: 2 }],
      ["fx.1.type", { String: "reverb" }],
      ["fx.1.enabled", { Number: 1 }],
      ["fx.2.type", { String: "delay" }],
      ["fx.2.enabled", { Number: 1 }],
      ["fx.2.time", { Number: 0.5 }],
    ]);

    const { container } = render(() => (
      <SynthFxEditor preset={preset} setParams={setParams} />
    ));

    const presetTrigger = container.querySelector<HTMLButtonElement>('[data-fx-module-preset="1"]')!;
    chooseDropdown(presetTrigger, "Bright Plate");

    await vi.waitFor(() => expect(setParams).toHaveBeenCalledTimes(1));
    const batch = (setParams.mock.calls[0] as unknown as [[string, string | null][]])[0];
    expect(batch.length).toBeGreaterThan(0);
    expect(batch.every(([key]) => key.startsWith("fx.1."))).toBe(true);
    expect(batch.some(([key]) => key.startsWith("osc.") || key.startsWith("fx.2."))).toBe(false);
  });

  it("warns when changing a module type on a preset with active fx modulation routes", async () => {
    const setParams = vi.fn(async () => null);
    const preset = makeSynthPreset([
      ["mod.1.dest", { String: "fx_reverb_mix" }],
      ["fx.count", { Number: 1 }],
      ["fx.1.type", { String: "reverb" }],
      ["fx.1.enabled", { Number: 1 }],
    ]);

    const { container } = render(() => (
      <SynthFxEditor preset={preset} setParams={setParams} />
    ));

    const typeTrigger = container.querySelector<HTMLButtonElement>(".synth-fx-type button")!;
    chooseDropdown(typeTrigger, "Delay");

    await vi.waitFor(() => {
      expect(container.querySelector("[data-fx-mod-warning]")?.textContent).toContain("Slot 1");
    });
  });
});
