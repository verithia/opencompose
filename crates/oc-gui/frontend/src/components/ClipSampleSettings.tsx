import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { PROJECT_TEMPO_MAX_BPM, PROJECT_TEMPO_MIN_BPM } from "../data/deviceCatalog.gen";
import { useDocumentDraft } from "../stores/documentAdmission";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { editSampleSettings, type ClipScope, type SampleSettingChanges, type SampleSettingFlag,
  type SampleSettingNumber } from "../stores/projectApi";
import type { Sample } from "../utils/clipInfo";
import type { ClipRowPlacement } from "../utils/clipRows";
import { createParameterGesture } from "../utils/parameterGesture";
import { CLIP_GAIN_MAX_DB, CLIP_GAIN_MIN_DB } from "../utils/waveform";
import { parameterFromPosition, parameterKeyValue, parameterPosition } from "./synth/numericRange";
import { SynthParameterButton } from "./synth/SynthParameterButton";
import "../styles/synth.css";
import "./ClipSampleSettings.css";

const t = i18n.t;
type DialRange = Parameters<typeof parameterPosition>[0];
type SampleNumber = {
  field: SampleSettingNumber;
  label: Parameters<typeof t>[0];
  unit: string;
  range: DialRange;
};
const numbers = [
  { field: "gain_db", label: "clipEditor.sampleGain", unit: "dB",
    range: { min: CLIP_GAIN_MIN_DB, max: CLIP_GAIN_MAX_DB, step: 0.5, default: 0, curve: "linear" } },
  { field: "speed", label: "clipPlayback.speed", unit: "×",
    range: { min: 0.25, max: 4, step: 0.01, default: 1, curve: "log" } },
  { field: "stretch", label: "clipEditor.sampleStretch", unit: "×",
    range: { min: 0.25, max: 4, step: 0.01, default: 1, curve: "log" } },
  { field: "pitch_st", label: "clipPlayback.pitch", unit: "st",
    range: { min: -24, max: 24, step: 0.1, default: 0, curve: "linear" } },
  { field: "source_tempo", label: "clipEditor.sampleTempo", unit: "BPM",
    range: { min: PROJECT_TEMPO_MIN_BPM, max: PROJECT_TEMPO_MAX_BPM, step: 1, default: 120, curve: "log" } },
  { field: "formant", label: "clipPlayback.formant", unit: "st",
    range: { min: -12, max: 12, step: 0.1, default: 0, curve: "linear" } },
] as const satisfies readonly SampleNumber[];
const flags = [
  ["reverse", "clipPlayback.reverse"], ["keep_pitch", "clipPlayback.keepPitch"],
  ["preserve_formants", "clipPlayback.preserve"], ["tempo_follow", "clipEditor.sampleFollowTempo"],
  ["invert", "clipEditor.sampleInvert"], ["bypass_processing", "clipPlayback.bypass"],
] as const satisfies readonly [SampleSettingFlag, Parameters<typeof t>[0]][];

function SamplePlaybackDial(props: {
  setting: SampleNumber;
  value: number | null | undefined;
  disabled: boolean;
  change: (value: number | null | undefined) => void;
}) {
  const { field, label, range, unit } = props.setting;
  const [preview, setPreview] = createSignal<number>();
  const shownValue = () => preview() ?? props.value;
  const current = () => shownValue() ?? (field === "source_tempo" ? store.project.properties.tempo :
    field === "gain_db" && props.value === undefined ? range.min : range.default);
  const text = () => {
    const value = shownValue();
    if (value != null) return `${Number(value.toFixed(6))} ${unit}`;
    return value === undefined && field === "gain_db" ? "−∞ dB" : "—";
  };
  const clearPreview = () => setPreview(undefined);
  const gesture = createParameterGesture({
    value: current,
    draft: setPreview,
    clearDraft: clearPreview,
    commit: value => {
      props.change(Number(value.toFixed(6)));
      clearPreview();
    },
    surface: () => null,
    quarter: () => 0,
  });
  onCleanup(gesture.dispose);
  const step = (key: string) => {
    const next = parameterKeyValue(range, current(), key);
    if (next === null) return false;
    gesture.discrete(next);
    return true;
  };
  const position = () => parameterPosition(range, current());
  const fromPosition = (next: number) => parameterFromPosition(range, next);

  return <SynthParameterButton label={t(label)} valueText={text()} position={position()}
    disabled={props.disabled} editable onStep={step}
    onClose={gesture.interrupt} onDragStart={gesture.pointerDown}
    onDragPosition={next => gesture.input(fromPosition(next))} onDragCancel={gesture.pointerCancel}
    numericEditor={() => <input type="number" step="any" aria-label={t(label)}
      aria-invalid={props.value === null || undefined} disabled={props.disabled}
      ref={input => createEffect(() => {
        const value = props.value;
        // Keep partial signs and exponents in the browser's native edit buffer.
        if (value !== null && (value === undefined ? input.value || input.validity.badInput : input.valueAsNumber !== value)) {
          input.value = String(value ?? "");
        }
      })}
      onInput={event => {
        const input = event.currentTarget;
        const value = input.valueAsNumber;
        props.change(input.validity.badInput ? null : input.value === "" ? undefined : Number.isFinite(value) ? value : null);
      }}
      onKeyDown={event => { if (event.key === "Enter") event.preventDefault(); }} />}>
    <input type="range" min={0} max={1} step="any" value={position()} aria-label={t(label)}
      aria-valuetext={text()} disabled={props.disabled}
      onPointerDown={gesture.pointerDown} onPointerCancel={gesture.pointerCancel}
      onInput={event => gesture.input(fromPosition(event.currentTarget.valueAsNumber))}
      onChange={event => gesture.change(fromPosition(event.currentTarget.valueAsNumber))}
      onKeyDown={event => {
        if (event.ctrlKey || event.metaKey || event.altKey || !step(event.key)) return;
        event.preventDefault();
        event.stopPropagation();
      }} />
  </SynthParameterButton>;
}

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
    for (const { field } of numbers) {
      const value = draft.numeric[field];
      if (value === null) return;
      if (value !== undefined) changes[field] = value;
    }
    return changes;
  });

  function changeNumber(field: SampleSettingNumber, value: number | null | undefined) {
    if (blocked()) return;
    setValues(previous => {
      const next = { ...previous };
      if (value === initial[field]) delete next[field];
      else next[field] = value ?? null;
      return next;
    });
    setError(undefined);
  }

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
        <For each={numbers}>{setting => {
          const field = setting.field;
          const value = () => values()[field] === undefined ? initial[field] : values()[field];
          return <SamplePlaybackDial setting={setting} value={value()} disabled={blocked()}
            change={next => changeNumber(field, next)} />;
        }}</For>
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
