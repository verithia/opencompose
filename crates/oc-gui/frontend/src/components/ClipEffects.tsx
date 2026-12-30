import { createEffect, createMemo, createSignal, For, on, Show } from "solid-js";
import { devicesCatalog, findDevice, findParam } from "../devices/catalog";
import type { DraftReader } from "../stores/documentAdmission";
import { i18n } from "../stores/i18n";
import { isSecondaryClick } from "../stores/gesture";
import type { ClipEditTarget, ClipScope, EffectAction, EffectSetting } from "../stores/projectApi";
import { port } from "../utils/clipInfo";
import { clipEffectName, isNamedPort, type ClipEffect, type Output, type Preset } from "../utils/clipMusic";
import { ParameterKnob } from "./ParameterKnob";
import { useContextMenuTrigger, type ContextMenuItem } from "./ContextMenu";

const t = i18n.t;
const attribute = (effect: ClipEffect, name: string) =>
  effect.attributes?.find(([key]) => key.SchemaPath?.join(".") === name)?.[1];

export function ClipEffects(props: {
  output: Output; preset?: Preset; fx: { chain: ClipEffect[]; namedGroups: boolean; unverified: boolean }; refreshPorts?: () => void; target: ClipEditTarget; fxScope: ClipScope; setFxScope: (scope: ClipScope) => void;
  disabled: (owner?: DraftReader) => boolean;
  capture: (scope: ClipEditTarget["scope"], owner?: DraftReader) => {
    available: () => boolean;
    apply: (action: EffectAction) => Promise<boolean>;
  };
}) {
  const scope = () => props.target.scope === "definition" ? "definition" : props.fxScope;
  const [copyAutomation, setCopyAutomation] = createSignal(false);
  const automationCopy = () => scope() === "occurrence" && copyAutomation() ? { copy_automation: true } : {};
  const preset = () => props.preset;
  createEffect(on([scope, () => props.target.placement_id, () => props.target.clip_id, () => props.output.instrument, () => preset()?.id],
    () => setCopyAutomation(false), { defer: true }));
  const selector = () => props.output.selector;
  const chain = () => props.fx.chain;
  const names = createMemo(() => chain().map(clipEffectName));
  const summary = createMemo(() => names().map((name, index) => attribute(chain()[index], "bypass")?.Bool
    ? name + " (" + t("effects.bypassed") + ")" : name).join(" → ") || t("effects.empty"));
  const needsMapping = () => isNamedPort(selector()) || props.fx.namedGroups;
  const unverified = () => props.fx.unverified;
  const canAppend = () => preset()?.id != null && !needsMapping();
  const editable = (effect: ClipEffect) => preset()?.id != null && effect.id != null && typeof effect.device === "string"
    && (!attribute(effect, "bypass") || typeof attribute(effect, "bypass")?.Bool === "boolean");
  const factor = (effect: ClipEffect) => {
    const gain = findDevice(devicesCatalog(), "gain");
    const value = attribute(effect, "factor");
    return effect.device === "Gain" && gain && (!value || typeof value.Number === "number") ? findParam(gain, "factor") : undefined;
  };
  const blocked = () => props.disabled();
  const appendOptions = createMemo(() => (["gain", "compression"] as const).flatMap(device => {
    const entry = findDevice(devicesCatalog(), device);
    if (!entry) return [];
    return [{ device, label: t("clipEditor.fxAppend", { name: entry.name }) +
      (device === "compression" ? " · " + t("effects.bypassed") : "") }];
  }));
  function captureAppend() {
    const expectedScope = scope();
    const automation = automationCopy();
    const presetId = preset()?.id;
    const commit = props.capture(expectedScope);
    const available = () => !blocked() && canAppend() && scope() === expectedScope &&
      preset()?.id === presetId && automation.copy_automation === automationCopy().copy_automation && commit.available();
    return {
      available,
      apply: (device: "gain" | "compression") => {
        if (presetId != null && available()) void commit.apply({ kind: "append_effect", preset_id: presetId, device, ...automation });
      },
    };
  }
  const { onKeyDown: appendMenuKey, onContextMenu: appendMenu } = useContextMenuTrigger(() => {
    if (!canAppend()) return;
    const options = appendOptions();
    if (!options.length) return;
    const { available, apply } = captureAppend();
    return {
      available, ariaLabel: t("plugin.addEffect"),
      items: () => options.map(({ device, label }) => ({ label, onSelect: () => apply(device) })),
    };
  });
  return <Show when={canAppend() || chain().some(editable)} fallback={<div class="cr-fx">{summary()}
    <Show when={unverified()}>
      <small role="status">{t("clipEditor.fxUnverifiedPort")}</small>
      <small>{t("routing.prepareOutputMapping")}</small>
      <Show when={props.refreshPorts}><button type="button" onClick={() => props.refreshPorts?.()}>
        {t("routing.refreshOutputMapping")}
      </button></Show>
    </Show>
    <Show when={preset()?.id != null && needsMapping()}><small>{t("clipEditor.fxNamedPort")}</small></Show>
  </div>}>
    <details class="cr-fx">
      <summary data-clip-fx="" data-context-menu-trigger={canAppend() ? "" : undefined}
        aria-keyshortcuts={canAppend() ? "Shift+F10 ContextMenu" : undefined}
        aria-label={canAppend() ? t("plugin.addEffect") : t("clip.info.effects")}
        title={summary()} onContextMenu={canAppend() ? appendMenu : undefined} onClick={event => {
          if (isSecondaryClick(event) || (blocked() && event.currentTarget.parentElement?.hasAttribute("open"))) event.preventDefault();
        }} on:keydown={event => {
          if (canAppend()) appendMenuKey(event);
          if (event.key !== "Enter" && event.key !== " ") return;
          event.stopPropagation();
          if (event.repeat || event.isComposing) event.preventDefault();
        }}><Show when={canAppend()}><b>{t("clipEditor.addFx")}</b></Show> <span>{summary()}</span></summary>
      <div class="cr-fx-owner">
        <strong>{preset()?.name} · {port(selector())}</strong>
        <Show when={props.target.scope !== "definition"} fallback={<small>{t("clipEditor.fxAll")}</small>}>
          <select aria-label={t("clipEditor.fxScope")} disabled={blocked()} value={scope()}
            onChange={event => props.setFxScope(event.currentTarget.value === "occurrence" ? "occurrence" : "linked")}>
            <option value="linked">{t("clipEditor.fxAll")}</option>
            <option value="occurrence">{t("clipEditor.single")}</option>
          </select>
        </Show>
        <Show when={scope() === "occurrence"}>
          <label><input type="checkbox" checked={copyAutomation()} disabled={blocked()}
            onChange={event => setCopyAutomation(event.currentTarget.checked)} />{t("clipEditor.fxCopyAutomation")}</label>
        </Show>
      </div>
      <For each={chain()}>{(effect, index) => {
        const name = () => names()[index()];
        const bypass = attribute(effect, "bypass")?.Bool ?? false;
        const capture = (owner?: DraftReader) => {
          const expectedScope = scope();
          const automation = automationCopy();
          const commit = props.capture(expectedScope, owner);
          const presetId = preset()!.id!;
          const sameScope = () => expectedScope === scope() && automation.copy_automation === automationCopy().copy_automation && !props.disabled(owner);
          return {
            available: () => sameScope() && commit.available(),
            apply: (setting: EffectSetting) => {
              if (!sameScope()) return false;
              return commit.apply({ kind: "effect", preset_id: presetId, effect_id: effect.id!, setting, ...automation });
            },
          };
        };
        const menu = useContextMenuTrigger(() => {
          if (blocked() || !editable(effect)) return;
          const { available, apply } = capture();
          const range = factor(effect);
          const items: ContextMenuItem[] = [{
            label: t("menu.effect.bypass"), checked: bypass, checkType: "checkbox",
            onSelect: () => { void apply({ kind: "bypass", value: !bypass }); },
          }];
          if (range) items.push({
            label: t("plugin.panel.reset"), hint: String(range.default),
            disabled: (attribute(effect, "factor")?.Number ?? range.default) === range.default,
            onSelect: () => { void apply({ kind: "factor", value: range.default }); },
          });
          return { ariaLabel: name(), available, items: () => items };
        });
        return <div class="cr-fx-slot" {...menu}>
          <span>{name()}</span>
          <Show when={editable(effect)}>
            <button type="button" disabled={blocked()} aria-pressed={bypass}
              aria-label={t("menu.effect.bypass") + " · " + name()} aria-keyshortcuts="Shift+F10 ContextMenu"
              onClick={event => { if (!isSecondaryClick(event)) void capture().apply({ kind: "bypass", value: !bypass }); }}>
              {bypass ? t("effects.bypassed") : t("menu.effect.bypass")}
            </button>
            <Show when={factor(effect)}>{range =>
              <div class="cr-level">
                <ParameterKnob label={t("clipEditor.fxFactor") + " · " + name()}
                  value={attribute(effect, "factor")?.Number ?? range().default} format={value => String(value)}
                  range={{ min: range().min, max: range().max, default: range().default, step: 0.01,
                    curve: "linear", accepts: { kind: "within", min: range().min, max: range().max } }}
                  disabled={false} draftBlocked={props.disabled} interruptOn={() => scope() + Boolean(automationCopy().copy_automation)}
                  capture={owner => {
                    const { apply } = capture(owner);
                    return value => value === undefined ? undefined : apply({ kind: "factor", value });
                  }} />
              </div>
            }</Show>
          </Show>
        </div>;
      }}</For>
      <Show when={canAppend()}>
        <div class="cr-fx-add"><For each={appendOptions()}>{option =>
          <button type="button" disabled={blocked()} onClick={() => captureAppend().apply(option.device)}>{option.label}</button>
        }</For></div>
      </Show>
      <small>{t(unverified() ? "clipEditor.fxUnverifiedPort" : canAppend() ? "clipEditor.fxSource" : "clipEditor.fxNamedPort")}</small>
    </details>
  </Show>;
}
