import { focusEditorSelection } from "../utils/editorFocus";
import { createRollZoom } from "./ClipRollZoom";
import { createEffect, createMemo, createSelector, createSignal, For, Index, on, onCleanup, Show } from "solid-js";
import { createRollGestures, fraction, type Lane } from "./ClipRollGestures";
import { createClipRollGrid } from "./ClipRollGrid";
import "./ClipRoll.css";
import { type DraftReader, hasClipDraft, useDocumentDraft } from "../stores/documentAdmission";
import { gridDivision, setGridDivision, GRID_OPTIONS, gridOptionLabel, snapQuarterToGrid } from "../stores/grid";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { presetOccurrence } from "../stores/clipInstruments";
import { terminalEditing } from "../stores/externalProjectChanges";
import { editClipNote, type ClipEditTarget, type ClipNoteChange, type ClipNoteUpdate } from "../stores/projectApi";
import { pitchToMidi, pitchToString } from "../types/project";
import { quarterFraction, timedSounds, type Part, type Preset, type QuarterFraction, type Step } from "../utils/clipMusic";
import { midiNoteName, pitchLabel } from "../utils/keyswitches";

import type { ProjectClock } from "../utils/projectClock";
import { ClipNoteFields, type NoteFields } from "./ClipNoteFields";

const t = i18n.t;
const fmt = (n: number) => Number(n.toFixed(5));
const snapped = (q: number) => fraction(Math.round(q * gridDivision()), gridDivision());

type Note = NoteFields & {
  event: number; member: number; count: number; lane: Lane; label: string;
  start: number; duration: number; channel?: number;
  exactStart: QuarterFraction; exactDuration: QuarterFraction;
};
interface Props {
  target: ClipEditTarget;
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
  for (const { event, sound, start, duration, exactStart, exactDuration } of timedSounds(props.part, props.step, props.clock, props.origin, true)) {
    end = Math.max(end, start + duration);
    const gate = sound.performance.duration;
    const position = event.position as { authored?: string; exact?: { musical: { num: number; den: number }; has_time: boolean } } | undefined;
    const value = position?.exact?.musical;
    const startText = position?.authored ?? (value && !position?.exact?.has_time
      ? fraction(value.num, value.den) : fmt(start) + "q");
    const data = { event: event.id, start, duration, channel: event.channel ?? props.part.midi_channel,
      exactStart: exactStart ?? quarterFraction(start), exactDuration: exactDuration ?? quarterFraction(duration),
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

// The roll follows the instrument, independently of which audio port is inspected.
export function ClipRoll(props: Props) {
  const roll = createMemo(() => performance(props));
  type NotePick = Pick<Note, "event" | "member">;
  const [pick, setPick] = createSignal<NotePick & { generation: number }>();
  const [selection, setSelection] = createSignal<{ roll: ReturnType<typeof performance>; notes: Note[] }>();
  const select = ({ event, member }: NotePick) => {
    setSelection(undefined);
    setPick({ event, member, generation: store.documentIdentity().generation });
  };
  // An isolated preset edit or routing change copies all events, including
  // rests and controllers. Remap only a proven copy of the selected part.
  createEffect(on(() => ({ part: props.part, placement: props.target.placement_id, source: store.authored() }),
    ({ part, placement, source }, previous) => {
      const current = pick();
      if (placement === undefined || !current || current.generation !== store.documentIdentity().generation || !previous ||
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
  const [reset, setReset] = createSignal(0);
  const [inspecting, setInspecting] = createSignal(false);
  const chosen = createMemo(() => {
    const group = selection();
    return group && group.roll === roll() ? group.notes : selected() ? [selected()!] : [];
  });
  const chosenSet = createMemo(() => new Set(chosen()));
  function highlight(notes: Note[]) {
    if (notes.length) select(notes[0]);
    setSelection({ roll: roll(), notes });
  }
  // The load flag is a synchronous guard. A replacement publishes a new
  // generation after the snapshot and must also release the old edit lock.
  const blocked = () => terminalEditing() || store.clipMenuPending() || !!store.dslDraft() || store.documentLoadPending;
  const mutationBlocked = () => blocked() || hasClipDraft();
  const context = createMemo(() => ({
    // A published Save As can change only the path. Retire the old fields
    // and pointer gesture before scopedEdit reads the new publication epoch.
    generation: store.documentIdentity().generation, path: store.filePath(), revision: store.documentRevision(),
    target: props.target,
    part: props.part, note: selected(), draft: store.dslDraft(), division: gridDivision(),
  }));
  let viewport!: HTMLDivElement;
  let lanes!: HTMLDivElement;
  let grid!: HTMLDivElement;
  let add!: HTMLButtonElement;
  const gestures = createRollGestures<Note>({
    grid: () => grid, roll, context, cell, highlight, chosen, moveKey,
    blocked: mutationBlocked, stale: () => !!blocked() || store.documentDecisionActive(),
    insert: ({ lane, q }, length) => ({
      action: "insert", ...noteKey(lane), start: snapped(q), duration: snapped(length), velocity: 96,
    }),
    submit: commit,
  });
  const timeline = createClipRollGrid(() => ({ viewport, grid }), () => props.clock, () => props.origin, () => roll().end);
  useDocumentDraft(() => gestures.dragging() || undefined, "note");
  const currentLane = createSelector(() => gestures.ghosts()[0]?.lane ?? insertion()?.pad ?? insertion()?.pitch ?? chosen()[0]?.lane);
  const cancel = gestures.cancel;
  const zoom = createRollZoom(
    () => ({ viewport, grid, lanes }),
    () => roll().end,
    () => roll().pads.length ? 96 : 52,
    () => cancel?.(),
  );
  const defaultLane = () => roll().pads[0] ?? 60;
  const active = () => viewport.querySelector<HTMLButtonElement>(".ce-key[tabindex='0']");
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
  // Authored order survives occurrence isolation even when identities change.
  // A split leaves the untouched members before the moved members. Follow
  // actual published group sizes, including unsplit pitch-only gestures.
  function movedSelection(prior: Part, change: Extract<ClipNoteChange, { action: "batch" }>) {
    const edited = new Map<number, Set<number>>();
    for (const operation of change.changes) {
      if (operation.action !== "update") return [];
      const members = edited.get(operation.event_id) ?? new Set<number>();
      members.add(operation.member);
      edited.set(operation.event_id, members);
    }
    const picked = new Map<number, Set<number>>();
    let index = 0;
    for (const event of prior.events) {
      const current = props.part.events[index++];
      const members = edited.get(event.id);
      if (!current || !members) continue;
      const count = event.kind.Notes?.pitches.length ?? event.kind.Hits?.pads.length;
      const retained = current.kind.Notes?.pitches.length ?? current.kind.Hits?.pads.length;
      if (count === retained) picked.set(current.id, members);
      else {
        const split = props.part.events[index++];
        if (!split || (split.kind.Notes?.pitches.length ?? split.kind.Hits?.pads.length) !== members.size) return [];
        picked.set(split.id, new Set(Array.from({ length: members.size }, (_, i) => i)));
      }
    }
    return roll().notes.filter(n => picked.get(n.event)?.has(n.member));
  }
  async function commit(change: ClipNoteChange, owner?: DraftReader) {
    if (blocked() || store.documentDecisionActive()) return;
    const before = context();
    let latest = before;
    const opener = document.activeElement;
    const panel = viewport.closest(".ce-performance");
    let restore = false;
    try {
      const ok = await store.scopedEdit(before.revision, async base => {
        const next = await editClipNote(base, before.target, before.part.id, change);
        // Capture focus before publication replaces the key buttons. Disabling
        // a submitted field can also move focus to the document body.
        latest = context();
        const focused = document.activeElement;
        restore = !!panel?.contains(focused) || (focused === document.body &&
          !!opener?.matches(":disabled") && !!panel?.contains(opener));
        return next;
      }, owner);
      if (!ok || !viewport.isConnected || store.documentIdentity().generation !== before.generation ||
        latest.revision !== before.revision || props.target.placement_id !== latest.target.placement_id ||
        (latest.target.scope === "definition" && props.target.clip_id !== latest.target.clip_id) ||
        props.part.name !== latest.part.name) return;
      // Navigation remains available during an edit. Resolve the latest pick
      // by authored order because isolating a placement replaces every ID.
      const note = latest.note;
      const prior = latest.part.events;
      const events = props.part.events;
      if (latest === before && change.action === "batch") {
        highlight(movedSelection(latest.part, change));
      } else if (latest === before && change.action === "insert") {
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
  function noteKey(key: Lane) {
    // Pitched kit notes and authored pad names belong to distinct event families.
    const pitch = typeof key === "number" ? key : selected()?.pitch != null ? mappedPitch(key) : undefined;
    return pitch != null ? { pitch } : { pad: String(key) };
  }
  function beginInsert(lane?: Lane, start?: number) {
    if (mutationBlocked()) return;
    const note = selected();
    const key = lane ?? note?.lane ?? defaultLane();
    setInspecting(true);
    insert({ ...noteKey(key),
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
      setInspecting(true);
      viewport.parentElement?.querySelector<HTMLElement>(".ce-note-fields :is(input,select)")?.focus();
    } else if (key === "Insert") beginInsert();
    else if (key === "Delete" || key === "Backspace") {
      if (!event.repeat && chosen().length) gestures.remove(chosenSet().has(note) ? chosen() : [note]);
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
  function shortcuts(e: KeyboardEvent) {
    if (e.isComposing || terminalEditing() || mutationBlocked()) return;
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "a") {
      highlight(roll().notes);
    } else if (e.key === "Delete" || e.key === "Backspace") {
      if (!e.repeat) gestures.remove(chosen());
    } else if (e.key === "Escape") {
      highlight([]);
      grid.focus({ preventScroll: true });
    } else return;
    e.stopPropagation();
    e.preventDefault();
  }
  const geometry = (note: { lane: Lane; start: number; duration: number }) => ({
    left: 100 * note.start / roll().end + "%",
    width: 100 * note.duration / roll().end + "%",
    top: "calc(" + roll().indices.get(note.lane) + " * var(--ce-height) + 2px)",
  });
  const fields = createMemo(() => ({ owner: context(), data: insertion() ?? selected(), insert: !!insertion(), reset: reset() }));
  return <section class="ce-performance" role="group" aria-label={title()}>
    <header><strong>{title()}</strong>
      <For each={["draw", "select"] as const}>{mode => {
        const label = () => t(mode === "draw" ? "pianoroll.drawTool" : "pianoroll.selectTool");
        return <button type="button" class="ce-tool" aria-label={label()} title={label()}
          aria-pressed={gestures.tool() === mode} onClick={() => { gestures.setTool(mode); grid.focus({ preventScroll: true }); }}>
          <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
            <path d={mode === "draw" ? "M2 12l1-3 7-7 2 2-7 7-3 1zM8 4l2 2" : "M2 1l4.5 12 1.5-4.5L12.5 7 2 1z"}
              stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" />
          </svg>
        </button>;
      }}</For>
      <select aria-label={t("menu.grid.grid")} value={gridDivision()} onChange={e => setGridDivision(Number(e.currentTarget.value))}>
        <For each={GRID_OPTIONS}>{option => <option value={option.value}>{gridOptionLabel(option)}</option>}</For>
      </select>
      <button type="button" aria-pressed={inspecting()} disabled={!!insertion() || hasClipDraft()}
        onClick={() => setInspecting(v => !v)}>{t("clipEditor.noteDetails")}</button>
      <zoom.Controls />
      <span>{props.part.name}</span>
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
    <div class="ce-roll" ref={viewport} onKeyDown={shortcuts} tabIndex={-1} style={{ "--ce-height": zoom.height() }}>
      <div class="ce-board" style={zoom.board()}>
        <div class="ce-ruler-corner" aria-hidden="true" />
        <timeline.Ruler />
        <div class="ce-lanes" ref={lanes}>
          <For each={roll().lanes}>{lane => {
            if (typeof lane === "string") return <div title={lane} classList={{ "ce-current": currentLane(lane) }}>{lane}</div>;
            const midi = midiNoteName(lane);
            const flat = () => roll().flats.get(lane);
            const name = () => pitchLabel(flat() ?? midi);
            const hint = () => flat() ? name() + " / " + pitchLabel(midi) : name();
            // A drum map can omit pitches, so only a contiguous chromatic roll
            // can share seven equal white key faces over twelve hit lanes.
            if (props.preset?.source.Kit)
              return <div title={hint()} classList={{ "ce-current": currentLane(lane) }}>{name()}</div>;
            const accidental = midi.includes("#");
            const degree = "CDEFGAB".indexOf(midi[0]);
            const offset = lane % 12 + 1 - (degree + 1) * 12 / 7;
            return <div class="ce-pitch" classList={{ accidental,
              "ce-octave": lane % 12 === 0, "ce-current": currentLane(lane),
            }} title={hint()}>
              <span style={accidental ? undefined : { top: offset * 100 + "%" }}>{name()}</span>
            </div>;
          }}</For>
        </div>
        <div class="ce-grid" classList={{ "ce-small-rows": zoom.compact() }} ref={grid} tabIndex={0}
          data-tool={gestures.tool()} style={{ "--ce-snap": timeline.subdivision() }}
          onContextMenu={e => e.preventDefault()}
          onPointerDown={e => { if (e.target === grid) gestures.down(e); }}
          onDblClick={e => {
            if (e.target !== grid || e.detail > 0) return;
            const hit = cell(e.clientX, e.clientY);
            if (hit) beginInsert(hit.lane, hit.q);
          }}>
          <timeline.Grid />
          <For each={roll().notes}>{(note, i) =>
            <button type="button" class="ce-key" title={description(note)} aria-label={description(note)}
              aria-pressed={chosenSet().has(note)} classList={{ "ce-erasing": gestures.erasing().has(note) }} tabIndex={note === selected() ? 0 : -1}
              onClick={e => {
                if (!e.detail && !gestures.dragging()) { select(note); insert(undefined); }
                focusEditorSelection(e);
              }}
              onDblClick={() => { if (!mutationBlocked()) { select(note); setInspecting(true); } }} onKeyDown={event => navigate(event, i())}
              onPointerDown={e => gestures.down(e, note)} style={geometry(note)}>
              <span class="ce-key-name">{typeof note.lane === "number" ? pitchLabel(note.label) : note.label}</span>
              <span class="ce-resize" />
            </button>
          }</For>
          <Index each={gestures.ghosts()}>{preview => <div class="ce-ghost" style={geometry(preview())} />}</Index>
          <Show when={gestures.box()}>{box => <div class="ce-marquee" style={box()} />}</Show>
        </div>
      </div>
    </div>
    <Show when={inspecting() && !insertion() && (selected()?.count ?? 0) > 1}>
      <div class="ce-chord">{t("clipEditor.chord", { n: selected()!.count })}</div>
    </Show>
    <footer hidden={!inspecting()}>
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
