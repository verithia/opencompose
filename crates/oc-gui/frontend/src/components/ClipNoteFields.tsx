import { createMemo, createSignal, For, onMount, Show } from "solid-js";
import { type DraftReader, hasClipDraft, useDocumentDraft } from "../stores/documentAdmission";
import { i18n } from "../stores/i18n";
import type { ClipNoteChange, ClipNoteUpdate } from "../stores/projectApi";
import { authoredMidiNoteName, pitchLabel } from "../utils/keyswitches";

const t = i18n.t;
// An incomplete number and a cleared optional field both serialize as "".
// Keep the browser's partial entry intact and distinguish it from a reset.
const numberText = (field: HTMLInputElement) => field.validity.badInput ? null : field.value;
export type NoteFields = {
  pitch?: number; spelling?: string; pad?: string; velocity?: number; startText: string; gate: string;
};

export function ClipNoteFields(props: {
  initial: NoteFields;
  selected?: { event: number; member: number };
  pads: string[];
  disabled: boolean;
  submit(change: ClipNoteChange, owner: DraftReader): void;
  cancel(): void;
}) {
  const initial = props.initial;
  const [key, setKey] = createSignal<string | null>(initial.pad ?? String(initial.pitch));
  const pitchName = () => {
    const text = key();
    if (!text) return "";
    const pitch = Number(text);
    if (!Number.isInteger(pitch) || pitch < 0 || pitch > 127) return "";
    const spelling = pitch === initial.pitch && initial.spelling;
    return pitchLabel(spelling || authoredMidiNoteName(pitch));
  };
  const [start, setStart] = createSignal(initial.startText);
  const [gate, setGate] = createSignal(initial.gate);
  const [velocity, setVelocity] = createSignal<string | null>(initial.velocity?.toString() ?? "");
  const draft = () => !props.selected || key() !== (initial.pad ?? String(initial.pitch)) || start() !== initial.startText ||
    gate() !== initial.gate || velocity() !== (initial.velocity?.toString() ?? "");
  const owner = useDocumentDraft(createMemo(() => draft() ? [key(), start(), gate(), velocity()] : undefined), "note");
  const disabled = () => props.disabled || hasClipDraft(owner);
  let form!: HTMLFormElement;
  onMount(() => { if (!props.selected) form.querySelector<HTMLElement>("input, select")?.focus(); });
  const quarters = (s: string) => /^\d+(?:[./]\d+)?$/.test(s.trim()) ? s.trim() + "q" : s.trim();
  function submit() {
    const target = key();
    if (disabled() || !draft() || target === null || velocity() === null || !form.checkValidity()) return;
    const note = props.selected;
    const lane = initial.pad != null ? { pad: target } : { pitch: Number(target) };
    const onset = quarters(start());
    const duration = quarters(gate());
    if (!note) {
      props.submit({ action: "insert", ...lane, start: onset, duration, velocity: Number(velocity()) }, owner);
      return;
    }
    const patch: ClipNoteUpdate = {};
    if (initial.pad != null ? target !== initial.pad : Number(target) !== initial.pitch) Object.assign(patch, lane);
    if (start() !== initial.startText && onset !== initial.startText) patch.start = onset;
    if (gate() !== initial.gate && duration !== initial.gate) patch.duration = duration;
    if (velocity() && Number(velocity()) !== initial.velocity) patch.velocity = Number(velocity());
    if (Object.keys(patch).length) props.submit({ action: "update", event_id: note.event, member: note.member, ...patch }, owner);
    // A numeric spelling change such as 75.0 has no authored edit to submit.
    else props.cancel();
  }
  return <form class="ce-note-fields" ref={form} onSubmit={event => { event.preventDefault(); submit(); }}
    onKeyDown={event => {
      event.stopPropagation();
      if (event.key === "Escape" && !event.isComposing) { event.preventDefault(); props.cancel(); }
    }}>
    <Show when={initial.pad != null} fallback={
      <label>{t("clipEditor.pitch")}
        <input required type="number" min={0} max={127} value={initial.pitch} disabled={disabled()}
          aria-label={t("clipEditor.pitch")} onInput={e => setKey(numberText(e.currentTarget))} />
        <span>{pitchName()}</span>
      </label>
    }>
      <label>{t("clipEditor.pad")}
        <select required aria-label={t("clipEditor.pad")} value={key() ?? ""} disabled={disabled()}
          onChange={e => setKey(e.currentTarget.value)}>
          <For each={props.pads}>{name => <option value={name}>{name}</option>}</For>
        </select>
      </label>
    </Show>
    <label>{t("clipEditor.localStart")}
      <input required aria-label={t("clipEditor.localStart")} value={start()} disabled={disabled()}
        onInput={e => setStart(e.currentTarget.value)} />
    </label>
    <label>{t("clipEditor.gate")}
      <input required aria-label={t("clipEditor.gate")} value={gate()} disabled={disabled()}
        onInput={e => setGate(e.currentTarget.value)} />
    </label>
    <label>{t("menu.note.velocity")}
      <input type="number" min={1} max={127} required={initial.velocity != null} value={initial.velocity ?? ""}
        aria-label={t("menu.note.velocity")} placeholder="—" disabled={disabled()}
        onInput={e => setVelocity(numberText(e.currentTarget))} />
    </label>
    <button type="submit" disabled={disabled() || !draft() || key() === null || velocity() === null}>
      {t(props.selected ? "toolbar.apply" : "clipEditor.insert")}</button>
    <Show when={draft()}>
      <button type="button" onClick={props.cancel}>{t("dialog.cancel")}</button>
    </Show>
  </form>;
}
