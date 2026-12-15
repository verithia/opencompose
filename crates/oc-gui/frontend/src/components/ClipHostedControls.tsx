import { createEffect, createSignal, For, onCleanup, Show } from "solid-js";
import { clipHostedAutomationControls, closePluginGui, createClipHostedAutomation, openPluginGui,
  pollPluginGuiClosed, pollPluginHostEvents, type ClipHostedControlCatalogue,
  type ClipHostedControlTarget, type NativePluginTouch } from "../stores/api";
import { terminalEditing } from "../stores/externalProjectChanges";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { automationClipRange } from "../utils/automationClipRange";

const t = i18n.t;

type Editor = {
  target: ClipHostedControlTarget;
  preset: string;
  generation: number;
  session: number | null;
  baseline: number | undefined;
};

export function ClipHostedControls(props: { placement: number; clip: number; instrument: number }) {
  const [target, setTarget] = createSignal<ClipHostedControlTarget>();
  const [catalogue, setCatalogue] = createSignal<ClipHostedControlCatalogue>();
  const [choice, setChoice] = createSignal<number>();
  const [editor, setEditor] = createSignal<Editor>();
  const [opening, setOpening] = createSignal(false);
  const [touch, setTouch] = createSignal<NativePluginTouch>();
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal("");
  let opener!: HTMLButtonElement;

  const blocked = () => terminalEditing() || store.documentLoadPending || store.documentDecisionActive()
    || !!store.dslDraft() || store.clipEditBlocked();
  const parameter = () => touch()?.parameter_id ?? choice();
  const current = (owner: ClipHostedControlTarget) => {
    const now = store.moveBase();
    return !!now && owner === target() && props.placement === owner.placement_id
      && props.clip === owner.clip_id && props.instrument === owner.instrument_id
      && now.document_start === owner.base.document_start && now.revision === owner.base.revision
      && now.content_epoch === owner.base.content_epoch && now.save_epoch === owner.base.save_epoch
      && now.workspace_epoch === owner.base.workspace_epoch;
  };
  function releaseEditor(window: Editor) {
    const base = store.moveBase();
    if (base && base.document_start === window.target.base.document_start
      && store.documentIdentity().generation === window.generation) {
      void closePluginGui(window.preset, base, window.session).catch(() => {});
    }
  }
  function cancelEditor() {
    const window = editor();
    setEditor(undefined);
    setTouch(undefined);
    if (window) releaseEditor(window);
  }
  const close = () => {
    cancelEditor();
    setTarget(undefined);
    setCatalogue(undefined);
    setChoice(undefined);
    setError("");
  };
  onCleanup(close);
  createEffect(() => {
    const owner = target();
    if (owner && !saving() && (!current(owner) || blocked())) close();
  });
  function refuse(cause: unknown) {
    const issue = cause as { message?: string } | null;
    setError(issue?.message ?? String(cause));
  }

  async function open() {
    const base = store.moveBase();
    if (!base || blocked() || saving()) return;
    if (target()) { close(); return; }
    const owner = { base, placement_id: props.placement, clip_id: props.clip, instrument_id: props.instrument };
    setTarget(owner);
    try {
      const rows = await clipHostedAutomationControls(owner);
      if (current(owner)) setCatalogue(rows);
    } catch (cause) {
      if (current(owner)) refuse(cause);
    }
  }

  async function openEditor() {
    const owner = target(), preset = catalogue()?.preset;
    if (!owner || !preset || !current(owner) || blocked() || opening() || saving()) return;
    if (editor()) { cancelEditor(); return; }
    setError("");
    setOpening(true);
    let opened: Editor | undefined;
    const generation = store.documentIdentity().generation;
    try {
      const [, , session] = await openPluginGui(preset, owner.base);
      opened = { target: owner, preset, generation, session, baseline: undefined };
      if (!current(owner)) return;
      const baseline = await pollPluginHostEvents(preset, session);
      if (!current(owner)) return;
      opened.baseline = baseline.native_touch?.generation;
      setChoice(undefined);
      setEditor(opened);
    } catch (cause) {
      if (current(owner)) refuse(cause);
    } finally {
      if (opened && editor() !== opened) releaseEditor(opened);
      setOpening(false);
    }
  }

  createEffect(() => {
    const window = editor();
    if (!window) return;
    let active = true;
    let last = window.baseline;
    let timer: ReturnType<typeof setTimeout>;
    const owns = () => active && editor() === window && current(window.target);
    const poll = async () => {
      if (!owns()) return;
      try {
        const closed = await pollPluginGuiClosed(window.preset, window.session);
        if (!owns()) return;
        if (closed) {
          setEditor(undefined);
          setTouch(undefined);
          return;
        }
        const events = await pollPluginHostEvents(window.preset, window.session);
        if (!owns()) return;
        if (events.native_touch && events.native_touch.generation !== last) {
          last = events.native_touch.generation;
          setTouch(events.native_touch);
        }
        timer = setTimeout(() => void poll(), 250);
      } catch (cause) {
        if (owns()) {
          cancelEditor();
          refuse(cause);
        }
      }
    };
    timer = setTimeout(() => void poll(), 250);
    onCleanup(() => { active = false; clearTimeout(timer); });
  });

  async function create(loop: boolean) {
    const owner = target(), id = parameter(), receipt = touch(), region = loop ? store.loopRegion() : null;
    if (!owner || id === undefined || (loop && !region) || !current(owner) || blocked() || saving()) return;
    const range = automationClipRange(store.project.properties, store.transport().position_beats, region);
    setSaving(true);
    setError("");
    let restoreFocus = false;
    try {
      const list = catalogue();
      const label = list?.listed ? list.controls.find(item => item.id === id)?.label : undefined;
      if (list?.listed && label === undefined) return;
      const ok = await store.scopedEdit(owner.base.revision, () => createClipHostedAutomation(owner, id, range, receipt, label));
      if (ok && target() === owner) {
        close();
        restoreFocus = true;
      } else if (current(owner)) {
        setError(t("dsl.stale"));
      }
    } catch (cause) {
      if (current(owner)) refuse(cause);
    } finally {
      setSaving(false);
      if (restoreFocus) opener.focus({ preventScroll: true });
    }
  }

  return <div class="ce-hosted-controls">
    <button ref={opener} type="button" disabled={blocked() || saving()} aria-expanded={!!target()}
      onClick={() => void open()}>{t("preset.nativePick")}</button>
    <Show when={target()}>
      <Show when={!catalogue() && !error()}><span role="status">{t("preset.loadingParams")}</span></Show>
      <Show when={error()}><span role="alert">{error()}</span></Show>
      <Show when={catalogue()}>{result => <>
        <Show when={result().controls.length > 0} fallback={<span role="status">{t("clipEditor.hostedNoControls")}</span>}>
          <select aria-label={t("clip.info.parameter")} value={parameter() ?? ""} disabled={saving() || opening()}
            onChange={event => {
              const id = event.currentTarget.value;
              setTouch(undefined);
              setChoice(id ? Number(id) : undefined);
            }}>
            <option value="" disabled>{t("preset.nativePick")}</option>
            <For each={result().controls}>{control => <option value={control.id}>{control.label} · #{control.id}</option>}</For>
          </select>
        </Show>
        <Show when={!result().listed}>
          <button type="button" disabled={blocked() || opening() || saving()} onClick={() => void openEditor()}>
            {t(editor() ? "preset.nativeCancelPick" : "effects.openAutomationEditor")}
          </button>
        </Show>
        <Show when={editor()}>
          <span role="status">{touch() ? result().controls.find(control => control.id === parameter())?.label
            ?? "#" + parameter() : t("preset.nativeTouchParameter")}</span>
        </Show>
        <button type="button" disabled={parameter() === undefined || blocked() || opening() || saving()}
          onClick={() => void create(false)}>{t("preset.nativeCreateClip")}</button>
        <Show when={store.loopRegion()}>
          <button type="button" disabled={parameter() === undefined || blocked() || opening() || saving()}
            onClick={() => void create(true)}>{t("preset.nativeCreateLoopClip")}</button>
        </Show>
      </>}</Show>
    </Show>
  </div>;
}
