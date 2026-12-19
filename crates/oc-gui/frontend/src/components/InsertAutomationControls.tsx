import { isPackedEditReply } from "../stores/clipReplyTransport";
import { For, Show, createEffect, createSignal, onCleanup } from "solid-js";
import * as api from "../stores/api";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { terminalEditing } from "../stores/externalProjectChanges";
import { automationClipRange } from "../utils/automationClipRange";
import { isListedHostedInsert } from "../utils/clipMusic";

type Props = { plugin: string } & (
  { owner: string; index: number; authored?: never } |
  { authored: api.AuthoredInsert; owner?: never; index?: never }
);

export function InsertAutomationControls(props: Props) {
  const [controls, setControls] = createSignal<api.InsertAutomationControls | null>(null);
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [pick, setPick] = createSignal<{ baseline: number; touch?: api.NativePluginTouch } | null>(null);
  const [parameter, setParameter] = createSignal<number | null>(null);
  let generation = 0;
  const blocked = () => !!props.authored && (terminalEditing() || store.documentDecisionActive()
    || store.documentLoadPending || !!store.dslDraft() || store.clipEditBlocked());

  createEffect(() => {
    props.owner;
    props.index;
    props.plugin;
    if (props.authored) {
      props.authored.effect_id;
      if (props.authored.kind === "clip") {
        props.authored.placement_id;
        props.authored.clip_id;
        props.authored.instrument_id;
        props.authored.preset_id;
        props.authored.output_id;
      } else if (props.authored.kind === "bus") props.authored.bus_id;
      store.authored();
      store.filePath();
    }
    store.documentIdentity();
    onCleanup(() => {
      generation += 1;
      const session = controls()?.session;
      if (session !== undefined) void api.closeInsertAutomationEditor(session).catch(() => {});
      setControls(null);
      setPending(false);
      setPick(null);
      setParameter(null);
      setError(null);
    });
  });

  async function open(editor: boolean) {
    if (pending() || blocked()) return;
    const current = ++generation;
    setPending(true);
    setError(null);
    setPick(null);
    try {
      const base = store.moveBase();
      if (props.authored && !base) return;
      const result = props.authored
        ? await api.openAuthoredInsertAutomationControls(base!, props.authored, editor)
        : await api.openInsertAutomationControls(props.owner, props.index, store.projectRevision, editor);
      if (current !== generation) {
        void api.closeInsertAutomationEditor(result.session).catch(() => {});
        return;
      }
      setControls(result);
      setParameter(null);
    } catch (reason) {
      if (current === generation) {
        setControls(null);
        setError(String(reason));
      }
    } finally {
      if (current === generation) setPending(false);
    }
  }

  createEffect(() => {
    const current = controls();
    if (!current?.editor_open) return;
    let active = true;
    let inFlight = false;
    const timer = window.setInterval(async () => {
      if (inFlight) return;
      inFlight = true;
      try {
        const status = await api.pollInsertAutomationEditor(current.session);
        if (!active) return;
        if (!status.editor_open) {
          if (pick()?.touch) setParameter(null);
          setControls({ ...current, editor_open: false });
          setPick(null);
          return;
        }
        const selection = pick();
        if (selection && status.touch && selection.baseline !== status.touch.generation) {
          setPick({ ...selection, touch: status.touch });
          setParameter(status.touch.parameter_id);
        }
      } catch {
        if (active) {
          void api.closeInsertAutomationEditor(current.session).catch(() => {});
          setControls(null);
          setPick(null);
          setParameter(null);
        }
      } finally {
        inFlight = false;
      }
    }, 250);
    onCleanup(() => { active = false; window.clearInterval(timer); });
  });

  async function arm() {
    const current = controls();
    if (!current?.editor_open || pending() || blocked()) return;
    if (pick()) { setPick(null); setParameter(null); return; }
    setPending(true);
    try {
      const status = await api.pollInsertAutomationEditor(current.session);
      if (controls()?.session === current.session && status.editor_open) {
        setPick({ baseline: status.touch?.generation ?? 0 });
        setParameter(null);
      }
    } catch (reason) {
      if (controls()?.session === current.session) setError(String(reason));
    } finally {
      if (controls()?.session === current.session) setPending(false);
    }
  }

  async function create(useLoop: boolean) {
    const session = controls()?.session;
    const id = parameter();
    if (session === undefined || id === null || pending() || blocked()) return;
    const current = generation;
    const range = automationClipRange(store.project.properties, store.transport().position_beats, useLoop ? store.loopRegion() : null);
    setPending(true);
    setError(null);
    try {
      const submit = () => api.createInsertAutomationClip({ session, parameter: id, range, touch: pick()?.touch });
      if (props.authored) {
        const ok = await store.scopedEdit(store.documentRevision(), submit);
        if (current === generation && !ok) setError(i18n.t("dsl.stale"));
      } else {
        const reply = await submit();
        if (current !== generation) return;
        if (isPackedEditReply(reply) || reply.edit_patch) setError(i18n.t("dsl.stale"));
        else { store.applyAiSnapshot(reply); setPick(null); setParameter(null); }
      }
    } catch (reason) {
      if (current === generation) setError(String(reason));
    } finally {
      if (current === generation) setPending(false);
    }
  }

  return <div class="effect-params-panel">
    <div class="clap-btn-row">
      <Show when={controls() ? controls()!.has_editor && !controls()!.editor_open
        : !/^(au|lv2|vst2)[.:]/i.test(props.plugin) && !isListedHostedInsert({ Plugin: props.plugin })}>
        <button type="button" class="clap-gui-btn" disabled={pending() || blocked()} onClick={() => void open(true)}>{i18n.t("effects.openAutomationEditor")}</button>
      </Show>
      <Show when={!controls()}>
        <button type="button" class="clap-gui-btn" disabled={pending() || blocked()} onClick={() => void open(false)}>{i18n.t("effects.inspectAutomationControls")}</button>
      </Show>
      <Show when={controls()?.editor_open}>
        <button type="button" class="clap-gui-btn" disabled={pending() || blocked()} onClick={() => void arm()}>
          {i18n.t(pick() ? "preset.nativeCancelPick" : "preset.nativePick")}
        </button>
      </Show>
    </div>
    <Show when={controls()}>{current => <>
      <label class="effect-control-input">
        <span class="effect-control-input-label">{i18n.t("effects.automationParameter")}</span>
        <select class="effect-control-input-select" disabled={pending() || blocked()}
          ref={select => createEffect(() => { current().controls; select.value = parameter()?.toString() ?? ""; })}
          onChange={event => {
            setPick(null);
            setParameter(event.currentTarget.value === "" ? null : Number(event.currentTarget.value));
          }}>
          <option value="">{i18n.t(pick() ? "preset.nativeTouchParameter" : "effects.selectAutomationParameter")}</option>
          <For each={current().controls}>{control => <option value={control.id}>{control.title}</option>}</For>
        </select>
      </label>
      <Show when={parameter() !== null}>
        <div class="clap-btn-row">
          <button type="button" class="clap-gui-btn" disabled={pending() || blocked()} onClick={() => void create(false)}>{i18n.t("preset.nativeCreateClip")}</button>
          <Show when={store.loopRegion()}>
            <button type="button" class="clap-gui-btn" disabled={pending() || blocked()} onClick={() => void create(true)}>{i18n.t("preset.nativeCreateLoopClip")}</button>
          </Show>
        </div>
      </Show>
    </>}</Show>
    <Show when={error()}>{message => <p role="alert">{message()}</p>}</Show>
  </div>;
}
