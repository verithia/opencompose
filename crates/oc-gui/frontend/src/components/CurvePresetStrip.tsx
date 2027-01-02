/**
 * Shared waveform preset button strip used by both OpenSynth LFOs and
 * Automation Clip LFO/shape generators.
 */
import { For } from "solid-js";
import { i18n, type I18nKey } from "../stores/i18n";
import { useTooltip } from "./Tooltip";
import { CURVE_PRESETS, type CurvePresetId } from "../utils/curveShapes";
import "../styles/curve-canvas.css";

const PRESET_ICON_PATHS: Record<CurvePresetId, string> = {
  triangle: "M1 9 L9 1 L17 9",
  sine: "M1 5 Q5 0 9 5 T17 5",
  ramp_up: "M1 9 L16 1 L16 9",
  ramp_down: "M2 9 L2 1 L17 9",
  square: "M1 9 L1 1 L9 1 L9 9 L17 9",
  pluck: "M1 1 Q4 8 17 9",
  pulse: "M1 9 L1 1 L5.5 1 L5.5 9 L17 9",
  stairs: "M1 9 H5 V6.3 H9 V3.6 H13 V1 H17",
};

const presetLabelKey = (id: CurvePresetId): I18nKey => `curve.preset.${id}`;

export interface CurvePresetStripProps {
  /** Currently active preset ID (optional highlight for generator forms). */
  active?: CurvePresetId | null;
  disabled?: boolean;
  onSelect: (preset: CurvePresetId) => void;
}

export function CurvePresetStrip(props: CurvePresetStripProps) {
  return (
    <div class="curve-preset-strip" role="group" aria-label={i18n.t("curve.presets")}>
      <For each={CURVE_PRESETS}>
        {(preset) => (
          <button
            type="button"
            class="curve-preset-btn"
            data-curve-preset={preset}
            aria-label={i18n.t(presetLabelKey(preset))}
            aria-pressed={props.active === preset ? true : undefined}
            disabled={props.disabled}
            {...useTooltip(() => i18n.t(presetLabelKey(preset)))}
            onClick={() => props.onSelect(preset)}
          >
            <svg viewBox="0 0 18 10" width="14" height="9" aria-hidden="true">
              <path
                d={PRESET_ICON_PATHS[preset]}
                fill="none"
                stroke="currentColor"
                stroke-width="1.5"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </button>
        )}
      </For>
    </div>
  );
}
