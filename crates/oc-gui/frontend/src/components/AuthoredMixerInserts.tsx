import { createMemo, createSignal, For, Show } from "solid-js";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { isAutomationHostedInsert, type ClipEffect } from "../utils/clipMusic";
import { InsertAutomationControls } from "./InsertAutomationControls";

type MixerProject = {
  master?: { effects: ClipEffect[] } | null;
  buses: { id: number; name: string; effects?: ClipEffect[] }[];
};

function authoredInserts(effects: ClipEffect[] = []) {
  return effects.flatMap((effect, index) => effect.id != null && isAutomationHostedInsert(effect.device)
    ? [{ id: effect.id, label: effect.label, index, plugin: effect.device.Plugin }]
    : []);
}

export function AuthoredMixerInserts() {
  const [selected, setSelected] = createSignal("master");
  const channels = createMemo(() => {
    const project = store.authored()?.project as MixerProject | undefined;
    if (!project) return [];
    return [
      { id: "master", name: i18n.t("mixer.master"), inserts: authoredInserts(project.master?.effects) },
      ...project.buses.map(bus => ({
        id: String(bus.id),
        name: i18n.t("mixer.busOption", { name: bus.name }),
        inserts: authoredInserts(bus.effects),
      })),
    ];
  });
  const channel = () => channels().find(channel => channel.id === selected()) ?? channels()[0];

  return (
    <section class="preset-detail-section" style={{ height: "100%", "overflow-y": "auto" }}
      aria-label={i18n.t("mixer.effectsChain")}>
      <label>
        {i18n.t("mixer.channel")}
        <select value={channel()?.id ?? "master"} onChange={event => setSelected(event.currentTarget.value)}>
          <For each={channels()}>{entry => <option value={entry.id}>{entry.name}</option>}</For>
        </select>
      </label>
      <Show when={channel()} keyed>{owner =>
        <For each={owner.inserts} fallback={<p>{i18n.t("effects.noHostedInserts")}</p>}>{effect =>
          <details>
            <summary>{effect.label ?? effect.plugin} · {effect.index + 1}</summary>
            <InsertAutomationControls plugin={effect.plugin} authored={owner.id === "master"
              ? { kind: "master", effect_id: effect.id }
              : { kind: "bus", bus_id: Number(owner.id), effect_id: effect.id }} />
          </details>
        }</For>
      }</Show>
    </section>
  );
}
