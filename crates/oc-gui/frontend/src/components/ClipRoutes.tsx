import { createEffect, createMemo, createSignal, createUniqueId, For, onCleanup, onMount, Show } from "solid-js";
import { Portal } from "solid-js/web";
import { staleOutputMapping } from "../stores/clipOutputPorts";
import { terminalEditing } from "../stores/externalProjectChanges";
import { i18n } from "../stores/i18n";
import { isSecondaryClick } from "../stores/gesture";
import { resolveBinding } from "../stores/keymap";
import { store } from "../stores/project";
import { hasNoteDraft, hasSampleDraft, useDocumentDraft, type DraftReader } from "../stores/documentAdmission";
import { clipDetectorPorts, type BusTarget, type ClipEditTarget, type ClipScope, type DetectorReceiver, type EffectAction, type OutputAction,
  type RouteOptions } from "../stores/projectApi";
import { destination, level, port, routes, type Sample } from "../utils/clipInfo";
import { clipLevelDb, effectiveOutputRoutes, isAutomationHostedInsert, portKey,
  type ClipEffect, type Level, type Mix, type Output, type Part, type Preset, type Send } from "../utils/clipMusic";
import { useDialogFocus } from "./dialogFocus";
import { dialogOpen, useTopmostEscape } from "./modalEscape";
import { InsertAutomationControls } from "./InsertAutomationControls";
import { CLIP_CONTROLS } from "../data/clipControls.gen";
import { ParameterKnob } from "./ParameterKnob";
import { ClipEffects } from "./ClipEffects";
import { useContextMenuTrigger, type ContextMenuItem } from "./ContextMenu";
import "./InstrumentPicker.css";
import "./ClipRoutes.css";

const t = i18n.t;
const pan = (value: number) => t("routing.pan") + " " + Number(value.toFixed(3));
const sendName = (send: Send) => [send.name, destination(send.destination),
  send.scope?.kind === "placement" && send.scope.name].filter(Boolean).join(" · ");
function sendDetails(send: Send) {
  const tap = t(send.tap === "pre" ? "routing.pre" : send.tap === "pre_fx" ? "clipEditor.preFx" : "routing.post");
  return [level(send.level), send.pan != null ? pan(send.pan) : "", tap].filter(Boolean).join(" · ");
}
function sendText(send: Send) {
  return sendName(send) + " · " + sendDetails(send);
}

type RouteProject = { buses: { id: number; name: string; mix?: Mix }[] };
type BusChoice = { name: string; bus?: string; context: string; to: BusTarget | { kind: "inspect_detector"; receiver: DetectorReceiver } };

export type ClipOutputActions = { output: Output; addSend: (opener: HTMLElement) => void; resetGain: () => void };

export function clipOutputMenuItems(output: { mix: Mix }, label: string, actions: Pick<ClipOutputActions, "addSend" | "resetGain">,
  opener: HTMLElement): ContextMenuItem[] {
  const db = CLIP_CONTROLS.outputGainDb.default;
  return [
    { label: t("plugin.panel.reset"), hint: level({ Db: db }), disabled: clipLevelDb(output.mix.gain) === db, onSelect: actions.resetGain },
    { label: t("mixer.addSendTarget", { name: label }), onSelect: () => actions.addSend(opener) },
  ];
}

type InstrumentProps = {
  target: ClipEditTarget; clipName: string; part: Part; output: Output; preset?: Preset; hostPlacement?: number; uses: number;
  fxScope: ClipScope; setFxScope: (scope: ClipScope) => void; fx: { chain: ClipEffect[]; namedGroups: boolean; unverified: boolean };
  refreshPorts?: () => void; invalidatePorts?: () => void;
  registerOutputActions?: (actions: ClipOutputActions) => () => void;
  sample?: undefined;
};
type SampleProps = {
  target: ClipEditTarget; clipName: string; sample: Sample; uses: number;
  part?: undefined; output?: undefined; preset?: undefined; hostPlacement?: undefined;
  fxScope?: undefined; setFxScope?: undefined; fx?: undefined;
  refreshPorts?: undefined; invalidatePorts?: undefined; registerOutputActions?: undefined;
};
type Props = InstrumentProps | SampleProps;

type Intent = ReturnType<typeof store.clockTarget> & { path: ReturnType<typeof store.filePath>; index?: number; target: ClipEditTarget };
const pending = store.clipMenuPending;

function ClipLevel(props: {
  label: string; level?: Level; scope: ClipEditTarget["scope"]; focus: string;
  draftBlocked: (owner?: DraftReader) => boolean;
  captureCommit: (owner?: DraftReader) => (db: number) => Promise<boolean>;
}) {
  return <div class="cr-level" data-clip-level={props.focus}>
    <ParameterKnob label={props.label} value={clipLevelDb(props.level)} disabled={false}
      draftBlocked={props.draftBlocked} center={0} range={props.focus === "gain" ? CLIP_CONTROLS.outputGainDb : CLIP_CONTROLS.sendLevelDb}
      format={db => db === clipLevelDb(props.level) ? level(props.level) : level(db === undefined ? undefined : { Db: db })}
      interruptOn={() => props.scope} capture={owner => {
        const commit = props.captureCommit(owner);
        return db => db === undefined ? undefined : commit(db);
      }} />
  </div>;
}

export function ClipRoutes(props: Props) {
  const source = store.authored()!;
  const { placement_id, clip_id } = props.target;
  const sample = props.sample;
  const output = props.output;
  const outputMix: Mix = sample ? (sample.mix ?? {}) : output!.mix;
  const part = props.part?.name;
  const current = effectiveOutputRoutes(outputMix);
  const outputKey = output ? portKey(output.selector) : undefined;
  const hostedInserts = () => !sample && output && (output.id != null || outputKey === "out1") && props.preset?.id != null
    ? props.fx.chain.flatMap((effect, slot) =>
      effect.id != null && isAutomationHostedInsert(effect.device)
        ? [{ id: effect.id, label: effect.label, plugin: effect.device.Plugin, slot }] : []) ?? []
    : [];
  const label = () => sample ? props.clipName : [props.clipName, part!, port(output!.selector)].join(" / ");
  const levelLabel = () => sample ? t("routing.level") + " · " + props.clipName : t("routing.level") + " · " + port(output!.selector);
  const routeTarget = () => sample ? {} : { instrument_id: output!.instrument, output_id: output!.id };
  const [intent, setIntent] = createSignal<Intent>();
  const [error, setError] = createSignal("");
  let mix!: HTMLDivElement;
  let live = true;
  onCleanup(() => { live = false; });
  const same = () => store.authored() === source && !store.dslDraft();
  const selected = () => store.selectedPlacementId() === (placement_id ?? null) &&
    (placement_id !== undefined || store.activeOpenedClip() === clip_id);
  const captureIntent = (): Intent => ({ ...store.clockTarget(), path: store.filePath(), target: props.target });
  const currentIntent = (target: Intent) => {
    const current = store.clockTarget();
    return same() && target.target.scope === props.target.scope && target.path === store.filePath() &&
      target.revision === current.revision && target.generation === current.generation &&
      target.document_start === current.document_start && target.content_epoch === current.content_epoch &&
      target.save_epoch === current.save_epoch;
  };
  const blocked = (owner?: DraftReader) => terminalEditing() || store.documentDecisionActive() || store.documentLoadPending || store.loading() ||
    !live || !same() || !selected() || store.clipEditBlocked(owner);
  const close = () => { setIntent(undefined); setError(""); };
  createEffect(() => {
    const target = intent();
    if (target && (hasNoteDraft() || hasSampleDraft() || !currentIntent(target))) close();
  });
  function open(opener?: HTMLElement, index?: number, target: Intent = captureIntent()) {
    if (blocked() || dialogOpen() || !currentIntent(target)) return;
    opener?.focus({ preventScroll: true });
    setError("");
    setIntent({ ...target, index });
  }
  const shortcut = createMemo(() => resolveBinding({ key: "b", shift: true, mod: false, alt: false }) ? undefined : "Shift+B");
  onMount(() => {
    const editor = mix.closest<HTMLElement>(".clip-editor")!;
    function key(event: KeyboardEvent) {
      if (event.defaultPrevented || event.isComposing || event.repeat || event.metaKey || event.ctrlKey ||
        event.altKey || !event.shiftKey || event.key.toLowerCase() !== "b" || !shortcut() || dialogOpen() || blocked()) return;
      if (!(event.target instanceof HTMLElement) || event.target.closest("input, textarea, select, [contenteditable]")) return;
      event.preventDefault();
      event.stopPropagation();
      open();
    }
    editor.addEventListener("keydown", key);
    onCleanup(() => editor.removeEventListener("keydown", key));
  });
  async function change(action: OutputAction, target: Intent = captureIntent(),
    editTarget = target.target, owner?: DraftReader) {
    if (blocked(owner)) return false;
    if (!currentIntent(target)) {
      if (owner) setError(t("dsl.stale"));
      return false;
    }
    const editor = mix.closest<HTMLElement>(".clip-editor");
    const { generation, revision, path } = target;
    const sourceLabel = label();
    setError("");
    try {
      const ok = await store.editOutput(revision, { ...editTarget, ...routeTarget(), action }, owner, part);
      if (!ok) {
        if (live && same()) setError(t("dsl.stale"));
        return false;
      }
      if (live) close();
      // Publication replaces the dialog and its opener. Restore focus only
      // when the operator is still in the same document, occurrence and port.
      if (!editor?.isConnected || store.filePath() !== path ||
        store.documentIdentity().generation !== generation || !selected()) return true;
      if (!sample && output) {
        const pick = store.selectedClipPart();
        if (!pick || pick.name !== part || pick.output !== portKey(output.selector)) return true;
      }
      const selector = action.kind === "retarget" ? '[data-route="' + action.index + '"]'
        : action.kind === "level" ? '[data-clip-level="' + action.index + '"] button'
        : action.kind === "gain" ? '[data-clip-level="gain"] button'
        : action.kind === "effect" || action.kind === "append_effect" ? "[data-clip-fx]" : "[data-add-route]";
      const opener = editor.querySelector<HTMLElement>(selector);
      if (action.kind === "effect" || action.kind === "append_effect") {
        const details = opener?.closest("details");
        if (details) details.open = true;
      }
      if (document.activeElement === document.body) {
        opener?.focus({ preventScroll: true });
        if (document.activeElement === document.body) editor.focus({ preventScroll: true });
      }
      return true;
    } catch (cause) {
      if (!same() || store.filePath() !== path || store.documentIdentity().generation !== generation) return false;
      const issue = cause as { code?: string; message?: string };
      if (staleOutputMapping(cause)) props.invalidatePorts?.();
      const message = issue?.code === "clip.duplicate" ? t("clipEditor.duplicateBus")
        : issue?.code === "clip.bus_name" ? t("clipEditor.busNameError")
        : issue?.code === "authored.output_facts" ? t("clipEditor.routeOutputFacts")
        : issue?.code === "clip.level_range" ? t("mixer.levelRange")
        : issue?.code === "clip.route_facts_stale" ? t("clipEditor.routeOptionsError") : issue?.message ?? String(cause);
      if (live) setError(message);
      else store.setError(sourceLabel + " · " + message);
      return false;
    }
  }
  function captureLevel(action: (db: number) => OutputAction, owner?: DraftReader) {
    const target = captureIntent();
    return (db: number) => change(action(db), target, target.target, owner);
  }
  function captureEffect(scope: ClipEditTarget["scope"], owner?: DraftReader) {
    const target = captureIntent();
    const editTarget = placement_id === undefined || scope === "definition" ? target.target
      : { clip_id, placement_id, scope };
    return {
      available: () => !blocked(owner) && currentIntent(target),
      apply: (action: EffectAction) => change(action, target, editTarget, owner),
    };
  }
  const levelBlocked = (owner?: DraftReader) => blocked(owner) || dialogOpen();
  function resetGain(target = captureIntent()) {
    if (!levelBlocked()) void change({ kind: "gain", db: CLIP_CONTROLS.outputGainDb.default }, target);
  }
  if (props.registerOutputActions && output) onCleanup(props.registerOutputActions({
    output, addSend: opener => open(opener), resetGain: () => resetGain(),
  }));

  function routeMenu(route?: { send: Send; index: () => number }) {
    return useContextMenuTrigger(() => {
      if (levelBlocked()) return;
      const target = captureIntent();
      const available = () => !levelBlocked() && currentIntent(target);
      if (!route) return { ariaLabel: label(), available, items: (opener: HTMLElement) =>
        clipOutputMenuItems({ mix: outputMix }, label(), { addSend: opener => open(opener, undefined, target),
          resetGain: () => resetGain(target) }, opener) };
      const index = route.index();
      const gain = route.send.level;
      const db = CLIP_CONTROLS.sendLevelDb.default;
      const reset = {
        label: t("plugin.panel.reset"),
        hint: level({ Db: db }),
        disabled: clipLevelDb(gain) === db,
        onSelect: () => {
          if (!available()) return;
          void change({ kind: "level", index, db }, target);
        },
      };
      return {
        ariaLabel: sendName(route.send), available,
        items: (opener: HTMLElement): ContextMenuItem[] => [
          {
            label: t("clipEditor.replaceSend", { name: sendName(route.send) }),
            disabled: route.send.scope?.kind === "placement",
            onSelect: () => open(opener, index, target),
          },
          reset,
          { type: "separator" },
          { label: t("mixer.removeSend", { target: sendName(route.send) }), danger: true, onSelect: () => {
            if (available()) void change({ kind: "remove", index }, target);
          } },
        ],
      };
    });
  }
  return <div ref={mix} class="ce-mix">
    <div class="cr-output-level" {...routeMenu()}>
      <strong>{t("routing.level")}</strong>
      <ClipLevel label={levelLabel()} level={outputMix.gain}
        focus="gain" scope={props.target.scope} draftBlocked={levelBlocked}
        captureCommit={owner => captureLevel(db => ({ kind: "gain", db }), owner)} />
    </div>
    <div class="cr-heading">
      <strong>{t("clipEditor.routes")}</strong>
      <button type="button" data-add-route="" aria-keyshortcuts={shortcut()} aria-label={t("mixer.addSendTarget", { name: label() })}
        title={[t("mixer.addSendTarget", { name: label() }), shortcut()].filter(Boolean).join(" · ")}
        disabled={blocked()} onClick={e => open(e.currentTarget)}>
        <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor"
          stroke-width="1.5" stroke-linecap="round"><path d="M8 3v10M3 8h10" /></svg>
      </button>
    </div>
    <Show when={hasNoteDraft()}><small role="status">{t("clipEditor.finishNote")}</small></Show>
    <For each={current} fallback={<div class="cr-disconnected">{t("clipEditor.disconnected")}</div>}>{(send, at) => {
      const name = () => sendName(send);
      const remove = () => t("mixer.removeSend", { target: name() });
      const fixed = send.scope?.kind === "placement";
      const compactName = () => !send.name && !fixed && send.destination !== "Master" && "Bus" in send.destination
        ? send.destination.Bus : name();
      // Numbered routes can share both a prefix and a port label. Keep
      // their last number group visible even when the port label is long.
      const numberStart = createMemo(() => {
        let start: number | undefined;
        for (const group of compactName().matchAll(/\p{Nd}+(?:[_.-]\p{Nd}+)*/gu)) start = group.index;
        return start;
      });
      return <div class="cr-send" {...routeMenu({ send, index: at })}>
        <div class="cr-route-target" title={sendText(send)} data-fixed={fixed || undefined}>
          <button type="button" data-route={at()} aria-label={t("routing.targetLabel") + " · " + name()}
            aria-description={sendText(send)} aria-keyshortcuts={fixed ? undefined : "Shift+F10 ContextMenu"}
            disabled={blocked() || fixed} onClick={event => {
              if (!isSecondaryClick(event)) open(event.currentTarget, at());
            }}>
            <span class="cr-route-name">{name()}</span>
            <span class="cr-route-compact" aria-hidden="true">
              <bdi>{compactName().slice(0, numberStart())}</bdi>
              <Show when={numberStart() !== undefined}>
                <bdi class="cr-route-suffix">{compactName().slice(numberStart())}</bdi>
              </Show>
            </span>
            <span class="cr-send-details"> · {sendDetails(send)}</span>
          </button>
        </div>
        <ClipLevel label={t("mixer.sendLevel", { target: name() })} level={send.level} focus={String(at())}
          scope={props.target.scope} draftBlocked={levelBlocked}
          captureCommit={owner => captureLevel(db => ({ kind: "level", index: at(), db }), owner)} />
        <button type="button" class="cr-remove" aria-label={remove()} title={remove()} disabled={blocked()}
          onClick={event => { if (!isSecondaryClick(event)) void change({ kind: "remove", index: at() }); }}>
          <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor"
            stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round">
            <path d="M2.5 4.5h11M6 4.5V2.8h4v1.7M4 4.5l.7 8.7h6.6l.7-8.7M7 7v4M9 7v4" />
          </svg>
        </button>
      </div>;
    }}</For>
    <div class="cr-extra">
      <Show when={outputMix.pan != null}><div>{pan(outputMix.pan!)}</div></Show>
      <Show when={!sample && output}>
        <strong>{t("clip.info.effects")}</strong>
        <ClipEffects output={output!} preset={props.preset} target={props.target} disabled={levelBlocked} capture={captureEffect}
          fxScope={props.fxScope!} setFxScope={props.setFxScope!} fx={props.fx!} refreshPorts={props.refreshPorts} />
        <Show when={store.outputAutomationLoss(placement_id, part).length}>
          <small role="status">{t("clipEditor.fxAutomationLost", { targets: store.outputAutomationLoss(placement_id, part).join(", ") })}</small>
        </Show>
        <For each={props.hostPlacement === undefined ? [] : hostedInserts()}>{effect => {
          return <details class="cr-hosted-insert">
            <summary>{effect.label ?? effect.plugin} · {effect.slot + 1}</summary>
            <InsertAutomationControls plugin={effect.plugin} authored={{ kind: "clip", placement_id: props.hostPlacement!,
              clip_id, instrument_id: output!.instrument, preset_id: props.preset!.id!, output_id: output!.id, effect_id: effect.id }} />
          </details>;
        }}</For>
      </Show>
    </div>
    <Show when={!intent() && error()}><p role="alert">{error()}</p></Show>
    <Show when={intent()} keyed>{selection =>
      <RoutePicker {...props} mix={outputMix} routeTarget={routeTarget()} project={source.project as RouteProject} label={label()} active={current} intent={selection}
        error={error()} close={close} clearError={() => setError("")} choose={(to, index) => {
          if (intent() !== selection || !currentIntent(selection) ||
            (selection.index != null && selection.index !== index)) return;
          void change(index == null ? { kind: "add", to } : { kind: "retarget", index, to }, selection);
        }} />
    }</Show>
  </div>;
}

type PickerProps = Props & {
  mix: Mix; routeTarget: { instrument_id?: number; output_id?: number };
  project: RouteProject; label: string; active: readonly Send[]; intent: Intent; error: string;
  close: () => void; clearError: () => void; choose: (to: BusTarget, index?: number) => void;
};

function pickerNavigation(event: KeyboardEvent) {
  return !event.defaultPrevented && !event.isComposing && !event.metaKey && !event.ctrlKey &&
    !event.altKey && !event.shiftKey && !(event.key === "Enter" && event.repeat);
}

function RoutePicker(props: PickerProps) {
  const id = createUniqueId();
  const [query, setQuery] = createSignal("");
  useDocumentDraft(() => query() || undefined);
  const [index, setIndex] = createSignal(0);
  const [creating, setCreating] = createSignal(false);
  const [detector, setDetector] = createSignal<{ receiver: DetectorReceiver; name: string }>();
  let root!: HTMLDivElement;
  function cancelCreate() {
    props.clearError();
    setCreating(false);
    root.querySelector<HTMLInputElement>('input[type="search"]')?.focus({ preventScroll: true });
  }
  function cancelDetector() {
    props.clearError();
    setDetector(undefined);
    root.querySelector<HTMLInputElement>('input[type="search"]')?.focus({ preventScroll: true });
  }
  const active = useTopmostEscape(() => detector() ? cancelDetector() : creating() ? cancelCreate() : props.close(), () => !pending());
  useDialogFocus(() => root, active);
  const [options, setOptions] = createSignal<RouteOptions>();
  const [optionsError, setOptionsError] = createSignal(false);
  const refused = (reason: "duplicate" | "feedback" | "needs_output_facts") =>
    options()?.choices.some(option => option.refusal === reason) ||
    options()?.detectors?.some(option => option.refusal === reason);
  const needsOutputFacts = () => refused("needs_output_facts");
  onMount(() => {
    let live = true;
    onCleanup(() => { live = false; });
    const { routeTarget, intent } = props;
    void store.routeOptions(intent.revision, {
      ...intent.target, ...routeTarget, replace: intent.index,
    }).then(result => {
      if (!live) return;
      if (result) setOptions(result);
      else setOptionsError(true);
    }).catch(() => {
      if (live) setOptionsError(true);
    });
  });
  const choices = createMemo(() => {
    const buses = new Map(props.project.buses.map(bus => [bus.id, bus]));
    const result: BusChoice[] = [];
    for (const { to, refusal } of options()?.choices ?? []) {
      if (refusal) continue;
      if (to.kind === "master") {
        result.push({ name: destination("Master"), context: t("routing.kindMain"), to });
      } else {
        const bus = buses.get(to.bus_id);
        if (bus) result.push({
          name: destination({ Bus: bus.name }), bus: bus.name, context: "→ " + routes(bus.mix), to,
        });
      }
    }
    for (const { owner, slot, label, receiver, refusal } of options()?.detectors ?? []) {
      if (refusal) continue;
      const node = owner === "Master" ? t("mixer.master") : "Bus" in owner ? owner.Bus
        : [owner.Clip.clip, owner.Clip.instrument,
          portKey(owner.Clip.output) === "out1" ? undefined : port(owner.Clip.output)].filter(Boolean).join(" / ");
      result.push({
        name: t("routing.sidechainIn", { node, index: slot + 1, effect: label }),
        context: t("routing.kindSidechain"),
        to: { kind: "inspect_detector", receiver },
      });
    }
    return result;
  });
  const matches = createMemo(() => {
    const search = query().trim().toLocaleLowerCase();
    if (!search) return choices();
    const terms = search.split(/\s+/);
    const labels = [], literal = [], direct = [], paths = [];
    for (const choice of choices()) {
      const name = choice.name.toLocaleLowerCase();
      if (name === search) labels.push(choice);
      else if (choice.bus?.toLocaleLowerCase() === search) literal.push(choice);
      else if (terms.every(term => name.includes(term))) direct.push(choice);
      else {
        const path = name + " " + choice.context.toLocaleLowerCase();
        if (terms.every(term => path.includes(term))) paths.push(choice);
      }
    }
    return labels.concat(literal, direct, paths);
  });
  function choose(at: number) {
    const choice = matches()[at];
    if (!active() || pending() || creating() || detector() || !choice) return;
    if (choice.to.kind === "inspect_detector") {
      props.clearError();
      setDetector({ receiver: choice.to.receiver, name: choice.name });
    } else {
      props.choose(choice.to, props.intent.index);
    }
  }
  function keydown(event: KeyboardEvent) {
    const length = matches().length;
    if (!active() || !pickerNavigation(event) || pending() || !length) return;
    const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
    if (step) setIndex((index() + step + length) % length);
    else if (event.key === "PageUp" || event.key === "PageDown") setIndex(event.key === "PageUp" ? 0 : length - 1);
    else if (event.key === "Enter") choose(index());
    else return;
    event.preventDefault();
    event.stopPropagation();
    document.getElementById(id + "-" + index())?.scrollIntoView?.({ block: "nearest" });
  }
  const scopeLabel = () => props.intent.target.scope === "occurrence"
    ? props.uses > 1 ? t("clipEditor.singleOf", { n: props.uses }) : t("clipEditor.single")
    : props.uses > 1 ? t("clipEditor.linked", { n: props.uses })
      : t(props.uses === 1 ? "clipEditor.linkedOne" : "clipEditor.shared");
  const heading = () => props.intent.index == null ? t("mixer.addSendTarget", { name: props.label })
    : t("routing.targetLabel") + " · " + sendText(props.active[props.intent.index]);
  return <Portal>
    <div class="ce-backdrop" onPointerDown={e => {
      if (active() && !pending() && e.target === e.currentTarget) { e.preventDefault(); props.close(); }
    }}>
      <div ref={root} class="ce-dialog cr-picker" role="dialog" aria-modal="true" aria-label={creating() ? t("routing.createBus") : heading()}
        aria-busy={pending()} aria-describedby={id + "-scope"} tabIndex={-1}>
        <Show when={!detector()} fallback={<DetectorPorts {...detector()!}
          scopeId={id + "-scope"} scopeLabel={scopeLabel()} cancel={cancelDetector} error={props.error}
          choose={(input, port_label) => {
            const chosen = detector();
            if (chosen && active() && !pending())
              props.choose({ kind: "detector", receiver: chosen.receiver, input, port_label }, props.intent.index);
          }} />}>
        <Show when={!creating()} fallback={<NewBus {...props} initial={query()} scopeId={id + "-scope"} scopeLabel={scopeLabel()} cancel={cancelCreate}
          create={(name, index) => {
            if (active() && creating() && !pending()) props.choose({ kind: "new_bus", name }, index);
          }} />}>
          <header>
            <input type="search" role="combobox" value={query()} aria-expanded="true" aria-controls={id}
              aria-activedescendant={matches().length ? id + "-" + index() : undefined}
              aria-label={t("routing.targetLabel")} placeholder={t("plugin.searchPlaceholder")} readOnly={pending() || store.documentLoadPending}
              onInput={e => { setQuery(e.currentTarget.value); setIndex(0); props.clearError(); }} onKeyDown={keydown} />
            <button type="button" aria-label={t("routing.createBus")} disabled={pending()}
              onClick={() => { props.clearError(); setCreating(true); }}>{t("routing.addBusButton")}</button>
            <button type="button" disabled={pending()} aria-label={t("preferences.close")} onClick={props.close}>×</button>
          </header>
          <p><strong>{heading()}</strong> · <span id={id + "-scope"}>{scopeLabel()}</span></p>
          <div class="cr-paths">
            <For each={props.active} fallback={<span>{t("clipEditor.disconnected")}</span>}>
              {(send, at) => <div classList={{ "cr-current": props.intent.index === at() }}>→ {sendText(send)}</div>}
            </For>
          </div>
          <Show when={refused("duplicate")}><p>{t("clipEditor.duplicateRoute")}</p></Show>
          <Show when={refused("feedback")}><p>{t("clipEditor.feedbackRoute")}</p></Show>
          <Show when={needsOutputFacts()}><p role="status">{t("clipEditor.routeOutputFacts")}</p></Show>
          <Show when={optionsError()}><p role="alert">{t("clipEditor.routeOptionsError")}</p></Show>
          <div class="ce-results" id={id} role="listbox" aria-label={t("routing.targetLabel")}>
            <For each={matches()} fallback={<Show when={!optionsError() && !needsOutputFacts()}><p role="status">
              {options() ? t("sample.noResults") : t("synth.ui.loading")}
            </p></Show>}>{(choice, at) =>
              <button type="button" role="option" tabIndex={-1} id={id + "-" + at()} aria-selected={at() === index()}
                aria-label={choice.name + " · " + choice.context} disabled={pending()} title={choice.name + "\n" + choice.context}
                onClick={() => { setIndex(at()); choose(at()); }}>
                <strong>{choice.name}</strong><small>{choice.context}</small>
              </button>
            }</For>
          </div>
          <Show when={props.error}><p role="alert">{props.error}</p></Show>
          <footer>
            <Show when={props.intent.index == null && props.active.length > 0}><span>{t("clipEditor.parallelHint")}</span></Show>
            <span>{t("palette.hint")}</span>
          </footer>
        </Show>
        </Show>
      </div>
    </div>
  </Portal>;
}

function DetectorPorts(props: { receiver: DetectorReceiver; name: string; scopeId: string; scopeLabel: string;
  cancel: () => void; error: string; choose: (input: number, label: string) => void }) {
  const [ports, setPorts] = createSignal<string[]>();
  const [failed, setFailed] = createSignal(false);
  const [input, setInput] = createSignal(1);
  let select: HTMLSelectElement | undefined;
  let cancel!: HTMLButtonElement;
  let active = true;
  onCleanup(() => { active = false; });
  onMount(async () => {
    cancel.focus({ preventScroll: true });
    const base = store.moveBase();
    if (!base) { setFailed(true); return; }
    try {
      const labels = await clipDetectorPorts(base, props.receiver);
      if (!active) return;
      setPorts(labels);
      select?.focus({ preventScroll: true });
    } catch {
      if (active) setFailed(true);
    }
  });
  return <div class="cr-new-bus">
    <strong>{props.name} · <span id={props.scopeId}>{props.scopeLabel}</span></strong>
    <Show when={!ports() && !failed()}><span role="status">{t("routing.readingSidechainPorts")}</span></Show>
    <Show when={failed()}><p role="alert">{t("routing.sidechainPortsFailed")}</p></Show>
    <Show when={ports()?.length === 0}><p role="status">{t("routing.noSidechainPorts")}</p></Show>
    <Show when={ports()?.length}>
      <label>{t("routing.sidechainPort")}
        <select ref={select} disabled={pending()} value={input()} onChange={e => setInput(Number(e.currentTarget.value))}>
          <For each={ports()}>{(label, index) => <option value={index() + 1}>
            {label || t("routing.sidechainPortNumber", { index: index() + 1 })}
          </option>}</For>
        </select>
      </label>
    </Show>
    <Show when={props.error}><p role="alert">{props.error}</p></Show>
    <button ref={cancel} type="button" disabled={pending()} onClick={props.cancel}>{t("routing.cancel")}</button>
    <button type="button" disabled={!ports()?.length || pending()}
      onClick={() => {
        const label = ports()?.[input() - 1];
        if (label !== undefined) props.choose(input(), label);
      }}>{t("clipEditor.connectDetector")}</button>
  </div>;
}

function NewBus(props: PickerProps & {
  initial: string; scopeId: string; scopeLabel: string; cancel: () => void; create: (name: string, index?: number) => void;
}) {
  const [draft, setDraft] = createSignal(props.initial);
  const implicit = !props.mix.routes || props.mix.routes === "Omitted";
  // An unconfigured output already feeds Master. Replace that path by
  // default so a first bus does not double the signal at the final mix.
  const [mode, setMode] = createSignal(props.intent.index ?? (implicit ? 0 : -1));
  useDocumentDraft(createMemo(() => [draft(), mode()]));
  const name = () => draft().trim();
  const issue = createMemo(() => {
    if (!draft()) return "";
    if (!name() || name() === "master" || Array.from(draft()).some(ch => {
      const code = ch.charCodeAt(0);
      return code < 32 || (code >= 127 && code < 160);
    })) return t("clipEditor.busNameError");
    const buses = props.project.buses;
    return buses.some(bus => bus.name === name()) ? t("clipEditor.duplicateBus") : "";
  });
  const replace = (send: Send) => t("clipEditor.replaceSend", { name: sendText(send) });
  const blocked = () => pending() || !name() || !!issue() ||
    (mode() >= 0 && (!props.active[mode()] || props.active[mode()].scope?.kind === "placement"));
  let field!: HTMLInputElement;
  onMount(() => {
    field.focus();
    field.select();
  });
  function submit() {
    if (!field.isConnected || blocked()) return;
    field.focus({ preventScroll: true });
    props.create(name(), mode() < 0 ? undefined : mode());
  }
  return <div class="cr-new-bus">
    <strong>{props.label} · <span id={props.scopeId}>{props.scopeLabel}</span></strong>
    <span>{t("clipEditor.projectBus")} → {destination("Master")}</span>
    <label>{t("routing.newBusName")}
      <input type="text" ref={field} value={draft()} aria-invalid={!!issue()} readOnly={pending() || store.documentLoadPending}
        onInput={e => { setDraft(e.currentTarget.value); props.clearError(); }} onKeyDown={e => {
          if (e.key !== "Enter" || !pickerNavigation(e)) return;
          e.preventDefault();
          e.stopPropagation();
          submit();
        }} />
    </label>
    <Show when={props.intent.index == null} fallback={<span>{replace(props.active[props.intent.index!])}</span>}>
      <Show when={props.active.length > 0}>
        <label>{t("routing.connection")}
          <select aria-label={t("routing.connection")} disabled={pending()}
            onChange={e => { setMode(Number(e.currentTarget.value)); props.clearError(); }}>
            <option value="-1" selected={mode() < 0}>{t("clipEditor.parallelSend")}</option>
            <For each={props.active}>{(send, at) =>
              <Show when={send.scope?.kind !== "placement"}>
                <option value={at()} selected={mode() === at()}>{replace(send)}</option>
              </Show>
            }</For>
          </select>
        </label>
        <Show when={mode() < 0}><span>{t("clipEditor.parallelHint")}</span></Show>
      </Show>
    </Show>
    <Show when={issue() || props.error}>{error => <p role="alert">{error()}</p>}</Show>
    <div>
      <button type="button" disabled={pending()} onClick={props.cancel}>{t("routing.cancel")}</button>
      <button type="button" disabled={blocked()} onClick={submit}>{t("clipEditor.connectBus")}</button>
    </div>
  </div>;
}
