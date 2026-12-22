import { createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { CLIP_CONTROLS, type ClipControlRange } from "../data/clipControls.gen";
import { useDocumentDraft } from "../stores/documentAdmission";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { editSampleSettings, type ClipEditTarget, type SampleSettingChanges, type SampleSettingFlag,
  type SampleSettingNumber } from "../stores/projectApi";
import type { Sample } from "../utils/clipInfo";
import { ParameterKnob } from "./ParameterKnob";
import { dialogOpen } from "./modalEscape";
import "./ClipSampleSettings.css";

const t = i18n.t;
type SampleNumber = {
  field: SampleSettingNumber;
  label: Parameters<typeof t>[0];
  range: ClipControlRange;
  format: (value: number) => string;
};
const exact = (value: number) => String(Number(value.toFixed(6)));
const numbers = [
  { field: "gain_db", label: "clipEditor.sampleGain", range: CLIP_CONTROLS.sampleGainDb,
    format: value => t("units.decibelValue", { value: exact(value) }) },
  { field: "speed", label: "clipPlayback.speed", range: CLIP_CONTROLS.sampleSpeed,
    format: value => t("units.ratioValue", { value: exact(value) }) },
  { field: "stretch", label: "clipEditor.sampleStretch", range: CLIP_CONTROLS.sampleStretch,
    format: value => t("units.ratioValue", { value: exact(value) }) },
  { field: "pitch_st", label: "clipPlayback.pitch", range: CLIP_CONTROLS.samplePitchSt,
    format: value => t("units.semitoneValue", { value: exact(value) }) },
  { field: "source_tempo", label: "clipEditor.sampleTempo", range: CLIP_CONTROLS.sampleSourceTempoBpm,
    format: value => t("units.bpmValue", { value: exact(value) }) },
  { field: "formant", label: "clipPlayback.formant", range: CLIP_CONTROLS.sampleFormantSt,
    format: value => t("units.semitoneValue", { value: exact(value) }) },
] as const satisfies readonly SampleNumber[];
const flags = [
  ["reverse", "clipPlayback.reverse"], ["keep_pitch", "clipPlayback.keepPitch"],
  ["preserve_formants", "clipPlayback.preserve"], ["tempo_follow", "clipEditor.sampleFollowTempo"],
  ["invert", "clipEditor.sampleInvert"], ["bypass_processing", "clipPlayback.bypass"],
] as const satisfies readonly [SampleSettingFlag, Parameters<typeof t>[0]][];

export function ClipSampleSettings(props: { sample: Sample; revision: number; target: ClipEditTarget }) {
  // The editor remounts this form when its clip or revision changes.
  const revision = props.revision;
  const sample = props.sample;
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
  // Null clears an optional number back to unset. Exact entry keeps
  // unfinished text in its own field until Enter confirms it.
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
  const blocked = () => pending() || dialogOpen() || !!store.dslDraft() || store.clipEditBlocked(owner);

  const patch = createMemo(() => {
    const draft = draftState();
    if (!draft) return;
    const changes: SampleSettingChanges = { ...draft.flags };
    for (const { field } of numbers) {
      const value = draft.numeric[field];
      if (value === null && field === "source_tempo") changes.source_tempo = null;
      else if (value != null) changes[field] = value;
    }
    return changes;
  });

  function changeNumber(field: SampleSettingNumber, value: number | undefined) {
    if (blocked() || (value === undefined && field !== "source_tempo")) return;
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
        ...props.target, changes,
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
          const value = () => {
            const staged = values()[field];
            return staged === undefined ? initial[field] : staged ?? undefined;
          };
          // Silence has no dB value; its dial rests at the bottom of the range.
          const fallback = field === "source_tempo" ? store.project.properties.tempo
            : field === "gain_db" ? setting.range.min : setting.range.default;
          return <ParameterKnob label={t(setting.label)} value={value()} fallback={fallback}
            range={setting.range} disabled={blocked()} clearable={field === "source_tempo"}
            format={next => next !== undefined ? setting.format(next)
              : field === "gain_db" ? t("units.decibelValue", { value: "−∞" }) : "—"}
            capture={() => next => changeNumber(field, next)} />;
        }}</For>
      </div>
      <div class="ce-sample-flags">
        <For each={flags}>{([field, label]) =>
          <label><input type="checkbox" role="switch" ref={input => { input.defaultChecked = initialFlags(field); }}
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
