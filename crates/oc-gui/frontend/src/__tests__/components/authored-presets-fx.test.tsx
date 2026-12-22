import { describe, expect, it } from "vitest";
import {
  authoredEffectToUiEffect,
  authoredPresetsToDefs,
  authoredPresetUsage,
  authoredValueToParamValue,
  effectTypeToString,
  paramValueToRawString,
} from "../../utils/authoredAdapters";
import { isDrumKitPreset, kitFromPreset } from "../../utils/drumkit";

describe("authoredAdapters", () => {
  it("projects authored OpenSynth and DrumKit presets with params, pads, layers, and effects", () => {
    const authored = {
      project: {
        presets: [
          {
            id: 1,
            name: "Lead",
            source: {
              Device: {
                kind: "Builtin",
                plugin: "builtin.open_synth",
                program: null,
                file: null,
                root_note: null,
              },
            },
            params: [
              [{ SchemaPath: ["filter", "cutoff"] }, { Hertz: 4200 }],
              [{ SchemaPath: ["amp", "attack"] }, { Seconds: 0.02 }],
              [{ SchemaPath: ["osc", "a", "unison"] }, { Number: 4 }],
            ],
            effects: [
              {
                selector: "Main" as const,
                chain: [
                  {
                    id: 10,
                    label: "space",
                    device: "Reverb" as const,
                    attributes: [
                      [{ SchemaPath: ["mix"] }, { Level: { Percent: 35 } }],
                      [{ SchemaPath: ["bypass"] }, { Bool: true }],
                    ],
                  },
                ],
              },
            ],
          },
          {
            id: 2,
            name: "Kit",
            source: {
              Kit: {
                max_voices: 16,
                pads: [
                  {
                    name: "kick",
                    note: { note: "C" as const, accidental: "Natural" as const, octave: 2 },
                    gain: { Db: -1.5 },
                    decay: 0.4,
                    one_shot: true,
                    choke: 1,
                  },
                ],
                layers: [{ pad: "kick", low: 1, high: 127, sample: "kick.wav" }],
              },
            },
            params: [],
            effects: [],
          },
        ],
        clips: [],
        tracks: [
          {
            name: "Synth",
            placements: [
              {
                content: {
                  Inline: {
                    name: "melody",
                    content: { Instrument: { instruments: [{ name: "v1", preset: "Lead" }] } },
                  },
                },
              },
            ],
          },
        ],
      },
    };

    const defs = authoredPresetsToDefs(authored);
    expect(defs).toHaveLength(2);

    const lead = defs[0];
    expect(lead.name).toBe("Lead");
    expect(lead.source).toBe("builtin");
    expect(lead.plugin).toBe("builtin.open_synth");
    expect(lead.params).toContainEqual(["filter.cutoff", { Frequency: 4200 }]);
    expect(lead.params).toContainEqual(["amp.attack", { Time: 0.02 }]);
    expect(lead.params).toContainEqual(["osc.a.unison", { Number: 4 }]);
    expect(lead.effects).toHaveLength(1);
    expect(lead.effects[0].effect_type).toBe("Reverb");
    expect(lead.effects[0].bypass).toBe(true);
    expect(lead.effects[0].params).toContainEqual(["mix", { Percentage: 35 }]);

    const kitDef = defs[1];
    expect(isDrumKitPreset(kitDef)).toBe(true);
    const kit = kitFromPreset(kitDef);
    expect(kit?.maxVoices).toBe(16);
    expect(kit?.pads).toHaveLength(1);
    expect(kit?.pads[0].name).toBe("kick");
    expect(kit?.pads[0].note).toBe(36);
    expect(kit?.pads[0].layers[0].sample).toBe("kick.wav");

    const usage = authoredPresetUsage(authored);
    expect(usage.Lead).toEqual(["Synth · v1"]);
    expect(usage.Kit).toEqual([]);
  });

  it("round-trips authored value conversions and plugin effect identifiers", () => {
    expect(authoredValueToParamValue({ Level: { Db: -6 } })).toEqual({ Db: -6 });
    expect(authoredValueToParamValue({ Kilohertz: 2.5 })).toEqual({ Frequency: 2500 });
    expect(authoredValueToParamValue({ Ratio: [8, 1] })).toEqual({ Number: 8 });
    expect(paramValueToRawString({ Db: -3 })).toBe("-3dB");
    expect(paramValueToRawString({ Frequency: 800 })).toBe("800Hz");
    expect(paramValueToRawString({ Percentage: 50 })).toBe("50%");
    expect(effectTypeToString("DynamicEq")).toBe("DynamicEq");
    expect(effectTypeToString({ Plugin: "clap:org.example.fx" })).toBe("plugin:clap:org.example.fx");

    const fx = authoredEffectToUiEffect({
      device: "Eq",
      attributes: [[{ SchemaPath: ["low_gain"] }, { Level: { Db: 3 } }]],
    });
    expect(fx.effect_type).toBe("Eq");
    expect(fx.bypass).toBe(false);
    expect(fx.params).toEqual([["low_gain", { Db: 3 }]]);
  });
});
