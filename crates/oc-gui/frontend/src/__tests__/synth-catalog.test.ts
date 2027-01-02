import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { EXTRA_PRESETS, FACTORY_INIT, FACTORY_RESET, FACTORY_PRESETS } from "../data/factoryPresets";
import {
  SYNTH_CATALOG,
  enumOptions,
  filterModelHasVariation,
  fxModParamsForType,
  isKnownParam,
  paramSpec,
  specForConcreteKey,
} from "../data/synthCatalog";
import { i18n, type I18nKey } from "../stores/i18n";

/** Expanded concrete keys; mirrors `parameter_keys()` in the Rust catalog. */
function expandedKeys(): string[] {
  const keys: string[] = [];
  for (const param of SYNTH_CATALOG.params) keys.push(...param.ids, ...param.aliases);
  for (const family of SYNTH_CATALOG.families) {
    for (let index = family.first; index <= family.last; index += 1) {
      if (family.fields.length === 1 && family.fields[0].suffix === "") {
        keys.push(`${family.prefix}${index}`);
      } else {
        for (const field of family.fields) keys.push(`${family.prefix}${index}.${field.suffix}`);
      }
    }
  }
  return keys;
}

function editorFactoryKeys(): string[] {
  return [...FACTORY_INIT, ...FACTORY_RESET, ...FACTORY_PRESETS.flatMap((preset) => preset.params)]
    .map(([key]) => key);
}

describe("OpenSynth parameter catalog", () => {
  it("pins the catalog shape so deleting entries fails", () => {
    expect(SYNTH_CATALOG.version).toBe(7);
    expect(SYNTH_CATALOG.pluginId).toBe("builtin.open_synth");
    expect(SYNTH_CATALOG.waveforms.options.filter(option => option.requiresSource).map(option => option.id))
      .toEqual([5, 6]);
    expect(SYNTH_CATALOG.params).toHaveLength(185);
    for (const [key, value] of [["osc.a.waveform", 1], ["osc.b.waveform", 2], ["osc.c.waveform", 0],
      ["osc.a.level", 0.78], ["osc.b.level", 0], ["osc.c.level", 0]] as const) {
      expect(specForConcreteKey(key)?.ids).toEqual([key]);
      expect(specForConcreteKey(key)?.default, key).toBe(value);
    }
    expect(SYNTH_CATALOG.families).toHaveLength(7);
    expect(SYNTH_CATALOG.groups).toHaveLength(12);
    expect(expandedKeys()).toHaveLength(1750);
    expect(new Set(expandedKeys()).size).toBe(1750);
    expect(SYNTH_CATALOG.modSources.options).toHaveLength(45);
    expect(SYNTH_CATALOG.modDestinations.options.map(option => option.id)).toEqual(
      Array.from({ length: 125 }, (_, id) => id),
    );
    expect(SYNTH_CATALOG.modAux.options).toHaveLength(46);
    expect(SYNTH_CATALOG.modLearnTargets).toHaveLength(78);
    expect(SYNTH_CATALOG.unmappedModDestinations).toHaveLength(0);
    expect(SYNTH_CATALOG.filterModels.options.map(option => option.id)).toEqual(
      Array.from({ length: 29 }, (_, id) => id),
    );
    expect(SYNTH_CATALOG.warpModes.options).toHaveLength(70);
    expect(SYNTH_CATALOG.waveforms.options).toHaveLength(7);
    expect(SYNTH_CATALOG.lfoShapes.options).toHaveLength(5);
    expect(SYNTH_CATALOG.grainWindows.options).toHaveLength(6);
    expect(SYNTH_CATALOG.sourceChannelModes.options).toHaveLength(2);
    expect(SYNTH_CATALOG.pitchModes.options).toHaveLength(2);
    expect(SYNTH_CATALOG.readModes.options).toHaveLength(2);
    expect(SYNTH_CATALOG.spectralWarps.options).toHaveLength(16);
    expect(SYNTH_CATALOG.fxTypes).toHaveLength(19);
    expect(fxModParamsForType("eq3")).toContain(3);
    expect(fxModParamsForType("eq3")).not.toContain(44);
    expect(fxModParamsForType("reverb")).toContain(44);
    expect(fxModParamsForType("reverb")).not.toContain(3);
    expect(filterModelHasVariation(0)).toBe(true);
    expect(filterModelHasVariation(27)).toBe(true);
    expect(filterModelHasVariation(12)).toBe(false);
    expect(filterModelHasVariation(18)).toBe(false);
    expect(paramSpec("fxmod.1.fx_index")?.note).toContain("Zero-based");
    expect(paramSpec("mod.1.aux")?.note).toContain("Offset by +1");
  });

  it("keeps learn targets inside the catalog and its destination ids", () => {
    const destinations = new Set(SYNTH_CATALOG.modDestinations.options.map((option) => option.id));
    const controls = new Set<string>();
    for (const target of SYNTH_CATALOG.modLearnTargets) {
      expect(isKnownParam(target.control), target.control).toBe(true);
      expect(controls.has(target.control), target.control).toBe(false);
      controls.add(target.control);
      expect(destinations.has(target.destination), target.control).toBe(true);
    }
    // The design's own counter-example: no destination, so no learn entry.
    expect(controls.has("unison.width")).toBe(false);
    expect(SYNTH_CATALOG.modDestinations.options.filter((option) => option.usesPitchRange).map((option) => option.id))
      .toEqual([1, 40, 41, 42, 68]);
    for (const [control, destination] of [["osc.a.pan", 46], ["osc.b.pan", 47], ["osc.c.pan", 48],
      ["amp.attack", 49], ["filter_env.decay", 54], ["env3.sustain", 59], ["env4.release", 64],
      ["osc.a.detune", 65], ["osc.b.detune", 66], ["osc.c.detune", 67],
      ["osc.b.semitones", 41], ["sub.semitones", 68], ["sub.fine", 69], ["filter.level_out", 80], ["filter2.level_out", 81], ["tuning.transpose", 1],
      ["lfo.rate", 70], ["lfo2.rate", 71], ["lfo10.rate", 79], ["macro.1", 82], ["macro.8", 89]] as const) {
      expect(SYNTH_CATALOG.modLearnTargets).toContainEqual({ control, destination });
    }
    expect(paramSpec("unison.detune")?.ids[0]).toBe("osc.a.detune");
    expect(paramSpec("osc.a.detune")?.aliases).toContain("unison.detune");
  });

  it("keeps warp mode support labels synchronized with the engine", () => {
    const plain = enumOptions("warpMode");
    const marked = enumOptions("warpMode", true);
    expect(marked).toHaveLength(70);
    expect(marked[11].label).toBe("Remap 1");
    expect(marked[57].label).toBe("Self PD");
    expect([39, 45, 51, 52, 58, 59, 64, 65].map((id) => marked[id].label)).toEqual([
      "FMX OSC (partial)",
      "FMP OSC (partial)",
      "PD OSC (partial)",
      "PD OSC2 (partial)",
      "AM OSC (partial)",
      "AM OSC2 (partial)",
      "RM OSC (partial)",
      "RM OSC2 (partial)",
    ]);
    expect(marked.slice(64).every((entry) => entry.label.endsWith("(partial)"))).toBe(true);
    expect(plain.filter((option) => option.label.includes("(no effect)"))).toHaveLength(0);
    expect(marked.filter((option) => option.label.includes("(no effect)"))).toHaveLength(0);
    expect(SYNTH_CATALOG.warpModes.options.filter((option) => option.status === "noOp")).toHaveLength(0);
    expect(enumOptions("modDestination").slice(65, 70)).toEqual([
      { value: 65, label: "Oscillator A Detune" },
      { value: 66, label: "Oscillator B Detune" },
      { value: 67, label: "Oscillator C Detune" },
      { value: 68, label: "Sub Pitch" },
      { value: 69, label: "Sub Fine Tune" },
    ]);
    expect(enumOptions("modDestination").slice(70, 80)).toEqual(
      Array.from({ length: 10 }, (_, slot) => ({ value: 70 + slot, label: `LFO ${slot + 1} Rate` })),
    );
    expect(enumOptions("modDestination").slice(82, 90)).toEqual(
      Array.from({ length: 8 }, (_, slot) => ({ value: 82 + slot, label: `Macro ${slot + 1} Value` })),
    );
    expect(enumOptions("modDestination").slice(90, 96)).toEqual([
      { value: 90, label: "Filter 1 Variation" },
      { value: 91, label: "Filter 2 Variation" },
      { value: 92, label: "Sub Pan" },
      { value: 93, label: "Noise Pan" },
      { value: 94, label: "Noise Color" },
      { value: 95, label: "LFO 1 Phase" },
    ]);
    expect(enumOptions("modDestination")[124]).toEqual({ value: 124, label: "LFO 10 Delay" });
  });

  it("resolves the keys the editor and the bank write", () => {
    for (const key of editorFactoryKeys()) {
      expect(isKnownParam(key), key).toBe(true);
    }
    for (const preset of EXTRA_PRESETS) {
      const unknown = preset.params.map(([key]) => key).filter((key) => !isKnownParam(key));
      expect(unknown, preset.name).toEqual([]);
    }
    // factoryParams writes warp_var even though the old editor had no control for it.
    expect(isKnownParam("osc.a.warp_var")).toBe(true);
    expect(specForConcreteKey("osc.a.warp_var")?.group).toBe("osc");
  });

  it("covers the controls it declares", () => {
    const filled = [
      "osc.a.warp_var",
      "osc.b.warp_var",
      "osc.c.warp_var",
      "osc.a.warp2_mode",
      "osc.b.warp2_amount",
      "osc.c.warp2_var",
      "osc.a.pan",
      "filter.wet",
      "filter2.wet",
    ];
    const source = readFileSync(`${process.cwd()}/src/components/OpenSynthEditor.tsx`, "utf8");
    for (const key of filled) {
      const spec = paramSpec(key);
      expect(spec, key).toBeDefined();
      expect(spec?.control, key).not.toBe("none");
      expect(source, key).toContain(`"${key}"`);
    }
  });

  it("gives every catalog label an en, zh-Hans and zh-Hant string", () => {
    const keys = new Set<string>();
    for (const param of SYNTH_CATALOG.params) keys.add(param.label);
    for (const family of SYNTH_CATALOG.families) {
      for (const field of family.fields) keys.add(field.label);
    }
    for (const group of SYNTH_CATALOG.groups) keys.add(group.label);
    for (const fx of SYNTH_CATALOG.fxTypes) {
      for (const param of fx.params) keys.add(param.label);
    }
    keys.add("synth.fx.noControls");
    expect(keys.size).toBeGreaterThan(120);
    for (const key of keys) {
      for (const locale of ["en", "zh-Hans", "zh-Hant"] as const) {
        expect(i18n.has(locale, key as I18nKey), `${locale} ${key}`).toBe(true);
      }
    }
  });

  it("has control metadata for every selectable parameter", () => {
    for (const param of SYNTH_CATALOG.params) {
      if (param.control === "none") continue;
      expect(param.label, param.ids[0]).toMatch(/^synth\.param\./);
      if (param.control === "select" && param.enumId) {
        const enumSpec = [
          SYNTH_CATALOG.modSources,
          SYNTH_CATALOG.modDestinations,
          SYNTH_CATALOG.filterModels,
          SYNTH_CATALOG.filterModes,
          SYNTH_CATALOG.filterRoutings,
          SYNTH_CATALOG.warpModes,
          SYNTH_CATALOG.waveforms,
          SYNTH_CATALOG.subShapes,
          SYNTH_CATALOG.lfoShapes,
          SYNTH_CATALOG.lfoWaveforms,
          SYNTH_CATALOG.syncDivisions,
          SYNTH_CATALOG.lfoSyncDivisions,
          SYNTH_CATALOG.qualityModes,
          SYNTH_CATALOG.grainWindows,
          SYNTH_CATALOG.sourceChannelModes,
          SYNTH_CATALOG.pitchModes,
          SYNTH_CATALOG.readModes,
          SYNTH_CATALOG.spectralWarps,
          SYNTH_CATALOG.fxParamKinds,
          SYNTH_CATALOG.fxTypeEnum,
        ].find((entry) => entry.id === param.enumId);
        expect(enumSpec, param.ids[0]).toBeDefined();
        expect(param.max, param.ids[0]).toBe((enumSpec?.options.length ?? 0) - 1);
      }
    }
  });
});
