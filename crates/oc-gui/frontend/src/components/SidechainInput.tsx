import { createEffect, createSignal, For, Show, onCleanup } from "solid-js";
import { effectDeviceId } from "../devices/effectIds";
import { type DetectorInventory, effectSidechainPorts } from "../stores/api";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import type { Effect, InputRoute } from "../types/project";

/** Resolve the same effective key as the render graph. */
export function sidechainSource(effects: Effect[], routes: InputRoute[] | undefined, index: number) {
  const effect = effects[index];
  if (!effect) return undefined;
  const lane = (slot: Effect) => effectDeviceId(slot.effect_type) ?? "plugin";
  const type = lane(effect);
  const uniqueType = effects.filter(candidate => lane(candidate) === type).length === 1;
  return routes?.findLast(route => route.kind === "audio"
    && ((/^fx[0-9]+$/.test(route.target) && Number(route.target.slice(2)) === index + 1)
      || (effect.label && route.target === `fx(${effect.label})`)
      || (uniqueType && route.target.replaceAll("_", "-") === type)))?.source
    ?? effect.sidechain_source ?? undefined;
}

export function sidechainOwner(owner: string) {
  if (owner === "master") return store.project.master;
  if (owner.startsWith("bus:")) return store.project.buses.find(bus => bus.name === owner.slice(4));
  return store.project.tracks[Number(owner.slice(6))];
}

export function sidechainPort(effect: Effect | undefined): number {
  const value = effect?.params.filter(([name]) => name === "sidechain_input").at(-1)?.[1];
  return value && "Number" in value ? value.Number : 0;
}

export function SidechainInput(props: { owner: string; index: number; onEdit?: (revision: number) => void }) {
  const target = () => sidechainOwner(props.owner);
  const effect = () => target()?.effects[props.index];
  const hosted = () => typeof effect()?.effect_type === "object";
  const [inventory, setPorts] = createSignal<DetectorInventory | null>(null);
  const ports = () => inventory()?.labels ?? null;
  const [loading, setLoading] = createSignal(false);
  const [queryFailed, setQueryFailed] = createSignal(false);
  let request = 0;
  onCleanup(() => { request += 1; });
  createEffect(() => {
    effect()?.effect_type;
    props.owner;
    props.index;
    store.documentIdentity();
    store.projectRevision;
    request += 1;
    setPorts(null);
    setLoading(false);
    setQueryFailed(false);
  });
  async function readPorts() {
    const current = ++request;
    setLoading(true);
    setQueryFailed(false);
    try {
      const result = await effectSidechainPorts(props.owner, props.index);
      if (current === request) setPorts(result);
    } catch {
      if (current === request) setQueryFailed(true);
    } finally {
      if (current === request) setLoading(false);
    }
  }
  const activeSource = () => {
    const channel = target();
    return channel ? sidechainSource(channel.effects, channel.input_routes, props.index) ?? "" : "";
  };
  const choices = () => {
    const channel = target();
    const allowed = props.owner.startsWith("track:") ? store.project.tracks
      : [...store.project.tracks, ...store.project.buses];
    return allowed.filter(candidate => candidate !== channel);
  };
  async function edit(source: string | null, port?: number) {
    const onEdit = props.onEdit;
    const result = await store.setEffectSidechain(
      props.owner, props.index, source, store.projectRevision, port, inventory() ?? undefined,
    );
    if (result && source) onEdit?.(result.revision);
  }
  return <>
    <Show when={hosted() && ports() === null}>
      <button type="button" class="effect-control-input-select" disabled={loading()} onClick={() => void readPorts()}>
        {i18n.t(loading() ? "routing.readingSidechainPorts" : "routing.inspectSidechainPorts")}
      </button>
      <Show when={queryFailed()}><span role="alert">{i18n.t("routing.sidechainPortsFailed")}</span></Show>
    </Show>
    <Show when={hosted() && ports()?.length === 0}><span role="status">{i18n.t("routing.noSidechainPorts")}</span></Show>
    <Show when={!hosted() || Boolean(activeSource()) || (ports()?.length ?? 0) > 0}>
    <label class="effect-control-input">
      <span class="effect-control-input-label">{i18n.t("device.peq.sidechain")}</span>
      <select class="effect-control-input-select"
        aria-label={i18n.t("device.peq.sidechain")}
        ref={select => createEffect(() => {
          const source = activeSource();
          choices();
          select.value = source;
        })}
        onChange={event => {
          const select = event.currentTarget;
          const source = select.value;
          select.value = activeSource();
          const port = hosted() && source && inventory() ? sidechainPort(effect()) : undefined;
          void edit(source || null, port);
        }}>
        <option value="">{i18n.t("device.peq.sidechainOff")}</option>
        <For each={choices()}>{channel => <option value={channel.name}>{channel.name}</option>}</For>
      </select>
    </label>
    </Show>
    <Show when={(ports()?.length ?? 0) > 1}>
      <label class="effect-control-input">
        <span class="effect-control-input-label">{i18n.t("routing.sidechainPort")}</span>
        <select class="effect-control-input-select" aria-label={i18n.t("routing.sidechainPort")}
          ref={select => createEffect(() => {
            ports();
            select.value = String(sidechainPort(effect()));
          })}
          onChange={event => {
            const select = event.currentTarget;
            const port = Number(select.value);
            select.value = String(sidechainPort(effect()));
            void edit(activeSource() || null, port);
          }}>
          <For each={ports()}>{(name, index) =>
            <option value={index()}>{name || i18n.t("routing.sidechainPortNumber", { index: index() + 1 })}</option>
          }</For>
        </select>
      </label>
    </Show>
  </>;
}
