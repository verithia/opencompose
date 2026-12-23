import { batch, createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { createStore, reconcile } from "solid-js/store";
import { editMixerNode, type AuthoredInsert, type MixerNode } from "../stores/api";
import { outputPortRequests, staleOutputMapping, useOutputPorts } from "../stores/clipOutputPorts";
import type { DraftReader } from "../stores/documentAdmission";
import { terminalEditing } from "../stores/externalProjectChanges";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { CLIP_CONTROLS } from "../data/clipControls.gen";
import { authoredMixerTopology, bindAuthoredMixerPorts, sameMixerInputs, type AuthoredMixerEdge, type AuthoredMixerNode, type UnplacedSidechain } from "../utils/authoredMixer";
import { level } from "../utils/clipInfo";
import { clipLevelDb, type Level } from "../utils/clipMusic";
import { authoredEffectToUiEffect } from "../utils/authoredAdapters";
import { BusGraph, type GraphModel } from "./BusGraph";
import { EffectsRack } from "./EffectsRack";
import { effectLabel } from "./effectIcons";
import { InsertAutomationControls } from "./InsertAutomationControls";
import { ParameterKnob } from "./ParameterKnob";
import { TextPromptDialog } from "./TextPromptDialog";

const t = i18n.t;
const name = (node: AuthoredMixerNode) => node.kind === "master" ? t("mixer.master") : node.name;
const channel = (node: AuthoredMixerNode) => node.kind === "output" ? `${node.name} · ${node.port}` : name(node);
const channelLabel = (node: AuthoredMixerNode) => node.owner ? channel(node) : t("mixer.unverifiedOutput", { output: channel(node) });

function sidechain(edge: AuthoredMixerEdge) {
  const destination = edge.route.destination;
  return destination !== "Master" && "Sidechain" in destination ? destination.Sidechain : undefined;
}

function detectorLabel(detector: NonNullable<ReturnType<typeof sidechain>>) {
  const effect = "Label" in detector.effect ? detector.effect.Label : t("mixer.effectSlot", { index: detector.effect.Position });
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

const blocked = (owner?: DraftReader) => terminalEditing() || store.documentLoadPending || store.documentDecisionActive()
  || !!store.dslDraft() || store.clipEditBlocked(owner);

/** Mixer refusals arrive as typed codes; the message text is never parsed. */
function issueText(reason: unknown) {
  const code = reason && typeof reason === "object" && "code" in reason ? reason.code : undefined;
  return t(code === "clip.level_range" ? "mixer.levelRange" : code === "clip.stale" ? "dsl.stale"
    : code === "clip.target" ? "mixer.streamChanged" : "mixer.editFailed");
}

function Fader(props: {
  label: string;
  gain?: Level;
  output?: boolean;
  capture: (owner?: DraftReader) => (db: number) => Promise<boolean>;
}) {
  return <div class="authored-mixer-fader">
    <ParameterKnob label={props.label} value={clipLevelDb(props.gain)} disabled={false} draftBlocked={blocked} center={0}
      range={props.output ? CLIP_CONTROLS.outputGainDb : CLIP_CONTROLS.sendLevelDb}
      format={db => db === clipLevelDb(props.gain) ? level(props.gain) : level(db === undefined ? undefined : { Db: db })}
      capture={owner => {
        const commit = props.capture(owner);
        return db => db === undefined ? undefined : commit(db);
      }} />
  </div>;
}

type MixerProject = Parameters<typeof authoredMixerTopology>[0];

function buildAuthoredGraph(project: MixerProject) {
  const requests = outputPortRequests();
  const topology = authoredMixerTopology(project, requests.add);
  return { topology, requests: requests.list() };
}

export function AuthoredMixerInserts() {
  const [mixer, setMixer] = createStore<{ nodes: AuthoredMixerNode[]; edges: AuthoredMixerEdge[]; unplaced: UnplacedSidechain[] }>({
    nodes: [], edges: [], unplaced: [] });
  const [graph, setGraph] = createStore<GraphModel>({ nodes: [], edges: [] });
  let observed: MixerProject | undefined;
  const authoredGraph = createMemo<ReturnType<typeof buildAuthoredGraph> | undefined>(previous => {
    const project = store.authored()?.project;
    const before = observed;
    observed = project;
    if (!project) return;
    return previous && before && sameMixerInputs(before, project) ? previous : buildAuthoredGraph(project);
  });
  const portFacts = useOutputPorts(() => authoredGraph()?.requests ?? []);
  createEffect(() => {
    const authored = authoredGraph();
    if (!authored) return;
    const number = portFacts.number();
    // Reconciliation updates the presentation in place. Keep snapshot data
    // independent of the editable graph and its inspector.
    const model = structuredClone(bindAuthoredMixerPorts(authored.topology, number));
    // Keep every source in the inspector. Only bus and master endpoints
    // participate in graph layout, even when a bus sends to a clip detector.
    const visible = model.nodes.filter(node => node.kind !== "output");
    const nodes = new Map(visible.map(node => [node.id, node]));
    const display: GraphModel = {
      nodes: visible.map(node => ({ id: node.id, kind: node.kind,
        label: name(node), effects: [],
        authoredEffects: node.effects.map(effect => typeof effect.device === "object" ? { ...effect.device } : effect.device),
        volumeDb: clipLevelDb(node.gain), mute: node.muted })),
      edges: model.edges.filter(edge => nodes.has(edge.from) && nodes.has(edge.to)).map(edge => {
        const detector = sidechain(edge);
        return { id: edge.id, from: edge.from, to: edge.to, kind: detector ? "sidechain" : "main",
          target: detector ? detectorLabel(detector) : routeLabel(edge),
          label: `${channel(nodes.get(edge.from)!)} → ${channelLabel(nodes.get(edge.to)!)} · ${routeLabel(edge)} · ${tapLabel(edge)}` };
      }),
    };
    batch(() => {
      setMixer(reconcile(model, { key: "id" }));
      setGraph(reconcile(display, { key: "id" }));
    });
  });

  const nodes = createMemo(() => new Map(mixer.nodes.map(node => [node.id, node])));
  const routing = createMemo(() => {
    const incoming = new Map<string, AuthoredMixerEdge[]>();
    const edges = new Map<string, AuthoredMixerEdge>();
    for (const edge of mixer.edges) {
      edges.set(edge.id, edge);
      const entries = incoming.get(edge.to);
      if (entries) entries.push(edge);
      else incoming.set(edge.to, [edge]);
    }
    return { incoming, edges };
  });
  const incoming = () => routing().incoming;
  const [picked, setPicked] = createSignal<{ generation: number; node: string; edge?: string }>();
  const pick = () => picked()?.generation === store.documentIdentity().generation ? picked() : undefined;
  const selected = () => {
    const target = pick();
    const edge = target?.edge && routing().edges.get(target.edge);
    return nodes().get((edge && edge.to) || target?.node || "master") ?? nodes().get("master");
  };
  const select = (node: string, edge?: string) => setPicked({
    generation: store.documentIdentity().generation, node,
    edge: edge ?? (nodes().get(node)?.owner ? undefined : incoming().get(node)?.[0]?.id),
  });

  function capture(owner: MixerNode, draft?: DraftReader, edge?: AuthoredMixerEdge) {
    const current = store.captureDocumentAuthority();
    const revision = store.documentRevision();
    const input = edge && { source: edge.source, index: edge.index };
    const endpoint = edge?.to;
    return async (db: number) => {
      if (!current() || blocked(draft) || (edge && routing().edges.get(edge.id)?.to !== endpoint)) return false;
      try {
        return await store.scopedEdit(revision, base => editMixerNode(base, { node: owner,
          change: input ? { kind: "input", ...input, db } : { kind: "gain", db } }), draft);
      } catch (error) {
        if (current()) {
          if (staleOutputMapping(error)) portFacts.invalidate();
          store.setError(issueText(error));
        }
        return false;
      }
    };
  }

  const [addingBus, setAddingBus] = createSignal(false);
  const effectTargetForNode = (node: AuthoredMixerNode): string | null => {
    if (node.kind === "master") return "master";
    if (node.kind === "bus") return `bus:${node.name}`;
    return null;
  };
  const uiEffectsForNode = (node: AuthoredMixerNode) =>
    node.effects.map(fx => authoredEffectToUiEffect(fx as Parameters<typeof authoredEffectToUiEffect>[0]));

  return <div class="mixer-panel authored-mixer">
    <Show when={addingBus()}>
      <TextPromptDialog
        title={t("mixer.newBusPrompt")}
        initial={`bus_${mixer.nodes.filter(n => n.kind === "bus").length + 1}`}
        onCancel={() => setAddingBus(false)}
        onConfirm={name => {
          setAddingBus(false);
          const trimmed = name.trim();
          if (trimmed) void store.manageClipBus({ kind: "create", name: trimmed });
        }}
      />
    </Show>
    <aside class="mixer-inspector">
      <section class="mixer-inserts" aria-label={t("mixer.channel")}>
        <div class="authored-mixer-header-row" style={{ display: "flex", gap: "6px", "align-items": "center" }}>
          <label style={{ flex: "1" }}>{t("mixer.channel")}
            <select class="effect-control-input-select" value={selected()?.id ?? "master"}
              onChange={event => select(event.currentTarget.value)}>
              <For each={mixer.nodes}>{node => <option value={node.id}>{channelLabel(node)}</option>}</For>
            </select>
          </label>
          <button type="button" class="toolbar-btn text-btn" disabled={blocked()}
            onClick={() => setAddingBus(true)}>{t("mixer.addBusShort")}</button>
        </div>
        <Show when={selected()} keyed>{node => <>
          <Show when={node.kind === "bus" && node.owner && node.owner.kind === "bus" ? node.owner.bus_id : undefined}>{busId =>
            <div class="authored-mixer-bus-actions" style={{ display: "flex", gap: "6px", "margin-top": "6px" }}>
              <button type="button" class="toolbar-btn text-btn" disabled={blocked()}
                aria-pressed={node.muted}
                onClick={() => void store.manageClipBus({ kind: "set_mute", bus_id: busId(), muted: !node.muted })}>
                {node.muted ? t("mixer.unmuteBus") : t("mixer.muteBusShort")}
              </button>
              <button type="button" class="toolbar-btn text-btn" disabled={blocked()}
                aria-label={t("mixer.deleteBusLabel", { name: node.name })}
                onClick={() => void store.manageClipBus({ kind: "delete", bus_id: busId() })}>
                {t("menu.mixer.deleteBus")}
              </button>
            </div>
          }</Show>
          <Show when={node.owner} fallback={<>
            <p role="status">{t("mixer.unverifiedOutputHelp")}</p>
            <Show when={node.canVerify && portFacts.canRefresh()}>
              <small>{t("routing.prepareOutputMapping")}</small>
              <button type="button" class="toolbar-btn text-btn" onClick={portFacts.refresh}>{t("routing.refreshOutputMapping")}</button>
            </Show>
          </>}>{owner =>
            <div class="authored-mixer-output">
              <h3>{t("mixer.outputLevel")}</h3>
              <Fader label={t("mixer.outputFader", { name: channel(node) })} gain={node.gain}
                output capture={draft => capture(owner(), draft)} />
            </div>
          }</Show>
          <Show when={node.kind !== "output" || incoming().has(node.id)}>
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
                    <Show when={node.owner} fallback={<output aria-label={t("mixer.authoredSendLevel")}>{level(edge.route.level)}</output>}>{owner =>
                      <Fader label={`${name(input())} · ${description()}`} gain={edge.route.level} capture={draft => capture(owner(), draft, edge)} />
                    }</Show>
                  </div>;
                }}
              </For>
            </section>
          </Show>
          <Show when={node.owner}><section class="authored-mixer-effects" aria-label={t("mixer.effectsChain")}>
            <h3>{t("mixer.effectsChain")}</h3>
            <Show when={effectTargetForNode(node)} fallback={
              <For each={node.effects} fallback={<p>{t("mixer.noEffects")}</p>}>{(effect, index) =>
                <Show when={effect.automation} fallback={<p>{effect.label ?? effectLabel(effect.device)}</p>}>
                  <details>
                    <summary>{effect.label ?? effectLabel(effect.device)} · {index() + 1}</summary>
                    <InsertAutomationControls plugin={typeof effect.device === "object" ? effect.device.Plugin : ""}
                      authored={effect.automation as AuthoredInsert} />
                  </details>
                </Show>}
              </For>
            }>{fxTarget => <>
              <EffectsRack target={fxTarget()} effects={uiEffectsForNode(node)} label={channel(node)} />
              <For each={node.effects}>{(effect, index) =>
                <Show when={effect.automation}>
                  <details>
                    <summary>{effect.label ?? effectLabel(effect.device)} · {index() + 1}</summary>
                    <InsertAutomationControls plugin={typeof effect.device === "object" ? effect.device.Plugin : ""}
                      authored={effect.automation as AuthoredInsert} />
                  </details>
                </Show>}
              </For>
            </>}</Show>
          </section></Show>
        </>}</Show>
        <Show when={mixer.unplaced.length}>
          <section class="authored-mixer-unplaced" aria-label={t("mixer.unplacedSidechains")}>
            <h3>{t("mixer.unplacedSidechains")}</h3>
            <For each={mixer.unplaced}>{entry => <p role="note">{t("mixer.unplacedSidechain", {
              source: channel(nodes().get(entry.from)!), clip: entry.clip })}</p>}</For>
          </section>
        </Show>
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
