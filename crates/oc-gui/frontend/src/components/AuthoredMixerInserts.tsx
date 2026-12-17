import { batch, createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { createStore, reconcile } from "solid-js/store";
import { editMixerNode, type AuthoredInsert } from "../stores/api";
import { terminalEditing } from "../stores/externalProjectChanges";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { authoredMixerGraph, type AuthoredMixerEdge, type AuthoredMixerNode } from "../utils/authoredMixer";
import { level } from "../utils/clipInfo";
import { clipLevelDb, type Level } from "../utils/clipMusic";
import { createParameterGesture } from "../utils/parameterGesture";
import { BusGraph, type GraphModel } from "./BusGraph";
import { effectLabel } from "./effectIcons";
import { InsertAutomationControls } from "./InsertAutomationControls";
import { parameterKeyValue } from "./synth/numericRange";

const t = i18n.t;
const name = (node: AuthoredMixerNode) => node.kind === "master" ? t("mixer.master") : node.name;
const channel = (node: AuthoredMixerNode) => node.kind === "output" ? `${node.name} · ${node.port}` : name(node);

function sidechain(edge: AuthoredMixerEdge) {
  const destination = edge.route.destination;
  return destination !== "Master" && "Sidechain" in destination ? destination.Sidechain : undefined;
}

function detectorLabel(detector: NonNullable<ReturnType<typeof sidechain>>) {
  const effect = "Label" in detector.effect ? detector.effect.Label : `FX ${detector.effect.Position}`;
  return `${effect} · ${t("routing.sidechainPortNumber", { index: detector.input })}`;
}

function routeLabel(edge: AuthoredMixerEdge) {
  const detector = sidechain(edge);
  if (!detector) return edge.route.name ?? t("routing.kindMain");
  return `${t("routing.kindSidechain")} · ${detectorLabel(detector)}`;
}

function tapLabel(edge: AuthoredMixerEdge) {
  return t(edge.route.tap === "pre" ? "routing.pre" : edge.route.tap === "pre_fx" ? "clipEditor.preFx" : "routing.post");
}

const blocked = () => terminalEditing() || store.documentLoadPending || store.documentDecisionActive()
  || !!store.dslDraft() || store.clipEditBlocked();

function Fader(props: {
  label: string;
  gain?: Level;
  output?: boolean;
  capture: () => (db: number) => Promise<unknown>;
}) {
  const [draft, setDraft] = createSignal<number>();
  const range = () => ({ min: -60, max: props.output ? 24 : 12, step: 0.5, default: 0, curve: "linear" as const });
  const shown = () => Math.min(range().max, Math.max(range().min, draft() ?? clipLevelDb(props.gain)));
  const text = () => draft() != null ? level({ Db: draft()! }) : level(props.gain);
  const gesture = createParameterGesture({
    value: shown,
    draft: setDraft,
    clearDraft: () => setDraft(undefined),
    commit: () => {},
    captureCommit: () => {
      const commit = props.capture();
      const before = clipLevelDb(props.gain);
      return async db => {
        try { if (db !== before) await commit(db); }
        finally { setDraft(undefined); }
      };
    },
    surface: () => null,
    quarter: () => 0,
  });
  onCleanup(gesture.dispose);
  return <div class="authored-mixer-fader">
    <input type="range" aria-label={props.label} aria-valuetext={text()} disabled={blocked()}
      value={shown()} min={range().min} max={range().max} step={range().step}
      onPointerDown={gesture.pointerDown} onPointerCancel={gesture.pointerCancel}
      onInput={event => gesture.input(event.currentTarget.valueAsNumber)}
      onChange={event => gesture.change(event.currentTarget.valueAsNumber)}
      onKeyDown={event => {
        if (event.ctrlKey || event.metaKey || event.altKey) return;
        const next = parameterKeyValue(range(), shown(), event.key);
        if (next === null) return;
        event.preventDefault();
        event.stopPropagation();
        gesture.discrete(next);
      }} />
    <output>{text()}</output>
  </div>;
}

export function AuthoredMixerInserts() {
  const [mixer, setMixer] = createStore<{ nodes: AuthoredMixerNode[]; edges: AuthoredMixerEdge[] }>({ nodes: [], edges: [] });
  const [graph, setGraph] = createStore<GraphModel>({ nodes: [], edges: [] });
  createEffect(() => {
    const project = store.authored()?.project;
    if (!project) return;
    // Reconciliation updates the presentation in place. Keep snapshot data
    // independent of the editable graph and its inspector.
    const model = structuredClone(authoredMixerGraph(project));
    const nodes = new Map(model.nodes.map(node => [node.id, node]));
    const display: GraphModel = {
      nodes: model.nodes.map(node => ({ id: node.id, kind: node.kind,
        label: node.kind === "output" ? `${node.port} · ${node.name}` : name(node), effects: [],
        authoredEffects: node.effects.map(effect => typeof effect.device === "object" ? { ...effect.device } : effect.device),
        volumeDb: clipLevelDb(node.gain), mute: node.muted })),
      edges: model.edges.map(edge => {
        const detector = sidechain(edge);
        return { id: edge.id, from: edge.from, to: edge.to, kind: detector ? "sidechain" : "main",
          target: detector ? detectorLabel(detector) : routeLabel(edge),
          label: `${channel(nodes.get(edge.from)!)} → ${channel(nodes.get(edge.to)!)} · ${routeLabel(edge)} · ${tapLabel(edge)}` };
      }),
    };
    batch(() => {
      setMixer(reconcile(model, { key: "id" }));
      setGraph(reconcile(display, { key: "id" }));
    });
  });

  const nodes = createMemo(() => new Map(mixer.nodes.map(node => [node.id, node])));
  const incoming = createMemo(() => {
    const byNode = new Map<string, AuthoredMixerEdge[]>();
    for (const edge of mixer.edges) {
      const entries = byNode.get(edge.to);
      if (entries) entries.push(edge);
      else byNode.set(edge.to, [edge]);
    }
    return byNode;
  });
  const [picked, setPicked] = createSignal<{ generation: number; node: string; edge?: string }>();
  const pick = () => picked()?.generation === store.documentIdentity().generation ? picked() : undefined;
  const selected = () => nodes().get(pick()?.node ?? "master") ?? nodes().get("master");
  const select = (node: string, edge?: string) => setPicked({ generation: store.documentIdentity().generation, node, edge });

  function capture(node: AuthoredMixerNode, edge?: AuthoredMixerEdge) {
    const current = store.captureDocumentAuthority();
    const revision = store.documentRevision();
    const source = edge?.source ?? node.source;
    const index = edge?.index;
    const owner = node.owner;
    return async (db: number) => {
      if (!current() || blocked()) return;
      try {
        if (source?.kind === "instrument" && (index !== undefined || !owner)) {
          await store.editOutput(revision, { ...source.output, action: index === undefined
            ? { kind: "gain", db } : { kind: "level", index, db } });
        } else if (owner && index === undefined) {
          await store.scopedEdit(revision, base => editMixerNode(base, { node: owner, change: { kind: "gain", db } }));
        } else if (owner && index !== undefined && source && source.kind !== "instrument") {
          await store.scopedEdit(revision, base => editMixerNode(base, { node: owner,
            change: { kind: "input", source, index, db } }));
        }
      } catch (error) { if (current()) store.setError(String(error)); }
    };
  }

  return <div class="mixer-panel authored-mixer">
    <aside class="mixer-inspector">
      <section class="mixer-inserts" aria-label={t("mixer.channel")}>
        <label>{t("mixer.channel")}
          <select class="effect-control-input-select" value={selected()?.id ?? "master"}
            onChange={event => select(event.currentTarget.value)}>
            <For each={mixer.nodes}>{node => <option value={node.id}>{channel(node)}</option>}</For>
          </select>
        </label>
        <Show when={selected()} keyed>{node => <>
          <Show when={node.owner || node.source?.kind === "instrument"}>
            <div class="authored-mixer-output">
              <h3>{t("mixer.outputLevel")}</h3>
              <Fader label={t("mixer.outputFader", { name: channel(node) })} gain={node.gain}
                output capture={() => capture(node)} />
            </div>
          </Show>
          <Show when={node.owner}>
            <section class="authored-mixer-inputs" aria-label={t("mixer.incomingStreams")}>
              <h3>{t("mixer.incomingStreams")}</h3>
              <For each={incoming().get(node.id)} fallback={<p>{t("mixer.noIncomingStreams")}</p>}>
                {edge => {
                  const input = () => nodes().get(edge.from)!;
                  const description = () => [input().port, tapLabel(edge), routeLabel(edge),
                    edge.route.scope?.kind === "placement" ? edge.route.scope.name : undefined].filter(Boolean).join(" · ");
                  return <div class="authored-mixer-input" data-input={edge.id}
                    classList={{ selected: pick()?.edge === edge.id, sidechain: !!sidechain(edge) }}>
                    <strong>{name(input())}</strong>
                    <small>{description()}</small>
                    <Fader label={`${name(input())} · ${description()}`} gain={edge.route.level} capture={() => capture(node, edge)} />
                  </div>;
                }}
              </For>
            </section>
          </Show>
          <section class="authored-mixer-effects" aria-label={t("mixer.effectsChain")}>
            <h3>{t("mixer.effectsChain")}</h3>
            <For each={node.effects} fallback={<p>{t("mixer.noEffects")}</p>}>{(effect, index) =>
              <Show when={effect.automation} fallback={<p>{effect.label ?? effectLabel(effect.device)}</p>}>
                <details>
                  <summary>{effect.label ?? effectLabel(effect.device)} · {index() + 1}</summary>
                  <InsertAutomationControls plugin={typeof effect.device === "object" ? effect.device.Plugin : ""}
                    authored={effect.automation as AuthoredInsert} />
                </details>
              </Show>}
            </For>
          </section>
        </>}</Show>
      </section>
    </aside>
    <div class="mixer-routing-workspace">
      <div class="mixer-graph-area">
        <BusGraph model={graph} selectedNode={selected()?.id ?? null} selectedEdgeId={pick()?.edge ?? null}
          onSelectNode={select} onSelectEdge={edge => select(edge?.to ?? selected()?.id ?? "master", edge?.id)} />
      </div>
    </div>
  </div>;
}
