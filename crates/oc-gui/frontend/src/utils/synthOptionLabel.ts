import { i18n, type I18nKey } from "../stores/i18n";
import { synthCopyEn, type SynthCopyKey } from "../stores/locales/synthCopy";

const optionKeys = new Map(Object.entries(synthCopyEn).map(([key, label]) => [
  label.toLowerCase().replaceAll("-", " "), key as SynthCopyKey,
]));

const PARAM_OPTION_KEYS: Readonly<Record<string, I18nKey>> = {
  feedback: "synth.param.feedback",
  depth: "synth.param.depth",
  "low freq": "synth.param.low_freq",
  "high freq": "synth.param.high_freq",
  "output level": "synth.param.level_out",
  cutoff: "synth.param.cutoff",
  tone: "synth.param.tone",
  rate: "synth.param.rate",
  width: "synth.param.width",
  time: "synth.param.time",
  makeup: "synth.param.makeup",
  resonance: "synth.param.resonance",
  predelay: "synth.param.predelay",
  level: "synth.param.level",
};

/** Translate the name shown in the editor; catalog IDs and option order never change. */
export function synthOptionLabel(label: string): string {
  if (i18n.locale() === "en") return label;
  const suffix = / \((no effect|partial)\)$/.exec(label);
  if (suffix) {
    return i18n.t(suffix[1] === "no effect" ? "synth.ui.optionNoEffect" : "synth.ui.optionPartial", {
      option: synthOptionLabel(label.slice(0, suffix.index)),
    });
  }
  const rhythmic = /^(.*) (dotted|triplet)$/.exec(label);
  if (rhythmic) return i18n.t(rhythmic[2] === "dotted" ? "synth.ui.dotted" : "synth.ui.triplet", { division: synthOptionLabel(rhythmic[1]) });
  const bars = /^(\d+) bars?$/.exec(label);
  if (bars) return i18n.t(Number(bars[1]) === 1 ? "synth.ui.bar" : "synth.ui.bars", { n: bars[1] });
  const macro = /^Macro (\d+)(?: Value)?$/.exec(label);
  if (macro) return i18n.t("synth.learn.macroOption", { n: macro[1] });
  const noteRandom = /^Note Random (\d+)$/.exec(label);
  if (noteRandom) return i18n.t("synth.option.noteRandom", { n: noteRandom[1] });
  const alternate = /^Alternate (\d+)$/.exec(label);
  if (alternate) return i18n.t("synth.option.alternate", { n: alternate[1] });
  const envelopeField = /^Env (\d+) (Attack|Decay|Sustain|Release)$/.exec(label);
  if (envelopeField) {
    const fieldKey = envelopeField[2].toLowerCase() as "attack" | "decay" | "sustain" | "release";
    return `${i18n.t("synth.ui.env", { n: envelopeField[1] })} · ${i18n.t(`synth.param.${fieldKey}`)}`;
  }
  const envelope = /^Env (\d+)$/.exec(label);
  if (envelope) return i18n.t("synth.ui.env", { n: envelope[1] });
  const lfoField = /^LFO (\d+) (Rate|Phase|Smooth|Delay)$/.exec(label);
  if (lfoField) {
    const fieldKey = lfoField[2].toLowerCase() as "rate" | "phase" | "smooth" | "delay";
    return `LFO ${lfoField[1]} · ${i18n.t(`synth.param.${fieldKey}`)}`;
  }
  if (label === "Amp Env") return i18n.t("synth.ui.ampEnv");
  if (label === "Filter Env") return i18n.t("synth.ui.filterEnv");
  const filter = /^Filter ([12] )?(Cutoff|Resonance|Drive|Variation|Wet|Output Level)$/.exec(label);
  if (filter) {
    const name = i18n.t(filter[1] === "2 " ? "synth.ui.secondFilter" : "synth.ui.filter");
    const key = filter[2] === "Cutoff" ? "cutoff"
      : filter[2] === "Resonance" ? "resonance"
      : filter[2] === "Drive" ? "filter_drive"
      : filter[2] === "Variation" ? "filter_variation"
      : filter[2] === "Wet" ? "wet"
      : "level_out";
    return `${name} · ${i18n.t(`synth.param.${key}`)}`;
  }
  if (label === "Resonance") return i18n.t("synth.param.resonance");
  if (label === "Ring Mod Level") return i18n.t("synth.param.ring");
  if (label === "Noise Level" || label === "Noise Pan" || label === "Noise Color") {
    const field = label === "Noise Level" ? i18n.t("synth.param.level")
      : label === "Noise Pan" ? i18n.t("synth.param.pan")
      : i18n.t("synth.ui.noiseColor");
    return `${i18n.t("synth.ui.noise")} · ${field}`;
  }
  if (label === "Sub Pitch" || label === "Sub Fine Tune" || label === "Sub Level" || label === "Sub Pan") {
    const key = label === "Sub Pitch" ? "semitones"
      : label === "Sub Fine Tune" ? "fine"
      : label === "Sub Level" ? "level"
      : "pan";
    return `${i18n.t("synth.group.sub")} · ${i18n.t(`synth.param.${key}`)}`;
  }
  const osc = /^Oscillator ([ABC]) (Tune|Pitch|Fine Tune|Level|Detune|Pan)$/.exec(label);
  if (osc) {
    const key = osc[2] === "Tune" ? "semitones"
      : osc[2] === "Pitch" ? "pitch"
      : osc[2] === "Fine Tune" ? "fine"
      : osc[2] === "Detune" ? "detune"
      : osc[2] === "Pan" ? "pan"
      : "level";
    return `${i18n.t("synth.ui.oscillator", { osc: osc[1] })} · ${i18n.t(`synth.param.${key}`)}`;
  }
  const oscillatorLabels = {
    "Pulse Width": "synth.param.pulse_width",
    "Wavetable Position": "synth.param.wavetable_position",
    "Warp Amount": "synth.param.warp_amount",
    "Warp 2 Amount": "synth.param.warp2_amount",
    "Source Density": "synth.ui.sourceDensity",
    "Source Position": "synth.ui.sourcePosition",
    "Source Morph": "synth.ui.sourceMorph",
    "Source Bend": "synth.ui.sourceBend",
  } as const;
  const target = /^(.+) ([ABC])$/.exec(label);
  if (target && target[1] in oscillatorLabels) {
    return `${i18n.t(oscillatorLabels[target[1] as keyof typeof oscillatorLabels])} ${target[2]}`;
  }
  const normalized = label.toLowerCase().replaceAll("-", " ");
  const key = optionKeys.get(normalized) ?? PARAM_OPTION_KEYS[normalized];
  return key ? i18n.t(key) : label;
}
