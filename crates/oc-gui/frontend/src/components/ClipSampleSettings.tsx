import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { useDocumentDraft } from "../stores/documentAdmission";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { editSampleSettings, type ClipScope, type SampleSettingChanges, type SampleSettingFlag,
  type SampleSettingNumber } from "../stores/projectApi";
import type { Sample } from "../utils/clipInfo";
import type { ClipRowPlacement } from "../utils/clipRows";

const t = i18n.t;
const numbers = [
  ["gain_db", "clipEditor.sampleGain"], ["speed", "clipPlayback.speed"],
  ["stretch", "clipEditor.sampleStretch"], ["pitch_st", "clipPlayback.pitch"],
  ["source_tempo", "clipEditor.sampleTempo"], ["formant", "clipPlayback.formant"],
] as const satisfies readonly [SampleSettingNumber, Parameters<typeof t>[0]][];
const flags = [
  ["reverse", "clipPlayback.reverse"], ["keep_pitch", "clipPlayback.keepPitch"],
  ["preserve_formants", "clipPlayback.preserve"], ["tempo_follow", "clipEditor.sampleFollowTempo"],
  ["invert", "clipEditor.sampleInvert"], ["bypass_processing", "clipPlayback.bypass"],
] as const satisfies readonly [SampleSettingFlag, Parameters<typeof t>[0]][];

export function ClipSampleSettings(props: { placement: ClipRowPlacement; revision: number; scope: ClipScope }) {
  // The editor remounts this form when its placement or revision changes.
  const placement = props.placement;
  const revision = props.revision;
  const sample = placement.data as Sample;
  const gain = sample.gain;
  const initial: Partial<Record<SampleSettingNumber, number>> = {
    gain_db: !gain ? 0 : gain === "Silence" ? undefined : "Db" in gain ? gain.Db
      : gain.Percent > 0 ? 20 * Math.log10(gain.Percent / 100) : undefined,
    speed: sample.speed ?? 1,
    stretch: sample.stretch ?? 1,
    pitch_st: sample.pitch ? sample.pitch.semitones + (sample.pitch.cents ?? 0) / 100 : 0,
    source_tempo: sample.source_tempo ?? undefined,
    formant: sample.formant ?? 0,
  };
  const initialFlags = (field: SampleSettingFlag) => sample[field] ?? (field === "keep_pitch");
  // Null represents an unfinished or cleared existing number, never a wire value.
  const [values, setValues] = createSignal<Partial<Record<SampleSettingNumber, number | null>>>({});
  const [checks, setChecks] = createSignal<Partial<Record<SampleSettingFlag, boolean>>>({});
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal<string>();
  let current = true;
  onCleanup(() => { current = false; });

  const draftState = createMemo(() => {
    const numeric = values(), flags = checks();
    return Object.keys(numeric).length || Object.keys(flags).length ? { numeric, flags } : undefined;
  });
  const owner = useDocumentDraft(draftState, "sample");
  const blocked = () => pending() || !!store.dslDraft() || store.clipEditBlocked(owner);

  const patch = createMemo(() => {
    const draft = draftState();
    if (!draft) return;
    const changes: SampleSettingChanges = { ...draft.flags };
    for (const [field] of numbers) {
      const value = draft.numeric[field];
      if (value === null) return;
      if (value !== undefined) changes[field] = value;
    }
    return changes;
  });

  function reset() {
    setValues({});
    setChecks({});
    setError(undefined);
  }

  async function apply(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const changes = patch();
    if (!changes || blocked()) return;
    const form = event.currentTarget;
    setPending(true);
    setError(undefined);
    try {
      const applied = await store.scopedEdit(revision, base => editSampleSettings(base, {
        placement_id: placement.id, clip_id: placement.clipId, scope: props.scope, changes,
      }), owner);
      if (current) {
        if (applied) form.reset();
        else setError(t("clipEditor.sampleEditFailed"));
      }
    } catch (reason) {
      if (current) {
        const message = typeof reason === "string" ? reason
          : reason && typeof reason === "object" && "message" in reason ? reason.message : undefined;
        setError(typeof message === "string" && message.trim() ? message : t("clipEditor.sampleEditFailed"));
      }
    } finally {
      if (current) setPending(false);
    }
  }

  return <form class="ce-sample-settings" onSubmit={apply} onReset={reset}
    onKeyDown={event => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing || pending() || !owner()) return;
      event.preventDefault();
      event.stopPropagation();
      event.currentTarget.reset();
    }}>
    <fieldset disabled={blocked()}>
      <legend>{t("clipEditor.sampleSettings")}</legend>
      <div class="ce-sample-grid">
        <For each={numbers}>{([field, label]) =>
          <label>{t(label)}
            <input type="number" step="any"
              ref={input => {
                input.defaultValue = String(initial[field] ?? "");
                input.value = input.defaultValue;
              }}
              aria-invalid={values()[field] === null ? true : undefined}
              onInput={event => {
                const input = event.currentTarget;
                const value = input.valueAsNumber;
                setValues(previous => {
                  const next = { ...previous };
                  if (!input.validity.badInput && (value === initial[field] || (!input.value && initial[field] === undefined))) {
                    delete next[field];
                  } else {
                    next[field] = Number.isFinite(value) ? value : null;
                  }
                  return next;
                });
                setError(undefined);
              }} />
          </label>
        }</For>
      </div>
      <div class="ce-sample-flags">
        <For each={flags}>{([field, label]) =>
          <label><input type="checkbox" ref={input => { input.defaultChecked = initialFlags(field); }}
            onChange={event => {
              const checked = event.currentTarget.checked;
              setChecks(previous => {
                const next = { ...previous };
                if (checked === initialFlags(field)) delete next[field];
                else next[field] = checked;
                return next;
              });
              setError(undefined);
            }} />{t(label)}</label>
        }</For>
      </div>
    </fieldset>
    <div class="ce-sample-actions">
      <button type="submit" disabled={blocked() || !patch()}>{t("clipPlayback.apply")}</button>
      <button type="reset" disabled={pending() || !owner()}>{t("dialog.cancel")}</button>
      <Show when={owner() && !pending() && !error()}><span role="status">{t("project.finishDraft")}</span></Show>
      <Show when={error()}>{message => <span role="status">{message()}</span>}</Show>
    </div>
  </form>;
}
