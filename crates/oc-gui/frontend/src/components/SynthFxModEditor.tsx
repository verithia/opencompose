import { For, Show, createMemo, createSignal } from "solid-js";
import type { ParamValue, PresetDef } from "../types/project";
import { Dropdown, type DropdownOption } from "./Dropdown";
import { useTooltip } from "./Tooltip";
import { SYNTH_CATALOG, enumOptions, fxModParamsForType } from "../data/synthCatalog";
import { synthOptionLabel } from "../utils/synthOptionLabel";
import { formatParameterValue } from "../utils/parameterUnits";
import { i18n } from "../stores/i18n";
import { effectLabel, readModules, type FxModule } from "./SynthFxEditor";

const FX_MOD_SLOTS = 64;
const MOD_SOURCES = enumOptions("modSource");
const FX_PARAM_LABELS = new Map(
  SYNTH_CATALOG.fxParamKinds.options.map((option) => [option.id, option.label]),
);

interface FxModRoute {
  slot: number;
  source: number;
  /** Zero-based index into the synth FX rack (`fxmod.N.fx_index`). */
  fxIndex: number;
  parameter: number;
  amount: number;
  bipolar: boolean;
}

function numericValue(value: ParamValue | undefined, fallback: number): number {
  if (!value) return fallback;
  if ("Bool" in value) return value.Bool ? 1 : 0;
  if ("Number" in value) return Number.isFinite(value.Number) ? value.Number : fallback;
  if ("Percentage" in value) return Number.isFinite(value.Percentage) ? value.Percentage / 100 : fallback;
  if ("String" in value) {
    const parsed = Number.parseFloat(value.String);
    return Number.isFinite(parsed) ? parsed : fallback;
  }
  return fallback;
}

/** Decode `fxmod.N.amount` using the catalog's linear [-1, 1] percentage domain. */
function amountValue(value: ParamValue | undefined, fallback: number): number {
  if (!value) return fallback;
  if ("Percentage" in value) {
    const pct = value.Percentage;
    if (Number.isFinite(pct) && pct >= 0 && pct <= 100) return -1 + (pct / 100) * 2;
    return fallback;
  }
  return numericValue(value, fallback);
}

function enumValue(
  value: ParamValue | undefined,
  options: readonly { value: number; label: string }[],
  fallback: number,
): number {
  if (!value) return fallback;
  if ("String" in value) {
    const parsed = Number.parseFloat(value.String);
    if (Number.isFinite(parsed)) return Math.round(parsed);
    const trimmed = value.String.trim().toLowerCase();
    const exact = options.find((option) => option.label.toLowerCase() === trimmed);
    if (exact) return exact.value;
    const normalize = (text: string) => text.trim().toLowerCase().replaceAll(/[\s_-]+/g, "");
    const needle = normalize(value.String);
    const fuzzy = options.find((option) => normalize(option.label) === needle);
    if (fuzzy) return fuzzy.value;
    return fallback;
  }
  return Math.round(numericValue(value, fallback));
}

const FX_PARAM_OPTIONS = SYNTH_CATALOG.fxParamKinds.options.map((option) => ({
  value: option.id,
  label: option.label,
}));

function readFxModRoutes(preset: PresetDef): FxModRoute[] {
  const slots = new Set<number>();
  const raw = new Map<string, ParamValue>();
  for (const [key, value] of preset.params) {
    const match = /^fxmod\.(\d+)\.(.+)$/.exec(key);
    if (!match) continue;
    const slot = Number(match[1]);
    const field = match[2];
    if (!Number.isInteger(slot) || slot < 1 || slot > FX_MOD_SLOTS) continue;
    slots.add(slot);
    raw.set(`fxmod.${slot}.${field}`, value);
  }
  return [...slots]
    .sort((left, right) => left - right)
    .map((slot) => ({
      slot,
      source: enumValue(raw.get(`fxmod.${slot}.source`), MOD_SOURCES, 0),
      fxIndex: Math.round(numericValue(raw.get(`fxmod.${slot}.fx_index`), 0)),
      parameter: enumValue(raw.get(`fxmod.${slot}.parameter`), FX_PARAM_OPTIONS, 0),
      amount: amountValue(raw.get(`fxmod.${slot}.amount`), 0),
      bipolar: numericValue(raw.get(`fxmod.${slot}.bipolar`), 0) >= 0.5,
    }));
}

function formatFxModAmount(amount: number): string {
  const sign = amount > 0 ? "+" : "";
  return `${sign}${formatParameterValue(amount, 0.01, "fraction")}`;
}

function amountFillPercent(amount: number): string {
  const ratio = Math.max(0, Math.min(1, (amount + 1) / 2));
  return `${Math.round(ratio * 1000) / 10}%`;
}

function fxParamOptionLabel(paramId: number): string {
  // Parameter id 5 is the Drive parameter, distinct from the Drive effect processor.
  if (paramId === 5) return i18n.t("synth.param.drive");
  const raw = FX_PARAM_LABELS.get(paramId);
  return raw ? synthOptionLabel(raw) : String(paramId);
}

export function SynthFxModEditor(props: {
  preset: PresetDef;
  setParams: (params: [string, string | null][], replaceSynth?: boolean) => Promise<string | null>;
  modules?: readonly FxModule[];
}) {
  const [drafts, setDrafts] = createSignal<Record<number, number>>({});
  const draftVersions = new Map<number, number>();
  const touchDraft = (slot: number) => {
    const next = (draftVersions.get(slot) ?? 0) + 1;
    draftVersions.set(slot, next);
    return next;
  };
  const modules = createMemo(() => props.modules ?? readModules(props.preset));
  const routes = createMemo(() => readFxModRoutes(props.preset));

  const routeSlots = createMemo(() => routes().map((route) => route.slot));
  const routesBySlot = createMemo(() => new Map(routes().map((route) => [route.slot, route])));

  const nextFreeSlot = createMemo(() => {
    const used = new Set(routes().map((route) => route.slot));
    for (let slot = 1; slot <= FX_MOD_SLOTS; slot += 1) {
      if (!used.has(slot)) return slot;
    }
    return null;
  });

  const canAdd = () => modules().length > 0 && nextFreeSlot() !== null;
  const addDisabledHint = () => {
    if (modules().length === 0) return i18n.t("synth.ui.fxModNeedEffect");
    if (nextFreeSlot() === null) return i18n.t("synth.ui.fxModFull");
    return null;
  };
  const addTooltip = useTooltip(addDisabledHint);

  const addRoute = async () => {
    const slot = nextFreeSlot();
    const first = modules()[0];
    if (slot === null || !first) return;
    const supported = fxModParamsForType(first.kind);
    const paramId = supported[0] ?? 0;
    await props.setParams([
      [`fxmod.${slot}.source`, "0"],
      [`fxmod.${slot}.fx_index`, "0"],
      [`fxmod.${slot}.parameter`, String(paramId)],
      [`fxmod.${slot}.amount`, "0.5"],
      [`fxmod.${slot}.bipolar`, "0"],
    ]);
  };

  const removeRoute = async (slot: number) => {
    await props.setParams([
      [`fxmod.${slot}.source`, null],
      [`fxmod.${slot}.fx_index`, null],
      [`fxmod.${slot}.parameter`, null],
      [`fxmod.${slot}.amount`, null],
      [`fxmod.${slot}.bipolar`, null],
    ]);
    setDrafts((current) => {
      if (!(slot in current)) return current;
      const copy = { ...current };
      delete copy[slot];
      return copy;
    });
  };

  const commitTargetFx = async (route: FxModRoute, nextFxIndex: number) => {
    const target = modules()[nextFxIndex];
    const updates: [string, string | null][] = [[`fxmod.${route.slot}.fx_index`, String(nextFxIndex)]];
    if (target) {
      const supported = fxModParamsForType(target.kind);
      if (supported.length > 0 && !supported.includes(route.parameter)) {
        updates.push([`fxmod.${route.slot}.parameter`, String(supported[0])]);
      }
    }
    await props.setParams(updates);
  };

  const commitAmount = async (slot: number, amount: number) => {
    const version = touchDraft(slot);
    await props.setParams([[`fxmod.${slot}.amount`, String(amount)]]);
    if (draftVersions.get(slot) !== version) return;
    setDrafts((current) => {
      if (!(slot in current)) return current;
      const copy = { ...current };
      delete copy[slot];
      return copy;
    });
  };

  const moduleOptions = (route: FxModRoute): DropdownOption<number>[] => {
    const list: DropdownOption<number>[] = modules().map((module: FxModule, position: number) => ({
      value: position,
      label: `${String(position + 1).padStart(2, "0")} · ${effectLabel(module.kind)}`,
    }));
    if (route.fxIndex < 0 || route.fxIndex >= modules().length) {
      list.push({
        value: route.fxIndex,
        label: i18n.t("synth.ui.fxModSlotMissing", {
          slot: String(route.fxIndex + 1).padStart(2, "0"),
        }),
      });
    }
    return list;
  };

  const parameterOptions = (route: FxModRoute): { options: DropdownOption<number>[]; invalid: boolean } => {
    const target = modules()[route.fxIndex];
    if (!target) {
      return {
        options: SYNTH_CATALOG.fxParamKinds.options.map((option) => ({
          value: option.id,
          label: synthOptionLabel(option.label),
        })),
        invalid: true,
      };
    }
    const supported = fxModParamsForType(target.kind);
    const list: DropdownOption<number>[] = supported.map((id) => ({
      value: id,
      label: fxParamOptionLabel(id),
    }));
    const invalid = !supported.includes(route.parameter);
    if (invalid) {
      list.unshift({
        value: route.parameter,
        label: i18n.t("synth.ui.fxModUnsupported", { param: fxParamOptionLabel(route.parameter) }),
      });
    }
    return { options: list, invalid };
  };

  return (
    <section class="synth-fxmod-panel" aria-label={i18n.t("synth.group.fxmod")}>
      <header class="synth-fxmod-header">
        <div class="synth-fxmod-title">
          <b>{i18n.t("synth.group.fxmod")}</b>
          <span class="synth-matrix-count">{`${routes().length} / ${FX_MOD_SLOTS}`}</span>
        </div>
        <button
          type="button"
          class="synth-fx-add-button"
          disabled={!canAdd()}
          onClick={() => void addRoute()}
          {...addTooltip}
        >
          {i18n.t("synth.ui.fxModAdd")}
        </button>
      </header>

      <Show
        when={routes().length > 0}
        fallback={<div class="synth-fx-empty">{i18n.t("synth.ui.fxModEmpty")}</div>}
      >
        <div class="synth-fxmod-list">
          <For each={routeSlots()}>
            {(slot) => {
              const route = () => routesBySlot().get(slot) ?? {
                slot,
                source: 0,
                fxIndex: 0,
                parameter: 0,
                amount: 0,
                bipolar: false,
              };
              const currentAmount = () => drafts()[slot] ?? route().amount;
              const paramMeta = () => parameterOptions(route());
              const missingTarget = () => route().fxIndex < 0 || route().fxIndex >= modules().length;
              return (
                <div
                  class="synth-fxmod-row"
                  classList={{ "is-warning": missingTarget() || paramMeta().invalid }}
                  data-fxmod-slot={slot}
                >
                  <b class="synth-fxmod-slot">{String(slot).padStart(2, "0")}</b>
                  <Dropdown
                    label={i18n.t("synth.ui.fxModSource", { slot })}
                    hideLabel
                    dataParam={`fxmod.${slot}.source`}
                    class="synth-fxmod-select synth-fxmod-source"
                    value={route().source}
                    options={MOD_SOURCES.map((option) => ({
                      value: option.value,
                      label: synthOptionLabel(option.label),
                    }))}
                    onSelect={(next) => void props.setParams([[`fxmod.${slot}.source`, String(next)]])}
                  />
                  <span class="synth-fxmod-arrow" aria-hidden="true">→</span>
                  <Dropdown
                    label={i18n.t("synth.ui.fxModTarget", { slot })}
                    hideLabel
                    dataParam={`fxmod.${slot}.fx_index`}
                    class="synth-fxmod-select synth-fxmod-target"
                    value={route().fxIndex}
                    options={moduleOptions(route())}
                    onSelect={(next) => void commitTargetFx(route(), next)}
                  />
                  <Dropdown
                    label={i18n.t("synth.ui.fxModParam", { slot })}
                    hideLabel
                    dataParam={`fxmod.${slot}.parameter`}
                    class="synth-fxmod-select synth-fxmod-param"
                    value={route().parameter}
                    options={paramMeta().options}
                    onSelect={(next) => void props.setParams([[`fxmod.${slot}.parameter`, String(next)]])}
                  />
                  <div class="synth-fxmod-amount" data-param={`fxmod.${slot}.amount`}>
                    <input
                      type="range"
                      aria-label={i18n.t("synth.ui.fxModAmount", { slot })}
                      min={-1}
                      max={1}
                      step={0.01}
                      value={currentAmount()}
                      style={{ "--slider-fill": amountFillPercent(currentAmount()) }}
                      onInput={(event) => {
                        const next = Number(event.currentTarget.value);
                        setDrafts((current) => ({ ...current, [slot]: next }));
                      }}
                      onChange={(event) => void commitAmount(slot, Number(event.currentTarget.value))}
                      onDblClick={() => void commitAmount(slot, 0)}
                    />
                    <output>{formatFxModAmount(currentAmount())}</output>
                  </div>
                  <label class="synth-fxmod-bipolar" data-param={`fxmod.${slot}.bipolar`}>
                    <input
                      type="checkbox"
                      aria-label={i18n.t("synth.ui.fxModBipolar", { slot })}
                      checked={route().bipolar}
                      onChange={(event) =>
                        void props.setParams([[`fxmod.${slot}.bipolar`, event.currentTarget.checked ? "1" : "0"]])
                      }
                    />
                    <span>{i18n.t("synth.attr.bipolar")}</span>
                  </label>
                  <button
                    type="button"
                    class="synth-route-remove"
                    aria-label={i18n.t("synth.ui.fxModRemove", { slot })}
                    onClick={() => void removeRoute(slot)}
                  >×</button>
                </div>
              );
            }}
          </For>
        </div>
      </Show>
    </section>
  );
}
