import { store } from "../stores/project";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { i18n } from "../stores/i18n";
import { pitchToMidi, pitchToString } from "../types/project";
import { timedSounds, type Part, type Preset, type Step } from "../utils/clipMusic";
import { midiNoteName } from "../utils/keyswitches";
import type { ProjectClock } from "../utils/projectClock";

const t = i18n.t;
const fmt = (n: number) => Number(n.toFixed(5));
type Note = {
  event: number; member: number; lane: number | string; label: string;
  start: number; duration: number; channel?: number; velocity?: number;
};
interface Props {
  part: Part;
  preset?: Preset;
  step?: Step;
  clock: ProjectClock;
  origin: number;
  length: number;
}

function performance(props: Props) {
  const notes: Note[] = [];
  const kit = props.preset?.source.Kit;
  const pads = new Set(kit?.pads.map(pad => pad.name));
  const keys = new Map(kit?.pads.filter(pad => pad.note).map(pad => [pitchToMidi(pad.note), pad.name]));
  let low = Infinity, high = -Infinity, end = props.length;
  for (const { event, sound, start, duration } of timedSounds(props.part, props.step, props.clock, props.origin)) {
    end = Math.max(end, start + duration);
    const data = { event: event.id, start, duration, channel: event.channel ?? props.part.midi_channel,
      velocity: sound.performance.velocity };
    if ("pads" in sound) sound.pads.forEach((label, member) => {
      pads.add(label);
      notes.push({ ...data, member, label, lane: label });
    });
    else sound.pitches.forEach((pitch, member) => {
      const midi = pitchToMidi(pitch);
      const pad = keys.get(midi);
      if (!pad) { low = Math.min(low, midi); high = Math.max(high, midi); }
      notes.push({ ...data, member, label: pad ?? pitchToString(pitch), lane: pad ?? midi });
    });
  }
  notes.sort((a, b) => a.start - b.start);
  const lanes: (string | number)[] = [...pads];
  for (let pitch = high; pitch >= low; pitch--) lanes.push(pitch);
  return { notes, lanes, end: Math.max(1, end), indices: new Map(lanes.map((lane, i) => [lane, i])) };
}

function description(note: Note) {
  const details = [note.label, t("clipEditor.localStart") + " " + fmt(note.start) + "q", fmt(note.duration) + "q"];
  if (note.channel != null) details.push(t("clipEditor.channel") + " " + note.channel);
  if (note.velocity != null) details.push(t("menu.note.velocity") + " " + note.velocity);
  return details.join(" · ");
}

// The roll follows the instrument, independently of which audio port is inspected.
export function ClipRoll(props: Props) {
  const roll = createMemo(() => performance(props));
  type NotePick = Pick<Note, "event" | "member">;
  const [pick, setPick] = createSignal<NotePick & { generation: number }>();
  const select = ({ event, member }: NotePick) => setPick({ event, member, generation: store.documentIdentity().generation });
  const selected = createMemo(() => {
    const current = pick();
    if (!current || current.generation !== store.documentIdentity().generation) return roll().notes[0];
    return roll().notes.find(note => note.event === current.event && note.member === current.member) ?? roll().notes[0];
  });
  const title = () => t(props.preset?.source.Kit ? "clipEditor.drums" : "clipEditor.roll");
  let viewport!: HTMLDivElement;
  createEffect(() => {
    if (!selected()) return;
    const key = viewport.querySelector<HTMLElement>(".ce-key[aria-pressed=true]");
    if (!key) return;
    const top = key.offsetTop, left = key.offsetLeft;
    if (top < viewport.scrollTop || top + key.offsetHeight > viewport.scrollTop + viewport.clientHeight)
      viewport.scrollTop = Math.max(0, top - viewport.clientHeight / 2);
    if (left < viewport.scrollLeft || left + key.offsetWidth + ((key.offsetParent as HTMLElement | null)?.offsetLeft ?? 0) > viewport.scrollLeft + viewport.clientWidth)
      viewport.scrollLeft = Math.max(0, left - viewport.clientWidth / 4);
  });
  function navigate(event: KeyboardEvent, index: number) {
    const notes = roll().notes;
    const next = event.key === "ArrowLeft" ? index - 1 : event.key === "ArrowRight" ? index + 1
      : event.key === "Home" ? 0 : event.key === "End" ? notes.length - 1 : undefined;
    if (next == null) return;
    event.stopPropagation();
    event.preventDefault();
    if (notes[next]) {
      select(notes[next]);
      viewport.querySelectorAll<HTMLButtonElement>(".ce-key")[next]?.focus({ preventScroll: true });
    }
  }
  return <section class="ce-performance" role="group" aria-label={title()}>
    <header><strong>{title()}</strong><span>{props.part.name}</span>
      <span>{t("clipEditor.channel")} {props.part.midi_channel ?? t("clipEditor.default")}</span>
      <Show when={props.part.transpose}>{shift =>
        <span>{t("clip.info.transpose")} {fmt(shift().semitones + (shift().cents ?? 0) / 100)}</span>}
      </Show>
    </header>
    <div class="ce-roll" ref={viewport}>
      <div class="ce-board" style={{ "min-width": Math.min(64000, 96 + roll().end * 50) + "px" }}>
        <div class="ce-lanes">
          <For each={roll().lanes}>{lane => {
            const name = typeof lane === "number" ? midiNoteName(lane) : lane;
            return <div classList={{ accidental: typeof lane === "number" && name.includes("#") }} title={name}>{name}</div>;
          }}</For>
        </div>
        <div class="ce-grid" style={{ "--ce-quarter": 100 / roll().end + "%" }}>
          <For each={roll().notes}>{(note, i) =>
            <button type="button" class="ce-key" title={description(note)} aria-label={description(note)}
              aria-pressed={note === selected()} tabIndex={note === selected() ? 0 : -1}
              onClick={() => select(note)} onKeyDown={event => navigate(event, i())}
              style={{
                left: 100 * note.start / roll().end + "%",
                width: 100 * note.duration / roll().end + "%",
                top: "calc(" + roll().indices.get(note.lane) + " * var(--ce-height) + 2px)",
              }}>{note.label}</button>
          }</For>
        </div>
      </div>
    </div>
    <footer>{selected() ? description(selected()) : t("clipEditor.noNotes")}</footer>
  </section>;
}
