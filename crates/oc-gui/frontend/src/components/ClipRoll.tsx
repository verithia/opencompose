import { focusEditorSelection } from "../utils/editorFocus";
import { Portal } from "solid-js/web";
import { createRollZoom } from "./ClipRollZoom";
import { createEffect, createMemo, createSelector, createSignal, createUniqueId, For, Index, on, onCleanup, onMount, Show, untrack } from "solid-js";
import { createRollGestures, fraction, quarterText, settle, soundKey, type Build, type Lane } from "./ClipRollGestures";
import { createClipRollGrid } from "./ClipRollGrid";
import "./ClipRoll.css";
import { registerCommand } from "../stores/commands";
import { ClipVelocityLane } from "./ClipVelocityLane";
import {
  compressVelocityChanges,
  humaniseNoteChanges,
  legatoNoteChanges,
  quantiseNoteChanges,
  rampVelocityChanges,
  scaleVelocityChanges,
  type RollNoteRef,
} from "../utils/clipNoteTransforms";
import { type DraftReader, hasClipDraft, useDocumentDraft } from "../stores/documentAdmission";
import { gridDivision, setGridDivision, GRID_OPTIONS, gridOptionLabel, snapQuarterToGrid, snappedQuarterText } from "../stores/grid";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { presetOccurrence } from "../stores/clipInstruments";
import { terminalEditing } from "../stores/externalProjectChanges";
import { editClipNote, type ClipEditTarget, type ClipNoteChange, type ClipNoteMemberChange, type ClipNoteUpdate } from "../stores/projectApi";
import { pitchToMidi, pitchToString } from "../types/project";
import { combineQuarters, quarterFraction, rollTiming, type Part, type Preset, type QuarterFraction, type Step } from "../utils/clipMusic";
import { midiNoteName, pitchLabel } from "../utils/keyswitches";
import { beginPointerDrag } from "../utils/pointerDrag";

import type { ProjectClock } from "../utils/projectClock";
import { ClipNoteFields, type NoteFields } from "./ClipNoteFields";

const t = i18n.t;
const fmt = (n: number) => Number(n.toFixed(5));
const snapped = (q: number) => fraction(Math.round(q * gridDivision()), gridDivision());
// Black keys sit on these semitones; the white keys around them share their rows.
const BLACK = new Set([1, 3, 6, 8, 10]);
const TOOL_KEYS = { draw: "D", select: "S" } as const;

type Note = NoteFields & {
  event: number; eventSlot: number; member: number; count: number; lane: Lane; label: string;
  start: number; duration: number; channel?: number; flat?: boolean;
  exactStart: QuarterFraction; exactDuration: QuarterFraction;
};
// Copied notes keep their key and their exact offset from the earliest copy.
type Copied = { pitch?: number; pad?: string; offset: QuarterFraction; duration: QuarterFraction; velocity?: number };
let clipboard: Copied[] = [];

interface Props {
  toolbarHost: HTMLElement;
  scrollPositions: Map<string, { left: number; top: number }>;
  showSource: () => void;
  target: ClipEditTarget;
  part: Part;
  preset?: Preset;
  step?: Step;
  clock: ProjectClock;
  origin: number;
  length: number;
  /** The edited placement in project quarters, when the roll shows one. */
  placement?: { id: number; start: number; end: number };
  reveal?: { event: number; member: number };
}

type TimedEntry = ReturnType<typeof rollTiming>["entries"][number];

function noteProjection(kit: Preset["source"]["Kit"], channel: Part["midi_channel"]) {
  const pads = kit?.pads.map(pad => pad.name) ?? [];
  const keys = new Map(kit?.pads.filter(pad => pad.note).map(pad => [pitchToMidi(pad.note), pad.name]));
  const projected = new WeakMap<TimedEntry, Note[]>();
  function notesFor(entry: TimedEntry): Note[] {
    const { event, eventSlot, sound, start, duration, exactStart, exactDuration } = entry;
    if (!sound) return [];
    const cached = projected.get(entry);
    if (cached) return cached;
    const gate = sound.performance.duration;
    const position = event.position as { authored?: string; exact?: { musical: { num: number; den: number }; has_time: boolean } } | undefined;
    const value = position?.exact?.musical;
    const startText = position?.authored ?? (value && !position?.exact?.has_time
      ? fraction(value.num, value.den) : fmt(start) + "q");
    const data = { event: event.id, eventSlot, start, duration, channel: event.channel ?? channel,
      exactStart: exactStart ?? quarterFraction(start), exactDuration: exactDuration ?? quarterFraction(duration),
      velocity: sound.performance.velocity, startText, gate: gate ? fraction(gate.num, gate.den) : "1q" };
    const notes: Note[] = "pads" in sound
      ? sound.pads.map((label, member) => ({ ...data, member, label, lane: label, pad: label, count: sound.pads.length }))
      : sound.pitches.map((pitch, member) => {
        const midi = pitchToMidi(pitch);
        const pad = keys.get(midi);
        const spelling = pitchToString(pitch);
        return { ...data, member, label: pad ?? spelling, spelling, lane: pad ?? midi, pitch: midi,
          flat: pitch.accidental === "Flat", count: sound.pitches.length };
      });
    projected.set(entry, notes);
    return notes;
  }
  return { pads, keys, notesFor, pitchedKit: !!kit };
}

function performance(entries: TimedEntry[], projection: ReturnType<typeof noteProjection>, length: number, usedOnly: boolean) {
  const { pads: configuredPads, keys, notesFor, pitchedKit } = projection;
  const notes: Note[] = [];
  const flats = new Map<number, string | null>();
  const pads = new Set(configuredPads);
  let low = pitchedKit ? Infinity : 0, high = pitchedKit ? -Infinity : 127, end = length;
  for (const entry of entries) {
    if (!entry.sound) continue;
    end = Math.max(end, entry.start + entry.duration);
    for (const note of notesFor(entry)) {
      notes.push(note);
      if (note.pad !== undefined) pads.add(note.pad);
      if (typeof note.lane !== "number") continue;
      const midi = note.lane;
      low = Math.min(low, midi);
      high = Math.max(high, midi);
      const flat = flats.get(midi);
      // An enharmonic lane uses the default MIDI name when its spelling varies.
      flats.set(midi, note.flat && (flat === undefined || flat === note.spelling) ? note.spelling! : null);
    }
  }
  notes.sort((a, b) => a.start - b.start);
  const used = usedOnly && pitchedKit && notes.length ? new Set(notes.map(note => note.lane)) : null;
  const lanes: Lane[] = [...pads].filter(pad => !used || used.has(pad));
  for (let pitch = high; pitch >= low; pitch--) {
    if (!keys.has(pitch) && (!used || used.has(pitch))) lanes.push(pitch);
  }
  const indices = new Map(lanes.map((lane, i) => [lane, i]));
  const firstOccupied = notes.reduce((row, note) => Math.min(row, indices.get(note.lane)!), Infinity);
  return { notes, lanes, flats, pads: [...pads], end: Math.max(1, end), indices, firstOccupied };
}

function description(note: Note) {
  const details = [note.label, t("clipEditor.localStart") + " " + fmt(note.start) + "q", fmt(note.duration) + "q"];
  if (note.channel != null) details.push(t("clipEditor.channel") + " " + note.channel);
  if (note.velocity != null) details.push(t("menu.note.velocity") + " " + note.velocity);
  return details.join(" · ");
}

function sameNoteDisplay(a: Note, b: Note) {
  return a.label === b.label && a.lane === b.lane && a.channel === b.channel && a.velocity === b.velocity &&
    a.start === b.start && a.duration === b.duration;
}

const memberCount = (event: Part["events"][number]) => event.kind.Notes?.pitches.length ?? event.kind.Hits?.pads.length ?? 0;

// The roll follows the instrument, independently of which audio port is inspected.
export function ClipRoll(props: Props) {
  // Routing edits can replace the part without changing its performance.
  const events = createMemo(() => props.part.events);
  const midiChannel = createMemo(() => props.part.midi_channel);
  const kit = createMemo(() => props.preset?.source.Kit);
  const step = createMemo(() => props.step);
  const clock = createMemo(() => props.clock);
  const origin = createMemo(() => props.origin);
  const length = createMemo(() => props.length);
  const timing = createMemo<ReturnType<typeof rollTiming> | undefined>(
    prior => rollTiming(events(), step(), clock(), origin(), prior), undefined,
  );
  const projection = createMemo(() => noteProjection(kit(), midiChannel()));
  const [usedOnly, setUsedOnly] = createSignal(false);
  const roll = createMemo(() => performance(timing()!.entries, projection(), length(), usedOnly()));
  const notesByKey = createMemo(() => {
    const notes = new Map<string, Note>();
    for (const note of roll().notes) notes.set(soundKey(note), note);
    return notes;
  });
  const noteOrder = createMemo(() => [...notesByKey().keys()], [], {
    equals: (a, b) => a.length === b.length && a.every((key, i) => key === b[i]),
  });
  const rollEnd = createMemo(() => roll().end);
  const generation = () => store.documentIdentity().generation;
  type NotePick = Pick<Note, "event" | "member" | "count">;
  const [pick, setPick] = createSignal<NotePick & { generation: number }>();
  // A group selection names notes by identity, so it survives every
  // republication of the same document and never outlives a replacement.
  const [selection, setSelection] = createSignal<{ generation: number; keys: Set<string> }>();
  const select = ({ event, member, count }: NotePick) => {
    setSelection(undefined);
    setPick({ event, member, count, generation: generation() });
  };
  createEffect(on(() => ({ part: props.part, placement: props.target.placement_id, source: store.authored(), order: noteOrder() }),
    ({ part, placement, source, order }, previous) => {
      const current = pick();
      const old = previous?.part;
      // Output and preset isolation can prove a copy, including unchanged
      // rests and controllers that occupy authored event slots.
      if (current?.generation === generation() && old && placement !== undefined &&
        previous.placement === placement && previous.source !== source && old.id !== part.id &&
        old.name === part.name && old.events.length === part.events.length) {
        const swap = presetOccurrence(source);
        const replaced = swap && swap.placement_id === placement && swap.instrument_id === old.id &&
          props.preset?.id === swap.preset_id;
        if (replaced || store.outputOccurrence(source) === placement) {
          const event = part.events[old.events.findIndex(e => e.id === current.event)];
          if (event && memberCount(event) === current.count) {
            select({ event: event.id, member: current.member, count: current.count });
            return;
          }
        }
      }
      if (previous?.order === order || old?.id !== part.id) return;
      const notes = notesByKey();
      if (current && !notes.has(soundKey(current))) setPick(undefined);
      const group = selection();
      if (group) {
        const keys = [...group.keys].filter(key => notes.has(key));
        if (keys.length !== group.keys.size) setSelection({ ...group, keys: new Set(keys) });
      }
    }));
  // Without an explicit pick nothing is selected, so Delete and the event
  // actions never fall back to an arbitrary note.
  const selectedKey = createMemo(() => {
    const current = pick();
    return current?.generation === generation() ? soundKey(current) : undefined;
  });
  const selected = createMemo(() => {
    const key = selectedKey();
    return key === undefined ? undefined : notesByKey().get(key);
  });
  const isPrimary = createSelector(selectedKey);
  const isChosen = createSelector(() => {
    const group = selection();
    return group?.generation === generation() ? group.keys : selectedKey();
  }, (key: string, chosen) => typeof chosen === "string" ? key === chosen : chosen?.has(key) ?? false);
  const title = () => t(props.preset?.source.Kit ? "clipEditor.drums" : "clipEditor.roll");
  const [insertion, insert] = createSignal<NoteFields>();
  const [reset, setReset] = createSignal(0);
  const [inspecting, setInspecting] = createSignal(false);
  const [velocityOpen, setVelocityOpen] = createSignal(false);
  let humaniseSeed = 1;
  const chosen = createMemo(() => {
    const group = selection();
    if (group && group.generation === store.documentIdentity().generation) return roll().notes.filter(n => group.keys.has(soundKey(n)));
    return selected() ? [selected()!] : [];
  });
  const chosenSet = createMemo(() => new Set(chosen()));
  function highlight(notes: Note[]) {
    if (notes.length) select(notes[0]);
    else setPick(undefined);
    setSelection({ generation: store.documentIdentity().generation, keys: new Set(notes.map(soundKey)) });
  }
  // Edits leave the roll through one queue. While an earlier edit is being
  // published the roll still previews new gestures and sends them afterwards.
  const [busy, setBusy] = createSignal(false);
  const queue: { build: Build; mayRevealMotion?: () => boolean; done: (ok: boolean) => void }[] = [];
  // The load flag is a synchronous guard. A replacement publishes a new
  // generation after the snapshot and must also release the old edit lock.
  const hardBlocked = () => terminalEditing() || !!store.dslDraft() || store.documentLoadPending;
  const foreignWrite = () => store.clipMenuPending() && !busy();
  const blocked = () => hardBlocked() || store.clipMenuPending();
  const mutationBlocked = () => blocked() || hasClipDraft();
  const editBlocked = () => hardBlocked() || foreignWrite() || hasClipDraft();
  const context = createMemo(() => ({
    // A published Save As can change only the path. Retire the old fields
    // and pointer gesture before scopedEdit reads the new publication epoch.
    generation: store.documentIdentity().generation, path: store.filePath(), revision: store.documentRevision(),
    target: props.target,
    part: props.part, note: selected(), draft: store.dslDraft(), division: gridDivision(),
  }));
  // A revision published by the roll's own queue keeps the running gesture.
  const [foreign, setForeign] = createSignal(0);
  createEffect(on(() => store.documentRevision(), () => { if (!busy()) setForeign(v => v + 1); }, { defer: true }));
  const scope = createMemo(() => [store.documentIdentity().generation, store.filePath(), props.target.scope,
    props.target.placement_id, props.target.clip_id, props.part.name, gridDivision(), foreign()].join("|"));
  let viewport!: HTMLDivElement;
  let lanes!: HTMLDivElement;
  let grid!: HTMLDivElement;
  let add!: HTMLButtonElement;
  let toolbar!: HTMLDivElement;
  let overflowButton!: HTMLButtonElement;
  const [overflow, setOverflow] = createSignal(false);
  const overflowId = createUniqueId();
  const gestures = createRollGestures<Note>({
    grid: () => grid, roll, scope, cell, highlight, chosen, moveKey, resolve,
    eraseHitTest() {
      // Overlapping notes erase in paint order. Keep the gesture's starting addresses.
      const notes = notesByKey();
      const events = props.part.events;
      return {
        hit(x: number, y: number) {
          const hit = grid.ownerDocument.elementFromPoint(x, y)?.closest<HTMLElement>(".ce-key[data-note-key]");
          if (hit && grid.contains(hit)) return notes.get(hit.dataset.noteKey!);
        },
        resolve: (marked: Note[]) => resolve(marked, events),
      };
    },
    blocked: editBlocked, stale: () => hardBlocked() || foreignWrite() || store.documentDecisionActive(),
    insert: (lane, start, duration) => ({ action: "insert", ...noteKey(lane), start, duration, velocity: 96 }),
    submit,
  });
  const placementEnd = () => {
    const placement = props.placement;
    if (!placement || props.target.placement_id !== placement.id) return;
    return { id: placement.id, end: placement.end, min: placement.start + 1 / gridDivision(),
      trim: (end: number, revision: number) => void trimEnd(placement.id, end, revision) };
  };
  const timeline = createClipRollGrid(() => ({ viewport, grid }), clock, origin, rollEnd, placementEnd, () => props.target.clip_id);
  const dragDraft = useDocumentDraft(() => gestures.dragging() || undefined, "note");
  const [pressedKey, setPressedKey] = createSignal<Lane>();
  const activeLanes = createMemo(() => {
    const lanes = new Set<Lane>();
    for (const ghost of gestures.ghosts()) lanes.add(ghost.lane);
    const field = insertion();
    if (field) lanes.add(field.pad ?? field.pitch!);
    for (const note of chosen()) lanes.add(note.lane);
    const hover = gestures.hover();
    if (hover) lanes.add(hover.lane);
    const key = pressedKey();
    if (key != null) lanes.add(key);
    return lanes;
  });
  const draggedKeys = createMemo(
    () => new Set(gestures.ghosts().flatMap(ghost => ghost.source ? [soundKey(ghost.source)] : [])),
    new Set<string>(),
    { equals: (before, after) => before.size === after.size && [...before].every(key => after.has(key)) },
  );
  const dragged = createSelector(draggedKeys, (key: string, keys) => keys.has(key));
  const erasing = createSelector(() => {
    const marked = gestures.erasing();
    if (!marked.size) return;
    const current = notesByKey();
    const keys = new Set<string>();
    for (const note of marked) {
      const key = soundKey(note);
      // A chord deletion can give this member's ordinal to another note.
      if (current.get(key) === note) keys.add(key);
    }
    return keys;
  }, (key: string, keys) => keys?.has(key) ?? false);
  const cancel = gestures.cancel;
  const zoom = createRollZoom(
    () => ({ viewport, grid, lanes }),
    rollEnd,
    () => roll().pads.length ? 96 : 52,
    () => cancel?.(),
  );
  const defaultLane = () => usedOnly() && kit() ? roll().lanes[0] ?? 60 : roll().pads[0] ?? 60;
  // Roving focus follows the selection; with none, Tab reaches the grid.
  const active = () => viewport.querySelector<HTMLButtonElement>(".ce-key[tabindex='0']");
  function focusNote() {
    const target = active() ?? add;
    target?.focus({ preventScroll: true });
    if (!target || document.activeElement !== target) grid?.focus({ preventScroll: true });
  }
  createEffect(on(context, () => insert(undefined)));
  createEffect(on(scope, () => cancel?.(), { defer: true }));
  createEffect(() => { if (terminalEditing()) cancel?.(); });
  onCleanup(() => {
    cancel?.();
    for (const job of queue.splice(0)) job.done(false);
  });
  // Pointer selection must keep the viewport used to sample the gesture.
  // Only entering an instrument or deliberately following a note requests a reveal.
  const [revealRequest, setRevealRequest] = createSignal(0);
  const requestReveal = () => setRevealRequest(value => value + 1);
  // An isolated occurrence can acquire fresh IDs while keeping this instrument open.
  const revealOwner = createMemo(() => JSON.stringify([generation(), props.target.placement_id === undefined ? "clip" : "placement",
    props.target.placement_id ?? props.target.clip_id, props.part.name]));
  let laidOutOwner: string | undefined;
  let revealObserver: ResizeObserver | undefined;
  function stopReveal() {
    revealObserver?.disconnect();
    revealObserver = undefined;
  }
  function revealTarget(mayReveal?: () => boolean, entering = false) {
    if (mayReveal && !mayReveal()) return;
    stopReveal();
    const reveal = () => {
      const height = viewport.clientHeight, width = viewport.clientWidth - grid.offsetLeft;
      if (height <= 0 || width <= 0) return false;
      const owner = revealOwner();
      laidOutOwner = owner;
      const saved = entering && props.scrollPositions.get(owner);
      if (saved) {
        viewport.scrollLeft = saved.left;
        viewport.scrollTop = saved.top;
        return true;
      }
      const key = !entering && selected() ? selectedKey() : undefined;
      const { firstOccupied, indices } = roll();
      const row = key === undefined
        ? (Number.isFinite(firstOccupied) ? firstOccupied : indices.get(defaultLane()))
        : undefined;
      const target = row == null ? active() : lanes.children.item(row);
      if (!(target instanceof HTMLElement)) return false;
      const top = target.offsetTop, left = key === undefined ? 0 : target.offsetLeft;
      const span = key === undefined ? 0 : target.offsetWidth;
      if (top < viewport.scrollTop || top + target.offsetHeight > viewport.scrollTop + height)
        viewport.scrollTop = Math.max(0, top - Math.max(0, height - target.offsetHeight) / 2);
      if (left < viewport.scrollLeft || left + span > viewport.scrollLeft + width)
        viewport.scrollLeft = Math.max(0, left - Math.max(0, width - span) / 4);
      return true;
    };
    // In the compact editor a part can change while the roll is display:none.
    // Wait for its first usable layout only. Later resizes respect manual scroll.
    if (reveal() || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (revealObserver === observer && (mayReveal?.() === false || reveal())) stopReveal();
    });
    revealObserver = observer;
    observer.observe(viewport);
  }
  onCleanup(stopReveal);
  createEffect(on([revealOwner, revealRequest], ([owner], before) => revealTarget(undefined, owner !== before?.[0])));
  function rememberScroll() {
    const owner = revealOwner();
    if (laidOutOwner === owner) {
      props.scrollPositions.set(owner, { left: viewport.scrollLeft, top: viewport.scrollTop });
    }
  }

  function navigateTo(note: Note) {
    select(note);
    focusNote();
    requestReveal();
  }
  createEffect(on(() => props.reveal, request => {
    if (!request) return;
    store.consumeClipPartReveal(request);
    const note = roll().notes.find(note => note.event === request.event && note.member === request.member);
    if (note) navigateTo(note);
  }));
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
      if (memberCount(event) === memberCount(current)) picked.set(current.id, members);
      else {
        const split = props.part.events[index++];
        if (!split || memberCount(split) !== members.size) return [];
        picked.set(split.id, new Set(Array.from({ length: members.size }, (_, i) => i)));
      }
    }
    return roll().notes.filter(n => picked.get(n.event)?.has(n.member));
  }
  type EventList = Part["events"];
  // A queued gesture holds its original event list. Sparse transitions let
  // it cross accepted edits without retaining unrelated document history.
  const transitions = new WeakMap<EventList, { events: EventList; retired: readonly number[] }>();
  function publishedNote(from: EventList, note: Note): Note | undefined {
    const current = notesByKey();
    const direct = current.get(soundKey(note));
    if (direct) return direct;
    let slot = note.eventSlot;
    if (from[slot]?.id !== note.event) return;
    const target = props.part.events;
    while (from !== target) {
      const transition = transitions.get(from);
      if (!transition) return;
      const { retired, events } = transition;
      let low = 0, high = retired.length;
      while (low < high) {
        const mid = low + Math.floor((high - low) / 2);
        if (retired[mid] < slot) low = mid + 1;
        else high = mid;
      }
      if (retired[low] === slot) return;
      slot -= low;
      const event = events[slot];
      if (!event || memberCount(event) !== note.count) return;
      from = events;
    }
    const event = target[slot];
    return event && current.get(soundKey({ event: event.id, member: note.member, count: note.count }));
  }

  async function commit(change: ClipNoteChange, owner?: DraftReader, mayRevealMotion?: () => boolean) {
    if (blocked() || store.documentDecisionActive()) return false;
    const before = context();
    let latest = before;
    const opener = document.activeElement;
    const panel = viewport.closest(".ce-performance");
    const ownsFocus = (element: Element | null) => panel?.contains(element) || toolbar?.contains(element);
    let restore = false;
    let retired: number[] = [];
    try {
      const ok = await store.scopedEdit(before.revision, async base => {
        const next = await editClipNote(base, before.target, before.part.id, change);
        retired = next.retired_event_slots ?? [];
        // Capture focus before publication replaces the key buttons. Disabling
        // a submitted field can also move focus to the document body.
        latest = context();
        const focused = document.activeElement;
        restore = !!ownsFocus(focused) || (focused === document.body &&
          !!opener?.matches(":disabled") && !!ownsFocus(opener));
        return next;
      }, owner);
      if (!ok) return false;
      if (!viewport.isConnected || store.documentIdentity().generation !== before.generation ||
        latest.revision !== before.revision || props.target.placement_id !== latest.target.placement_id ||
        (latest.target.scope === "definition" && props.target.clip_id !== latest.target.clip_id) ||
        props.part.name !== latest.part.name) return true;
      // Navigation remains available during an edit. Resolve the latest pick
      // by authored order because isolating a placement replaces every ID.
      const note = latest.note;
      const prior = latest.part.events;
      const events = props.part.events;
      const samePart = latest.part.id === before.part.id;
      const inserted = !samePart ? 0 : change.action === "batch" ? change.changes.filter(op => op.action === "insert").length
        : Number(change.action === "insert");
      const retiredSlots = samePart ? retired : [];
      // An event split adds another slot without retiring its original slot.
      // Only edits accounted for by the retirement list and trailing inserts
      // can be projected by ordinal when occurrence isolation changes IDs.
      if (events !== prior && events.length === prior.length - retiredSlots.length + inserted)
        transitions.set(prior, { events, retired: retiredSlots });
      if (change.action === "batch" && inserted === change.changes.length && inserted) {
        // A batch appends its inserts in request order after every other event.
        const added = new Set(events.slice(-inserted).map(event => event.id));
        highlight(roll().notes.filter(n => added.has(n.event)));
      } else if (latest === before && change.action === "batch" && change.changes.every(op => op.action === "update")) {
        highlight(movedSelection(latest.part, change));
      } else if (latest === before && change.action === "insert") {
        const added = events.at(-1);
        if (added) select({ event: added.id, member: 0, count: memberCount(added) });
      } else if (note) {
        const published = publishedNote(prior, note);
        if (published) select(published);
        else setPick(undefined);
      }
      insert(undefined);
      if (restore && (document.activeElement === opener || document.activeElement === document.body)) focusNote();
      if (latest === before && note && mayRevealMotion) {
        const moved = selected();
        if (moved && (moved.lane !== note.lane || moved.start !== note.start)) revealTarget(mayRevealMotion);
      }
      return true;
    } catch (error) {
      // A later selection or queued gesture does not hide this refusal.
      const current = context();
      if (current.generation === before.generation && current.path === before.path && current.part.id === before.part.id)
        store.setError((error as { message?: string })?.message ?? String(error));
      return false;
    }
  }
  // Each build reads the roll when its turn comes, so a queued gesture lands
  // on the notes as the earlier edit published them. A refused edit drops
  // the gestures queued behind it, whose premise no longer holds.
  let sending = false;
  function submit(build: Build, mayRevealMotion?: () => boolean) {
    return new Promise<boolean>(done => {
      queue.push({ build, mayRevealMotion, done });
      pump();
    });
  }
  // Settle the previous edit's slot transition before building another edit.
  // A refusal drops the gestures queued behind it.
  function pump() {
    while (queue.length && !store.clipMenuPending() && !sending) {
      const job = queue.shift()!;
      // A gesture started meanwhile does not hold back the edits before it.
      const change = hardBlocked() || hasClipDraft(dragDraft) ? undefined : job.build();
      if (!change) { job.done(false); continue; }
      sending = true;
      setBusy(true);
      void commit(change, dragDraft, job.mayRevealMotion).then(ok => {
        job.done(ok);
        if (!ok) for (const rest of queue.splice(0)) rest.done(false);
        sending = false;
        setBusy(false);
        pump();
      });
    }
  }
  createEffect(on(() => store.clipMenuPending(), pending => { if (!pending && queue.length) queueMicrotask(pump); }));
  function resolve(notes: Note[], from = props.part.events) {
    const capturedGeneration = generation();
    return () => {
      if (capturedGeneration !== generation()) return;
      const found: Note[] = [];
      for (const note of notes) {
        const match = publishedNote(from, note);
        if (!match) return;
        found.push(match);
      }
      return found;
    };
  }
  function mappedPitch(lane: string) {
    const pad = props.preset?.source.Kit?.pads.find(p => p.name === lane);
    return pad?.note ? pitchToMidi(pad.note) : undefined;
  }
  function noteKey(key: Lane) {
    // Pitched kit notes and authored pad names belong to distinct event families.
    // Without a selection the part's first note tells which family it writes.
    const family = selected() ?? roll().notes[0];
    const pitch = typeof key === "number" ? key : family?.pitch != null ? mappedPitch(key) : undefined;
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
  // Keyboard edits act on the whole selection as one batch and one undo step.
  function shift(notes: Note[], kind: "key" | "velocity" | "time", direction: number) {
    if (!notes.length || editBlocked()) return;
    const division = gridDivision(), den = BigInt(division);
    const later = resolve(notes);
    // An accepted keyboard edit may arrive during a newer pointer gesture
    // or after manual scrolling, even if the selected identity is unchanged.
    let mayRevealMotion: (() => boolean) | undefined;
    if (kind !== "velocity" && !gestures.dragging()) {
      const pointer = gestures.gestureVersion();
      const { scrollLeft, scrollTop } = viewport;
      mayRevealMotion = () => gestures.gestureVersion() === pointer &&
        viewport.scrollLeft === scrollLeft && viewport.scrollTop === scrollTop;
    }
    void submit(() => {
      const current = later();
      if (!current) return;
      const { lanes, indices } = roll();
      if (kind === "key") {
        const edits = [];
        for (const note of current) {
          const lane = lanes[indices.get(note.lane)! + direction];
          const patch = lane == null ? undefined : moveKey(note, lane);
          if (!patch) return;
          edits.push({ note, patch });
        }
        return settle(edits);
      }
      if (kind === "velocity") return settle(current.map(note => {
        const velocity = Math.max(1, Math.min(127, (note.velocity ?? 96) - direction));
        return { note, patch: velocity === note.velocity ? {} : { velocity } };
      }));
      // The first note lands on the grid and the rest keep their exact offsets.
      const anchor = current.reduce((min, n) => n.start < min.start ? n : min);
      const target = snapQuarterToGrid(anchor.start + direction / division, division);
      const delta = combineQuarters({ num: BigInt(Math.round(target * division)), den }, anchor.exactStart, -1n);
      if (!delta.num || current.some(n => n.start + Number(delta.num) / Number(delta.den) < -1e-9)) return;
      return settle(current.map(note => ({ note, patch: { start: quarterText(combineQuarters(note.exactStart, delta), den) } })));
    }, mayRevealMotion);
  }
  function copy(picked: Note[]) {
    // Keep authored order so pasted notes follow the original sequence.
    const set = new Set(picked);
    const notes = roll().notes.filter(note => set.has(note));
    if (!notes.length) return;
    const first = notes.reduce((min, n) => n.start < min.start ? n : min).exactStart;
    clipboard = notes.map(note => ({
      ...(note.pitch != null ? { pitch: note.pitch } : { pad: note.pad }),
      offset: combineQuarters(note.exactStart, first, -1n), duration: note.exactDuration, velocity: note.velocity,
    }));
  }
  function place(entries: Copied[], at: QuarterFraction) {
    if (!entries.length || editBlocked()) return;
    const den = BigInt(gridDivision());
    void submit(() => ({ action: "batch", changes: entries.map((entry): ClipNoteMemberChange => ({
      action: "insert", ...(entry.pitch != null ? { pitch: entry.pitch } : { pad: entry.pad! }),
      start: quarterText(combineQuarters(at, entry.offset), den), duration: quarterText(entry.duration, den),
      velocity: entry.velocity ?? 96,
    })) }));
  }
  // Paste starts at the play cursor when it is inside the clip, on the grid
  // cell under it; otherwise at the clip start.
  function paste() {
    const division = gridDivision();
    const local = store.transport().position_beats - props.origin;
    const units = local >= 0 && local < roll().end ? Math.floor(local * division + 1e-9) : 0;
    place(clipboard, { num: BigInt(units), den: BigInt(division) });
  }
  // A duplicate follows the selection, rounded up to whole grid steps.
  function duplicate(notes: Note[]) {
    if (!notes.length) return;
    const division = gridDivision();
    const first = notes.reduce((min, n) => n.start < min.start ? n : min);
    const span = notes.reduce((end, note) => Math.max(end, note.start + note.duration), first.start) - first.start;
    const units = Math.max(1, Math.ceil(span * division - 1e-9));
    copy(notes);
    const entries = clipboard;
    place(entries, combineQuarters(first.exactStart, { num: BigInt(units), den: BigInt(division) }));
  }
  // A key pressed on a focused note outside the selection acts on that note
  // alone and makes it the selection, so the result stays selected.
  function targets(note?: Note) {
    if (!note || chosenSet().has(note)) return chosen();
    select(note);
    return [note];
  }
  function editKey(event: KeyboardEvent, note?: Note) {
    const key = event.key;
    const direction = key === "ArrowLeft" || key === "ArrowUp" ? -1 : 1;
    if (key === "Delete" || key === "Backspace") {
      if (!event.repeat) gestures.remove(targets(note));
    } else if (key === "ArrowUp" || key === "ArrowDown") {
      shift(targets(note), event.shiftKey ? "velocity" : "key", direction);
    } else if (event.shiftKey && (key === "ArrowLeft" || key === "ArrowRight")) {
      shift(targets(note), "time", direction);
    } else return false;
    return true;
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
    else if (!editKey(event, note)) {
      const next = key === "Home" ? 0 : key === "End" ? notes.length - 1 : index + direction;
      if (notes[next]) navigateTo(notes[next]);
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
  function chooseTool(mode: "draw" | "select") {
    gestures.setTool(mode);
    gestures.leave();
    grid.focus({ preventScroll: true });
  }
  function shortcuts(e: KeyboardEvent) {
    if (e.isComposing || terminalEditing()) return;
    const command = e.metaKey || e.ctrlKey;
    const letter = e.key.toLowerCase();
    if (command && !e.altKey && !e.shiftKey && letter === "a") {
      highlight(roll().notes);
    } else if (command && !e.altKey && !e.shiftKey && letter === "c") {
      copy(chosen());
    } else if (command && !e.altKey && !e.shiftKey && letter === "v") {
      paste();
    } else if (command && !e.altKey && !e.shiftKey && letter === "d") {
      duplicate(chosen());
    } else if (e.key === "Escape") {
      highlight([]);
      grid.focus({ preventScroll: true });
    } else if (!command && !e.altKey && !e.shiftKey && (letter === "d" || letter === "s")) {
      chooseTool(letter === "d" ? "draw" : "select");
    } else if (command || e.altKey || !editKey(e)) {
      // From the grid, the horizontal keys enter the notes at either end.
      const notes = roll().notes;
      const edge = e.key === "Home" || e.key === "ArrowRight" ? notes[0] : e.key === "End" || e.key === "ArrowLeft" ? notes.at(-1) : undefined;
      if (command || e.altKey || e.shiftKey || e.target !== grid || !edge) return;
      navigateTo(edge);
    }
    e.stopPropagation();
    e.preventDefault();
  }
  async function trimEnd(placement: number, end: number, revision: number) {
    if (editBlocked()) return;
    try {
      await store.trimPlacement(placement, "end", snappedQuarterText(end, gridDivision()), revision);
    } catch (error) {
      store.setError((error as { message?: string })?.message ?? String(error));
    }
  }
  // Pressing a key auditions its pitch through the instrument's existing
  // preview path. Shift selects every note on that key instead.
  function pressKey(e: PointerEvent) {
    const row = (e.target as Element).closest<HTMLElement>("[data-lane]")?.dataset.lane;
    const lane = row == null ? undefined : roll().lanes[Number(row)];
    if (lane == null || e.button !== 0) return;
    e.preventDefault();
    if (e.shiftKey) {
      highlight(roll().notes.filter(note => note.lane === lane));
      return;
    }
    const release = audition(lane);
    setPressedKey(lane);
    beginPointerDrag({ element: e.currentTarget as Element, pointerId: e.pointerId, onMove() {},
      onEnd() { setPressedKey(undefined); release?.(); } });
  }
  function audition(lane: Lane) {
    const preset = props.preset;
    if (!preset) return;
    const pitch = typeof lane === "number" ? lane : mappedPitch(lane);
    if (pitch == null) return;
    if (preset.source.Kit) {
      void store.previewDrumPad(preset.name, pitch, 100);
      return;
    }
    if (preset.source.Device?.plugin !== "builtin.open_synth") return;
    void store.openSynthNoteOn(preset.name, pitch);
    return () => void store.openSynthNoteOff(preset.name, pitch);
  }
  const geometry = (note: { lane: Lane; start: number; duration: number }, row = roll().indices.get(note.lane)) => ({
    left: 100 * note.start / rollEnd() + "%",
    width: 100 * note.duration / rollEnd() + "%",
    top: "calc(" + row + " * var(--ce-height) + 2px)",
  });
  const transformNotes = (): readonly RollNoteRef[] => chosen().length ? chosen() : roll().notes;
  const chosenKeySet = createMemo(() => new Set(chosen().map(soundKey)));
  function applyBatch(changes: ClipNoteMemberChange[]) {
    if (!changes.length || editBlocked()) return;
    void submit(() => ({ action: "batch", changes }));
  }
  const runQuantise = () => applyBatch(quantiseNoteChanges(transformNotes(), gridDivision(), 1));
  const runHumanise = () => applyBatch(humaniseNoteChanges(transformNotes(), 1 / 32, 8, humaniseSeed++));
  const runLegato = () => applyBatch(legatoNoteChanges(transformNotes(), 0));
  const runRamp = () => applyBatch(rampVelocityChanges(chosen()));
  const runScale = (percent = 115) => applyBatch(scaleVelocityChanges(chosen(), percent));
  const runCompress = (target = 96) => applyBatch(compressVelocityChanges(chosen(), target));

  onMount(() => {
    const canTransform = () => !editBlocked() && transformNotes().length > 0;
    const canRamp = () => !editBlocked() && chosen().length >= 2;
    const canVelocity = () => !editBlocked() && chosen().length >= 1;
    const unregister = [
      registerCommand("pattern.quantise", runQuantise, { enabled: canTransform }),
      registerCommand("pattern.humanise", runHumanise, { enabled: canTransform }),
      registerCommand("pattern.legato", runLegato, { enabled: () => !editBlocked() && transformNotes().length >= 2 }),
      registerCommand("pattern.ramp", runRamp, { enabled: canRamp }),
      registerCommand("pattern.scale", () => runScale(115), { enabled: canVelocity }),
      registerCommand("pattern.compress", () => runCompress(96), { enabled: canVelocity }),
    ];
    onCleanup(() => { for (const off of unregister) off(); });
  });
  const fields = createMemo(() => ({ owner: context(), data: insertion() ?? selected(), insert: !!insertion(), reset: reset() }));
  return <section class="ce-performance" role="group" aria-label={title()}>
    <Portal mount={props.toolbarHost}>
      <div class="ce-roll-controls" ref={toolbar} on:keydown={event => {
        if (event.key === "Escape" && overflow() && overflowButton.getClientRects().length) {
          event.preventDefault();
          event.stopPropagation();
          setOverflow(false);
          overflowButton.focus({ preventScroll: true });
        }
      }}>
        <div class="ce-roll-primary">
          <For each={["draw", "select"] as const}>{mode => {
            const label = () => t(mode === "draw" ? "pianoroll.drawTool" : "pianoroll.selectTool");
            const hint = () => t(mode === "draw" ? "clipEditor.drawToolHint" : "clipEditor.selectToolHint", { key: TOOL_KEYS[mode] });
            return <button type="button" class="ce-tool" aria-label={label()} title={hint()} aria-keyshortcuts={TOOL_KEYS[mode]}
              aria-pressed={gestures.tool() === mode} onClick={() => chooseTool(mode)}>
              <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
                <path d={mode === "draw" ? "M2 12l1-3 7-7 2 2-7 7-3 1zM8 4l2 2" : "M2 1l4.5 12 1.5-4.5L12.5 7 2 1z"}
                  stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" />
              </svg>
              <kbd aria-hidden="true">{TOOL_KEYS[mode]}</kbd>
            </button>;
          }}</For>
          <select aria-label={t("menu.grid.grid")} value={gridDivision()} onChange={e => setGridDivision(Number(e.currentTarget.value))}>
            <For each={GRID_OPTIONS}>{option => <option value={option.value}>{gridOptionLabel(option)}</option>}</For>
          </select>
          <button ref={overflowButton} type="button" class="ce-roll-overflow" aria-label={t("clipEditor.rollOptions")}
            title={t("clipEditor.rollOptions")} aria-controls={overflowId} aria-expanded={overflow()} onClick={() => setOverflow(open => !open)}>…</button>
        </div>
        <div id={overflowId} class="ce-roll-secondary" data-expanded={overflow() || undefined}>
          <zoom.Controls />
          <div class="ce-roll-actions" onFocusIn={() => setOverflow(true)}>
            <button type="button" aria-pressed={velocityOpen()} onClick={() => setVelocityOpen(v => !v)}>
              {t("menu.note.velocity")}
            </button>
            <button type="button" disabled={mutationBlocked() || !transformNotes().length} title={t("clipEditor.quantiseHint")} onClick={runQuantise}>
              {t("command.pattern.quantise")}
            </button>
            <button type="button" disabled={mutationBlocked() || !transformNotes().length} title={t("clipEditor.humaniseHint")} onClick={runHumanise}>
              {t("command.pattern.humanise")}
            </button>
            <button type="button" disabled={mutationBlocked() || transformNotes().length < 2} title={t("clipEditor.legatoHint")} onClick={runLegato}>
              {t("command.pattern.legato")}
            </button>
            <button type="button" aria-pressed={inspecting()} disabled={!!insertion() || hasClipDraft()}
              onClick={() => setInspecting(v => !v)}>{t("clipEditor.noteDetails")}</button>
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
            <button type="button" onClick={() => props.showSource()}>{t("arrangement.editSource")}</button>
          </div>
        </div>
      </div>
    </Portal>
    <div class="ce-roll" classList={{ "ce-drum-roll": !!kit() }} ref={viewport} onScroll={rememberScroll} onKeyDown={shortcuts} tabIndex={-1} style={{ "--ce-height": zoom.height() }}>
      <div class="ce-board" style={zoom.board()}>
        <div class="ce-ruler-corner">
          <Show when={kit()}>
            <button type="button" aria-pressed={usedOnly()} disabled={gestures.dragging() || !!insertion()}
              onClick={() => {
                setUsedOnly(value => !value);
                viewport.scrollTop = 0;
                requestReveal();
              }}>{t("drumkit.used")}</button>
          </Show>
        </div>
        <timeline.Ruler />
        <div class="ce-lanes" ref={lanes} onPointerDown={pressKey}>
          <For each={roll().lanes}>{(lane, row) => {
            if (typeof lane === "string")
              return <div class="ce-pad" data-lane={row()} title={lane} classList={{ "ce-current": activeLanes().has(lane) }}><span>{lane}</span></div>;
            const midi = midiNoteName(lane);
            const flat = () => roll().flats.get(lane);
            const name = () => pitchLabel(flat() ?? midi);
            const hint = () => flat() ? name() + " / " + pitchLabel(midi) : name();
            // A drum map can omit pitches, so only a contiguous chromatic roll
            // draws a keyboard.
            if (props.preset?.source.Kit)
              return <div class="ce-pad" data-lane={row()} title={hint()} classList={{ "ce-current": activeLanes().has(lane) }}><span>{name()}</span></div>;
            const accidental = BLACK.has(lane % 12);
            // A white key covers its own row and half of each neighbouring
            // black row, so C, E, F and B span 1.5 rows and D, G and A span
            // 2 rows. The E–F and B–C seams then fall on row lines.
            const above = BLACK.has((lane + 1) % 12), below = BLACK.has((lane + 11) % 12);
            const face = accidental ? undefined
              : { top: above ? "-50%" : "0", height: 100 + (above ? 50 : 0) + (below ? 50 : 0) + "%" };
            return <div class="ce-pitch" data-lane={row()} classList={{ accidental,
              "ce-octave": lane % 12 === 0, "ce-current": activeLanes().has(lane),
            }} title={hint()}>
              <span style={face}>{name()}</span>
            </div>;
          }}</For>
        </div>
        <div class="ce-grid" classList={{ "ce-small-rows": zoom.compact() }} ref={grid} tabIndex={0}
          data-tool={gestures.tool()} style={{ "--ce-snap": timeline.subdivision() }}
          onContextMenu={e => e.preventDefault()}
          onPointerDown={e => { if (e.target === grid) gestures.down(e); }}
          onPointerMove={gestures.track} onPointerLeave={gestures.leave}
          onDblClick={e => {
            if (e.target !== grid || e.detail > 0) return;
            const hit = cell(e.clientX, e.clientY);
            if (hit) beginInsert(hit.lane, hit.q);
          }}>
          <timeline.Grid />
          <Show when={generation() + 1} keyed>{_document => <For each={noteOrder()}>{(key, i) => {
            const latest = () => notesByKey().get(key);
            // Display equality keeps sibling attributes steady. Events always
            // read the current authored address and the latest timing.
            const display = createMemo<Note>(previous => latest() ?? previous, untrack(latest)!, { equals: sameNoteDisplay });
            const row = createMemo(() => roll().indices.get(display().lane));
            const label = createMemo(() => description(display()));
            return <button type="button" class="ce-key" data-note-key={key} title={label()} aria-label={label()}
              aria-pressed={isChosen(key)} tabIndex={isPrimary(key) ? 0 : -1}
              classList={{ "ce-erasing": erasing(key), "ce-dragged": dragged(key) }}
              onClick={e => {
                const note = latest();
                if (note && !e.detail && !gestures.dragging()) { select(note); insert(undefined); requestReveal(); }
                focusEditorSelection(e);
              }}
              onDblClick={() => {
                const note = latest();
                if (note && !mutationBlocked()) { select(note); setInspecting(true); }
              }} onKeyDown={event => { if (latest()) navigate(event, i()); }}
              onPointerDown={e => { const note = latest(); if (note) gestures.down(e, note); }}
              style={geometry(display(), row())}>
              <span class="ce-resize-start" />
              <span class="ce-key-name">{typeof display().lane === "number" ? pitchLabel(display().label) : display().label}</span>
              <span class="ce-resize" />
            </button>;
          }}</For>}</Show>
          <Show when={gestures.hover()}>{block => <div class="ce-ghost ce-hover" style={geometry(block())} />}</Show>
          <Index each={gestures.ghosts()}>{preview => <div class="ce-ghost" style={geometry(preview())} />}</Index>
          <Show when={gestures.box()}>{box => <div class="ce-marquee" style={box()} />}</Show>
        </div>
      </div>
    </div>
    <Show when={velocityOpen()}>
      <ClipVelocityLane
        notes={roll().notes}
        selectedKeys={chosenKeySet()}
        noteKey={(note) => soundKey({ event: note.event, member: note.member, count: note.count ?? 1 })}
        rollEnd={rollEnd()}
        disabled={mutationBlocked()}
        onCommitVelocity={(note, velocity) => applyBatch([{ action: "update", event_id: note.event, member: note.member, velocity }])}
        onRamp={runRamp}
        onScale={runScale}
        onCompress={runCompress}
      />
    </Show>
    <Show when={inspecting() && !insertion() && (selected()?.count ?? 0) > 1}>
      <div class="ce-chord">{t("clipEditor.chord", { n: selected()!.count })}</div>
    </Show>
    <footer hidden={!inspecting()}>
      <Show when={fields()} keyed>{field =>
        <Show when={field.data} fallback={t(roll().notes.length ? "clipEditor.noNoteSelected" : "clipEditor.noNotes")}>{data =>
          <ClipNoteFields initial={data()} selected={field.insert ? undefined : field.owner.note} pads={roll().pads} disabled={blocked()}
            submit={(change, owner) => { if (fields() === field) void commit(change, owner); }}
            cancel={() => { insert(undefined); setReset(v => v + 1); focusNote(); }} />}
        </Show>}
      </Show>
    </footer>
  </section>;
}
