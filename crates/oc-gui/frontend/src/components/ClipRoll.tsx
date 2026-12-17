import { focusEditorSelection } from "../utils/editorFocus";
import { createRollZoom } from "./ClipRollZoom";
import { createEffect, createMemo, createSelector, createSignal, For, on, onCleanup, Show } from "solid-js";
import { isSecondaryClick } from "../stores/gesture";
import { type DraftReader, hasClipDraft, holdDocumentWrite, useDocumentDraft } from "../stores/documentAdmission";
import { gridDivision, snapQuarterToGrid } from "../stores/grid";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { presetOccurrence } from "../stores/clipInstruments";
import { terminalEditing } from "../stores/externalProjectChanges";
import { editClipNote, type ClipNoteChange, type ClipNoteUpdate, type ClipScope } from "../stores/projectApi";
import { pitchToMidi, pitchToString } from "../types/project";
import { timedSounds, type Part, type Preset, type Step } from "../utils/clipMusic";
import { midiNoteName, pitchLabel } from "../utils/keyswitches";
import { beginPointerDrag } from "../utils/pointerDrag";
import type { ProjectClock } from "../utils/projectClock";
import { ClipNoteFields, type NoteFields } from "./ClipNoteFields";

const t = i18n.t;
const fmt = (n: number) => Number(n.toFixed(5));
const fraction = (num: number, den: number) => num % den ? num + "/" + den + "q" : num / den + "q";
const snapped = (q: number) => fraction(Math.round(q * gridDivision()), gridDivision());
type Lane = number | string;
type Note = NoteFields & {
  event: number; member: number; count: number; lane: Lane; label: string;
  start: number; duration: number; channel?: number;
};
interface Props {
  placement: number;
  scope: ClipScope;
  part: Part;
  preset?: Preset;
  step?: Step;
  clock: ProjectClock;
  origin: number;
  length: number;
}

function performance(props: Props) {
  const notes: Note[] = [];
  const flats = new Map<number, string | null>();
  const kit = props.preset?.source.Kit;
  const pads = new Set(kit?.pads.map(pad => pad.name));
  const keys = new Map(kit?.pads.filter(pad => pad.note).map(pad => [pitchToMidi(pad.note), pad.name]));
  let low = kit ? Infinity : 0, high = kit ? -Infinity : 127, end = props.length;
  for (const { event, sound, start, duration } of timedSounds(props.part, props.step, props.clock, props.origin)) {
    end = Math.max(end, start + duration);
    const gate = sound.performance.duration;
    const position = event.position as { authored?: string; exact?: { musical: { num: number; den: number }; has_time: boolean } } | undefined;
    const value = position?.exact?.musical;
    const startText = position?.authored ?? (value && !position?.exact?.has_time
      ? fraction(value.num, value.den) : fmt(start) + "q");
    const data = { event: event.id, start, duration, channel: event.channel ?? props.part.midi_channel,
      velocity: sound.performance.velocity, startText, gate: gate ? fraction(gate.num, gate.den) : "1q" };
    if ("pads" in sound) sound.pads.forEach((label, member) => {
      pads.add(label);
      notes.push({ ...data, member, label, lane: label, pad: label, count: sound.pads.length });
    });
    else sound.pitches.forEach((pitch, member) => {
      const midi = pitchToMidi(pitch);
      const pad = keys.get(midi);
      if (!pad) { low = Math.min(low, midi); high = Math.max(high, midi); }
      const spelling = pitchToString(pitch);
      if (!pad) {
        const flat = flats.get(midi);
        // An enharmonic lane uses the default MIDI name when its spelling varies.
        flats.set(midi, pitch.accidental === "Flat" && (flat === undefined || flat === spelling) ? spelling : null);
      }
      notes.push({ ...data, member, label: pad ?? spelling, spelling, lane: pad ?? midi, pitch: midi, count: sound.pitches.length });
    });
  }
  notes.sort((a, b) => a.start - b.start);
  const lanes: Lane[] = [...pads];
  for (let pitch = high; pitch >= low; pitch--) if (!keys.has(pitch)) lanes.push(pitch);
  return { notes, lanes, flats, pads: [...pads], end: Math.max(1, end), indices: new Map(lanes.map((lane, i) => [lane, i])) };
}

function description(note: Note) {
  const details = [note.label, t("clipEditor.localStart") + " " + fmt(note.start) + "q", fmt(note.duration) + "q"];
  if (note.channel != null) details.push(t("clipEditor.channel") + " " + note.channel);
  if (note.velocity != null) details.push(t("menu.note.velocity") + " " + note.velocity);
  return details.join(" · ");
}

type Ghost = { lane: Lane; start: number; duration: number; patch: ClipNoteUpdate };

// The roll follows the instrument, independently of which audio port is inspected.
export function ClipRoll(props: Props) {
  const roll = createMemo(() => performance(props));
  type NotePick = Pick<Note, "event" | "member">;
  const [pick, setPick] = createSignal<NotePick & { generation: number }>();
  const select = ({ event, member }: NotePick) => setPick({ event, member, generation: store.documentIdentity().generation });
  // An isolated preset edit or routing change copies all events, including
  // rests and controllers. Remap only a proven copy of the selected part.
  createEffect(on(() => ({ part: props.part, placement: props.placement, source: store.authored() }),
    ({ part, placement, source }, previous) => {
      const current = pick();
      if (!current || current.generation !== store.documentIdentity().generation || !previous ||
        previous.source === source || previous.placement !== placement) return;
      const old = previous.part;
      if (old.id === part.id || old.name !== part.name || old.events.length !== part.events.length) return;
      const swap = presetOccurrence(source);
      const replaced = swap && swap.placement_id === placement && swap.instrument_id === old.id &&
        props.preset?.id === swap.preset_id;
      const routed = store.outputOccurrence(source) === placement && old.preset === part.preset;
      if (!replaced && !routed) return;
      const event = part.events[old.events.findIndex(e => e.id === current.event)];
      if (event && current.member < (event.kind.Notes?.pitches.length ?? event.kind.Hits?.pads.length ?? 0))
        select({ event: event.id, member: current.member });
    }));
  const selected = createMemo(() => {
    const current = pick();
    if (!current || current.generation !== store.documentIdentity().generation) return roll().notes[0];
    return roll().notes.find(note => note.event === current.event && note.member === current.member) ?? roll().notes[0];
  });
  const title = () => t(props.preset?.source.Kit ? "clipEditor.drums" : "clipEditor.roll");
  const [insertion, insert] = createSignal<NoteFields>();
  const [ghost, preview] = createSignal<Ghost>();
  const currentLane = createSelector(() => ghost()?.lane ?? insertion()?.pad ?? insertion()?.pitch ?? selected()?.lane);
  const [reset, setReset] = createSignal(0);
  const [dragging, setDragging] = createSignal(false);
  useDocumentDraft(() => dragging() || ghost() || undefined, "note");
  // The load flag is a synchronous guard. A replacement publishes a new
  // generation after the snapshot and must also release the old edit lock.
  const blocked = () => terminalEditing() || store.clipMenuPending() || !!store.dslDraft() || store.documentLoadPending;
  const mutationBlocked = () => blocked() || hasClipDraft();
  const context = createMemo(() => ({
    // A published Save As can change only the path. Retire the old fields
    // and pointer gesture before scopedEdit reads the new publication epoch.
    generation: store.documentIdentity().generation, path: store.filePath(), revision: store.documentRevision(),
    placement: props.placement,
    part: props.part, scope: props.scope, note: selected(), draft: store.dslDraft(), division: gridDivision(),
  }));
  let viewport!: HTMLDivElement;
  let lanes!: HTMLDivElement;
  let grid!: HTMLDivElement;
  let add!: HTMLButtonElement;
  let cancel: (() => void) | undefined;
  const zoom = createRollZoom(
    () => ({ viewport, grid, lanes }),
    () => roll().end,
    () => roll().pads.length ? 96 : 52,
    () => cancel?.(),
  );
  const defaultLane = () => roll().pads[0] ?? 60;
  const active = () => viewport.querySelector<HTMLButtonElement>(".ce-key[aria-pressed=true]");
  const focusNote = () => (active() ?? add)?.focus({ preventScroll: true });
  createEffect(on(context, () => { cancel?.(); insert(undefined); }));
  createEffect(() => { if (terminalEditing()) cancel?.(); });
  onCleanup(() => cancel?.());
  createEffect(() => {
    const note = selected();
    // Empty parts open at the same pad or pitch as Insert.
    const row = note ? undefined : roll().indices.get(defaultLane());
    if (!note && row == null) return;
    const reveal = () => {
      const height = viewport.clientHeight, width = viewport.clientWidth - grid.offsetLeft;
      if (height <= 0 || width <= 0) return false;
      const target = row == null ? active() : lanes.children.item(row);
      if (!(target instanceof HTMLElement)) return false;
      const top = target.offsetTop, left = note ? target.offsetLeft : 0;
      const span = note ? target.offsetWidth : 0;
      if (top < viewport.scrollTop || top + target.offsetHeight > viewport.scrollTop + height)
        viewport.scrollTop = Math.max(0, top - Math.max(0, height - target.offsetHeight) / 2);
      if (left < viewport.scrollLeft || left + span > viewport.scrollLeft + width)
        viewport.scrollLeft = Math.max(0, left - Math.max(0, width - span) / 4);
      return true;
    };
    // In the compact editor a part can change while the roll is display:none.
    // Wait for its first usable layout only. Later resizes respect manual scroll.
    if (reveal() || typeof ResizeObserver === "undefined") return;
    let waiting = true;
    const observer = new ResizeObserver(() => {
      if (waiting && reveal()) stop();
    });
    function stop() {
      waiting = false;
      observer.disconnect();
    }
    observer.observe(viewport);
    onCleanup(stop);
  });
  async function commit(change: ClipNoteChange, owner?: DraftReader) {
    if (blocked() || store.documentDecisionActive()) return;
    const before = context();
    let latest = before;
    const opener = document.activeElement;
    const panel = viewport.closest(".ce-performance");
    let restore = false;
    try {
      const ok = await store.scopedEdit(before.revision, async base => {
        const next = await editClipNote(base, {
          placement_id: before.placement, instrument_id: before.part.id, scope: before.scope, change,
        });
        // Capture focus before publication replaces the key buttons. Disabling
        // a submitted field can also move focus to the document body.
        latest = context();
        const focused = document.activeElement;
        restore = !!panel?.contains(focused) || (focused === document.body &&
          !!opener?.matches(":disabled") && !!panel?.contains(opener));
        return next;
      }, owner);
      if (!ok || !viewport.isConnected || store.documentIdentity().generation !== before.generation ||
        latest.revision !== before.revision || props.placement !== latest.placement ||
        props.part.name !== latest.part.name) return;
      // Navigation remains available during an edit. Resolve the latest pick
      // by authored order because isolating a placement replaces every ID.
      const note = latest.note;
      const prior = latest.part.events;
      const events = props.part.events;
      if (latest === before && change.action === "insert") {
        const added = events.at(-1);
        if (added) select({ event: added.id, member: 0 });
      } else if (note && (change.action !== "delete" || note.event !== change.event_id)) {
        let index = prior.findIndex(e => e.id === note.event);
        // Delete either leaves a rest in place or removes one event.
        if (change.action === "delete" && events.length < prior.length &&
          prior.findIndex(e => e.id === change.event_id) < index) index--;
        if (events[index]) select({ event: events[index].id, member: note.member });
      }
      insert(undefined);
      if (restore && (document.activeElement === opener || document.activeElement === document.body)) focusNote();
    } catch (error) {
      if (context() === before) store.setError((error as { message?: string })?.message ?? String(error));
    }
  }
  function update(note: Note, patch: ClipNoteUpdate) {
    if (Object.keys(patch).length) void commit({ action: "update", event_id: note.event, member: note.member, ...patch });
  }
  function mappedPitch(lane: string) {
    const pad = props.preset?.source.Kit?.pads.find(p => p.name === lane);
    return pad?.note ? pitchToMidi(pad.note) : undefined;
  }
  function beginInsert(lane?: Lane, start?: number) {
    if (mutationBlocked()) return;
    const note = selected();
    const key = lane ?? note?.lane ?? defaultLane();
    // Kits can be authored with pitched notes or pad names. Do not mix
    // those two event families when a mapped note displays a pad label.
    const pitch = typeof key === "number" ? key : note?.pitch != null ? mappedPitch(key) : undefined;
    insert({ ...(pitch != null ? { pitch } : { pad: String(key) }),
      startText: snapped(start ?? (note ? note.start + note.duration : 0)), gate: fraction(1, gridDivision()), velocity: 96 });
  }
  function moveKey(note: Note, lane: Lane): ClipNoteUpdate | undefined {
    if (note.lane === lane) return {};
    if (note.pad != null) return typeof lane === "string" ? { pad: lane } : undefined;
    if (typeof lane === "number") return { pitch: lane };
    const pitch = mappedPitch(lane);
    return pitch != null ? { pitch } : undefined;
  }
  function navigate(event: KeyboardEvent, index: number) {
    if (terminalEditing() || event.altKey || event.metaKey || event.ctrlKey) return;
    const notes = roll().notes;
    const note = notes[index];
    const key = event.key;
    if (!["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End", "Delete", "Backspace", "Insert", "Enter"].includes(key)) return;
    event.stopPropagation();
    event.preventDefault();
    const direction = key === "ArrowLeft" || key === "ArrowUp" ? -1 : 1;
    if (key === "Enter") {
      viewport.parentElement?.querySelector<HTMLElement>(".ce-note-fields :is(input,select)")?.focus();
    } else if (key === "Insert") beginInsert();
    else if (key === "Delete" || key === "Backspace") {
      if (!event.repeat) void commit({ action: "delete", event_id: note.event });
    } else if (key === "ArrowUp" || key === "ArrowDown") {
      if (event.shiftKey) update(note, { velocity: Math.max(1, Math.min(127, (note.velocity ?? 96) - direction)) });
      else {
        const lane = roll().lanes[roll().indices.get(note.lane)! + direction];
        if (lane != null) update(note, moveKey(note, lane) ?? {});
      }
    } else if (event.shiftKey && key.startsWith("Arrow")) {
      const q = snapQuarterToGrid(note.start + direction / gridDivision(), gridDivision());
      if (q !== note.start) update(note, { start: snapped(q) });
    } else {
      const next = key === "Home" ? 0 : key === "End" ? notes.length - 1 : index + direction;
      if (notes[next]) {
        select(notes[next]);
        focusNote();
      }
    }
  }
  function cell(x: number, y: number) {
    const rect = grid.getBoundingClientRect(), view = viewport.getBoundingClientRect();
    const row = viewport.querySelector(".ce-lanes > div")?.getBoundingClientRect().height;
    if (!row || !rect.width || x < Math.max(rect.left, view.left, lanes.getBoundingClientRect().right) ||
      x >= Math.min(rect.right, view.right) || y < Math.max(rect.top, view.top) || y >= Math.min(rect.bottom, view.bottom)) return;
    const lane = roll().lanes[Math.floor((y - rect.top) / row)];
    if (lane != null) return { lane, q: (x - rect.left) / rect.width * roll().end };
  }
  function gesture(e: PointerEvent & { currentTarget: HTMLButtonElement }, note: Note) {
    if (e.button !== 0 || isSecondaryClick(e) || mutationBlocked() || store.documentDecisionActive()) return;
    select(note);
    insert(undefined);
    e.currentTarget.focus({ preventScroll: true });
    const before = context();
    const origin = cell(e.clientX, e.clientY);
    if (!origin) return;
    const resize = (e.target as Element).classList.contains("ce-resize");
    const proposal = (x: number, y: number): Ghost | undefined => {
      if (context() !== before || blocked()) return;
      const to = cell(x, y);
      if (!to || Math.hypot(e.clientX - x, e.clientY - y) < 4) return;
      const dx = to.q - origin.q;
      if (resize) {
        if (Math.abs(e.clientX - x) < 3) return;
        const duration = Math.max(1 / gridDivision(), snapQuarterToGrid(note.duration + dx, gridDivision()));
        if (duration !== note.duration) return { lane: note.lane, start: note.start, duration, patch: { duration: snapped(duration) } };
        return;
      }
      const patch = moveKey(note, to.lane);
      if (!patch) return;
      const start = Math.abs(e.clientX - x) < 3 ? note.start : snapQuarterToGrid(note.start + dx, gridDivision());
      if (start !== note.start) patch.start = snapped(start);
      if (Object.keys(patch).length) return { lane: to.lane, start, duration: note.duration, patch };
    };
    cancel?.();
    const releaseDrag = holdDocumentWrite(() => before.generation === store.documentIdentity().generation);
    setDragging(true);
    cancel = beginPointerDrag({ element: e.currentTarget, pointerId: e.pointerId, cursor: resize ? "ew-resize" : "move",
      onMove: (x, y) => preview(proposal(x, y)),
      onEnd(committed, release) {
        cancel = undefined;
        setDragging(false);
        preview(undefined);
        try {
          const final = committed && release && proposal(release.clientX, release.clientY);
          if (final) update(note, final.patch);
        } finally { releaseDrag(); }
      },
    });
  }
  const geometry = (note: { lane: Lane; start: number; duration: number }) => ({
    left: 100 * note.start / roll().end + "%",
    width: 100 * note.duration / roll().end + "%",
    top: "calc(" + roll().indices.get(note.lane) + " * var(--ce-height) + 2px)",
  });
  const fields = createMemo(() => ({ owner: context(), data: insertion() ?? selected(), insert: !!insertion(), reset: reset() }));
  return <section class="ce-performance" role="group" aria-label={title()}>
    <header><strong>{title()}</strong><span>{props.part.name}</span>
      <zoom.Controls />
      <label>{t("clipEditor.channel")} <select aria-label={t("clipEditor.channel")} disabled={mutationBlocked()} value={props.part.midi_channel ?? ""}
        onChange={e => {
          const channel = Number(e.currentTarget.value) || null;
          e.currentTarget.value = String(props.part.midi_channel ?? "");
          void commit({ action: "channel", channel });
        }}>
        <option value="">{t("clipEditor.default")}</option>
        <For each={Array.from({ length: 16 }, (_, i) => i + 1)}>{n => <option value={n}>{n}</option>}</For>
      </select></label>
      <Show when={props.part.transpose}>{shift =>
        <span>{t("clip.info.transpose")} {fmt(shift().semitones + (shift().cents ?? 0) / 100)}</span>}
      </Show>
      <Show when={!insertion()}>
        <button ref={add} type="button" disabled={mutationBlocked()} onClick={() => beginInsert()}>{t("clipEditor.insert")}</button>
        <Show when={selected()}>{note =>
          <button type="button" disabled={mutationBlocked()} onClick={() => void commit({ action: "delete", event_id: note().event })}>
            {t("clipEditor.deleteEvent")}</button>}
        </Show>
      </Show>
    </header>
    <div class="ce-roll" ref={viewport} tabIndex={-1} style={{ "--ce-height": zoom.height() }}>
      <div class="ce-board" style={zoom.board()}>
        <div class="ce-lanes" ref={lanes}>
          <For each={roll().lanes}>{lane => {
            if (typeof lane === "string") return <div title={lane} classList={{ "ce-current": currentLane(lane) }}>{lane}</div>;
            const midi = midiNoteName(lane);
            const flat = () => roll().flats.get(lane);
            const name = () => pitchLabel(flat() ?? midi);
            const hint = () => flat() ? name() + " / " + pitchLabel(midi) : name();
            return <div class="ce-pitch" classList={{ accidental: midi.includes("#"),
              "ce-octave": lane % 12 === 0, "ce-current": currentLane(lane),
            }} title={hint()}>{name()}</div>;
          }}</For>
        </div>
        <div class="ce-grid" classList={{ "ce-small-rows": zoom.compact() }} ref={grid} style={{ "--ce-quarter": 100 / roll().end + "%" }}
          onDblClick={e => {
            if (e.target !== grid) return;
            const hit = cell(e.clientX, e.clientY);
            if (hit) beginInsert(hit.lane, hit.q);
          }}>
          <For each={roll().notes}>{(note, i) =>
            <button type="button" class="ce-key" title={description(note)} aria-label={description(note)}
              aria-pressed={note === selected()} tabIndex={note === selected() ? 0 : -1}
              onClick={e => { select(note); insert(undefined); focusEditorSelection(e); }} onKeyDown={event => navigate(event, i())}
              onPointerDown={e => gesture(e, note)} style={geometry(note)}>
              <span class="ce-key-name">{typeof note.lane === "number" ? pitchLabel(note.label) : note.label}</span>
              <span class="ce-resize" />
            </button>
          }</For>
          <Show when={ghost()}>{preview => <div class="ce-ghost" style={geometry(preview())} />}</Show>
        </div>
      </div>
    </div>
    <Show when={!insertion() && (selected()?.count ?? 0) > 1}>
      <div class="ce-chord">{t("clipEditor.chord", { n: selected()!.count })}</div>
    </Show>
    <footer>
      <Show when={fields()} keyed>{field =>
        <Show when={field.data} fallback={t("clipEditor.noNotes")}>{data =>
          <ClipNoteFields initial={data()} selected={field.insert ? undefined : field.owner.note} pads={roll().pads} disabled={blocked()}
            submit={(change, owner) => { if (fields() === field) void commit(change, owner); }}
            cancel={() => { insert(undefined); setReset(v => v + 1); focusNote(); }} />}
        </Show>}
      </Show>
    </footer>
  </section>;
}
