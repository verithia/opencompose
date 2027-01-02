import type { ParameterRequestOwner } from "../stores/parameterAdmission";
import { For, Show, createEffect, createMemo, createSignal, onCleanup, untrack } from "solid-js";
import { Portal } from "solid-js/web";
import "../styles/synth.css";
import type { Effect, PresetDef } from "../types/project";
import { Dropdown } from "./Dropdown";
import { EffectsRack } from "./EffectsRack";
import { FactoryPatchBrowser, type FactoryPatchInfo } from "./FactoryPatchBrowser";
import { PatchActionDialog } from "./PatchActionDialog";
import { FACTORY_PRESETS, factoryParams } from "../data/factoryPresets";
import {
  SynthFxEditor,
  hasExplicitFxRack,
  hasInheritedSynthState,
  resolveFxModules,
} from "./SynthFxEditor";
import { SynthFxModEditor } from "./SynthFxModEditor";
import { SynthWaveDisplay } from "./synth/SynthWaveDisplay";
import { SynthEnvelopeEditor, type EnvField, type EnvUpdates } from "./synth/SynthEnvelopeEditor";
import { SynthLfoCurveEditor } from "./synth/SynthLfoCurveEditor";
import { SynthParameterButton } from "./synth/SynthParameterButton";
import { formatLfoArrayParam, presetLfoShape, resolveLfoPointCount } from "../utils/curveShapes";
import { parameterFromPosition, parameterKeyValue, parameterPosition, parameterValue } from "./synth/numericRange";
import { SYNTH_CATALOG, enumOptions, filterModelHasVariation, paramLabel, paramSpec, specForConcreteKey } from "../data/synthCatalog";
import { openContextMenu, type ContextMenuItem } from "./ContextMenu";
import {
  automationLabel,
  automationLaneKey,
  automationLaneName,
  automationTarget,
  type AutomateTarget,
} from "../utils/automationTarget";
import {
  automationReadout,
  unwatchAutomation,
  watchAutomation,
} from "../stores/automationReadout";
import { store, type AbCandidateInput } from "../stores/project";
import { importExternalPreset, type ExternalPresetImport } from "../stores/api";
import {
  beginParameterGesture,
  endOwnedUndoGesture,
  exportPatchBundle,
  importPatchBundle,
  inspectSynthFxRack,
  type AbSnapshot,
  type ResolvedSynthFxSlot,
  type UndoGestureToken,
} from "../stores/api";
import { isSecondaryClick } from "../stores/gesture";
import { paramValueToRawString as paramText } from "../utils/authoredAdapters";
import {
  automateOwnedSynthParamAt,
  beginGuardedSynthParamGesture,
  endOwnedSynthParamGesture,
  removeSynthParamAutomation,
  updateOwnedSynthParamGesture,
  type AutomationPosition,
} from "../stores/synthAutomation";
import {
  automationWriteArmed,
  closeAutomationWrite,
  endAutomationWrite,
  toggleAutomationWriteArm,
  writeAutomationOnce,
  type AutomationWriteHandle,
  type AutomationWriteSurface,
} from "../stores/automationWrite";
import { createParameterGesture } from "../utils/parameterGesture";
import { capturePresetMacroPreview } from "../stores/presetMacroPreview";
import { automationPositionAt } from "../utils/automationSampler";
import { i18n, type I18nKey } from "../stores/i18n";
import { log } from "../stores/log";
import type { MacroLearnResult } from "../stores/api";
import { useTooltip, type TooltipAttachment } from "./Tooltip";
import { synthOptionLabel } from "../utils/synthOptionLabel";
import { ControlLinkEditor } from "./ControlLinkEditor";
import { rememberTweaked } from "../stores/controlLinks";
import { formatParameterValue } from "../utils/parameterUnits";

function formatModAmount(amount: number): string {
  const spec = specForConcreteKey("mod.1.amount")!;
  return formatParameterValue(amount, spec.step, spec.unit);
}

type View = "sound" | "mod" | "fx" | "voice";
type SoundPage = "osc" | "filter" | "amp";
type LearnMessage = { key: I18nKey; values?: Record<string, string | number> };

// Every list below is generated from the parameter catalog, so an engine
// enum id cannot exist without a matching dropdown entry.
const WAVEFORMS = enumOptions("waveform").map((option) => option.label);
// Every oscillator can stack up to sixteen voices; the engine clamps to the same.
const UNISON_VOICES = Array.from({ length: 16 }, (_, index) => [index + 1, `${index + 1}v`] as [number, string]);
// No-op warp ids stay visible and carry a status suffix instead of vanishing.
const WARP_MODES = enumOptions("warpMode", true).map((option) => option.label);
const FILTER_MODES = enumOptions("filterMode").map((option) => option.label);
const FILTER_ROUTINGS = enumOptions("filterRouting").map(
  (option) => [option.value, option.label] as [number, string],
);
const ALL_PASS_FILTER = enumOptions("filterModel").find((option) => option.label === "All-pass")?.value;
const FILTER_MODELS = enumOptions("filterModel").map((option) => option.label);
const MOD_SOURCES = enumOptions("modSource").map((option) => option.label);
const MOD_DESTINATIONS = enumOptions("modDestination").map((option) => option.label);
const PITCH_RANGE_DESTINATIONS = new Set(
  SYNTH_CATALOG.modDestinations.options.filter((option) => option.usesPitchRange).map((option) => option.id),
);
const MOD_AUX = enumOptions("modAux").map((option) => option.label);
/** Control → destination pairs are generated from the Rust catalog. */
const MOD_DESTINATION_BY_CONTROL = new Map(
  SYNTH_CATALOG.modLearnTargets.map((target) => [target.control, target.destination]),
);
const MOD_ALIASES_BY_CONTROL = new Map(SYNTH_CATALOG.modLearnTargets.flatMap(({ control }) => {
  const spec = paramSpec(control);
  return spec?.ids[0] === control && spec.aliases.length ? [[control, spec.aliases] as const] : [];
}));
const MOD_CONTROL_BY_ALIAS = new Map(
  [...MOD_ALIASES_BY_CONTROL].flatMap(([key, aliases]) => aliases.map(alias => [alias, key] as const)),
);
const learnTargetKey = (key: string) => MOD_CONTROL_BY_ALIAS.get(key) ?? key;
/**
 * Concrete parameter synonyms matching Rust `synth_control::bind`: `spec.ids[0]`
 * with `spec.aliases`, plus Oscillator A's shared unison descriptors where
 * multiple `spec.ids` refer to the same voice control. Distinct sibling controls
 * that only share a range descriptor (such as `osc.a/b/c.pitch_track`) stay separate.
 */
const SHARED_UNISON_CANONICAL = new Set(["osc.a.unison", "osc.a.detune", "osc.a.width"]);
const PARAM_SYNONYMS = (() => {
  const groups = new Map<string, readonly string[]>();
  for (const spec of SYNTH_CATALOG.params) {
    const canonical = spec.ids[0];
    if (!canonical || canonical.includes("{")) continue;
    const members = [
      ...(SHARED_UNISON_CANONICAL.has(canonical) ? spec.ids : [canonical]),
      ...spec.aliases,
    ].filter((id) => !id.includes("{"));
    if (members.length < 2) continue;
    const unique = [...new Set(members)];
    for (const id of unique) groups.set(id, unique);
  }
  return groups;
})();
const normalizeSlotParamKey = (key: string) => {
  const match = /^(mod|macro|step|fxmod|fx)\.0*(\d+)(.*)$/.exec(key);
  return match ? `${match[1]}.${Number(match[2])}${match[3]}` : key;
};
const LFO_SHAPES = enumOptions("lfoShape").map((option) => option.label);
const LFO_COUNT = 10;
const MATRIX_SLOTS = 64;
const MATRIX_PAGE_SIZE = 16;
const MATRIX_PAGES = MATRIX_SLOTS / MATRIX_PAGE_SIZE;
// 43 sync divisions matching the engine's ladder; entry 22 is a quarter note.
const LFO_DIVISIONS = (() => {
  const names = [
    "32 bars", "16 bars", "8 bars", "4 bars", "2 bars", "1 bar",
    "1/2", "1/4", "1/8", "1/16", "1/32", "1/64", "1/128", "1/256",
  ];
  const entries: [number, string][] = [];
  let base = 128;
  for (const name of names) {
    entries.push([base * 1.5, `${name} dotted`], [base, name], [(base * 2) / 3, `${name} triplet`]);
    base /= 2;
  }
  entries.push([0.0078125, "1/512"]);
  entries.sort((a, b) => b[0] - a[0]);
  return entries.map(([, label]) => label);
})();

/** LFO 1 keeps the original `lfo.*` contract; LFO 2-10 write `lfoN.*`. */
function lfoParamName(index: number, field: string): string {
  return index === 1 ? `lfo.${field}` : `lfo${index}.${field}`;
}
export const AUDITION_KEYS = [
  [60, "C4"], [61, "C#4"], [62, "D4"], [63, "D#4"], [64, "E4"], [65, "F4"],
  [66, "F#4"], [67, "G4"], [68, "G#4"], [69, "A4"], [70, "A#4"], [71, "B4"], [72, "C5"],
] as const;

/** Whole-patch batch the backend read from an external preset file. */
const EXTERNAL_PRESET_DIR = "opencompose.externalPresetDir";

/** Folder of the last import, so the picker reopens where the user left it. */
function rememberedPresetDir(): string | undefined {
  try {
    return window.localStorage.getItem(EXTERNAL_PRESET_DIR) ?? undefined;
  } catch {
    return undefined;
  }
}

function rememberPresetDir(path: string) {
  const cut = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  if (cut <= 0) return;
  try {
    window.localStorage.setItem(EXTERNAL_PRESET_DIR, path.slice(0, cut));
  } catch {
    // Storage can be unavailable; the picker still works without a default.
  }
}

const FACTORY_PATCH_INFO = new Map<string, FactoryPatchInfo>(
  FACTORY_PRESETS.map(({ name, category }) => [name, { name, category }]),
);

/** Browser rows: the factory bank first, then the user library. */
function factoryPatchInfos(library: FactoryPatchInfo[]): FactoryPatchInfo[] {
  return [...FACTORY_PATCH_INFO.values(), ...library];
}

function storedParameter(preset: PresetDef, name: string) {
  const canonical = normalizeSlotParamKey(learnTargetKey(name));
  const synonyms = PARAM_SYNONYMS.get(canonical);
  if (synonyms) {
    return preset.params.findLast(([key]) => synonyms.includes(normalizeSlotParamKey(key)));
  }
  return preset.params.findLast(([key]) => normalizeSlotParamKey(key) === canonical);
}

function storedValue(preset: PresetDef, name: string, fallback: number): number {
  const found = storedParameter(preset, name);
  if (!found) return fallback;
  const raw = found[1];
  if ("Bool" in raw) return raw.Bool ? 1 : 0;
  const spec = specForConcreteKey(name);
  if ("Time" in raw && spec?.unit === "ms") {
    return Number.isFinite(raw.Time) ? raw.Time * 1000 : fallback;
  }
  if ("Cents" in raw && spec?.unit === "st") {
    return Number.isFinite(raw.Cents) ? raw.Cents / 100 : fallback;
  }
  if ("Percentage" in raw && spec && (spec.unit === "fraction" || (spec.unit === "none" && spec.min === 0 && spec.max === 1))) {
    const pct = raw.Percentage;
    if (Number.isFinite(pct) && pct >= 0 && pct <= 100) {
      return spec.min + (pct / 100) * (spec.max - spec.min);
    }
  }
  if ("String" in raw) {
    const numeric = Number.parseFloat(raw.String);
    if (Number.isFinite(numeric)) return numeric;
    const options = spec?.enumId ? enumOptions(spec.enumId) : undefined;
    const trimmed = raw.String.trim().toLowerCase();
    const exact = options?.find((option) => option.label.toLowerCase() === trimmed);
    if (exact) return exact.value;
    const normalize = (text: string) => text.trim().toLowerCase().replaceAll(/[\s_-]+/g, "");
    const needle = normalize(raw.String);
    const fuzzy = options?.find((option) => normalize(option.label) === needle);
    if (fuzzy) return fuzzy.value;
    return fallback;
  }
  const value = Number.parseFloat(paramText(raw));
  return Number.isFinite(value) ? value : fallback;
}

const EMPTY_NUMBERS: number[] = [];

function storedArray(preset: PresetDef, name: string): number[] {
  const found = preset.params.findLast(([key]) => key === name)?.[1];
  if (!found) return EMPTY_NUMBERS;
  if ("Array" in found) return found.Array;
  if ("String" in found) {
    return found.String
      .replace(/^\s*\[|\]\s*$/g, "")
      .split(",")
      .map((item) => item.trim())
      .filter(Boolean)
      .map(Number)
      .filter(Number.isFinite);
  }
  return EMPTY_NUMBERS;
}

function storedString(preset: PresetDef, name: string): string | null {
  const found = preset.params.findLast(([key]) => key === name)?.[1];
  return found && "String" in found && found.String.trim() ? found.String : null;
}

function storedLastString(preset: PresetDef, names: readonly string[]): string | null {
  const found = preset.params.findLast(([key]) => names.includes(key))?.[1];
  return found && "String" in found && found.String.trim() ? found.String : null;
}

const PHASE_FILTER_PREVIEWS = new Map<number, { stages: number; subtract: boolean }>([
  [12, { stages: 4, subtract: false }],
  [13, { stages: 4, subtract: true }],
  [14, { stages: 6, subtract: false }],
  [15, { stages: 6, subtract: true }],
  [16, { stages: 8, subtract: false }],
  [17, { stages: 8, subtract: true }],
]);

const COMB_FILTER_POLARITY = new Map([
  [18, 1], [19, -1], [20, 1], [21, -1], [23, 1], [24, -1], [25, 1], [26, -1],
]);

function FilterDisplay(props: { cutoff: number; resonance: number; mode: number; model?: number; label?: string }) {
  const phaseModel = () => PHASE_FILTER_PREVIEWS.get(props.model ?? 0);
  const combPolarity = () => COMB_FILTER_POLARITY.get(props.model ?? 0);
  const path = createMemo(() => {
    if (props.model === ALL_PASS_FILTER) return "M0 26H100";
    const comb = combPolarity();
    if (comb) {
      // Show the first teeth with linear frequency spacing so the pattern
      // stays readable even when the complete spectrum has many more teeth.
      return Array.from({ length: 101 }, (_, x) => {
        const amplitude = comb * Math.cos(2 * Math.PI * (x / 25));
        const y = (26 - 18 * props.resonance * amplitude).toFixed(2);
        return `${x === 0 ? "M" : "L"}${x} ${y}`;
      }).join(" ");
    }
    const phase = phaseModel();
    if (phase) {
      // Approximate the magnitude of the dry signal mixed with the all-pass
      // cascade. Its pole frequency is an octave below the cutoff control.
      const pole = props.cutoff / 2;
      const feedback = Math.min(0.95, props.resonance);
      const sign = phase.subtract ? -1 : 1;
      return Array.from({ length: 101 }, (_, x) => {
        const frequency = 20 * 1000 ** (x / 100);
        const halfPhase = phase.stages * Math.atan(frequency / pole);
        const dryWet = Math.abs(phase.subtract ? Math.sin(halfPhase) : Math.cos(halfPhase));
        const loop = Math.sqrt(1 + feedback ** 2 - 2 * feedback * sign * Math.cos(2 * halfPhase));
        const magnitude = dryWet / ((1 + feedback) * loop);
        const y = Math.max(2, 44 - 34 * magnitude).toFixed(2);
        return `${x === 0 ? "M" : "L"}${x} ${y}`;
      }).join(" ");
    }
    const x = Math.max(5, Math.min(94, Math.log(props.cutoff / 20) / Math.log(1000) * 100));
    const bump = 4 + props.resonance * 18;
    const model = props.model ?? 0;
    if (props.mode === 4 && [0, 5, 6, 7].includes(model)) {
      if (model === 5) return "M0 26H100";
      const center = 26 - Math.min(1, 4 * props.resonance - 1) * 7;
      return `M0 26 C${x - 14} 26 ${x - 9} ${center} ${x} ${center} S${x + 10} 26 100 26`;
    }
    if (model > 0) return `M0 10 L${Math.max(0, x - 20)} 10 Q${x - 3} ${10 - bump} ${x + 4} 16 L100 46`;
    if (props.mode === 1) return `M0 44 Q${x - 12} 42 ${x} ${10 - bump} Q${x + 12} 42 100 44`;
    if (props.mode === 2) return `M0 44 Q${Math.max(0, x - 8)} 38 ${x} 10 L100 10`;
    if (props.mode === 3) return `M0 10 L${Math.max(0, x - 11)} 10 Q${x} ${44 + bump * 0.25} ${Math.min(100, x + 11)} 10 L100 10`;
    return `M0 10 L${Math.max(0, x - 14)} 10 Q${x - 3} ${10 - bump} ${x} 10 Q${x + 8} 38 100 44`;
  });
  const responseLabel = () => {
    const name = props.label ?? "";
    const model = synthOptionLabel(FILTER_MODELS[props.model ?? 0] ?? FILTER_MODELS[0]);
    const mode = synthOptionLabel(FILTER_MODES[props.mode] ?? FILTER_MODES[0]);
    return i18n.t((phaseModel() || combPolarity() || props.model === ALL_PASS_FILTER) ? "synth.ui.modelFilterResponse" : "synth.ui.filterResponse", { name, model, mode }).trim();
  };
  return (
    <svg class="synth-filter-display" viewBox="0 0 100 52" preserveAspectRatio="none" role="img" aria-label={responseLabel()}>
      <path class="synth-graph-grid" d="M0 10H100 M0 26H100 M0 44H100 M25 0V52 M50 0V52 M75 0V52" />
      <path class="synth-graph-fill" d={`${path()} L100 50 L0 50 Z`} />
      <path class="synth-graph-line" d={path()} />
    </svg>
  );
}

/** Source groups for the route graph, in MOD_SOURCES index space. */
const SOURCE_KIND = (index: number): "lfo" | "env" | "macro" | "perf" => {
  const name = MOD_SOURCES[index];
  if (name.startsWith("LFO")) return "lfo";
  if (name.includes("Env")) return "env";
  if (name.startsWith("Macro")) return "macro";
  return "perf";
};
/** Destination groups: oscillators / filters / mix & width. */
const DEST_KIND = (index: number): "osc" | "filter" | "mix" => {
  const name = MOD_DESTINATIONS[index] ?? "";
  if (/Filter|Resonance/.test(name)) return "filter";
  if (/Pitch|Fine Tune|Pulse|Wavetable|Oscillator|Warp|Source/.test(name)) return "osc";
  return "mix";
};
const DEST_ORDER = { osc: 0, filter: 1, mix: 2 } as const;
const SOURCE_ORDER = { lfo: 0, env: 1, macro: 2, perf: 3 } as const;

type ModRoute = { slot: number; source: number; destination: number; amount: number };

/** Mini routing graph for the modulation matrix: participating sources on the
 * left, destinations on the right, one bezier per active slot. Width and
 * opacity encode |amount|; positive is solid accent, negative dashed cool. */
function ModRouteGraph(props: {
  routes: ModRoute[];
  selected: number | null;
  /** Destination hovered on a modulated control, whose edges light up. */
  highlight?: number | null;
  onSelect: (slot: number) => void;
  onAdd: () => void;
}) {
  const NODE_H = 20;
  const GAP = 4;
  const PAD = 6;
  const SRC_W = 104;
  const DST_W = 150;
  const WIDTH = 760;
  const DST_X = WIDTH - PAD - DST_W;

  // Barycentre ordering: each column is sorted by the mean position of its
  // partners in the other column, which is the cheapest way to stop edges
  // from criss-crossing. Ties fall back to the semantic group order.
  const destinations = createMemo(() => {
    const raw = [...new Set(props.routes.map((r) => r.destination))];
    const sourceIndex = new Map(
      [...new Set(props.routes.map((r) => r.source))].sort((a, b) => a - b).map((source, i) => [source, i]),
    );
    const bary = (destination: number) => {
      const partners = props.routes.filter((r) => r.destination === destination).map((r) => sourceIndex.get(r.source) ?? 0);
      return partners.reduce((sum, i) => sum + i, 0) / Math.max(1, partners.length);
    };
    return raw.sort((a, b) => bary(a) - bary(b) || DEST_ORDER[DEST_KIND(a)] - DEST_ORDER[DEST_KIND(b)] || a - b);
  });
  const sources = createMemo(() => {
    const raw = [...new Set(props.routes.map((r) => r.source))];
    const destIndex = new Map(destinations().map((destination, i) => [destination, i]));
    const bary = (source: number) => {
      const partners = props.routes.filter((r) => r.source === source).map((r) => destIndex.get(r.destination) ?? 0);
      return partners.reduce((sum, i) => sum + i, 0) / Math.max(1, partners.length);
    };
    return raw.sort((a, b) => bary(a) - bary(b) || SOURCE_ORDER[SOURCE_KIND(a)] - SOURCE_ORDER[SOURCE_KIND(b)] || a - b);
  });
  const rows = () => Math.max(sources().length, destinations().length, 1);
  const height = () => PAD * 2 + rows() * NODE_H + (rows() - 1) * GAP;
  // Centre the shorter column against the taller one.
  const colY = (index: number, count: number) =>
    PAD + ((rows() - count) * (NODE_H + GAP)) / 2 + index * (NODE_H + GAP);
  const srcY = (source: number) => colY(sources().indexOf(source), sources().length);
  const dstY = (destination: number) => colY(destinations().indexOf(destination), destinations().length);
  const routesTo = (destination: number) => props.routes.filter((r) => r.destination === destination);

  return (
    <div class="synth-route-graph">
      <Show
        when={props.routes.length > 0}
        fallback={
          <div class="synth-route-empty">
            <span>{i18n.t("synth.noRoutes")}</span>
            <button onClick={props.onAdd}>{i18n.t("synth.addRoute")}</button>
          </div>
        }
      >
        <svg
          viewBox={`0 0 ${WIDTH} ${height()}`}
          preserveAspectRatio="xMidYMid meet"
          role="group"
          aria-label={i18n.t("synth.routeGraph")}
        >
          <For each={props.routes}>
            {(route) => {
              const x1 = PAD + SRC_W;
              const x2 = DST_X;
              const y1 = () => srcY(route.source) + NODE_H / 2;
              const y2 = () => dstY(route.destination) + NODE_H / 2;
              const magnitude = () => Math.min(1, Math.abs(route.amount));
              const negative = () => route.amount < 0;
              const selected = () => props.selected === route.slot;
              const highlighted = () => props.highlight === route.destination;
              const d = () => {
                const dx = (x2 - x1) * 0.5;
                return `M ${x1} ${y1()} C ${x1 + dx} ${y1()}, ${x2 - dx} ${y2()}, ${x2} ${y2()}`;
              };
              const select = () => props.onSelect(route.slot);
              return (
                <g
                  class="synth-route-edge"
                  classList={{ negative: negative(), selected: selected(), highlighted: highlighted() }}
                  data-slot={route.slot}
                  role="button"
                  tabIndex={0}
                  aria-pressed={selected()}
                  aria-label={`${synthOptionLabel(MOD_SOURCES[route.source])} → ${synthOptionLabel(MOD_DESTINATIONS[route.destination])} ${formatModAmount(route.amount)}`}
                  onClick={select}
                  onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); select(); } }}
                >
                  {/* Wide transparent hit path so thin edges stay clickable. */}
                  <path class="synth-route-hit" d={d()} fill="none" stroke="transparent" stroke-width={10} />
                  <path
                    class="synth-route-line"
                    d={d()}
                    fill="none"
                    stroke={negative() ? "var(--accent-cool)" : "var(--accent)"}
                    stroke-width={selected() ? 1.2 + magnitude() * 3 + 1 : 1 + magnitude() * 3}
                    stroke-opacity={selected() ? 1 : 0.35 + magnitude() * 0.6}
                    stroke-dasharray={negative() ? "4,3" : "none"}
                  />
                </g>
              );
            }}
          </For>

          <For each={sources()}>
            {(source) => (
              <g class="synth-route-node source" data-kind={SOURCE_KIND(source)}>
                <rect x={PAD} y={srcY(source)} width={SRC_W} height={NODE_H} rx={4} />
                <text x={PAD + 8} y={srcY(source) + NODE_H / 2 + 3.5}>{synthOptionLabel(MOD_SOURCES[source])}</text>
              </g>
            )}
          </For>

          <For each={destinations()}>
            {(destination) => {
              const inbound = () => routesTo(destination);
              const selected = () => inbound().some((r) => r.slot === props.selected);
              const select = () => props.onSelect(inbound()[0].slot);
              const total = () => inbound().reduce((sum, r) => sum + r.amount, 0);
              return (
                <g
                  class="synth-route-node destination"
                  classList={{ selected: selected() }}
                  data-kind={DEST_KIND(destination)}
                  data-destination={destination}
                  role="button"
                  tabIndex={0}
                  aria-label={`${synthOptionLabel(MOD_DESTINATIONS[destination])}: ${inbound().length}`}
                  onClick={select}
                  onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); select(); } }}
                >
                  <rect x={DST_X} y={dstY(destination)} width={DST_W} height={NODE_H} rx={4} />
                  <text x={DST_X + 8} y={dstY(destination) + NODE_H / 2 + 3.5}>{synthOptionLabel(MOD_DESTINATIONS[destination])}</text>
                  <text
                    class="synth-route-amount"
                    classList={{ negative: total() < 0 }}
                    x={DST_X + DST_W - 6}
                    y={dstY(destination) + NODE_H / 2 + 3.5}
                    text-anchor="end"
                  >{`${total() > 0 ? "+" : ""}${formatModAmount(total())}`}</text>
                </g>
              );
            }}
          </For>
        </svg>
      </Show>
    </div>
  );
}

export type PatchActionKind = "rename" | "duplicate" | "save-as" | "library";

const PATCH_ACTIONS: readonly { id: PatchActionKind | "share"; labelKey: I18nKey }[] = [
  { id: "rename", labelKey: "synth.ui.renameMenu" },
  { id: "duplicate", labelKey: "synth.ui.duplicate" },
  { id: "save-as", labelKey: "synth.ui.saveAs" },
  { id: "library", labelKey: "synth.ui.saveLibraryMenu" },
  { id: "share", labelKey: "synth.ui.sharePatch" },
];

const PATCH_MENU_GAP = 4;
const PATCH_MENU_MARGIN = 8;
let nextPatchMenuId = 0;

export interface PatchMenuPlacement {
  x: number;
  y: number;
  side: "below" | "above";
}

/** Right-align the menu to its trigger, flipping above when the viewport is short. */
export function placePatchMenu(
  trigger: { right: number; top: number; bottom: number },
  size: { width: number; height: number },
  viewport: { width: number; height: number },
  gap = PATCH_MENU_GAP,
  margin = PATCH_MENU_MARGIN,
): PatchMenuPlacement {
  const below = trigger.bottom + gap;
  const above = trigger.top - gap - size.height;
  const fitsBelow = below + size.height + margin <= viewport.height;
  const side = !fitsBelow && above >= margin ? "above" : "below";
  const preferred = side === "above" ? above : below;
  return {
    x: Math.max(margin, Math.min(trigger.right - size.width, viewport.width - margin - size.width)),
    y: Math.max(margin, Math.min(viewport.height - margin - size.height, preferred)),
    side,
  };
}

export function OpenSynthEditor(props: {
  preset: PresetDef;
  authoredEffects?: Effect[];
  setParam: (name: string, value: string, token?: UndoGestureToken) => Promise<string | null>;
  setParams: (params: [string, string | null][], replaceSynth?: boolean, token?: UndoGestureToken) => Promise<string | null>;
  /** Toggle one macro-learn route; the backend picks the slot and undo step. */
  macroLearn: (
    macroIndex: number,
    control: string,
    token?: UndoGestureToken,
  ) => Promise<{ error: string | null; result: MacroLearnResult | null }>;
  /** Replace the whole patch: parameters, effect chain, and provenance label. */
  loadPatch: (
    name: string,
    patchLabel: string | null,
    params: [string, string | null][],
    effects: Effect[] | undefined,
    token?: UndoGestureToken,
  ) => Promise<string | null>;
  noteOn: (note: number) => Promise<void>;
  noteOff: (note: number) => Promise<void>;
  /** Audition a candidate; nothing is loaded into the project. */
  auditionPatch: (label: string, params: [string, string | null][], effects?: Effect[]) => Promise<void>;
  stopAudition: () => Promise<void>;
  /** Candidate currently sounding or being prepared, by patch name. */
  auditioning: () => string | null;
  auditionStatus: () => string | null;
  auditionPaused?: () => boolean;
  /** Render two candidates over the same segment; B comes back matched to A. */
  comparePatch?: (a: AbCandidateInput, b: AbCandidateInput) => Promise<AbSnapshot | null>;
  /** Flip between the two measured takes. */
  switchAb?: () => Promise<AbSnapshot | null>;
  /** Last measured pair, used by the browser's switch and readout. */
  abPair?: () => AbSnapshot | null;
  abBusy?: () => boolean;
  abError?: () => string | null;
  clearAbPair?: () => void;
  /** User library rows, refreshed when the browser opens. */
  libraryPatches: () => FactoryPatchInfo[];
  libraryWarnings: () => string[];
  refreshLibrary: () => Promise<string | null>;
  patchActions: {
    rename: (newName: string) => Promise<string | null>;
    duplicate: (newName: string) => Promise<string | null>;
    saveAs: (newName: string) => Promise<string | null>;
    saveToLibrary: (name: string, category: string | null) => Promise<string | null>;
    /** Replace the patch with a safety-bounded variation; the store owns the seed. */
    randomize: (token?: UndoGestureToken) => Promise<string | null>;
  };
}) {
  const [view, setView] = createSignal<View>("sound");
  const [soundPage, setSoundPage] = createSignal<SoundPage>("osc");
  const [modPage, setModPage] = createSignal("matrix");
  const [expanded, setExpanded] = createSignal(true);
  const [drafts, setDrafts] = createSignal<Record<string, number>>({});
  const [browserOpen, setBrowserOpen] = createSignal(false);
  const [menuOpen, setMenuOpen] = createSignal(false);
  const [menuActive, setMenuActive] = createSignal(0);
  const [menuPlacement, setMenuPlacement] = createSignal<PatchMenuPlacement | null>(null);
  const [dialog, setDialog] = createSignal<PatchActionKind | null>(null);
  const patchMenuId = `synth-patch-menu-${++nextPatchMenuId}`;
  let patchField: HTMLButtonElement | undefined;
  let patchMenuTrigger: HTMLButtonElement | undefined;
  let patchMenuElement: HTMLDivElement | undefined;
  const [armedSource, setArmedSource] = createSignal<number | null>(null);
  const [routeError, setRouteError] = createSignal(false);
  const [patchIssue, setPatchIssue] = createSignal<{ key: I18nKey; message: string } | null>(null);
  const setPatchError = (message: string, key: I18nKey = "synth.ui.patchFailure") =>
    setPatchIssue(message ? { key, message } : null);
  /** Row the user chose; it paints before the load resolves. */
  const [chosenPatch, setChosenPatch] = createSignal<string | null>(null);
  const [loading, setLoading] = createSignal(false);
  const [importing, setImporting] = createSignal(false);
  const [importReview, setImportReview] = createSignal<{
    imported: ExternalPresetImport;
    confirm: () => Promise<string | null>;
  } | null>(null);
  let importTrigger: HTMLButtonElement | undefined;
  /** Any whole-patch write is in flight; both affordances wait for it. */
  const [exporting, setExporting] = createSignal(false);
  const busy = () => loading() || importing() || exporting() || importReview() !== null;
  const [activeNotes, setActiveNotes] = createSignal<Set<number>>(new Set());
  const [matrixPage, setMatrixPage] = createSignal(0);
  const [selectedRoute, setSelectedRoute] = createSignal<number | null>(null);
  const [lfoIndex, setLfoIndex] = createSignal(1);
  const [resolvedFxRack, setResolvedFxRack] = createSignal<ResolvedSynthFxSlot[] | null>(null);
  const [fxRackState, setFxRackState] = createSignal<"ready" | "loading" | "error">("ready");
  let fxInspectSeq = 0;
  let lastInspectedKey: string | null = null;
  const needsFxInspection = createMemo(() =>
    hasInheritedSynthState(props.preset) && !hasExplicitFxRack(props.preset),
  );
  // Only structural rack keys and external patch provenance invalidate the base
  // inherited rack inspection; scalar `fx.<slot>.<field>` edits and undos are
  // overlaid purely client-side by `resolveFxModules` without re-reading disk.
  const fxInspectionKey = createMemo(() => {
    if (!needsFxInspection()) return null;
    const relevant = props.preset.params.filter(([key]) =>
      key === "open_synth_state_file"
      || key === "serum_file"
      || key === "serum_root"
      || key === "fx.count"
      || /^fx\.\d+\.type$/.test(key),
    );
    return JSON.stringify([
      props.preset.name,
      store.filePath() ?? null,
      props.preset.state ?? null,
      props.preset.create_from ?? null,
      relevant,
    ]);
  });
  createEffect(() => {
    const key = fxInspectionKey();
    const onFxTab = view() === "fx";
    if (!key) {
      fxInspectSeq += 1;
      lastInspectedKey = null;
      setResolvedFxRack(null);
      setFxRackState("ready");
      return;
    }
    if (key !== lastInspectedKey) {
      setResolvedFxRack(null);
    }
    // Defer backend I/O until the FX tab is opened; reuse cached slots when
    // switching away and back with an unchanged structural key.
    if (!onFxTab) return;
    if (key === lastInspectedKey && fxRackState() === "ready") return;
    const seq = ++fxInspectSeq;
    const presetName = props.preset.name;
    setFxRackState("loading");
    void inspectSynthFxRack(presetName)
      .then((slots) => {
        if (disposed || seq !== fxInspectSeq) return;
        lastInspectedKey = key;
        setResolvedFxRack(Array.isArray(slots) ? slots : []);
        setFxRackState("ready");
      })
      .catch(() => {
        if (disposed || seq !== fxInspectSeq) return;
        lastInspectedKey = null;
        setResolvedFxRack(null);
        setFxRackState("error");
      });
  });
  const effectiveFxModules = createMemo(() =>
    resolveFxModules(props.preset, resolvedFxRack()),
  );
  /** Macro learn: which macro receives the click, and whether clicks are armed. */
  const [learnMacro, setLearnMacro] = createSignal(1);
  const [learnArmed, setLearnArmed] = createSignal(false);
  const [learnMessage, setLearnMessage] = createSignal<LearnMessage | null>(null);
  /** Destination highlighted in the graph while a modulated control is hovered. */
  const [hoveredDestination, setHoveredDestination] = createSignal<number | null>(null);
  let learnBusy = false;
  // The compact strip owns no controls, so collapse cannot leave learn armed.
  createEffect(() => {
    if (!expanded() && learnArmed()) setLearnArmed(false);
  });

  const startNote = (note: number) => {
    if (activeNotes().has(note)) return;
    setActiveNotes((current) => new Set(current).add(note));
    void props.noteOn(note);
  };
  const stopNote = (note: number) => {
    if (!activeNotes().has(note)) return;
    setActiveNotes((current) => {
      const next = new Set(current);
      next.delete(note);
      return next;
    });
    void props.noteOff(note);
  };

  const ownerName = props.preset.name;
  const ownerGeneration = store.documentIdentity().generation;
  let disposed = false;
  onCleanup(() => { disposed = true; });
  const ownsCurrentPreset = () => !disposed && !store.loading()
    && store.documentIdentity().generation === ownerGeneration
    && props.preset.name === ownerName;
  // Both parameter and patch writes use this owner queue. Waiting on begin/end
  // acknowledgments keeps backend undo admission in the same order as edits.
  let mutationQueue: Promise<unknown> = Promise.resolve();
  const mutate = <T,>(action: () => Promise<T>): Promise<T | undefined> => {
    const pending = mutationQueue.then(() => ownsCurrentPreset() ? action() : undefined);
    mutationQueue = pending.catch(() => {});
    return pending;
  };
  const mutateOwned = async (
    action: (token?: UndoGestureToken) => Promise<string | null>,
    admitted: () => boolean = () => true,
    owner: ParameterRequestOwner = store.parameterRequestOwner(),
  ): Promise<string | null> => {
    const written = endAutomationWrite();
    try {
      return await mutate(async () => {
        await written;
        if (!ownsCurrentPreset() || !admitted()) return null;
        // Authored clip projects commit through scoped clip IPCs with their own
        // atomic undo step; `begin_parameter_gesture` is a score-only command.
        if (store.authored()) {
          return await action(undefined);
        }
        if (!owner()) return null;
        const token = await beginParameterGesture("preset", owner.requireStamp());
        try {
          if (!ownsCurrentPreset() || !owner() || !admitted()) return null;
          return await action(token);
        } finally {
          await endOwnedUndoGesture(token);
        }
      }) ?? null;
    } catch (error) {
      return String(error);
    }
  };
  const setBatch = async (params: [string, string | null][], replaceSynth = false, owner = store.parameterRequestOwner()) => {
    const error = await mutateOwned((token) => props.setParams(params, replaceSynth, token), () => true, owner);
    if (ownsCurrentPreset()) setPatchError(error ?? "");
    return error;
  };
  const draftVersions = new Map<string, number>();
  const touchDraft = (key: string) => {
    const version = (draftVersions.get(key) ?? 0) + 1;
    draftVersions.set(key, version);
    return version;
  };
  const value = (name: string, fallback: number) => drafts()[name]
    ?? storedValue(props.preset, name, specForConcreteKey(name)?.default ?? fallback);
  const releaseAudition = () => {
    for (const note of [...activeNotes()]) stopNote(note);
  };
  window.addEventListener("blur", releaseAudition);
  onCleanup(() => {
    window.removeEventListener("blur", releaseAudition);
    releaseAudition();
    void props.stopAudition();
  });
  const commit = async (name: string, next: number, owner = store.parameterRequestOwner()) => {
    if (busy() || !ownsCurrentPreset()) return false;
    const version = touchDraft(name);
    try {
      const key = storedParameter(props.preset, name)?.[0] ?? name;
      const error = await mutateOwned((token) => props.setParam(key, String(next), token), () => true, owner);
      if (!ownsCurrentPreset() || draftVersions.get(name) !== version) return false;
      setPatchError(error ?? "");
      clearDraft(name);
      return error === null;
    } catch (error) {
      if (ownsCurrentPreset() && draftVersions.get(name) === version) {
        setPatchError(String(error));
        clearDraft(name);
      }
      return false;
    }
  };
  const setDraft = (name: string, next: number) => {
    touchDraft(name);
    setDrafts((current) => ({ ...current, [name]: next }));
  };
  const lfoPointCount = (index: number, xs: readonly number[], ys: readonly number[]) => {
    const key = lfoParamName(index, "shape.points");
    const hasExplicit = drafts()[key] !== undefined || storedParameter(props.preset, key) !== undefined;
    return resolveLfoPointCount(hasExplicit ? value(key, 3) : undefined, xs, ys);
  };
  const effectiveLfoShapeType = (index: number): number => {
    const shapeKey = lfoParamName(index, "shape");
    if (drafts()[shapeKey] !== undefined || storedParameter(props.preset, shapeKey) !== undefined) {
      return Math.round(value(shapeKey, 0));
    }
    const waveformKey = lfoParamName(index, "waveform");
    if (storedParameter(props.preset, waveformKey) !== undefined) {
      const waveform = Math.round(storedValue(props.preset, waveformKey, -1));
      if (waveform === 6) return 1;
      if (waveform === 4) return 4;
    }
    return 0;
  };
  const effectiveLfoDisplay = (index: number) => {
    const xVals = storedArray(props.preset, lfoParamName(index, "shape.x"));
    const yVals = storedArray(props.preset, lfoParamName(index, "shape.y"));
    const curveVals = storedArray(props.preset, lfoParamName(index, "shape.curve"));
    const shapeType = effectiveLfoShapeType(index);
    const shapeKey = lfoParamName(index, "shape");
    const hasExplicitShape =
      drafts()[shapeKey] !== undefined || storedParameter(props.preset, shapeKey) !== undefined;
    if (xVals.length === 0 && yVals.length === 0 && !hasExplicitShape) {
      const waveformKey = lfoParamName(index, "waveform");
      if (storedParameter(props.preset, waveformKey) !== undefined) {
        const waveform = Math.round(storedValue(props.preset, waveformKey, -1));
        const presetId =
          waveform === 0
            ? "sine"
            : waveform === 1
              ? "triangle"
              : waveform === 2
                ? "ramp_up"
                : waveform === 3
                  ? "square"
                  : null;
        if (presetId) {
          const fallbackShape = presetLfoShape(presetId);
          return {
            shapeType,
            xVals: fallbackShape.x,
            yVals: fallbackShape.y,
            curveVals: fallbackShape.curve,
            points: fallbackShape.x.length,
          };
        }
      }
    }
    return {
      shapeType,
      xVals,
      yVals,
      curveVals,
      points: lfoPointCount(index, xVals, yVals),
    };
  };
  const commitLfoShapeType = (index: number, next: number, owner: ParameterRequestOwner) => {
    const shapeKey = lfoParamName(index, "shape");
    const waveformKey = lfoParamName(index, "waveform");
    if (!automationWriteArmed() && storedParameter(props.preset, waveformKey) !== undefined) {
      if (busy() || !ownsCurrentPreset()) return;
      void setBatch([
        [shapeKey, String(next)],
        [waveformKey, null],
      ]);
      return;
    }
    void commitDiscrete(shapeKey, next, owner);
  };
  const commitLfoShape = (
    index: number,
    shape: { x: number[]; y: number[]; curve: number[]; points: number; shapeType?: number },
  ): Promise<string | null> => {
    if (busy() || !ownsCurrentPreset()) return Promise.resolve(null);
    const prefix = index === 1 ? "lfo." : `lfo${index}.`;
    const shapeKey = lfoParamName(index, "shape");
    const updates: [string, string | null][] = [
      [lfoParamName(index, "shape.x"), formatLfoArrayParam(shape.x)],
      [lfoParamName(index, "shape.y"), formatLfoArrayParam(shape.y)],
      [lfoParamName(index, "shape.curve"), formatLfoArrayParam(shape.curve)],
      [lfoParamName(index, "shape.points"), String(shape.points)],
    ];
    if (shape.shapeType !== undefined) {
      updates.push([shapeKey, String(shape.shapeType)]);
    } else if (storedParameter(props.preset, shapeKey) === undefined) {
      const implicitShapeType = effectiveLfoShapeType(index);
      if (implicitShapeType !== 0) {
        updates.push([shapeKey, String(implicitShapeType)]);
      }
    }
    // Atomically clear any competing legacy `lfo*.waveform` or `lfo*.curve.*`
    // keys on this lane so saving, reloading, and playback keep the drawn contour.
    const waveformKey = lfoParamName(index, "waveform");
    const cleared = new Set<string>();
    for (const [key] of props.preset.params) {
      if ((key === waveformKey || key.startsWith(`${prefix}curve.`)) && !cleared.has(key)) {
        cleared.add(key);
        updates.push([key, null]);
      }
    }
    return setBatch(updates);
  };
  const envelopeBounds = (prefix: string) => ({
    attackMax: specForConcreteKey(`${prefix}.attack`)?.max,
    decayMax: specForConcreteKey(`${prefix}.decay`)?.max,
    releaseMax: specForConcreteKey(`${prefix}.release`)?.max,
  });
  const envelopeHandlers = (prefix: string) => ({
    onDraft: (updates: EnvUpdates) => {
      for (const [field, next] of Object.entries(updates)) {
        if (typeof next === "number") setDraft(`${prefix}.${field}`, next);
      }
    },
    onClearDraft: (fields: readonly EnvField[]) => {
      for (const field of fields) clearDraft(`${prefix}.${field}`);
    },
    onCommit: (updates: EnvUpdates) => {
      const entries = Object.entries(updates).filter(
        (pair): pair is [EnvField, number] => typeof pair[1] === "number",
      );
      if (!entries.length) return;
      if (busy() || !ownsCurrentPreset()) {
        for (const [field] of entries) clearDraft(`${prefix}.${field}`);
        return;
      }
      const versions = entries.map(([field]) => {
        const key = `${prefix}.${field}`;
        return [key, touchDraft(key)] as const;
      });
      const params: [string, string | null][] = entries.map(([field, next]) => {
        const name = `${prefix}.${field}`;
        const key = storedParameter(props.preset, name)?.[0] ?? name;
        return [key, String(next)];
      });
      void setBatch(params).finally(() => {
        if (!ownsCurrentPreset()) return;
        for (const [key, version] of versions) {
          if (draftVersions.get(key) === version) clearDraft(key);
        }
      });
    },
  });

  // ── Parameter automation ────────────────────────────────────────────────
  // Every control routes a parameter key through `automationTarget`: the same
  // wrapper yields the lane name, the display<->normalized mapping, and the
  // lane's human label. A write is a gesture owned by `stores/automationWrite`:
  // it samples the transport poll, keeps one point per grid cell, and closes as
  // one undo entry, so this editor only describes the parameter it writes.
  const writeArmed = automationWriteArmed;
  const [affordance, setAffordance] = createSignal<{ key: string; x: number; y: number } | null>(null);

  const automationTrack = () => {
    const selected = store.selectedTrackIndex();
    if (selected !== null && store.project.tracks[selected]?.preset === props.preset.name) return selected;
    return store.project.tracks.findIndex((track) => track.preset === props.preset.name);
  };

  /** Current transport position as an automation point. */
  const automationPosition = (): AutomationPosition => {
    const numerator = Math.max(1, store.project.properties.time_signature.numerator);
    const absolute = Math.max(0, store.transport().position_beats);
    const bar = Math.floor(absolute / numerator) + 1;
    const beatOffset = absolute - (bar - 1) * numerator;
    const beatWhole = Math.floor(beatOffset);
    return {
      bar,
      beat: beatWhole + 1,
      subdivision: Math.min(3, Math.round((beatOffset - beatWhole) * 4)),
    };
  };

  /** Value the control currently shows; drives the one-point affordance. */
  const automationValue = (key: string) => {
    const draft = drafts()[key];
    if (draft !== undefined) return draft;
    return storedValue(props.preset, key, specForConcreteKey(key)?.default ?? 0);
  };

  /** Label of every lane already targeting this preset, for the header. */
  const automatedTargets = createMemo(() => {
    const index = automationTrack();
    if (index < 0) return [] as { key: string; label: string }[];
    const lanes = store.project.tracks[index]?.automation ?? [];
    return lanes
      .map((lane) => automationLaneKey(lane.param))
      .filter((key): key is string => key !== null)
      .map((key) => ({ key, label: automationLabel(key) }));
  });

  const hasAutomationLane = (target: AutomateTarget) => {
    const index = automationTrack();
    if (index < 0) return false;
    return (store.project.tracks[index]?.automation ?? []).some((lane) => lane.param === target.lane);
  };

  /** The lane on this preset's track that drives one patch parameter. */
  const laneForParam = (key: string): { target: string; lane: string } | null => {
    const index = automationTrack();
    if (index < 0) return null;
    const lane = automationLaneName(key);
    const found = (store.project.tracks[index]?.automation ?? []).find((entry) => entry.param === lane);
    return found ? { target: `track:${index}`, lane: found.param } : null;
  };

  /** The read-out for one control; `null` when no lane targets it. */
  const readoutFor = (key: string) => {
    const watched = laneForParam(key);
    return watched ? automationReadout(watched.target, watched.lane) ?? null : null;
  };

  /** A normalized lane value in the control's own unit. */
  const physicalOf = (key: string, normalized: number) => {
    const target = automationTarget(key);
    return target.available ? target.decode(normalized) : normalized;
  };

  const clearDraft = (key: string) => setDrafts((current) => {
    if (!(key in current)) return current;
    const copy = { ...current };
    delete copy[key];
    return copy;
  });

  const encodeAutomationValue = (target: AutomateTarget, physical: number) => {
    const [minimum, maximum] = target.domain;
    if (!Number.isFinite(physical) || physical < minimum || physical > maximum) {
      const spec = specForConcreteKey(target.key);
      const display = (value: number) => spec
        ? formatParameterValue(value, spec.step, spec.unit) : String(value);
      throw new Error(i18n.t("synth.automation.outsideRange", {
        min: display(minimum), max: display(maximum),
      }));
    }
    return target.encode(physical);
  };

  const automatePoint = async (key: string, physical: number) => {
    const target = automationTarget(key);
    const trackIndex = automationTrack();
    if (!target.available || trackIndex < 0) return;
    try {
      await automateOwnedSynthParamAt(
        props.preset.name,
        trackIndex,
        key,
        encodeAutomationValue(target, physical),
        automationPosition(),
        physical,
      );
      setPatchError("");
    } catch (error) {
      setPatchError(String(error));
    }
  };

  const removeAutomation = async (target: AutomateTarget) => {
    const trackIndex = automationTrack();
    if (trackIndex < 0) return;
    try {
      await removeSynthParamAutomation(trackIndex, target.key);
      clearDraft(target.key);
      setPatchError("");
    } catch (error) {
      setPatchError(String(error));
    }
  };

  /** Bar numerator a sampled quarter is read against. */
  const writeNumerator = () => Math.max(1, store.project.properties.time_signature.numerator);

  /** One write surface for a patch parameter; null when it cannot be written. */
  const writeSurface = (key: string, owner = store.parameterRequestOwner()): AutomationWriteSurface | null => {
    if (store.authored()) return null;
    const target = automationTarget(key);
    const trackIndex = automationTrack();
    if (!target.available || trackIndex < 0) return null;
    const presetName = props.preset.name;
    const pendingMutations = mutationQueue;
    let token: UndoGestureToken | null = null;
    return {
      key: `synth\u0000${presetName}\u0000${key}`,
      label: key,
      value: () => automationValue(key),
      position: (quarter) => automationPositionAt(quarter, writeNumerator()),
      open: async () => {
        await pendingMutations;
        if (!ownsCurrentPreset() || !owner()) throw new Error(i18n.t("synth.ui.ownerChanged"));
        token = await beginGuardedSynthParamGesture(presetName, trackIndex, key, owner.requireStamp());
      },
      point: async (position, physical) => {
        if (!ownsCurrentPreset() || !owner()) throw new Error(i18n.t("synth.ui.ownerChanged"));
        if (!token) throw new Error(i18n.t("synth.ui.ownerChanged"));
        await updateOwnedSynthParamGesture(token, presetName, key, encodeAutomationValue(target, physical), physical, position);
      },
      close: async () => {
        const closingToken = token;
        token = null;
        if (!closingToken) return;
        const result = await endOwnedSynthParamGesture(closingToken, presetName, key);
        if (result.closed && owner() && ownsCurrentPreset()) store.applyAiSnapshot(result.snapshot);
      },
    };
  };

  const ownedWrites = new Set<AutomationWriteHandle>();
  const rangeGestures = new Set<ReturnType<typeof createParameterGesture>>();
  const rangeGesture = (key: string, current: () => number) => {
    const gesture = createParameterGesture({
      value: current,
      draft: (next) => setDraft(key, next),
      clearDraft: () => clearDraft(key),
      commit: (next) => commit(key, next),
      captureCommit: () => {
        const owner = store.parameterRequestOwner();
        return next => commit(key, next, owner);
      },
      capturePreview: () => {
        if (store.authored() || !key.startsWith("macro.") || !ownsCurrentPreset()) return null;
        const source = store.project.properties.control_links?.find(({ source }) =>
          source.kind === "preset_macro"
          && source.preset === props.preset.name && `macro.${source.index}` === key,
        )?.source;
        if (source?.kind !== "preset_macro") return null;
        return capturePresetMacroPreview(source.preset, source.index, store.parameterRequestOwner());
      },
      surface: () => ownsCurrentPreset() ? writeSurface(key) : null,
      quarter: () => store.transport().position_beats,
      opened: (handle) => { ownedWrites.add(handle); },
      closed: (handle) => { ownedWrites.delete(handle); },
    });
    rangeGestures.add(gesture);
    onCleanup(() => { gesture.dispose(); rangeGestures.delete(gesture); });
    return gesture;
  };
  const interruptRanges = () => { for (const gesture of rangeGestures) gesture.interrupt(); };
  window.addEventListener("blur", interruptRanges);
  onCleanup(() => {
    window.removeEventListener("blur", interruptRanges);
    for (const handle of ownedWrites) void closeAutomationWrite(handle);
    ownedWrites.clear();
  });
  const focusRange = (event: PointerEvent | MouseEvent) => {
    if (learnArmed() || isSecondaryClick(event)) return;
    if (event.currentTarget instanceof HTMLInputElement) event.currentTarget.focus({ preventScroll: true });
  };
  const resetRange = (event: MouseEvent, gesture: ReturnType<typeof createParameterGesture>, fallback: number) => {
    if (learnArmed() || busy() || isSecondaryClick(event)) return;
    event.preventDefault();
    gesture.reset(fallback);
  };

  const automationKeyFrom = (target: EventTarget | null): string | null => {
    if (!(target instanceof Element)) return null;
    const key = target.closest("[data-param]")?.getAttribute("data-param")?.trim();
    // Patch-effect parameters belong to the FX editor's own controllers.
    if (!key || key.startsWith("fx.")) return null;
    return key;
  };

  /** Value carried by the control that received the event. */
  const automationValueFrom = (event: Event, key: string) => {
    const element = event.target instanceof Element
      ? event.target.closest("[data-automation-value]")
      : null;
    const parsed = element ? Number(element.getAttribute("data-automation-value")) : Number.NaN;
    return Number.isFinite(parsed) ? parsed : automationValue(key);
  };

  const openAutomationMenu = (event: MouseEvent, key: string, physical: number) => {
    if (store.authored()) return;
    const target = automationTarget(key);
    const label = automationLabel(key);
    const trackIndex = automationTrack();
    const items: ContextMenuItem[] = [{ type: "heading", label }];
    if (!target.available) {
      items.push({
        type: "item",
        label: i18n.t("synth.automation.automate"),
        disabled: true,
        hint: target.reason,
        onSelect: () => {},
      });
    } else {
      const missingTrack = trackIndex < 0;
      items.push({
        type: "item",
        label: i18n.t("synth.automation.automate"),
        disabled: missingTrack,
        hint: missingTrack ? i18n.t("synth.automation.noTrack") : undefined,
        onSelect: () => void automatePoint(target.key, physical),
      });
      if (!missingTrack && hasAutomationLane(target)) {
        items.push({
          type: "item",
          label: i18n.t("synth.automation.remove"),
          danger: true,
          onSelect: () => void removeAutomation(target),
        });
      }
    }
    event.preventDefault();
    event.stopPropagation();
    openContextMenu({ x: event.clientX, y: event.clientY, ariaLabel: label, items });
  };

  /** One floating "A" affordance, positioned next to the hovered control. */
  const trackAutomationAffordance = (event: PointerEvent) => {
    if (store.authored()) {
      if (affordance()) setAffordance(null);
      return;
    }
    if (event.target instanceof Element && event.target.closest(".synth-automate-affordance")) return;
    const key = automationKeyFrom(event.target);
    if (!key) {
      setAffordance(null);
      return;
    }
    const element = (event.target as Element).closest("[data-param]");
    const target = automationTarget(key);
    if (!target.available || !element) {
      setAffordance(null);
      return;
    }
    const rect = element.getBoundingClientRect();
    const next = { key, x: rect.right - 9, y: rect.top + 2 };
    setAffordance((current) => (
      current && current.key === next.key
        && Math.abs(current.x - next.x) < 1
        && Math.abs(current.y - next.y) < 1
        ? current
        : next
    ));
  };

  /** Remember the last parameter the operator touched for "bind last". */
  const rememberTouchedParam = (event: PointerEvent) => {
    if (isSecondaryClick(event)) return;
    // WebKit does not focus range inputs on pointer clicks by default. Keep
    // keyboard edits on the touched control rather than the workspace.
    if (event.target instanceof HTMLInputElement && event.target.type === "range") {
      event.target.focus({ preventScroll: true });
    }
    const key = automationKeyFrom(event.target);
    if (!key) return;
    const index = automationTrack();
    const track = index >= 0 ? store.project.tracks[index] : undefined;
    if (!track) return;
    rememberTweaked({ track: track.name, trackIndex: index, param: key, label: automationLabel(key) });
  };

  const matrixSlots = () => Array.from(
    { length: MATRIX_PAGE_SIZE },
    (_, index) => matrixPage() * MATRIX_PAGE_SIZE + index + 1,
  );
  const usedRoutes = createMemo(() => {
    let used = 0;
    for (let slot = 1; slot <= MATRIX_SLOTS; slot += 1) {
      if (Math.abs(value(`mod.${slot}.amount`, 0)) >= 0.0001) used += 1;
    }
    return used;
  });
  /** Every slot with a non-zero amount, as a graph edge. */
  const activeRoutes = createMemo(() => {
    const routes: { slot: number; source: number; destination: number; amount: number }[] = [];
    for (let slot = 1; slot <= MATRIX_SLOTS; slot += 1) {
      const amount = value(`mod.${slot}.amount`, 0);
      if (Math.abs(amount) < 0.0001) continue;
      const source = Math.round(value(`mod.${slot}.source`, 0));
      const destination = Math.round(value(`mod.${slot}.destination`, 0));
      if (source < 0 || source >= MOD_SOURCES.length || destination < 0 || destination >= MOD_DESTINATIONS.length) continue;
      routes.push({ slot, source, destination, amount });
    }
    return routes;
  });
  const removeRoute = async (slot: number) => {
    await commit(`mod.${slot}.amount`, 0);
    if (selectedRoute() === slot) setSelectedRoute(null);
  };

  // ── Macro learn and reverse lookup ──────────────────────────────────────
  const destinationLabel = (destination: number) =>
    synthOptionLabel(MOD_DESTINATIONS[destination] ?? String(destination));
  /** Controls the catalog can learn, with the destination each one drives. */
  const controlDestination = (key: string) => MOD_DESTINATION_BY_CONTROL.get(learnTargetKey(key));
  const inboundRoutes = (destination: number) =>
    activeRoutes().filter((route) => route.destination === destination);
  const modulationTooltip = (key: string) => {
    const destination = controlDestination(key);
    if (destination === undefined) return null;
    const routes = inboundRoutes(destination);
    if (routes.length === 0) return null;
    return {
      title: i18n.t("synth.modulated.title"),
      subtitle: destinationLabel(destination),
      rows: routes.map((route) => ({
        label: synthOptionLabel(MOD_SOURCES[route.source] ?? String(route.source)),
        value: `${route.amount > 0 ? "+" : ""}${formatModAmount(route.amount)}`,
        mono: true,
      })),
    };
  };
  // One attachment per learnable control, created once so a re-render cannot
  // strand a tooltip.
  const modulationAttachments = new Map<string, TooltipAttachment>();
  for (const target of SYNTH_CATALOG.modLearnTargets) {
    modulationAttachments.set(target.control, useTooltip(() => modulationTooltip(target.control)));
  }
  /** Tooltip + hover highlight for a control with an inbound route. */
  const modulationProps = (key: string) => {
    const destination = controlDestination(key);
    const attachment = modulationAttachments.get(learnTargetKey(key));
    if (destination === undefined || !attachment) return null;
    const active = () => inboundRoutes(destination).length > 0;
    return {
      active,
      attrs: {
        ...attachment,
        onMouseEnter: (event: MouseEvent & { currentTarget: Element }) => {
          attachment.onMouseEnter(event);
          setHoveredDestination(destination);
        },
        onMouseLeave: () => {
          attachment.onMouseLeave();
          setHoveredDestination(null);
        },
        onFocusIn: (event: FocusEvent & { currentTarget: Element }) => {
          attachment.onFocusIn(event);
          setHoveredDestination(destination);
        },
        onFocusOut: () => {
          attachment.onFocusOut();
          setHoveredDestination(null);
        },
      } satisfies TooltipAttachment,
    };
  };
  /** The control key under a learn click, ignoring the learn bar itself. */
  const learnControlKey = (target: EventTarget | null) => {
    if (!(target instanceof Element) || target.closest("[data-learn-ui]")) return null;
    const key = target.closest("[data-param]")?.getAttribute("data-param")?.trim();
    return key ? key : null;
  };
  const learnControl = async (key: string) => {
    // A whole-patch load owns the preset; a learn would race its snapshot.
    if (learnBusy || busy()) return;
    const owner = store.parameterRequestOwner();
    learnBusy = true;
    try {
      const macro = learnMacro();
      const written = endAutomationWrite();
      const learned = await mutate(async () => {
        await written;
        if (!ownsCurrentPreset()) return undefined;
        if (store.authored()) {
          return await props.macroLearn(macro, key, undefined);
        }
        if (!owner()) return undefined;
        const token = await beginParameterGesture("preset", owner.requireStamp());
        try {
          if (!ownsCurrentPreset() || !owner()) return undefined;
          return await props.macroLearn(macro, key, token);
        } finally {
          await endOwnedUndoGesture(token);
        }
      });
      if (!ownsCurrentPreset() || !learned) return;
      const { error, result } = learned;
      if (!result) {
        setLearnMessage({
          key: "synth.learn.failed",
          values: { message: error ?? "" },
        });
        return;
      }
      if (result.status === "unsupported") {
        setLearnMessage({
          key: "synth.learn.unsupported",
          values: { control: `${paramLabel(key)} (${key})` },
        });
        return;
      }
      if (result.status === "full") {
        setLearnMessage({ key: "synth.learn.full" });
        return;
      }
      const slot = result.slot;
      setLearnMessage({
        key: result.status === "bound" ? "synth.learn.bound" : "synth.learn.unbound",
        values: {
          macro,
          destination:
            result.destination === null ? "" : destinationLabel(result.destination),
          slot: slot === null ? "" : String(slot).padStart(2, "0"),
        },
      });
      setPatchError("");
      if (slot !== null) {
        setMatrixPage(Math.floor((slot - 1) / MATRIX_PAGE_SIZE));
        setSelectedRoute(slot);
      }
    } catch (error) {
      if (ownsCurrentPreset()) setLearnMessage({ key: "synth.learn.failed", values: { message: String(error) } });
    } finally {
      learnBusy = false;
    }
  };
  const focusLearnControl = (target: EventTarget | null) => {
    if (!(target instanceof Element)) return;
    const row = target.closest("[data-param]");
    const control = target.closest<HTMLElement>("input,button,select,[tabindex]")
      ?? row?.querySelector<HTMLElement>("input,button,select,[tabindex]");
    control?.focus({ preventScroll: true });
  };
  const learnPointerDown = (event: PointerEvent) => {
    if (!learnArmed() || isSecondaryClick(event)) return;
    const key = learnControlKey(event.target);
    if (!key) return;
    event.preventDefault();
    event.stopPropagation();
    focusLearnControl(event.target);
    void learnControl(key);
  };
  const learnClick = (event: MouseEvent) => {
    if (!learnArmed() || isSecondaryClick(event)) return;
    const key = learnControlKey(event.target);
    if (!key) return;
    event.preventDefault();
    event.stopPropagation();
    // Learning prevents the native input action, but focus still belongs to
    // this control so Escape exits learning before workspace shortcuts run.
    focusLearnControl(event.target);
    // A pointer learn already ran on pointerdown; only keyboard/screen-reader
    // activation (detail 0) still needs this path.
    if (event.detail === 0) void learnControl(key);
  };
  const learnKeyDown = (event: KeyboardEvent) => {
    if (!learnArmed()) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setLearnArmed(false);
      return;
    }
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const key = learnControlKey(event.target);
    if (key && ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) {
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (event.key !== "Enter" && event.key !== " ") return;
    if (!key) return;
    event.preventDefault();
    event.stopPropagation();
    if (!event.repeat) void learnControl(key);
  };
  // Capture phase runs before a slider or dropdown can start its own edit.
  let workbenchElement: HTMLElement | undefined;
  const attachLearnCapture = (element: HTMLElement) => {
    if (workbenchElement) {
      workbenchElement.removeEventListener("pointerdown", learnPointerDown, true);
      workbenchElement.removeEventListener("click", learnClick, true);
      workbenchElement.removeEventListener("keydown", learnKeyDown, true);
    }
    workbenchElement = element;
    element.addEventListener("pointerdown", learnPointerDown, true);
    element.addEventListener("click", learnClick, true);
    element.addEventListener("keydown", learnKeyDown, true);
  };
  onCleanup(() => {
    if (!workbenchElement) return;
    workbenchElement.removeEventListener("pointerdown", learnPointerDown, true);
    workbenchElement.removeEventListener("click", learnClick, true);
    workbenchElement.removeEventListener("keydown", learnKeyDown, true);
  });
  const learnStatusText = () => {
    if (learnMessage()) {
      const message = learnMessage()!;
      return i18n.t(message.key, message.values);
    }
    return learnArmed()
      ? i18n.t("synth.learn.armed", { macro: learnMacro() })
      : i18n.t("synth.learn.idle");
  };

  const libraryParams = (info: FactoryPatchInfo): [string, string | null][] =>
    (info.params ?? []).map(([key, value]) => [key, paramText(value)] as [string, string | null]);
  const patchRows = () => factoryPatchInfos(props.libraryPatches());
  const findPatch = (name: string) => patchRows().find((patch) => patch.name === name);
  /** Writes are ordered; the newest queued choice supersedes unstarted loads.
   * An already running load may finish but cannot dismiss the newer choice. */
  let loadSeq = 0;
  const loadPatch = async (info: FactoryPatchInfo, owner = store.parameterRequestOwner()) => {
    // Repeating the patch already loading would only duplicate the work.
    if (loading() && chosenPatch() === info.name) return;
    const seq = ++loadSeq;
    // The row paints as chosen now; the project catches up when the load lands.
    setChosenPatch(info.name);
    setLoading(true);
    setPatchError("");
    // A load ends any running candidate audition before the project changes.
    void props.stopAudition();
    try {
      const params = info.tier === "user" ? libraryParams(info) : factoryParams(info.name);
      const error = await mutateOwned(
        (token) => props.loadPatch(ownerName, info.name, params, info.effects ?? [], token),
        () => seq === loadSeq,
        owner,
      );
      if (!ownsCurrentPreset() || seq !== loadSeq) return;
      if (error) {
        setChosenPatch(null);
        setPatchError(error);
        return;
      }
      setBrowserOpen(false);
      releaseAudition();
      setDrafts({});
    } finally {
      if (seq === loadSeq) setLoading(false);
    }
  };
  const auditionPatch = (name: string, patch?: FactoryPatchInfo) => {
    if (busy()) return;
    const info = patch ?? findPatch(name);
    if (info?.tier === "user") {
      void props.auditionPatch(name, libraryParams(info), info.effects ?? []);
    } else {
      void props.auditionPatch(name, factoryParams(name), []);
    }
  };
  /** A is the patch loaded in this editor; B is the candidate row. */
  const comparePatch = (name: string, patch?: FactoryPatchInfo) => {
    if (busy() || props.abBusy?.()) return;
    const info = patch ?? findPatch(name);
    if (!info) return;
    const a: AbCandidateInput = {
      label: props.preset.name,
      params: props.preset.params.map(([key, value]) => [key, paramText(value)]),
      effects: props.preset.effects ?? [],
    };
    const b: AbCandidateInput = {
      label: name,
      params: info.tier === "user" ? libraryParams(info) : factoryParams(name),
      effects: info.tier === "user" ? info.effects ?? [] : [],
    };
    void props.comparePatch?.(a, b);
  };
  const openBrowser = () => {
    setMenuOpen(false);
    setChosenPatch(null);
    void props.refreshLibrary();
    setBrowserOpen(true);
  };
  const closeBrowser = () => {
    setBrowserOpen(false);
    props.clearAbPair?.();
    void props.stopAudition();
  };
  /** Category recorded with a library save: the factory origin's own category. */
  const provenanceCategory = () => {
    const origin = props.preset.patch;
    if (!origin) return null;
    return FACTORY_PATCH_INFO.get(origin)?.category
      ?? props.libraryPatches().find((patch) => patch.name === origin)?.category
      ?? null;
  };
  const openDialog = (kind: PatchActionKind) => {
    setMenuOpen(false);
    setDialog(kind);
  };
  const randomizePatch = async () => {
    if (busy()) return;
    setLoading(true);
    setPatchError("");
    try {
      const error = await mutateOwned((token) => props.patchActions.randomize(token));
      if (!ownsCurrentPreset()) return;
      if (error) {
        setPatchError(error);
        return;
      }
      setDrafts({});
      releaseAudition();
    } finally {
      setLoading(false);
    }
  };

  const closeMenu = (restoreFocus = false) => {
    if (!menuOpen()) return;
    setMenuOpen(false);
    setMenuPlacement(null);
    if (restoreFocus) patchMenuTrigger?.focus({ preventScroll: true });
  };
  const openMenu = () => {
    setMenuActive(0);
    setMenuPlacement(null);
    setMenuOpen(true);
  };
  const runMenuAction = (index: number) => {
    const action = PATCH_ACTIONS[index];
    if (!action) return;
    setMenuOpen(false);
    setMenuPlacement(null);
    if (action.id === "share") {
      patchMenuTrigger?.focus({ preventScroll: true });
      void sharePatch();
      return;
    }
    openDialog(action.id);
  };
  const moveMenuActive = (delta: number) => {
    const total = PATCH_ACTIONS.length;
    setMenuActive((current) => (current + delta + total) % total);
  };
  createEffect(() => {
    if (!menuOpen()) return;
    const trigger = patchMenuTrigger;
    if (!trigger) return;

    const reposition = () => {
      if (!patchMenuElement) return;
      const anchor = trigger.getBoundingClientRect();
      // Clear the header row, not just the button's own box: its padding is
      // still header, and the menu must not paint over the border.
      const row = trigger.closest(".synth-patch-browser")?.getBoundingClientRect().bottom;
      const size = patchMenuElement.getBoundingClientRect();
      setMenuPlacement(placePatchMenu(
        { right: anchor.right, top: anchor.top, bottom: Math.max(anchor.bottom, row ?? anchor.bottom) },
        size,
        { width: window.innerWidth || 1024, height: window.innerHeight || 768 },
      ));
    };

    // The portalled menu mounts before this effect; measure once it is styled.
    queueMicrotask(() => {
      if (!menuOpen()) return;
      reposition();
      patchMenuElement?.focus({ preventScroll: true });
    });

    const onPointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (!(target instanceof Node)) return;
      if (trigger.contains(target) || patchMenuElement?.contains(target)) return;
      closeMenu();
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        closeMenu(true);
      } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        event.stopPropagation();
        moveMenuActive(event.key === "ArrowDown" ? 1 : -1);
      } else if (event.key === "Home" || event.key === "End") {
        event.preventDefault();
        event.stopPropagation();
        setMenuActive(event.key === "Home" ? 0 : PATCH_ACTIONS.length - 1);
      } else if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        event.stopPropagation();
        runMenuAction(menuActive());
      } else if (event.key === "Tab") {
        closeMenu();
      } else {
        // Keep app shortcuts from firing behind the open menu.
        event.stopPropagation();
      }
    };
    const onScroll = () => reposition();
    const onResize = () => reposition();
    const onWindowBlur = () => closeMenu();

    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("scroll", onScroll, true);
    window.addEventListener("resize", onResize);
    window.addEventListener("blur", onWindowBlur);
    onCleanup(() => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("scroll", onScroll, true);
      window.removeEventListener("resize", onResize);
      window.removeEventListener("blur", onWindowBlur);
    });
  });
  const dialogTitle = () => {
    switch (dialog()) {
      case "rename": return i18n.t("synth.ui.renamePatch");
      case "duplicate": return i18n.t("synth.ui.duplicatePatch");
      case "save-as": return i18n.t("synth.ui.savePatchAs");
      default: return i18n.t("synth.ui.saveLibrary");
    }
  };
  const dialogInitial = () => {
    switch (dialog()) {
      case "rename": return props.preset.name;
      case "duplicate": return `${props.preset.name} copy`;
      case "save-as": return `${props.preset.name} 2`;
      default: return props.preset.name;
    }
  };
  const dialogConfirmLabel = () => (i18n.t(dialog() === "rename" ? "synth.ui.rename" : dialog() === "library" ? "synth.ui.save" : "synth.ui.create"));
  const confirmDialog = async (newName: string): Promise<string | null> => {
    switch (dialog()) {
      case "rename": return props.patchActions.rename(newName);
      case "duplicate": return props.patchActions.duplicate(newName);
      case "save-as": return props.patchActions.saveAs(newName);
      default: return props.patchActions.saveToLibrary(newName, provenanceCategory());
    }
  };
  const oscWavetableFile = (slot: "a" | "b" | "c") =>
    slot === "a"
      ? storedLastString(props.preset, ["wavetable.file", "osc.a.wavetable_file"])
      : storedString(props.preset, `osc.${slot}.wavetable_file`);
  const browseOscWavetable = async (slot: "a" | "b" | "c") => {
    const owner = store.parameterRequestOwner();
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const path = await open({
        multiple: false,
        filters: [{ name: i18n.t("synth.ui.wavetableWav"), extensions: ["wav"] }],
      });
      if (!path || Array.isArray(path)) return;
      const updates: [string, string | null][] = slot === "a"
        ? [["wavetable.file", null], ["osc.a.wavetable_file", JSON.stringify(path)], ["osc.a.waveform", "4"]]
        : [[`osc.${slot}.wavetable_file`, JSON.stringify(path)], [`osc.${slot}.waveform`, "4"]];
      const error = await setBatch(updates, false, owner);
      setPatchError(error ?? "", "synth.ui.wavetableFailure");
    } catch (error) {
      setPatchError(String(error), "synth.ui.wavetableFailure");
    }
  };
  const clearOscWavetable = async (slot: "a" | "b" | "c") => {
    const updates: [string, string | null][] = slot === "a"
      ? [["wavetable.file", null], ["osc.a.wavetable_file", null]]
      : [[`osc.${slot}.wavetable_file`, null]];
    await setBatch(updates);
  };
  const browseOscSample = async (slot: "a" | "b" | "c", mode: "granular" | "spectral") => {
    const owner = store.parameterRequestOwner();
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const path = await open({
        multiple: false,
        filters: [{ name: i18n.t("synth.ui.audioFiles"), extensions: ["wav", "flac", "aiff", "aif", "ogg", "mp3"] }],
      });
      if (!path || Array.isArray(path)) return;
      const error = await setBatch([[`osc.${slot}.${mode}.sample`, JSON.stringify(path)]], false, owner);
      setPatchError(error ?? "", "synth.ui.sampleFailure");
    } catch (error) {
      setPatchError(String(error), "synth.ui.sampleFailure");
    }
  };
  const clearOscSample = async (slot: "a" | "b" | "c", mode: "granular" | "spectral") => {
    await setBatch([[`osc.${slot}.${mode}.sample`, null]]);
  };
  const browseWavetable = () => browseOscWavetable("a");
  const sharePatch = async () => {
    if (busy()) return;
    const presetName = props.preset.name;
    const category = provenanceCategory();
    const generation = store.documentIdentity().generation;
    setExporting(true);
    setPatchError("");
    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const name = presetName.replace(/[<>:"/\\|?*]/g, "_");
      const path = await save({
        title: i18n.t("synth.ui.sharePatch"),
        defaultPath: `${name}.ocppatch`,
        filters: [{ name: i18n.t("synth.ui.patchBundle"), extensions: ["ocppatch"] }],
      });
      if (!path || store.documentIdentity().generation !== generation) return;
      await exportPatchBundle(
        presetName,
        category,
        /\.ocppatch$/i.test(path) ? path : `${path}.ocppatch`,
      );
    } catch (error) {
      setPatchError(String(error), "synth.ui.shareFailure");
    } finally {
      setExporting(false);
    }
  };

  const importPresetAt = async (path: string, owner = store.parameterRequestOwner()) => {
    if (busy() || (!store.authored() && !owner())) return;
    const presetName = props.preset.name;
    const sameDocument = store.captureDocumentAuthority();
    const canApply = () => ownsCurrentPreset() && (store.authored() || owner()) && sameDocument();
    setImporting(true);
    setPatchError("");
    try {
      if (/\.ocppatch$/i.test(path)) {
        const imported = await importPatchBundle(path);
        await props.refreshLibrary();
        if (canApply()) {
          await loadPatch({ ...imported, tier: "user" }, owner);
        }
        return;
      }
      const imported = await importExternalPreset(path);
      if (!canApply()) return;
      const confirm = async () => {
        if (!canApply()) return i18n.t("synth.ui.ownerChanged");
        let applied = false;
        const error = await mutateOwned(async (token) => {
          void props.stopAudition();
          const result = await props.loadPatch(presetName, imported.label, imported.params, undefined, token);
          applied = result === null;
          return result;
        }, canApply, owner);
        if (error) return error;
        if (!applied) return i18n.t("synth.ui.ownerChanged");
        if (ownsCurrentPreset()) {
          setBrowserOpen(false);
          releaseAudition();
          setDrafts({});
        }
        log.info("synth", `Imported ${imported.name || imported.label}`
          + `${imported.author ? ` by ${imported.author}` : ""} from ${imported.label}`);
        return null;
      };
      if (imported.diagnostics.warnings.length || imported.diagnostics.omitted) {
        setBrowserOpen(false);
        setImportReview({ imported, confirm });
        return;
      }
      const error = await confirm();
      if (!ownsCurrentPreset()) return;
      if (error) {
        setPatchError(error, "synth.ui.importFailure");
      }
    } catch (error) {
      setPatchError(String(error), "synth.ui.importFailure");
    } finally {
      setImporting(false);
    }
  };
  /** LOAD: pick one external file, then import it as a whole patch. */
  const importPreset = async () => {
    if (busy()) return;
    const owner = store.parameterRequestOwner();
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const path = await open({
        multiple: false,
        title: i18n.t("synth.importPresetTitle"),
        defaultPath: rememberedPresetDir(),
        filters: [{ name: i18n.t("synth.ui.presetFiles"), extensions: ["ocppatch", "SerumPreset"] }],
      });
      if (!path || Array.isArray(path)) return;
      rememberPresetDir(path);
      await importPresetAt(path, owner);
    } catch (error) {
      setPatchError(String(error), "synth.ui.importFailure");
    }
  };
  const assignRoute = async (source: number, destination: number) => {
    if (!Number.isInteger(source) || source < 0 || source >= MOD_SOURCES.length) return;
    let slot: number | null = null;
    for (let candidate = 1; candidate <= MATRIX_SLOTS; candidate += 1) {
      if (Math.abs(value(`mod.${candidate}.amount`, 0)) < 0.0001) {
        slot = candidate;
        break;
      }
    }
    if (slot === null) {
      setRouteError(true);
      return;
    }
    setRouteError(false);
    const error = await setBatch([
      [`mod.${slot}.source`, String(source)],
      [`mod.${slot}.destination`, String(destination)],
      [`mod.${slot}.amount`, "0.5"],
    ]);
    if (error) {
      setPatchError(error);
      return;
    }
    setPatchError("");
    // Follow the new route to its page so 17–64 stay discoverable.
    setMatrixPage(Math.floor((slot - 1) / MATRIX_PAGE_SIZE));
    setArmedSource(null);
    setSelectedRoute(slot);
  };

  const Range = (control: {
    name: string; label: string;
    /** Explanatory tooltip for controls whose label cannot carry the meaning. */
    hint?: () => string;
  }) => {
    const spec = specForConcreteKey(control.name);
    if (!spec) throw new Error(`Missing synth parameter schema: ${control.name}`);
    const { min, max, step, default: fallback } = spec;
    const unit = spec.unit;
    const position = () => parameterPosition(spec, current());
    const fromInput = (raw: string) => parameterFromPosition(spec, Number(raw));
    const id = `open-synth-${control.name.replaceAll(".", "-")}`;
    const modulation = modulationProps(control.name);
    // A lane drives the value and shows a badge until a drag takes over.
    const lane = createMemo(() => laneForParam(control.name));
    createEffect(() => {
      const watched = lane();
      if (!watched) return;
      watchAutomation(watched.target, watched.lane, untrack(() => store.transport().position_beats));
      onCleanup(() => unwatchAutomation(watched.target, watched.lane));
    });
    const answer = () => readoutFor(control.name);
    const driving = () => {
      const live = answer();
      return live?.status === "driven" ? live : null;
    };
    const driven = () => (drafts()[control.name] === undefined ? driving() : null);
    const driveHint = () => {
      if (!lane() || drafts()[control.name] !== undefined) return null;
      const current = answer();
      return current?.status === "not_driven" ? current.reason : null;
    };
    const tooltip = useTooltip(() => driveHint() ?? (control.hint ? control.hint() : null));
    const current = () => {
      const draft = drafts()[control.name];
      if (draft !== undefined) return draft;
      const live = driven();
      if (live) return live.domain === "normalized" ? physicalOf(control.name, live.value) : live.value;
      return value(control.name, fallback);
    };
    const gesture = rangeGesture(control.name, current);
    return (
      <div
        class="synth-control"
        classList={{
          "synth-modulated": !!modulation && modulation.active(),
          driven: driven() !== null,
        }}
        data-param={control.name}
        data-param-min={min}
        data-param-max={max}
        data-param-step={step}
        data-range-input={id}
        data-automation-value={String(current())}
        data-driven={driven() !== null ? "true" : undefined}
        {...tooltip}
        onMouseEnter={(event) => {
          if (modulation?.active()) modulation.attrs.onMouseEnter(event);
          else tooltip.onMouseEnter(event);
          setHoveredDestination(modulation?.active() ? controlDestination(control.name) ?? null : null);
        }}
        onMouseLeave={() => {
          tooltip.onMouseLeave();
          modulation?.attrs.onMouseLeave();
          setHoveredDestination(null);
        }}
        onFocusIn={(event) => {
          tooltip.onFocusIn(event);
          setHoveredDestination(modulation?.active() ? controlDestination(control.name) ?? null : null);
        }}
        onFocusOut={() => {
          tooltip.onFocusOut();
          modulation?.attrs.onFocusOut();
          setHoveredDestination(null);
        }}
      >
        <SynthParameterButton
          id={`${id}-button`}
          label={control.label}
          valueText={formatParameterValue(current(), step, unit)}
          position={position()}
          disabled={busy()}
          editable={!learnArmed()}
          onDragStart={(event) => gesture.pointerDown(event)}
          onDragPosition={(next) => gesture.input(parameterFromPosition(spec, next))}
          onDragCancel={(event) => gesture.pointerCancel(event)}
          onStep={(key) => {
            const next = parameterKeyValue(spec, current(), key);
            if (next !== null) gesture.discrete(next);
          }}
          onReset={(event) => resetRange(event, gesture, fallback)}
          onClose={() => gesture.interrupt()}
          decoration={<>
            <Show when={modulation?.active()}>
              <span class="synth-modulated-dot" aria-hidden="true" />
            </Show>
            <Show when={driven()}>
              <span
                class="synth-driven-badge"
                data-driven-badge="true"
                aria-label={i18n.t("automation.drivenBadge")}
                title={i18n.t("automation.drivenTitle")}
              >A</span>
            </Show>
          </>}
        >
        <input
          id={id}
          type="range"
          aria-label={control.label}
          data-param={control.name}
          data-automation-value={String(current())}
          aria-valuetext={formatParameterValue(current(), step, unit)}
          min="0"
          max="1"
          step="any"
          value={position()}
          style={{ "--slider-fill": `${Math.round(position() * 1000) / 10}%` }}
          disabled={busy()}
          onPointerUp={focusRange}
          onClick={focusRange}
          onBlur={(event) => {
            const next = event.relatedTarget;
            if (next === null || next === document.body || next === document.documentElement) return;
            gesture.interrupt();
          }}
          onPointerDown={(event) => { if (!busy() && !learnArmed()) gesture.pointerDown(event); }}
          onInput={(event) => {
            if (busy() || learnArmed()) return;
            gesture.input(fromInput(event.currentTarget.value));
          }}
          onChange={(event) => {
            if (busy() || learnArmed()) return;
            gesture.change(fromInput(event.currentTarget.value));
          }}
          onKeyDown={(event) => {
            if (busy() || event.metaKey || event.ctrlKey || event.altKey) return;
            const next = parameterKeyValue(spec, current(), event.key);
            if (next === null) return;
            event.preventDefault();
            gesture.discrete(next);
          }}
          onPointerCancel={(event) => gesture.pointerCancel(event)}
          onDblClick={(event) => resetRange(event, gesture, fallback)}
        />
        </SynthParameterButton>
      </div>
    );
  };

  /** Discrete controls write one lane point per choice. */
  const commitDiscrete = async (name: string, next: number, owner: ParameterRequestOwner) => {
    if (!ownsCurrentPreset() || (!store.authored() && !owner())) return;
    if (!store.authored() && writeArmed()) {
      const surface = writeSurface(name, owner);
      if (surface) {
        const handle = writeAutomationOnce(surface, next, store.transport().position_beats);
        if (handle) await closeAutomationWrite(handle);
        return;
      }
    }
    await commit(name, next, owner);
  };
  const Select = (control: {
    name: string; label: string; options: string[]; fallback: number; compact?: boolean;
    hint?: () => string;
    valueOverride?: () => number;
    onSelectOverride?: (next: number, owner: ParameterRequestOwner) => void;
  }) => {
    let menuOwner: ParameterRequestOwner | null = null;
    const modulation = modulationProps(control.name);
    const hintTooltip = control.hint ? useTooltip(control.hint) : null;
    const currentValue = () =>
      control.valueOverride ? control.valueOverride() : Math.round(value(control.name, control.fallback));
    return (
      <Dropdown
        class="synth-select-control"
        dataParam={control.name}
        disabled={busy()}
        label={control.label}
        stack={control.compact}
        value={currentValue()}
        options={control.options.map((label, index) => ({ value: index, label: synthOptionLabel(label) }))}
        triggerAttrs={{ "data-automation-value": String(currentValue()) }}
        triggerProps={{ ...(hintTooltip ?? {}), ...(modulation?.attrs ?? {}) }}
        onOpen={() => { menuOwner = store.parameterRequestOwner(); }}
        onClose={() => { menuOwner = null; }}
        onSelect={(next) => {
          const owner = menuOwner;
          if (!owner) return;
          if (control.onSelectOverride) {
            control.onSelectOverride(next, owner);
            return;
          }
          void commitDiscrete(control.name, next, owner);
        }}
      />
    );
  };
  const ValueSelect = (control: {
    name: string; label: string; options: [number, string][]; fallback: number; compact?: boolean;
    hint?: () => string;
  }) => {
    let menuOwner: ParameterRequestOwner | null = null;
    const modulation = modulationProps(control.name);
    const hintTooltip = control.hint ? useTooltip(control.hint) : null;
    return (
      <Dropdown
        class="synth-select-control"
        dataParam={control.name}
        disabled={busy()}
        label={control.label}
        stack={control.compact}
        value={Math.round(value(control.name, control.fallback))}
        options={control.options.map(([optionValue, label]) => ({ value: optionValue, label: synthOptionLabel(label) }))}
        triggerAttrs={{ "data-automation-value": String(Math.round(value(control.name, control.fallback))) }}
        triggerProps={{ ...(hintTooltip ?? {}), ...(modulation?.attrs ?? {}) }}
        onOpen={() => { menuOwner = store.parameterRequestOwner(); }}
        onClose={() => { menuOwner = null; }}
        onSelect={(next) => {
          const owner = menuOwner;
          if (owner) void commitDiscrete(control.name, next, owner);
        }}
      />
    );
  };
  const Toggle = (control: {
    name: string;
    label: string;
    fallback: number;
    /** A disabled control must say why; the hint shows on hover and focus. */
    disabled?: () => boolean;
    hint?: () => string | null;
  }) => {
    let interactionOwner: ParameterRequestOwner | null = null;
    let canceled = false;
    let interactionVersion = 0;
    const capture = () => { interactionVersion += 1; interactionOwner = store.parameterRequestOwner(); canceled = false; };
    const disabled = () => busy() || (control.disabled?.() ?? false);
    const hintTooltip = control.hint ? useTooltip(control.hint) : null;
    const modulation = modulationProps(control.name);
    return (
      <label
        class="synth-toggle-control"
        classList={{
          "synth-modulated": !!modulation && modulation.active(),
          "is-disabled": disabled(),
        }}
        data-param={control.name}
        data-automation-value={String(value(control.name, control.fallback) >= 0.5 ? 1 : 0)}
        tabIndex={disabled() ? 0 : undefined}
        title={disabled() ? control.hint?.() ?? undefined : undefined}
        {...(hintTooltip ?? {})}
        {...(modulation?.attrs ?? {})}
      >
        <input
          type="checkbox"
          aria-label={control.label}
          checked={value(control.name, control.fallback) >= 0.5}
          disabled={disabled()}
          onPointerDown={(event) => { if ((event.button ?? 0) === 0 && !isSecondaryClick(event)) capture(); }}
          onKeyDown={(event) => { if (!event.repeat && (event.key === " " || event.key === "Enter")) capture(); }}
          onInput={() => { if (!interactionOwner || canceled) capture(); }}
          onPointerCancel={() => { canceled = true; }}
          onBlur={() => { if (interactionOwner) canceled = true; }}
          onChange={(event) => {
            const input = event.currentTarget;
            const next = input.checked ? 1 : 0;
            const owner = interactionOwner ?? store.parameterRequestOwner();
            interactionOwner = null;
            const version = ++interactionVersion;
            const restore = () => {
              if (version === interactionVersion) input.checked = value(control.name, control.fallback) >= 0.5;
            };
            if (canceled || (!store.authored() && !owner()) || !ownsCurrentPreset()) { canceled = false; restore(); return; }
            void commitDiscrete(control.name, next, owner).finally(restore);
          }}
        />
        <span>
          <Show when={modulation?.active()}>
            <span class="synth-modulated-dot" aria-hidden="true" />
          </Show>
          {control.label}
          <Show when={disabled()}>
            <span class="synth-toggle-reason" aria-hidden="true">?</span>
          </Show>
        </span>
      </label>
    );
  };

  /** Catalog-driven slider: one loop covers every new control. */
  const CatalogRange = (key: string, labelOverride?: string) => {
    const spec = specForConcreteKey(key);
    if (!spec || spec.control !== "slider") return null;
    return Range({ name: key, label: labelOverride ?? paramLabel(key) });
  };
  const CatalogToggle = (key: string) => {
    const spec = specForConcreteKey(key);
    if (!spec || spec.control !== "toggle") return null;
    return Toggle({ name: key, label: paramLabel(key), fallback: spec.default });
  };
  /** Catalog-driven enum select, including the no-op status suffix. */
  const CatalogSelect = (key: string) => {
    const spec = specForConcreteKey(key);
    if (!spec || spec.control !== "select" || !spec.enumId) return null;
    return Select({
      name: key,
      label: paramLabel(key),
      options: enumOptions(spec.enumId, true).map((option) => option.label),
      fallback: spec.default,
      compact: true,
    });
  };

  /** Contextual sample/wavetable file strip and Granular/Spectral controls per oscillator. */
  const OscModeExtras = (slot: "a" | "b" | "c", waveform: () => number) => {
    const prefix = `osc.${slot}`;
    const wtFile = () => oscWavetableFile(slot);
    const granFile = () => storedString(props.preset, `${prefix}.granular.sample`);
    const specFile = () => storedString(props.preset, `${prefix}.spectral.sample`);
    const wtTip = useTooltip(() => wtFile() ?? i18n.t("synth.ui.internalWavetable"));
    const granTip = useTooltip(() => granFile() ?? i18n.t("synth.ui.sampleRequiredHint"));
    const specTip = useTooltip(() => specFile() ?? i18n.t("synth.ui.sampleRequiredHint"));
    return (
      <>
        <Show when={waveform() === 4}>
          <div class="synth-osc-asset-bar" data-param={`${prefix}.wavetable_file`}>
            <button type="button" onClick={() => void browseOscWavetable(slot)}>
              {i18n.t("synth.ui.loadWavetable")}
            </button>
            <span class="synth-osc-asset-name" classList={{ empty: !wtFile() }} {...wtTip}>
              {wtFile()?.split(/[\\/]/).pop() ?? i18n.t("synth.ui.internalBank")}
            </span>
            <Show when={wtFile()}>
              <button
                type="button"
                class="synth-osc-asset-clear"
                aria-label={i18n.t("synth.ui.clearWavetable")}
                onClick={() => void clearOscWavetable(slot)}
              >×</button>
            </Show>
          </div>
        </Show>

        <Show when={waveform() === 5}>
          <div class="synth-osc-mode-panel" data-osc-mode="granular">
            <div class="synth-osc-asset-bar" classList={{ missing: !granFile() }} data-param={`${prefix}.granular.sample`}>
              <button type="button" onClick={() => void browseOscSample(slot, "granular")}>
                {i18n.t("synth.ui.loadSample")}
              </button>
              <span class="synth-osc-asset-name" classList={{ empty: !granFile() }} {...granTip}>
                {granFile()?.split(/[\\/]/).pop() ?? i18n.t("synth.ui.noSampleLoaded")}
              </span>
              <Show when={granFile()}>
                <button
                  type="button"
                  class="synth-osc-asset-clear"
                  aria-label={i18n.t("synth.ui.clearSample")}
                  onClick={() => void clearOscSample(slot, "granular")}
                >×</button>
              </Show>
            </div>
            <div class="synth-param-row">
              {CatalogRange(`${prefix}.granular.position`)}
              {CatalogRange(`${prefix}.granular.density`)}
              {CatalogRange(`${prefix}.granular.grain_length`)}
              {CatalogRange(`${prefix}.granular.scan_rate`)}
              {CatalogRange(`${prefix}.granular.root_note`)}
              {CatalogSelect(`${prefix}.granular.window`)}
              {CatalogToggle(`${prefix}.granular.pitch_track`)}
              {CatalogToggle(`${prefix}.granular.loop_grains`)}
              {CatalogToggle(`${prefix}.granular.reverse`)}
              {CatalogToggle(`${prefix}.granular.ping_pong`)}
            </div>
            <details class="synth-osc-advanced">
              <summary>{i18n.t("synth.ui.advanced")}</summary>
              <div class="synth-param-row">
                {CatalogRange(`${prefix}.granular.loop_start`)}
                {CatalogRange(`${prefix}.granular.loop_end`)}
                {CatalogRange(`${prefix}.granular.window_param`)}
                {CatalogRange(`${prefix}.granular.window_skew`)}
                {CatalogSelect(`${prefix}.granular.channel_mode`)}
                {CatalogSelect(`${prefix}.granular.pitch_mode`)}
                {CatalogSelect(`${prefix}.granular.read_mode`)}
                {CatalogRange(`${prefix}.granular.random_offset`)}
                {CatalogRange(`${prefix}.granular.random_length`)}
                {CatalogRange(`${prefix}.granular.random_pitch`)}
                {CatalogRange(`${prefix}.granular.random_direction`)}
                {CatalogRange(`${prefix}.granular.random_pan`)}
                {CatalogRange(`${prefix}.granular.random_gain`)}
              </div>
            </details>
          </div>
        </Show>

        <Show when={waveform() === 6}>
          <div class="synth-osc-mode-panel" data-osc-mode="spectral">
            <div class="synth-osc-asset-bar" classList={{ missing: !specFile() }} data-param={`${prefix}.spectral.sample`}>
              <button type="button" onClick={() => void browseOscSample(slot, "spectral")}>
                {i18n.t("synth.ui.loadSample")}
              </button>
              <span class="synth-osc-asset-name" classList={{ empty: !specFile() }} {...specTip}>
                {specFile()?.split(/[\\/]/).pop() ?? i18n.t("synth.ui.noSampleLoaded")}
              </span>
              <Show when={specFile()}>
                <button
                  type="button"
                  class="synth-osc-asset-clear"
                  aria-label={i18n.t("synth.ui.clearSample")}
                  onClick={() => void clearOscSample(slot, "spectral")}
                >×</button>
              </Show>
            </div>
            <div class="synth-param-row">
              {CatalogRange(`${prefix}.spectral.position`)}
              {CatalogRange(`${prefix}.spectral.scan_rate`)}
              {CatalogRange(`${prefix}.spectral.root_note`)}
              {CatalogSelect(`${prefix}.spectral.warp`)}
              {CatalogRange(`${prefix}.spectral.morph`)}
              {CatalogRange(`${prefix}.spectral.warp_var`)}
              {CatalogRange(`${prefix}.spectral.bend`)}
              {CatalogRange(`${prefix}.spectral.filter_mix`)}
              {CatalogRange(`${prefix}.spectral.low_hz`)}
              {CatalogRange(`${prefix}.spectral.high_hz`)}
              {CatalogToggle(`${prefix}.spectral.pitch_track`)}
            </div>
            <details class="synth-osc-advanced">
              <summary>{i18n.t("synth.ui.advanced")}</summary>
              <div class="synth-param-row">
                {CatalogRange(`${prefix}.spectral.loop_start`)}
                {CatalogRange(`${prefix}.spectral.loop_end`)}
                {CatalogToggle(`${prefix}.spectral.ping_pong`)}
                {CatalogSelect(`${prefix}.spectral.warp2`)}
                {CatalogRange(`${prefix}.spectral.morph2`)}
                {CatalogRange(`${prefix}.spectral.warp2_var`)}
                {CatalogRange(`${prefix}.spectral.phase_lock`)}
                {CatalogToggle(`${prefix}.spectral.transients`)}
                {CatalogToggle(`${prefix}.spectral.band_smooth`)}
              </div>
            </details>
          </div>
        </Show>
      </>
    );
  };

  const amp = () => ({
    attack: value("amp.attack", 0.008), decay: value("amp.decay", 0.16),
    sustain: value("amp.sustain", 0.72), release: value("amp.release", 0.28), curve: value("amp.curve", 0),
  });
  const filterEnv = () => ({
    attack: value("filter_env.attack", 0.01), decay: value("filter_env.decay", 0.2),
    sustain: value("filter_env.sustain", 0), release: value("filter_env.release", 0.25), curve: value("filter_env.curve", 0),
  });

  return (
    <section
      ref={attachLearnCapture}
      class="synth-workbench"
      classList={{
        expanded: expanded(),
        "synth-write-armed": writeArmed(),
        "synth-learn-armed": learnArmed(),
      }}
      aria-label={i18n.t("synth.ui.controls")}
      onContextMenu={(event) => {
        const key = automationKeyFrom(event.target);
        if (!key) return;
        openAutomationMenu(event, key, automationValueFrom(event, key));
      }}
      onPointerDown={rememberTouchedParam}
      onPointerMove={trackAutomationAffordance}
      onPointerLeave={() => setAffordance(null)}
    >
      <header class="synth-workbench-header">
        <div class="synth-brand-block">
          <span class="synth-brand-mark">OS</span>
          <strong>OpenSynth</strong>
        </div>
        <div class="synth-patch-browser">
          <button
            ref={(el) => { patchField = el; }}
            class="synth-patch-field"
            data-patch-trigger
            aria-label={i18n.t("synth.patchField")}
            aria-haspopup="dialog"
            aria-expanded={browserOpen()}
            disabled={busy()}
            onClick={() => (browserOpen() ? closeBrowser() : openBrowser())}
            {...useTooltip(() => i18n.t("synth.patchFieldTooltip"))}
          >
            <span class="synth-patch-name">{props.preset.name}</span>
            <Show when={props.preset.patch}>
              {(origin) => <span class="synth-patch-origin">{origin()}</span>}
            </Show>
            <span class="synth-patch-caret" aria-hidden="true">▾</span>
          </button>
          <button
            class="synth-load-button"
            ref={(element) => { importTrigger = element; }}
            aria-label={i18n.t("synth.loadExternal")}
            disabled={busy()}
            onClick={() => void importPreset()}
            {...useTooltip(() => i18n.t("synth.loadExternal"))}
          >
            {i18n.t(importing() ? "synth.ui.loading" : "synth.ui.load").toUpperCase()}
          </button>
          <button
            class="synth-randomize-button"
            aria-label={i18n.t("synth.ui.randomize")}
            disabled={busy()}
            onClick={() => void randomizePatch()}
            {...useTooltip(() => i18n.t("synth.ui.randomizeHint"))}
          >
            <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"
              fill="none" stroke="currentColor" stroke-width="1.2">
              <rect x="2.4" y="2.4" width="11.2" height="11.2" rx="2.2" />
              <circle cx="5.7" cy="5.7" r="0.85" fill="currentColor" stroke="none" />
              <circle cx="10.3" cy="5.7" r="0.85" fill="currentColor" stroke="none" />
              <circle cx="8" cy="8" r="0.85" fill="currentColor" stroke="none" />
              <circle cx="5.7" cy="10.3" r="0.85" fill="currentColor" stroke="none" />
              <circle cx="10.3" cy="10.3" r="0.85" fill="currentColor" stroke="none" />
            </svg>
          </button>
          <div class="synth-patch-actions">
            <button
              ref={(el) => { patchMenuTrigger = el; }}
              class="synth-patch-menu-button"
              aria-label={i18n.t("synth.ui.actions")}
              aria-haspopup="menu"
              aria-expanded={menuOpen()}
              aria-controls={menuOpen() ? patchMenuId : undefined}
              onClick={() => (menuOpen() ? closeMenu() : openMenu())}
              onKeyDown={(event) => {
                if (menuOpen()) return;
                if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Enter" || event.key === " ") {
                  event.preventDefault();
                  event.stopPropagation();
                  openMenu();
                }
              }}
            >
              ⋯
            </button>
          </div>
          <Show when={menuOpen()}>
            <Portal>
              <div
                ref={(el) => { patchMenuElement = el; }}
                id={patchMenuId}
                class="synth-patch-menu"
                role="menu"
                aria-label={i18n.t("synth.ui.actions")}
                aria-activedescendant={`${patchMenuId}-item-${menuActive()}`}
                tabIndex={-1}
                data-placement={menuPlacement()?.side ?? "below"}
                style={{
                  left: `${menuPlacement()?.x ?? -9999}px`,
                  top: `${menuPlacement()?.y ?? -9999}px`,
                  visibility: menuPlacement() ? "visible" : "hidden",
                }}
              >
                <For each={PATCH_ACTIONS}>
                  {(action, index) => (
                    <button
                      type="button"
                      role="menuitem"
                      id={`${patchMenuId}-item-${index()}`}
                      data-action={action.id}
                      class="synth-patch-menu-item"
                      classList={{ active: menuActive() === index() }}
                      tabIndex={-1}
                      onMouseEnter={() => setMenuActive(index())}
                      onClick={() => runMenuAction(index())}
                    >
                      {i18n.t(action.labelKey)}
                    </button>
                  )}
                </For>
              </div>
            </Portal>
          </Show>
          <Show when={dialog()}>
            <PatchActionDialog
              title={dialogTitle()}
              initial={dialogInitial()}
              confirmLabel={dialogConfirmLabel()}
              onConfirm={confirmDialog}
              onClose={() => {
                setDialog(null);
                patchMenuTrigger?.focus({ preventScroll: true });
              }}
            />
          </Show>
          <Show when={importReview()} keyed>
            {(review) => (
              <PatchActionDialog
                title={i18n.t("synth.import.review")}
                confirmLabel={i18n.t("synth.import.replace")}
                onConfirm={review.confirm}
                onClose={() => {
                  setImportReview(null);
                  importTrigger?.focus({ preventScroll: true });
                }}
              >
                <p class="synth-import-summary">
                  {i18n.t("synth.import.replacement", {
                    file: review.imported.label,
                    preset: ownerName,
                  })}
                </p>
                <ul class="synth-import-findings" tabIndex={0} aria-label={i18n.t("synth.import.findings")}>
                  <For each={review.imported.diagnostics.warnings}>
                    {(warning) => (
                      <li>
                        <strong>
                          {[
                            i18n.t(`synth.import.kind.${warning.kind}`),
                            i18n.t(`synth.import.activity.${warning.activity}`),
                            i18n.t(`synth.import.scope.${warning.scope}`),
                          ].join(" · ")}
                        </strong>
                        <div>{warning.count === 1 ? warning.message
                          : i18n.t("synth.import.repeated", { message: warning.message, count: warning.count })}</div>
                      </li>
                    )}
                  </For>
                </ul>
                <Show when={review.imported.diagnostics.omitted}>
                  <p class="synth-import-summary">
                    {i18n.t("synth.import.omitted", { count: review.imported.diagnostics.omitted })}
                  </p>
                </Show>
              </PatchActionDialog>
            )}
          </Show>
        </div>
        <Show when={props.libraryWarnings().length > 0}>
          <p class="synth-library-warning selectable" role="status">
            {i18n.t("synth.ui.libraryWarnings", { message: props.libraryWarnings().join(" · ") })}
          </p>
        </Show>
        <Show when={browserOpen()}>
          <FactoryPatchBrowser
            anchor={() => patchField}
            current={props.preset.patch ?? ""}
            chosen={chosenPatch}
            abA={props.preset.name}
            patches={patchRows()}
            auditioning={props.auditioning}
            auditionStatus={props.auditionStatus}
            auditionPaused={props.auditionPaused}
            loading={busy}
            ab={props.abPair}
            abBusy={props.abBusy}
            abError={props.abError}
            onCompare={comparePatch}
            onSwitchAb={() => { void props.switchAb?.(); }}
            onLoad={(name, patch) => { const info = patch ?? findPatch(name); if (info) void loadPatch(info); }}
            onAudition={auditionPatch}
            onStopAudition={() => void props.stopAudition()}
            onClose={closeBrowser}
          />
        </Show>
        <nav class="synth-view-tabs" aria-label={i18n.t("synth.ui.views")}>
          <For each={["sound", "mod", "fx", "voice"] as View[]}>
            {(tab) => <button classList={{ active: view() === tab }} onClick={() => { releaseAudition(); setView(tab); }}>{i18n.t(`synth.ui.${tab}`).toUpperCase()}</button>}
          </For>
        </nav>
        <button class="synth-expand-button" aria-label={i18n.t(expanded() ? "synth.ui.collapseLabel" : "synth.ui.expandLabel")} onClick={() => { releaseAudition(); setExpanded(!expanded()); }}>
          {i18n.t(expanded() ? "synth.ui.compact" : "synth.ui.expand").toUpperCase()}
        </button>
      </header>

      <div class="synth-performance-toolbar">
        <Show when={!store.authored()}>
        <div class="synth-automation-bar">
          <button
            type="button"
            class="synth-write-arm"
            aria-label={i18n.t("synth.automation.writeArm")}
            aria-pressed={writeArmed()}
            title={i18n.t("automation.write.armHint")}
            onClick={() => toggleAutomationWriteArm()}
          >W</button>
          <span class="synth-automation-mode">
            {writeArmed() ? i18n.t("synth.automation.writeArmed") : ""}
          </span>
          <Show when={automatedTargets().length > 0}>
            <div class="synth-automation-targets" aria-label={i18n.t("synth.automation.lanes")}>
              <For each={automatedTargets()}>
                {(lane) => <span class="synth-automation-target" title={lane.label}>{lane.label}</span>}
              </For>
            </div>
          </Show>
        </div>

        <ControlLinkEditor />
        </Show>

        <Show when={expanded()}>
        <div class="synth-learn-bar" data-learn-ui>
          <button
            type="button"
            class="synth-learn-toggle"
            aria-pressed={learnArmed()}
            onClick={() => {
              setLearnArmed((armed) => !armed);
              setLearnMessage(null);
            }}
            {...useTooltip(() => i18n.t("synth.learn.modeHint"))}
          >{i18n.t("synth.learn.mode")}</button>
          <Dropdown
            class="synth-learn-target"
            label={i18n.t("synth.learn.target")}
            hideLabel
            value={learnMacro()}
            options={Array.from({ length: 8 }, (_, index) => ({
              value: index + 1,
              label: i18n.t("synth.learn.macroOption", { n: index + 1 }),
            }))}
            onSelect={(next) => {
              setLearnMacro(next);
              setLearnMessage(null);
            }}
            triggerProps={useTooltip(() => i18n.t("synth.learn.targetHint"))}
          />
          <span class="synth-learn-status" role="status" aria-live="polite">{learnStatusText()}</span>
        </div>
        </Show>
      </div>

      <Show when={expanded() && hoveredDestination() !== null && !(view() === "mod" && modPage() === "matrix")}>
        <div class="synth-mod-preview" aria-hidden="true" inert>
          <ModRouteGraph
            routes={activeRoutes().filter((route) => route.destination === hoveredDestination())}
            selected={null}
            highlight={hoveredDestination()}
            onSelect={() => {}}
            onAdd={() => {}}
          />
        </div>
      </Show>

      <Show when={patchIssue()}>
        {issue => <p class="synth-patch-error selectable" role="alert">{i18n.t(issue().key, { message: issue().message })}</p>}
      </Show>

      <Show when={expanded()} fallback={
        <div class="synth-compact-strip">
          <SynthWaveDisplay preset={props.preset} drafts={drafts()} oscillator={0}
            waveform={value("osc.a.waveform", 1)} label={i18n.t("synth.ui.oscillator", { osc: "A" })} />
          <div><b>{synthOptionLabel(WAVEFORMS[Math.round(value("osc.a.waveform", 1))] ?? WAVEFORMS[0])}</b><small>{i18n.t("synth.ui.oscillator", { osc: "A" })}</small></div>
          <div><b>{Math.round(value("filter.cutoff", 12000))} Hz</b><small>{i18n.t("synth.ui.filter")}</small></div>
          <div><b>{Math.round(value("osc.a.detune", 7))} ct</b><small>{i18n.t("synth.ui.detune")}</small></div>
        </div>
      }>
        <Show when={view() === "sound"}>
          <nav class="synth-subtabs" aria-label={i18n.t("synth.ui.soundPages")}>
            <For each={[
              { id: "osc", labelKey: "synth.ui.oscTab" },
              { id: "filter", labelKey: "synth.ui.filter" },
              { id: "amp", labelKey: "synth.ui.ampTab" },
            ] as { id: SoundPage; labelKey: I18nKey }[]}>
              {(page) => (
                <button aria-pressed={soundPage() === page.id} onClick={() => setSoundPage(page.id)}>{i18n.t(page.labelKey).toUpperCase()}</button>
              )}
            </For>
            <button class="synth-subtab-link" aria-label={i18n.t("synth.openModView")} onClick={() => { releaseAudition(); setView("mod"); }} {...useTooltip(() => i18n.t("synth.openModView"))}>{i18n.t("synth.ui.mod").toUpperCase()} ↗</button>
            <span class="synth-subtab-readout">{i18n.t("synth.ui.soundPage", { page: i18n.t(soundPage() === "osc" ? "synth.ui.oscTab" : soundPage() === "amp" ? "synth.ui.ampTab" : "synth.ui.filter") }).toUpperCase()}</span>
          </nav>

          <div class="synth-sound-page" data-page={soundPage()}>
            <Show when={soundPage() === "osc"}>
              <div class="synth-osc-grid">
                <article class="synth-osc-module" data-osc="a" data-active={value("osc.a.level", 0.78) > 0.0001 ? "on" : "off"}>
                  <header>
                    <span><i class="synth-osc-led" aria-hidden="true" />{i18n.t("synth.ui.oscillator", { osc: "A" })}</span>
                    <i>{synthOptionLabel(WAVEFORMS[Math.round(value("osc.a.waveform", 1))] ?? WAVEFORMS[0])}</i>
                  </header>
                  <div class="synth-osc-top">
                    <SynthWaveDisplay preset={props.preset} drafts={drafts()} oscillator={0}
                      waveform={value("osc.a.waveform", 1)} label={i18n.t("synth.ui.oscillator", { osc: "A" })} />
                    <Select name="osc.a.waveform" label={paramLabel("osc.a.waveform")} options={WAVEFORMS} fallback={1} />
                    <ValueSelect name="unison.voices" label={paramLabel("unison.voices")} options={UNISON_VOICES} fallback={2} />
                  </div>
                  <div class="synth-osc-controls">
                    <div class="synth-param-row">
                      {Range({ name: "osc.a.level", label: paramLabel("osc.a.level") })}
                      {CatalogRange("osc.a.semitones")}
                      {Range({ name: "osc.a.detune", label: paramLabel("osc.a.detune") })}
                      {CatalogRange("osc.a.pan")}
                      <Show when={Math.round(value("osc.a.waveform", 1)) < 5}>
                        {Range({ name: "osc.a.pulse_width", label: paramLabel("osc.a.pulse_width") })}
                        {Range({ name: "osc.a.wavetable_position", label: paramLabel("osc.a.wavetable_position") })}
                        <Select name="osc.a.warp_mode" label={paramLabel("osc.a.warp_mode")} options={WARP_MODES} fallback={0} compact={true} />
                        {Range({ name: "osc.a.warp_amount", label: paramLabel("osc.a.warp_amount") })}
                      </Show>
                    </div>
                    <Show when={Math.round(value("osc.a.waveform", 1)) < 5}>
                      <div class="synth-param-row">
                        {CatalogRange("osc.a.warp_var")}
                        {CatalogSelect("osc.a.warp2_mode")}
                        {CatalogRange("osc.a.warp2_amount")}
                        {CatalogRange("osc.a.warp2_var")}
                        <Show when={Math.round(value("osc.a.waveform", 1)) === 4}>
                          {CatalogToggle("osc.a.pitch_track")}
                        </Show>
                      </div>
                    </Show>
                  </div>
                  {OscModeExtras("a", () => Math.round(value("osc.a.waveform", 1)))}
                </article>
                <article class="synth-osc-module" data-osc="b" data-active={value("osc.b.level", 0) > 0.0001 ? "on" : "off"}>
                  <header>
                    <span><i class="synth-osc-led" aria-hidden="true" />{i18n.t("synth.ui.oscillator", { osc: "B" })}</span>
                    <i>{synthOptionLabel(WAVEFORMS[Math.round(value("osc.b.waveform", 2))] ?? WAVEFORMS[0])}</i>
                  </header>
                  <div class="synth-osc-top">
                    <SynthWaveDisplay preset={props.preset} drafts={drafts()} oscillator={1}
                      waveform={value("osc.b.waveform", 2)} label={i18n.t("synth.ui.oscillator", { osc: "B" })} />
                    <Select name="osc.b.waveform" label={paramLabel("osc.b.waveform")} options={WAVEFORMS} fallback={2} />
                    <ValueSelect name="osc.b.unison" label={paramLabel("osc.b.unison")} options={UNISON_VOICES} fallback={1} />
                  </div>
                  <div class="synth-osc-controls">
                    <div class="synth-param-row">
                      {Range({ name: "osc.b.level", label: paramLabel("osc.b.level") })}
                      {Range({ name: "osc.b.semitones", label: paramLabel("osc.b.semitones") })}
                      {Range({ name: "osc.b.detune", label: paramLabel("osc.b.detune") })}
                      {Range({ name: "osc.b.width", label: paramLabel("osc.b.width") })}
                      {Range({ name: "osc.b.pan", label: paramLabel("osc.b.pan") })}
                      <Show when={Math.round(value("osc.b.waveform", 2)) < 5}>
                        {Range({ name: "osc.b.pulse_width", label: paramLabel("osc.b.pulse_width") })}
                        {Range({ name: "osc.b.wavetable_position", label: paramLabel("osc.b.wavetable_position") })}
                        <Select name="osc.b.warp_mode" label={paramLabel("osc.b.warp_mode")} options={WARP_MODES} fallback={0} compact={true} />
                        {Range({ name: "osc.b.warp_amount", label: paramLabel("osc.b.warp_amount") })}
                      </Show>
                    </div>
                    <Show when={Math.round(value("osc.b.waveform", 2)) < 5}>
                      <div class="synth-param-row">
                        {CatalogRange("osc.b.warp_var")}
                        {CatalogSelect("osc.b.warp2_mode")}
                        {CatalogRange("osc.b.warp2_amount")}
                        {CatalogRange("osc.b.warp2_var")}
                        <Show when={Math.round(value("osc.b.waveform", 2)) === 4}>
                          {CatalogToggle("osc.b.pitch_track")}
                        </Show>
                      </div>
                    </Show>
                  </div>
                  {OscModeExtras("b", () => Math.round(value("osc.b.waveform", 2)))}
                </article>
                <article class="synth-osc-module" data-osc="c" data-active={value("osc.c.level", 0) > 0.0001 ? "on" : "off"}>
                  <header>
                    <span><i class="synth-osc-led" aria-hidden="true" />{i18n.t("synth.ui.oscillator", { osc: "C" })}</span>
                    <i>{synthOptionLabel(WAVEFORMS[Math.round(value("osc.c.waveform", 0))] ?? WAVEFORMS[0])}</i>
                  </header>
                  <div class="synth-osc-top">
                    <SynthWaveDisplay preset={props.preset} drafts={drafts()} oscillator={2}
                      waveform={value("osc.c.waveform", 0)} label={i18n.t("synth.ui.oscillator", { osc: "C" })} />
                    <Select name="osc.c.waveform" label={paramLabel("osc.c.waveform")} options={WAVEFORMS} fallback={0} />
                    <ValueSelect name="osc.c.unison" label={paramLabel("osc.c.unison")} options={UNISON_VOICES} fallback={1} />
                  </div>
                  <div class="synth-osc-controls">
                    <div class="synth-param-row">
                      {Range({ name: "osc.c.level", label: paramLabel("osc.c.level") })}
                      {Range({ name: "osc.c.semitones", label: paramLabel("osc.c.semitones") })}
                      {Range({ name: "osc.c.detune", label: paramLabel("osc.c.detune") })}
                      {Range({ name: "osc.c.width", label: paramLabel("osc.c.width") })}
                      {Range({ name: "osc.c.pan", label: paramLabel("osc.c.pan") })}
                      <Show when={Math.round(value("osc.c.waveform", 0)) < 5}>
                        {Range({ name: "osc.c.pulse_width", label: paramLabel("osc.c.pulse_width") })}
                        {Range({ name: "osc.c.wavetable_position", label: paramLabel("osc.c.wavetable_position") })}
                        <Select name="osc.c.warp_mode" label={paramLabel("osc.c.warp_mode")} options={WARP_MODES} fallback={0} compact={true} />
                        {Range({ name: "osc.c.warp_amount", label: paramLabel("osc.c.warp_amount") })}
                      </Show>
                    </div>
                    <Show when={Math.round(value("osc.c.waveform", 0)) < 5}>
                      <div class="synth-param-row">
                        {CatalogRange("osc.c.warp_var")}
                        {CatalogSelect("osc.c.warp2_mode")}
                        {CatalogRange("osc.c.warp2_amount")}
                        {CatalogRange("osc.c.warp2_var")}
                        <Show when={Math.round(value("osc.c.waveform", 0)) === 4}>
                          {CatalogToggle("osc.c.pitch_track")}
                        </Show>
                      </div>
                    </Show>
                  </div>
                  {OscModeExtras("c", () => Math.round(value("osc.c.waveform", 0)))}
                </article>
              </div>
              <div class="synth-sample-strip">
                <div class="synth-file-control">
                  <button onClick={() => void browseWavetable()}>{i18n.t("synth.ui.loadWavetable").toUpperCase()}</button>
                  <span {...useTooltip(() => oscWavetableFile("a") ?? i18n.t("synth.ui.internalWavetable"))}>
                    {oscWavetableFile("a")?.split(/[\\/]/).pop() ?? i18n.t("synth.ui.internalBank")}
                  </span>
                  <Show when={oscWavetableFile("a")}>
                    <button aria-label={i18n.t("synth.ui.clearWavetable")} onClick={() => void clearOscWavetable("a")}>×</button>
                  </Show>
                </div>
                <div class="synth-file-control">
                  <button
                    aria-label={i18n.t("synth.loadExternal")}
                    onClick={() => void importPreset()}
                    {...useTooltip(() => i18n.t("synth.loadExternal"))}
                  >{i18n.t("synth.ui.importPreset").toUpperCase()}</button>
                  <span {...useTooltip(() => storedString(props.preset, "serum_file") ?? i18n.t("synth.ui.importedPreset"))}>
                    {storedString(props.preset, "serum_file")?.split(/[\\/]/).pop() ?? i18n.t("synth.ui.noImportedPreset")}
                  </span>
                  <Show when={storedString(props.preset, "serum_file")}>
                    <button aria-label={i18n.t("synth.ui.clearImported")} onClick={() => void setBatch([["serum_file", null]])}>×</button>
                  </Show>
                </div>
              </div>
            </Show>

            <Show when={soundPage() === "filter"}>
              <div class="synth-filter-grid">
                <article class="synth-filter-module">
                  <header><span>{i18n.t("synth.ui.multimodeFilter").toUpperCase()}</span></header>
                  <FilterDisplay cutoff={value("filter.cutoff", 12000)} resonance={value("filter.resonance", 0.15)} mode={Math.round(value("filter.mode", 0))} model={Math.round(value("filter.model", 0))} />
                  <div class="synth-compact-selects">
                    <Select name="filter.model" label={paramLabel("filter.model")} options={FILTER_MODELS} fallback={0} />
                    <Select name="filter.mode" label={paramLabel("filter.mode")} options={FILTER_MODES} fallback={0} />
                  </div>
                  <div class="synth-param-row">
                    {Range({ name: "filter.cutoff", label: paramLabel("filter.cutoff") })}
                    {Range({ name: "filter.resonance", label: paramLabel("filter.resonance") })}
                    {Range({ name: "filter.drive", label: paramLabel("filter.drive") })}
                    <Show when={filterModelHasVariation(Math.round(value("filter.model", 0)))}>
                      {CatalogRange("filter.variation")}
                    </Show>
                    {Range({ name: "filter.keytrack", label: paramLabel("filter.keytrack") })}
                    {CatalogRange("filter.wet")}
                    {CatalogRange("filter.level_out")}
                    {Range({ name: "filter.env.amount", label: paramLabel("filter.env.amount") })}
                  </div>
                </article>
                <article class="synth-filter-module" data-enabled={value("filter2.enabled", 0) >= 0.5 ? "on" : "off"}>
                  <header>
                    <span>{i18n.t("synth.ui.secondFilter").toUpperCase()}</span>
                    <i>{synthOptionLabel(FILTER_ROUTINGS[Math.round(value("filter.routing", 0))]?.[1] ?? "Serial")}</i>
                  </header>
                  <FilterDisplay cutoff={value("filter2.cutoff", 12000)} resonance={value("filter2.resonance", 0)} mode={Math.round(value("filter2.mode", 0))} model={Math.round(value("filter2.model", 0))} label={i18n.t("synth.ui.secondFilter")} />
                  <div class="synth-compact-selects">
                    <Select name="filter2.model" label={paramLabel("filter2.model")} options={FILTER_MODELS} fallback={0} />
                    <Select name="filter2.mode" label={paramLabel("filter2.mode")} options={FILTER_MODES} fallback={0} />
                    <ValueSelect name="filter.routing" label={paramLabel("filter.routing")} options={FILTER_ROUTINGS} fallback={0} />
                  </div>
                  <div class="synth-param-row">
                    {Range({ name: "filter2.cutoff", label: paramLabel("filter2.cutoff") })}
                    {Range({ name: "filter2.resonance", label: paramLabel("filter2.resonance") })}
                    {Range({ name: "filter2.drive", label: paramLabel("filter2.drive") })}
                    <Show when={filterModelHasVariation(Math.round(value("filter2.model", 0)))}>
                      {CatalogRange("filter2.variation")}
                    </Show>
                    {CatalogRange("filter2.wet")}
                    {CatalogRange("filter2.level_out")}
                    {Toggle({ name: "filter2.enabled", label: paramLabel("filter2.enabled"), fallback: 0 })}
                  </div>
                </article>
              </div>
            </Show>

            <Show when={soundPage() === "amp"}>
              <div class="synth-amp-grid">
                <article class="synth-amp-module">
                  <header><span>{i18n.t("synth.ui.sourceMix")}</span></header>
                  <div class="synth-source-meters" aria-hidden="true">
                    <For each={[
                      ["A", value("osc.a.level", 0.78)],
                      ["B", value("osc.b.level", 0)],
                      ["C", value("osc.c.level", 0)],
                      ["S", value("sub.level", 0)],
                      ["N", value("noise.level", 0)],
                    ] as const}>
                      {([tag, level]) => (
                        <div class="synth-source-meter-item">
                          <span class="synth-source-meter-tag">{tag}</span>
                          <span class="synth-source-meter"><i style={{ width: `${Math.max(0, Math.min(1, level)) * 100}%` }} /></span>
                        </div>
                      )}
                    </For>
                  </div>
                  <div class="synth-param-row">
                    {Range({ name: "sub.level", label: paramLabel("sub.level") })}
                    {CatalogSelect("sub.waveform")}
                    {CatalogRange("sub.semitones")}
                    {CatalogRange("sub.fine")}
                    {CatalogRange("sub.pan")}
                    {Range({ name: "noise.level", label: paramLabel("noise.level") })}
                    {CatalogRange("noise.color", i18n.t("synth.ui.noiseColor"))}
                    {CatalogRange("noise.pan")}
                    {Range({ name: "ring.level", label: paramLabel("ring.level") })}
                    {Range({ name: "output.gain", label: paramLabel("output.gain") })}
                  </div>
                </article>
                <article class="synth-amp-module">
                  <header><span>{i18n.t("synth.ui.ampEnv").toUpperCase()}</span></header>
                  <SynthEnvelopeEditor
                    {...amp()}
                    {...envelopeBounds("amp")}
                    label={i18n.t("synth.ui.amplitude")}
                    disabled={busy()}
                    {...envelopeHandlers("amp")}
                  />
                  <div class="synth-param-row">
                    {Range({ name: "amp.attack", label: paramLabel("amp.attack") })}
                    {Range({ name: "amp.decay", label: paramLabel("amp.decay") })}
                    {Range({ name: "amp.sustain", label: paramLabel("amp.sustain") })}
                    {Range({ name: "amp.release", label: paramLabel("amp.release") })}
                    {Range({ name: "amp.curve", label: paramLabel("amp.curve") })}
                  </div>
                </article>
                <article class="synth-amp-module">
                  <header><span>{i18n.t("synth.ui.filterEnv").toUpperCase()}</span></header>
                  <SynthEnvelopeEditor
                    {...filterEnv()}
                    {...envelopeBounds("filter_env")}
                    label={i18n.t("synth.ui.filter")}
                    disabled={busy()}
                    {...envelopeHandlers("filter_env")}
                  />
                  <div class="synth-param-row">
                    {Range({ name: "filter_env.attack", label: paramLabel("filter_env.attack") })}
                    {Range({ name: "filter_env.decay", label: paramLabel("filter_env.decay") })}
                    {Range({ name: "filter_env.sustain", label: paramLabel("filter_env.sustain") })}
                    {Range({ name: "filter_env.release", label: paramLabel("filter_env.release") })}
                    {Range({ name: "filter_env.curve", label: paramLabel("filter_env.curve") })}
                  </div>
                </article>
                <article class="synth-amp-module">
                  <header><span>LFO 1</span></header>
                  <SynthLfoCurveEditor
                    lfoIndex={1}
                    shapeType={effectiveLfoDisplay(1).shapeType}
                    xVals={effectiveLfoDisplay(1).xVals}
                    yVals={effectiveLfoDisplay(1).yVals}
                    curveVals={effectiveLfoDisplay(1).curveVals}
                    points={effectiveLfoDisplay(1).points}
                    label="LFO 1"
                    disabled={busy()}
                    compact={true}
                    onCommitShape={(shape) => commitLfoShape(1, shape)}
                  />
                  <div class="synth-param-row">
                    {Range({ name: "lfo.rate", label: paramLabel("lfo.rate") })}
                    {Range({ name: "lfo.phase", label: paramLabel("lfo.phase") })}
                    <Select
                      name="lfo.shape"
                      label={paramLabel("lfo.shape")}
                      options={LFO_SHAPES}
                      fallback={0}
                      compact={true}
                      valueOverride={() => effectiveLfoShapeType(1)}
                      onSelectOverride={(next, owner) => commitLfoShapeType(1, next, owner)}
                    />
                    <Select name="lfo.sync_div" label={paramLabel("lfo.sync_div")} options={LFO_DIVISIONS} fallback={22} compact={true} />
                  </div>
                  <div class="synth-param-row">
                    {Range({ name: "lfo.smooth", label: paramLabel("lfo.smooth") })}
                    {Range({ name: "lfo.rise", label: paramLabel("lfo.rise") })}
                    {Range({ name: "lfo.delay", label: paramLabel("lfo.delay") })}
                    {Range({ name: "lfo.pitch", label: paramLabel("lfo.pitch") })}
                  </div>
                  <div class="synth-toggle-row">
                    {Toggle({ name: "lfo.sync", label: paramLabel("lfo.sync"), fallback: 0 })}
                    {Toggle({ name: "lfo.retrigger", label: paramLabel("lfo.retrigger"), fallback: 0 })}
                    {Toggle({ name: "lfo.rate_x10", label: paramLabel("lfo.rate_x10"), fallback: 0 })}
                  </div>
                </article>
              </div>
            </Show>
          </div>

          <section class="synth-audition synth-audition-footer" aria-label={i18n.t("synth.ui.previewKeyboard")}>
            <header><span>{i18n.t("synth.ui.play").toUpperCase()}</span><small {...useTooltip(() => i18n.t("synth.dryAudition"))}>{i18n.t("synth.dryAudition")}</small></header>
            <div class="synth-keyboard">
              <For each={AUDITION_KEYS}>{([note, label]) => (
                <button
                  classList={{ black: label.includes("#"), active: activeNotes().has(note) }}
                  aria-label={i18n.t("synth.ui.previewNote", { note: label })}
                  aria-pressed={activeNotes().has(note)}
                  {...useTooltip(() => i18n.t("synth.ui.previewNote", { note: label }))}
                  onPointerDown={(event) => {
                    event.preventDefault();
                    event.currentTarget.setPointerCapture?.(event.pointerId);
                    startNote(note);
                  }}
                  onPointerUp={(event) => {
                    stopNote(note);
                    event.currentTarget.releasePointerCapture?.(event.pointerId);
                  }}
                  onPointerCancel={() => stopNote(note)}
                  onLostPointerCapture={() => stopNote(note)}
                  onBlur={() => stopNote(note)}
                  onKeyDown={(event) => {
                    if ((event.key === " " || event.key === "Enter") && !event.repeat) {
                      event.preventDefault();
                      startNote(note);
                    }
                  }}
                  onKeyUp={(event) => {
                    if (event.key === " " || event.key === "Enter") {
                      event.preventDefault();
                      stopNote(note);
                    }
                  }}
                ><span>{label}</span></button>
              )}</For>
            </div>
          </section>
        </Show>

        <Show when={view() === "mod"}>
          <nav class="synth-module-tabs" aria-label={i18n.t("synth.ui.modPages")}>
            <For each={["matrix", "routing", "macros", "steps", "envelopes", "lfos"] as const}>
              {(id) => <button aria-pressed={modPage() === id} onClick={() => setModPage(id)}>{i18n.t(`synth.ui.${id}`).toUpperCase()}</button>}
            </For>
          </nav>
          <div class="synth-mod-view" data-page={modPage()}>
            <div class="synth-direct-routing">
              <section>
                <header>{i18n.t("synth.ui.sources").toUpperCase()}</header>
                <div class="synth-routing-options">
                  <For each={MOD_SOURCES}>{(source, index) => (
                    <button
                      draggable
                      classList={{ active: armedSource() === index() }}
                      aria-label={i18n.t("synth.ui.armSource", { source: synthOptionLabel(source) })}
                      onClick={() => setArmedSource(armedSource() === index() ? null : index())}
                      onDragStart={(event) => {
                        event.dataTransfer?.setData("text/opencompose-mod-source", String(index()));
                        setArmedSource(index());
                      }}
                    >{synthOptionLabel(source)}</button>
                  )}</For>
                </div>
              </section>
              <span class="synth-route-arrow" aria-hidden="true">→</span>
              <section>
                <header>{i18n.t("synth.ui.targets").toUpperCase()}</header>
                <div class="synth-routing-options targets">
                  <For each={MOD_DESTINATIONS}>{(destination, index) => (
                    <button
                      aria-label={i18n.t("synth.ui.routeTo", { destination: synthOptionLabel(destination) })}
                      disabled={armedSource() === null}
                      onClick={() => armedSource() !== null && void assignRoute(armedSource()!, index())}
                      onDragOver={(event) => event.preventDefault()}
                      onDrop={(event) => {
                        event.preventDefault();
                        const raw = event.dataTransfer?.getData("text/opencompose-mod-source");
                        if (raw?.trim()) void assignRoute(Number(raw), index());
                      }}
                    >{synthOptionLabel(destination)}</button>
                  )}</For>
                </div>
              </section>
            </div>
            <Show when={routeError()}><p class="synth-route-error selectable" role="alert">{i18n.t("synth.matrixFull")}</p></Show>
            <div class="synth-macro-bank">
              <For each={[1, 2, 3, 4, 5, 6, 7, 8]}>{(macro) => (
                <div class="synth-macro">
                  {Range({ name: `macro.${macro}`, label: i18n.t("synth.learn.macroOption", { n: macro }) })}
                </div>
              )}</For>
            </div>
            <section class="synth-step-sequencer" aria-label={i18n.t("synth.ui.stepMod")}>
              <header>
                <div><b>{i18n.t("synth.ui.stepMod").toUpperCase()}</b></div>
                <div class="synth-step-options">
                  {Range({ name: "step.rate", label: paramLabel("step.rate") })}
                  {Toggle({ name: "step.sync", label: paramLabel("step.sync"), fallback: 1 })}
                  <Select name="step.division" label={paramLabel("step.division")} options={["1/16", "1/8", "1/4", "1/2", "1 bar", "2 bars"]} fallback={0} />
                  {Range({ name: "step.smoothing", label: paramLabel("step.smoothing") })}
                </div>
              </header>
              <div class="synth-step-grid">
                <For each={Array.from({ length: 16 }, (_, index) => index + 1)}>{(step) => {
                  const key = `step.${step}`;
                  const spec = specForConcreteKey(key)!;
                  const gesture = rangeGesture(key, () => value(key, spec.default));
                  return (<label
                    class="synth-step"
                    data-param={key}
                    data-automation-value={String(value(key, spec.default))}
                  >
                    <output>{formatParameterValue(value(key, spec.default), spec.step, spec.unit)}</output>
                    <input
                      aria-label={i18n.t("synth.ui.stepNumber", { n: step })}
                      aria-valuetext={formatParameterValue(value(key, spec.default), spec.step, spec.unit)}
                      type="range"
                      min={spec.min}
                      max={spec.max}
                      step={spec.step}
                      value={value(key, spec.default)}
                      disabled={busy()}
                      onPointerUp={focusRange}
                      onClick={focusRange}
                      onBlur={() => gesture.interrupt()}
                      onPointerDown={(event) => { if (!busy() && !learnArmed()) gesture.pointerDown(event); }}
                      onKeyDown={(event) => {
                        if (busy() || event.metaKey || event.ctrlKey || event.altKey) return;
                        const next = parameterKeyValue(spec, value(key, spec.default), event.key);
                        if (next === null) return;
                        event.preventDefault();
                        gesture.discrete(next);
                      }}
                      onInput={(event) => {
                        if (busy() || learnArmed()) return;
                        gesture.input(parameterValue(spec, Number(event.currentTarget.value)));
                      }}
                      onChange={(event) => {
                        if (busy() || learnArmed()) return;
                        gesture.change(parameterValue(spec, Number(event.currentTarget.value)));
                      }}
                      onPointerCancel={(event) => gesture.pointerCancel(event)}
                      onDblClick={(event) => resetRange(event, gesture, spec.default)}
                    />
                    <span>{String(step).padStart(2, "0")}</span>
                  </label>
                ); }}</For>
              </div>
            </section>
            <div class="synth-env-bank" aria-label={i18n.t("synth.ui.envEditors")}>
              <For each={[3, 4]}>{(env) => (
                <article class="synth-module-card synth-env-card" data-env={env} aria-label={i18n.t("synth.ui.env", { n: env })}>
                  <header><span>{i18n.t("synth.ui.modEnvelope").toUpperCase()}</span><i>{i18n.t("synth.ui.env", { n: env })}</i></header>
                  <SynthEnvelopeEditor
                    attack={value(`env${env}.attack`, 0.01)}
                    decay={value(`env${env}.decay`, 0.4)}
                    sustain={value(`env${env}.sustain`, 0.5)}
                    release={value(`env${env}.release`, 0.5)}
                    curve={value(`env${env}.curve`, 0)}
                    {...envelopeBounds(`env${env}`)}
                    label={`Env ${env}`}
                    disabled={busy()}
                    {...envelopeHandlers(`env${env}`)}
                  />
                  <div class="synth-mini-controls">
                    {Range({ name: `env${env}.attack`, label: paramLabel(`env${env}.attack`) })}
                    {Range({ name: `env${env}.decay`, label: paramLabel(`env${env}.decay`) })}
                    {Range({ name: `env${env}.sustain`, label: paramLabel(`env${env}.sustain`) })}
                    {Range({ name: `env${env}.release`, label: paramLabel(`env${env}.release`) })}
                    {Range({ name: `env${env}.curve`, label: paramLabel(`env${env}.curve`) })}
                  </div>
                </article>
              )}</For>
            </div>
            <div class="synth-lfo-bank" aria-label={i18n.t("synth.ui.lfoEditors")}>
              <section class="synth-lfo-picker">
                <header>{i18n.t("synth.ui.lfoBank").toUpperCase()}</header>
                <Dropdown
                  label={i18n.t("synth.ui.lfo")}
                  class="synth-select-control"
                  value={lfoIndex()}
                  options={Array.from({ length: LFO_COUNT }, (_, index) => ({ value: index + 1, label: `LFO ${index + 1}` }))}
                  onSelect={(next) => setLfoIndex(next)}
                />

              </section>
              <Show when={lfoIndex()} keyed>
                {(selected) => (
                  <article class="synth-module-card synth-lfo-card" aria-label={i18n.t("synth.ui.lfoEditor", { n: selected })}>
                    <header><i>{`LFO ${selected}`}</i></header>
                    <SynthLfoCurveEditor
                      lfoIndex={selected}
                      shapeType={effectiveLfoDisplay(selected).shapeType}
                      xVals={effectiveLfoDisplay(selected).xVals}
                      yVals={effectiveLfoDisplay(selected).yVals}
                      curveVals={effectiveLfoDisplay(selected).curveVals}
                      points={effectiveLfoDisplay(selected).points}
                      label={`LFO ${selected}`}
                      disabled={busy()}
                      onCommitShape={(shape) => commitLfoShape(selected, shape)}
                    />
                    <div class="synth-param-row">
                      {Range({ name: lfoParamName(selected, "rate"), label: paramLabel(lfoParamName(selected, "rate")) })}
                      {Range({ name: lfoParamName(selected, "phase"), label: paramLabel(lfoParamName(selected, "phase")) })}
                      {Range({ name: lfoParamName(selected, "smooth"), label: paramLabel(lfoParamName(selected, "smooth")) })}
                      {Range({ name: lfoParamName(selected, "rise"), label: paramLabel(lfoParamName(selected, "rise")) })}
                      {Range({ name: lfoParamName(selected, "delay"), label: paramLabel(lfoParamName(selected, "delay")) })}
                      <Show when={selected === 1}>
                        {Range({ name: "lfo.pitch", label: paramLabel("lfo.pitch") })}
                      </Show>
                      <Select
                        name={lfoParamName(selected, "shape")}
                        label={paramLabel(lfoParamName(selected, "shape"))}
                        options={LFO_SHAPES}
                        fallback={0}
                        compact={true}
                        valueOverride={() => effectiveLfoShapeType(selected)}
                        onSelectOverride={(next, owner) => commitLfoShapeType(selected, next, owner)}
                      />
                      <Select name={lfoParamName(selected, "sync_div")} label={paramLabel(lfoParamName(selected, "sync_div"))} options={LFO_DIVISIONS} fallback={22} compact={true} />
                    </div>
                    <div class="synth-toggle-row">
                      {Toggle({ name: lfoParamName(selected, "sync"), label: paramLabel(lfoParamName(selected, "sync")), fallback: 0 })}
                      {Toggle({ name: lfoParamName(selected, "retrigger"), label: paramLabel(lfoParamName(selected, "retrigger")), fallback: 0 })}
                      {Toggle({ name: lfoParamName(selected, "rate_x10"), label: paramLabel(lfoParamName(selected, "rate_x10")), fallback: 0 })}
                    </div>
                  </article>
                )}
              </Show>
            </div>
            <ModRouteGraph
              routes={activeRoutes()}
              selected={selectedRoute()}
              highlight={hoveredDestination()}
              onSelect={setSelectedRoute}
              onAdd={() => setModPage("routing")}
            />
            <Show when={selectedRoute()}>
              {(slot) => (
                <div class="synth-route-inspector" data-slot={slot()} aria-label={i18n.t("synth.routeInspector", { slot: slot() })} role="group">
                  <b>{String(slot()).padStart(2, "0")}</b>
                  <Select name={`mod.${slot()}.source`} label={i18n.t("synth.ui.routeSource", { slot: slot() })} options={MOD_SOURCES} fallback={0} />
                  <span class="synth-route-arrow" aria-hidden="true">→</span>
                  <Select name={`mod.${slot()}.destination`} label={i18n.t("synth.ui.routeDestination", { slot: slot() })} options={MOD_DESTINATIONS} fallback={0} />
                  {Range({ name: `mod.${slot()}.amount`, label: i18n.t("synth.ui.routeAmount", { slot: slot() }) })}
                  <button class="synth-route-remove" aria-label={i18n.t("synth.removeRoute", { slot: slot() })} onClick={() => void removeRoute(slot())}>×</button>
                  <div class="synth-route-attrs" role="group" aria-label={i18n.t("synth.attr.group", { slot: slot() })}>
                    {Toggle({
                      name: `mod.${slot()}.bipolar`,
                      label: i18n.t("synth.attr.bipolar"),
                      fallback: 0,
                      hint: () => i18n.t("synth.attr.bipolarHint"),
                    })}
                    {Range({ name: `mod.${slot()}.curve`, label: i18n.t("synth.attr.curve"), hint: () => i18n.t("synth.attr.curveHint") })}
                    {Range({ name: `mod.${slot()}.slew_up`, label: i18n.t("synth.attr.slewUp"), hint: () => i18n.t("synth.attr.slewHint") })}
                    {Range({ name: `mod.${slot()}.slew_down`, label: i18n.t("synth.attr.slewDown"), hint: () => i18n.t("synth.attr.slewHint") })}
                    {Select({
                      name: `mod.${slot()}.aux`,
                      label: i18n.t("synth.attr.aux"),
                      options: MOD_AUX,
                      fallback: 0,
                      hint: () => i18n.t("synth.attr.auxHint"),
                    })}
                    {Toggle({
                      name: `mod.${slot()}.aux_invert`,
                      label: i18n.t("synth.attr.auxInvert"),
                      fallback: 0,
                      disabled: () => Math.round(value(`mod.${slot()}.aux`, 0)) <= 0,
                      hint: () =>
                        Math.round(value(`mod.${slot()}.aux`, 0)) <= 0
                          ? i18n.t("synth.attr.auxInvertDisabled")
                          : i18n.t("synth.attr.auxInvertHint"),
                    })}
                    <Show when={PITCH_RANGE_DESTINATIONS.has(Math.round(value(`mod.${slot()}.destination`, 0)))}>
                      {Range({
                        name: `mod.${slot()}.pitch_range`,
                        label: i18n.t("synth.attr.pitchRange"),
                        hint: () => i18n.t("synth.attr.pitchRangeHint"),
                      })}
                      <span class="synth-route-depth" aria-label={i18n.t("synth.attr.pitchDepth")}>
                        {(() => {
                          const depth = value(`mod.${slot()}.amount`, 0) * value(`mod.${slot()}.pitch_range`, 12);
                          const sign = depth > 0 ? "+" : "";
                          return `${sign}${depth.toFixed(1)} st`;
                        })()}
                      </span>
                    </Show>
                  </div>
                </div>
              )}
            </Show>
            <div class="synth-slot-row">
            <details class="synth-slot-list">
              <summary>{i18n.t("synth.slotList")} <span class="synth-matrix-count">{`${usedRoutes()} / ${MATRIX_SLOTS}`}</span></summary>
            <div class="synth-matrix-toolbar">
              <div class="synth-matrix-pages">
                <button
                  aria-label={i18n.t("synth.ui.prevSlots")}
                  disabled={matrixPage() === 0}
                  onClick={() => setMatrixPage((page) => Math.max(0, page - 1))}
                >{i18n.t("synth.ui.prev").toUpperCase()}</button>
                <For each={Array.from({ length: MATRIX_PAGES }, (_, page) => page)}>{(page) => (
                  <button
                    aria-label={i18n.t("synth.ui.slotPage", { first: page * MATRIX_PAGE_SIZE + 1, last: (page + 1) * MATRIX_PAGE_SIZE })}
                    aria-pressed={matrixPage() === page}
                    onClick={() => setMatrixPage(page)}
                  >{`${String(page * MATRIX_PAGE_SIZE + 1).padStart(2, "0")}–${(page + 1) * MATRIX_PAGE_SIZE}`}</button>
                )}</For>
                <button
                  aria-label={i18n.t("synth.ui.nextSlots")}
                  disabled={matrixPage() === MATRIX_PAGES - 1}
                  onClick={() => setMatrixPage((page) => Math.min(MATRIX_PAGES - 1, page + 1))}
                >{i18n.t("synth.ui.next").toUpperCase()}</button>
              </div>
              <span class="synth-matrix-count">{i18n.t("synth.ui.slots", { first: matrixPage() * MATRIX_PAGE_SIZE + 1, last: (matrixPage() + 1) * MATRIX_PAGE_SIZE, total: MATRIX_SLOTS })}</span>
              <span class="synth-matrix-count">{i18n.t("synth.ui.routes", { used: usedRoutes(), total: MATRIX_SLOTS })}</span>
            </div>
            <div class="synth-matrix" role="table" aria-label={i18n.t("synth.ui.modMatrix")}>
              <div class="synth-matrix-header" role="row"><span>{i18n.t("synth.ui.slot").toUpperCase()}</span><span>{i18n.t("synth.ui.source").toUpperCase()}</span><span>{i18n.t("synth.ui.destination").toUpperCase()}</span><span>{i18n.t("synth.ui.amount").toUpperCase()}</span></div>
              <For each={matrixSlots()}>{(slot) => (
                <div class="synth-matrix-row" role="row" data-slot={slot} onClick={() => setSelectedRoute(slot)}>
                  <b>{String(slot).padStart(2, "0")}</b>
                  <Select name={`mod.${slot}.source`} label={i18n.t("synth.ui.routeSource", { slot })} options={MOD_SOURCES} fallback={0} />
                  <Select name={`mod.${slot}.destination`} label={i18n.t("synth.ui.routeDestination", { slot })} options={MOD_DESTINATIONS} fallback={0} />
                  {Range({ name: `mod.${slot}.amount`, label: i18n.t("synth.ui.routeAmount", { slot }) })}
                </div>
              )}</For>
            </div>
            </details>
            <button class="synth-route-add" onClick={() => setModPage("routing")} aria-label={i18n.t("synth.addRoute")}>+ {i18n.t("synth.addRoute")}</button>
            </div>
          </div>
        </Show>

        <Show when={view() === "fx"}>
          <div class="synth-fx-view">
            <SynthFxEditor
              preset={props.preset}
              resolvedRack={resolvedFxRack()}
              rackState={fxRackState()}
              setParams={async (params, replaceSynth) => {
                const error = await setBatch(params, replaceSynth);
                setPatchError(error ?? "");
                return error;
              }}
              onError={(message, key) => setPatchError(message, key)}
            />
            <SynthFxModEditor
              preset={props.preset}
              modules={effectiveFxModules()}
              setParams={async (params, replaceSynth) => {
                const error = await setBatch(params, replaceSynth);
                setPatchError(error ?? "");
                return error;
              }}
            />
            <div class="synth-view-intro"><b>{i18n.t("synth.ui.presetInserts")}</b></div>
            <EffectsRack
              target={`preset:${props.preset.name}`}
              effects={props.authoredEffects ?? props.preset.effects}
              inheritedEffects={props.authoredEffects
                ? props.preset.effects.slice(0, props.preset.effects.length - props.authoredEffects.length)
                : undefined}
              label={i18n.t("synth.ui.effectChain")}
            />
          </div>
        </Show>

        <Show when={view() === "voice"}>
          <div class="synth-voice-view">
            <div class="synth-voice-readout">
              <strong>{value("voice.polyphony", 16)}</strong>
              <span>{i18n.t("synth.ui.voicePolyphony").toUpperCase()}</span>
              <small>
                {value("voice.mono", 0) >= 0.5 ? paramLabel("voice.mono") : i18n.t("synth.ui.polyMode")}
                {" · "}
                {["1×", "2×", "4×"][Math.round(value("quality.oversampling", 1))] ?? "2×"}
              </small>
            </div>
            <div class="synth-voice-controls">
              <div class="synth-voice-options">
                {Toggle({ name: "voice.mono", label: paramLabel("voice.mono"), fallback: 0 })}
                {Toggle({ name: "voice.legato", label: paramLabel("voice.legato"), fallback: 1 })}
                <ValueSelect name="voice.polyphony" label={paramLabel("voice.polyphony")} options={[1, 2, 4, 8, 16, 24, 32].map(n => [n, i18n.t(n === 1 ? "synth.ui.voiceOne" : "synth.ui.voiceMany", { n })])} fallback={16} />
                <Select name="quality.oversampling" label={paramLabel("quality.oversampling")} options={["Eco · 1×", "Studio · 2×", "Ultra · 4×"]} fallback={1} />
                <ValueSelect name="unison.voices" label={paramLabel("unison.voices")} options={Array.from({ length: 16 }, (_, index) => [index + 1, i18n.t(index === 0 ? "synth.ui.unisonOne" : "synth.ui.unisonMany", { n: index + 1 })] as [number, string])} fallback={2} />
              </div>
              <div class="synth-param-row">
                {Range({ name: "voice.glide", label: paramLabel("voice.glide") })}
                {Range({ name: "osc.a.detune", label: paramLabel("osc.a.detune") })}
                {Range({ name: "unison.width", label: paramLabel("unison.width") })}
                {Range({ name: "osc.start_phase", label: paramLabel("osc.start_phase") })}
                {Range({ name: "osc.random_phase", label: paramLabel("osc.random_phase") })}
                {Range({ name: "tuning.reference_hz", label: paramLabel("tuning.reference_hz") })}
                {Range({ name: "tuning.transpose", label: paramLabel("tuning.transpose") })}
                {Range({ name: "tuning.fine", label: paramLabel("tuning.fine") })}
                {Range({ name: "filter.keytrack", label: paramLabel("filter.keytrack") })}
                {CatalogRange("voice.amp")}
                {Range({ name: "output.gain", label: paramLabel("output.gain") })}
              </div>
            </div>
          </div>
        </Show>
      </Show>

      <Show when={affordance()}>
        {(spot) => (
          <button
            type="button"
            class="synth-automate-affordance"
            aria-label={i18n.t("synth.automation.badge", { param: automationLabel(spot().key) })}
            style={{ left: `${spot().x}px`, top: `${spot().y}px` }}
            onPointerDown={(event) => event.stopPropagation()}
            onClick={(event) => {
              event.preventDefault();
              event.stopPropagation();
              const key = spot().key;
              const physical = automationValue(key);
              setAffordance(null);
              void automatePoint(key, physical);
            }}
          >A</button>
        )}
      </Show>
    </section>
  );
}
