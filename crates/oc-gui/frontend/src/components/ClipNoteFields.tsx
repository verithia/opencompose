import { createEffect, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { i18n } from "../stores/i18n";
import type { ClipNoteChange, ClipNoteUpdate } from "../stores/projectApi";
import { midiNoteName } from "../utils/keyswitches";

const t = i18n.t;
export type NoteFields = {
  pitch?: number; spelling?: string; pad?: string; velocity?: number; startText: string; gate: string;
};

// Keep ASCII names in the source, tools and accessible labels.
export function pitchLabel(name: string) {
  return name.replaceAll("#", "♯").replaceAll("b", "♭");
}

export function ClipNoteFields(props: {
  initial: NoteFields;
  onDirty(value: boolean): void;
  selected?: { event: number; member: number };
  pads: string[];
  disabled: boolean;
  submit(change: ClipNoteChange): void;
  cancel(): void;
}) {
  const initial = props.initial;
  const [key, setKey] = createSignal(initial.pad ?? String(initial.pitch));
  const pitchName = () => {
    const midi = Number(key());
    if (!key() || !Number.isInteger(midi) || midi < 0 || midi > 127) return "";
    if (midi === initial.pitch && initial.spelling) return pitchLabel(initial.spelling);
    // Pitch::from_midi spells these three black keys as flats on insert or transposition.
    return pitchLabel(midiNoteName(midi).replace("D#", "Eb").replace("G#", "Ab").replace("A#", "Bb"));
  };
  const [start, setStart] = createSignal(initial.startText);
  const [gate, setGate] = createSignal(initial.gate);
  const [velocity, setVelocity] = createSignal(initial.velocity?.toString() ?? "");
  // An incomplete number and an unset optional velocity can both read as "".
  const [incomplete, setIncomplete] = createSignal(false);
  const changed = () => incomplete() || key() !== (initial.pad ?? String(initial.pitch)) || start() !== initial.startText ||
    gate() !== initial.gate || velocity() !== (initial.velocity?.toString() ?? "");
  createEffect(() => props.onDirty(changed()));
  onCleanup(() => props.onDirty(false));
  let form!: HTMLFormElement;
  onMount(() => { if (!props.selected) form.querySelector<HTMLElement>("input, select")?.focus(); });
  const quarters = (s: string) => /^\d+(?:[./]\d+)?$/.test(s.trim()) ? s.trim() + "q" : s.trim();
  function submit() {
    if (props.disabled || !form.checkValidity()) return;
    const note = props.selected;
    const lane = initial.pad != null ? { pad: key() } : { pitch: Number(key()) };
    if (!note) {
      props.submit({ action: "insert", ...lane, start: quarters(start()), duration: quarters(gate()), velocity: Number(velocity()) });
      return;
    }
    const patch: ClipNoteUpdate = {};
    if (key() !== (initial.pad ?? String(initial.pitch))) Object.assign(patch, lane);
    if (start() !== initial.startText) patch.start = quarters(start());
    if (gate() !== initial.gate) patch.duration = quarters(gate());
    if (velocity() && Number(velocity()) !== initial.velocity) patch.velocity = Number(velocity());
    if (Object.keys(patch).length) props.submit({ action: "update", event_id: note.event, member: note.member, ...patch });
    // A numeric spelling change such as 75.0 has no authored edit to submit.
    else if (changed()) props.cancel();
  }
  return <form class="ce-note-fields" ref={form} onSubmit={event => { event.preventDefault(); submit(); }}
    onKeyDown={event => {
      event.stopPropagation();
      if (event.key === "Escape") { event.preventDefault(); props.cancel(); }
    }}>
    <Show when={initial.pad != null} fallback={
      <label>{t("clipEditor.pitch")}
        <input required type="number" min={0} max={127} value={key()} disabled={props.disabled}
          aria-label={t("clipEditor.pitch")} onInput={e => setKey(e.currentTarget.value)} />
        <span>{pitchName()}</span>
      </label>
    }>
      <label>{t("clipEditor.pad")}
        <select required aria-label={t("clipEditor.pad")} value={key()} disabled={props.disabled}
          onChange={e => setKey(e.currentTarget.value)}>
          <For each={props.pads}>{name => <option value={name}>{name}</option>}</For>
        </select>
      </label>
    </Show>
    <label>{t("clipEditor.localStart")}
      <input required aria-label={t("clipEditor.localStart")} value={start()} disabled={props.disabled}
        onInput={e => setStart(e.currentTarget.value)} />
    </label>
    <label>{t("clipEditor.gate")}
      <input required aria-label={t("clipEditor.gate")} value={gate()} disabled={props.disabled}
        onInput={e => setGate(e.currentTarget.value)} />
    </label>
    <label>{t("menu.note.velocity")}
      <input type="number" min={1} max={127} required={initial.velocity != null} value={velocity()}
        aria-label={t("menu.note.velocity")} placeholder="—" disabled={props.disabled}
        onInput={e => { setIncomplete(e.currentTarget.validity.badInput); setVelocity(e.currentTarget.value); }} />
    </label>
    <button type="submit" disabled={props.disabled || (!!props.selected && !changed())}>
      {t(props.selected ? "toolbar.apply" : "clipEditor.insert")}</button>
    <Show when={!props.selected || changed()}>
      <button type="button" onClick={props.cancel}>{t("dialog.cancel")}</button>
    </Show>
  </form>;
}
