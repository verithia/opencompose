import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { i18n, LOCALES } from "../../stores/i18n";
import { setGridDivision } from "../../stores/grid";
import { store } from "../../stores/project";
import { invokeMock, makeSnapshot } from "../setup";

// A small model of the note command: it applies each request to one part and
// publishes the next revision, so a sequence of gestures can be checked end to end.
type Fraction = { num: number; den: number };
type Event = { id: number; position: unknown; kind: { Notes?: { pitches: unknown[]; performance: { velocity: number; duration: Fraction } };
  Hits?: { pads: string[]; performance: { velocity: number; duration: Fraction } }; Rest?: { duration: Fraction } } };
type Insert = { action: "insert"; pitch?: number; pad?: string; start: string; duration: string; velocity: number };
type Op = Insert | { action: "update"; event_id: number; member: number; pitch?: number; pad?: string; start?: string; duration?: string; velocity?: number }
  | { action: "delete"; event_id: number; member?: number };
type Change = Op | { action: "batch"; changes: Op[] };

const NAMES = ["C", "C", "D", "D", "E", "F", "F", "G", "G", "A", "A", "B"];
const pitch = (midi: number) => ({ note: NAMES[midi % 12], accidental: [1, 3, 6, 8, 10].includes(midi % 12) ? "Sharp" : "Natural",
  octave: Math.floor(midi / 12) - 1 });
function quarters(text: string): Fraction {
  const match = /^(\d+)(?:\/(\d+))?q$/.exec(text);
  if (!match) throw { code: "clip.position", message: "bad position " + text };
  return { num: Number(match[1]), den: Number(match[2] ?? 1) };
}
const position = (text: string) => {
  const musical = quarters(text);
  return { bar: 1, beat: 1, subdivision: 0, authored: text,
    exact: { anchored: false, has_time: false, musical, time: { mantissa: 0, scale: 0 } } };
};
const note = (id: number, midi: number, start: string, duration: Fraction, velocity = 80): Event =>
  ({ id, position: position(start), kind: { Notes: { pitches: [pitch(midi)], performance: { velocity, duration } } } });

let model: { revision: number; next: number; parts: Map<number, Event[]>; refuse: number };
const requests: { instrument_id: number; change: Change }[] = [];

function snapshot(upperId = 10) {
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
  const part = (id: number, name: string, preset: string) => ({ id, name, preset, events: structuredClone(model.parts.get(id)!) });
  const project = {
    tracks: [{ id: 1, name: "Phrases", placements: [
      { id: 3, name: "Intro", pass: { start: at(1), end: at(2) }, content: { Shared: { name: "Theme", id: 2 } } },
    ] }],
    clips: [{ id: 2, name: "Theme", content: { Instrument: {
      instruments: [part(upperId, "Upper", "Keys"), part(11, "Groove", "Kit")], step: "Follow", outputs: [] } } }],
    buses: [],
    presets: [
      { id: 1001, name: "Keys", source: { Device: { kind: "Builtin", plugin: "builtin.open_synth" } }, effects: [] },
      { id: 1002, name: "Kit", source: { Kit: { pads: [{ name: "Rim", note: pitch(62) }, { name: "Hat", note: pitch(65) }] } }, effects: [] },
    ],
  };
  return { ...makeSnapshot(), document_start: 3, save_epoch: 5, revision: model.revision, content_epoch: model.revision,
    authored: { project, playback_gap: null } };
}

function apply(events: Event[], change: Change) {
  const ops = change.action === "batch" ? change.changes : [change];
  const added: Event[] = [];
  for (const op of ops) {
    if (op.action === "insert") {
      const kind = op.pitch != null ? { Notes: { pitches: [pitch(op.pitch)], performance: { velocity: op.velocity, duration: quarters(op.duration) } } }
        : { Hits: { pads: [op.pad!], performance: { velocity: op.velocity, duration: quarters(op.duration) } } };
      added.push({ id: model.next++, position: position(op.start), kind });
      continue;
    }
    const index = events.findIndex(e => e.id === op.event_id);
    if (index < 0) throw { code: "clip.target", message: "missing event" };
    const sound = events[index].kind.Notes ?? events[index].kind.Hits!;
    if (op.action === "delete") {
      const keys = events[index].kind.Notes?.pitches ?? events[index].kind.Hits!.pads;
      if (op.member === undefined || keys.length === 1) events.splice(index, 1);
      else keys.splice(op.member, 1);
      continue;
    }
    if (op.pitch != null) events[index].kind.Notes!.pitches[op.member] = pitch(op.pitch);
    if (op.pad != null) events[index].kind.Hits!.pads[op.member] = op.pad;
    if (op.start) events[index].position = position(op.start);
    if (op.duration) sound.performance.duration = quarters(op.duration);
    if (op.velocity) sound.performance.velocity = op.velocity;
  }
  events.push(...added);
}

beforeEach(async () => {
  i18n.setLocale("en");
  setGridDivision(4);
  requests.length = 0;
  const half = { num: 1, den: 2 };
  model = { revision: 1, next: 100, refuse: 0, parts: new Map([
    [10, [note(20, 60, "0q", half), note(21, 64, "1/2q", half), note(22, 62, "2q", { num: 1, den: 1 })]],
    [11, [{ id: 23, position: position("0q"), kind: { Hits: { pads: ["Rim"], performance: { velocity: 80, duration: half } } } }]],
  ]) };
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "get_project") return snapshot();
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    if (command === "clip_notes") {
      const { request } = args as { request: { instrument_id: number; change: Change } };
      requests.push(structuredClone(request));
      if (model.refuse > 0) { model.refuse--; throw { code: "clip.target", message: "Refused" }; }
      const events = structuredClone(model.parts.get(request.instrument_id)!);
      apply(events, request.change);
      model.parts.set(request.instrument_id, events);
      model.revision++;
      return snapshot();
    }
    throw new Error("Unexpected command " + command);
  });
  await store.initProject();
  store.selectPlacement(3);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  setGridDivision(4);
});

const button = (name: RegExp) => screen.getByRole("button", { name });
const pressed = (grid: HTMLElement) => Array.from(grid.querySelectorAll(".ce-key[aria-pressed=true]"), key => key.getAttribute("aria-label")!.split(" ·")[0]);
const midiOf = (event: Event) => {
  const p = event.kind.Notes!.pitches[0] as { note: string; accidental: string; octave: number };
  return (p.octave + 1) * 12 + "C D EF G A B".indexOf(p.note) + (p.accidental === "Sharp" ? 1 : 0);
};
const upper = () => model.parts.get(10)!.map(e => ({ midi: midiOf(e), start: (e.position as { authored: string }).authored,
  gate: e.kind.Notes!.performance.duration }));

// Lanes run from MIDI 127 down at 20 px; the visible grid is four quarters at 100 px each.
function board() {
  const { container } = render(() => <ClipEditor />);
  const viewport = container.querySelector<HTMLElement>(".ce-roll")!;
  const grid = container.querySelector<HTMLElement>(".ce-grid")!;
  const keyboard = container.querySelector<HTMLElement>(".ce-lanes")!;
  viewport.getBoundingClientRect = () => new DOMRect(0, 0, 452, 240);
  keyboard.getBoundingClientRect = () => new DOMRect(0, -1200, 52, 2560);
  keyboard.firstElementChild!.getBoundingClientRect = () => new DOMRect(0, -1200, 52, 20);
  grid.getBoundingClientRect = () => new DOMRect(52, -1200, 400, 2560);
  const at = (q: number, midi: number, pointerId = 31) => ({ pointerId, clientX: 52 + q * 100, clientY: (127 - midi) * 20 - 1190 });
  const drag = (target: Element, from: [number, number], to: [number, number], button = 0) => {
    fireEvent.pointerDown(target, { button, ...at(...from) });
    fireEvent.pointerMove(window, at(...to));
    fireEvent.pointerUp(window, { button, ...at(...to) });
  };
  const key = (midi: number) => keyboard.querySelector<HTMLElement>(`[data-lane="${127 - midi}"] > span`)!;
  return { container, viewport, grid, keyboard, at, drag, key };
}

it("reveals the requested chord member once", async () => {
  model.parts.get(10)![0].kind.Notes!.pitches = [pitch(60), pitch(72)];
  await store.initProject();
  expect(store.selectPlacement(3)).toBe(true);
  const { unmount } = render(() => <ClipEditor />);
  store.setSelectedClipPart({ clip: 2, placement: 3, part: 10, name: "Upper", reveal: { event: 20, member: 1 } });
  await waitFor(() => expect(screen.getByRole("button", { name: /^C5 ·/ })).toHaveAttribute("aria-pressed", "true"));
  expect(screen.getByRole("button", { name: /^C4 ·/ })).toHaveAttribute("aria-pressed", "false");
  expect(store.selectedClipPart()?.reveal).toBeUndefined();

  unmount();
  render(() => <ClipEditor />);
  expect(screen.getByRole("button", { name: /^C5 ·/ })).toHaveAttribute("aria-pressed", "false");
});
// The roll restores its selection just after the publication lands.
const settled = async (revision: number) => {
  await waitFor(() => {
    expect(store.documentRevision()).toBe(revision);
    expect(store.clipMenuPending()).toBe(false);
  });
  await new Promise(resolve => setTimeout(resolve));
};

it("uses one clip heading for the roll tools and exposes secondary controls through a disclosure", () => {
  const { container, grid } = board();
  const header = container.querySelector<HTMLElement>(".ce-heading")!;
  expect(header.querySelector("strong")).toHaveTextContent("Theme");
  const tools = within(header);
  const draw = tools.getByRole("button", { name: "Draw tool" });
  const select = tools.getByRole("button", { name: "Select tool" });
  expect(screen.getAllByRole("button", { name: "Draw tool" })).toEqual([draw]);
  expect(tools.getByRole("combobox", { name: "Grid" })).toHaveValue("4");
  const zoom = header.querySelector('[data-zoom="time-in"]');
  expect(zoom).toBeInTheDocument();
  expect(container.querySelector(".ce-performance header")).toBeNull();
  fireEvent.click(select);
  expect(grid).toHaveFocus();
  expect(select).toHaveAttribute("aria-pressed", "true");
  fireEvent.keyDown(grid, { key: "d" });
  expect(draw).toHaveAttribute("aria-pressed", "true");

  const options = tools.getByRole("button", { name: "Piano roll options" });
  const secondary = header.querySelector(".ce-roll-secondary")!;
  expect(options).toHaveAttribute("aria-controls", secondary.id);
  expect(options).toHaveAttribute("aria-expanded", "false");
  fireEvent.click(options);
  expect(options).toHaveAttribute("aria-expanded", "true");
  expect(secondary).toHaveAttribute("data-expanded", "true");
  expect(header.querySelectorAll('[data-zoom="time-in"]')).toHaveLength(1);
  expect(secondary.querySelector('[data-zoom="time-in"]')).toBe(zoom);
  expect(tools.getByLabelText("MIDI channel")).toBeVisible();
  expect(requests).toHaveLength(0);
});

it("never falls back to the first note when nothing is selected", async () => {
  const { grid } = board();
  expect(pressed(grid)).toEqual([]);
  expect(screen.queryByRole("button", { name: /^Delete event$/ })).toBeNull();
  for (const key of ["Delete", "Backspace", "ArrowUp", "ArrowDown"]) fireEvent.keyDown(grid, { key });
  fireEvent.click(button(/^Note details$/));
  expect(screen.getByText("Select a note or hit to see its exact values.")).toBeVisible();
  expect(requests).toEqual([]);
  fireEvent.click(button(/^D4 ·/));
  fireEvent.keyDown(grid, { key: "Escape" });
  expect(pressed(grid)).toEqual([]);
  fireEvent.keyDown(grid, { key: "Delete" });
  expect(requests).toEqual([]);
  fireEvent.click(button(/^D4 ·/));
  fireEvent.click(button(/^Delete event$/));
  expect(requests[0].change).toEqual({ action: "delete", event_id: 22 });
  await settled(2);
});

it("transposes, nudges and changes velocity of the whole selection as one batch on the chosen part", async () => {
  const { grid } = board();
  fireEvent.keyDown(grid, { key: "a", ctrlKey: true });
  expect(pressed(grid)).toEqual(["C4", "E4", "D4"]);
  fireEvent.keyDown(button(/^E4 ·/), { key: "ArrowUp" });
  expect(requests).toHaveLength(1);
  expect(requests[0]).toMatchObject({ instrument_id: 10, change: { action: "batch", changes: [
    { action: "update", event_id: 20, member: 0, pitch: 61 },
    { action: "update", event_id: 21, member: 0, pitch: 65 },
    { action: "update", event_id: 22, member: 0, pitch: 63 },
  ] } });
  await settled(2);
  expect(pressed(grid)).toEqual(["C#4", "F4", "D#4"]);
  fireEvent.keyDown(grid, { key: "ArrowRight", shiftKey: true });
  await settled(3);
  fireEvent.keyDown(grid, { key: "ArrowDown", shiftKey: true });
  await settled(4);
  expect(requests).toHaveLength(3);
  expect(requests[1].change).toEqual({ action: "batch", changes: [
    { action: "update", event_id: 20, member: 0, start: "1/4q" },
    { action: "update", event_id: 21, member: 0, start: "3/4q" },
    { action: "update", event_id: 22, member: 0, start: "9/4q" },
  ] });
  expect(requests[2].change).toEqual({ action: "batch", changes: [20, 21, 22].map(event_id =>
    ({ action: "update", event_id, member: 0, velocity: 79 })) });
  expect(requests.every(request => request.instrument_id === 10)).toBe(true);
  expect(model.parts.get(11)![0].id).toBe(23);
  expect(pressed(grid)).toHaveLength(3);
});

it("retains note buttons and updates their geometry through repeat, undo and redo", async () => {
  setGridDivision(2);
  const { grid } = board();
  const c4 = button(/^C4 ·/);
  const e4 = button(/^E4 ·/);
  const expectOrder = (first: HTMLElement, second: HTMLElement) => {
    const keys = grid.querySelectorAll(".ce-key");
    expect(keys[0]).toBe(first);
    expect(keys[1]).toBe(second);
  };
  const original = structuredClone(model.parts.get(10)!);
  c4.focus();
  fireEvent.click(c4);
  fireEvent.keyDown(c4, { key: "ArrowRight", shiftKey: true });
  await settled(2);
  expect(button(/^C4 ·/)).toBe(c4);
  expect(c4.style.left).toBe("12.5%");
  expect(c4).toHaveFocus();

  // The retained element must edit its new position, even after it passes E4 in time.
  fireEvent.keyDown(c4, { key: "ArrowRight", shiftKey: true, repeat: true });
  await settled(3);
  expect(requests.map(request => request.change)).toEqual([
    { action: "update", event_id: 20, member: 0, start: "1/2q" },
    { action: "update", event_id: 20, member: 0, start: "1q" },
  ]);
  expectOrder(e4, c4);
  expect(c4.style.left).toBe("25%");
  expect(c4).toHaveAttribute("aria-pressed", "true");
  expect(c4).toHaveFocus();

  const edited = structuredClone(model.parts.get(10)!);
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command !== "history_undo" && command !== "history_redo") return fallback(command, args);
    model.parts.set(10, command === "history_undo" ? original : edited);
    model.revision++;
    return { status: "applied", snapshot: snapshot() };
  });
  await store.undo();
  expect(c4.style.left).toBe("0%");
  expectOrder(c4, e4);
  expect(c4).toHaveAttribute("aria-pressed", "true");
  await store.redo();
  expect(c4.style.left).toBe("25%");
  expectOrder(e4, c4);
});

it("resolves a queued bulk edit by authored slot when event IDs change, including rests", async () => {
  const [c4, e4, d4] = model.parts.get(10)!;
  model.parts.set(10, [d4, { id: 24, position: position("0q"), kind: { Rest: { duration: { num: 1, den: 4 } } } }, c4, e4]);
  const published = snapshot();
  const events = published.authored.project.clips[0].content.Instrument.instruments[0].events;
  const search = vi.spyOn(events, "findIndex");
  store.applyPreviewSnapshot(published);
  const { grid } = board();
  let finish!: () => void;
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command !== "clip_notes") return fallback(command, args);
    const { request } = args as { request: { instrument_id: number; change: Change } };
    requests.push(structuredClone(request));
    const next = structuredClone(model.parts.get(request.instrument_id)!);
    apply(next, request.change);
    if (requests.length === 1) return new Promise(resolve => {
      finish = () => {
        model.parts.set(110, next.map(event => ({ ...event, id: event.id + 1000 })));
        model.revision++;
        resolve(snapshot(110));
      };
    });
    model.parts.set(request.instrument_id, next);
    model.revision++;
    return snapshot(110);
  });
  fireEvent.keyDown(grid, { key: "a", ctrlKey: true });
  fireEvent.keyDown(grid, { key: "ArrowDown", shiftKey: true });
  fireEvent.keyDown(grid, { key: "ArrowDown", shiftKey: true, repeat: true });
  expect(requests).toHaveLength(1);
  expect(search).not.toHaveBeenCalled();
  finish();
  await settled(3);
  expect(requests[1]).toMatchObject({ instrument_id: 110, change: { action: "batch", changes: [1020, 1021, 1022].map(event_id =>
    ({ action: "update", event_id, member: 0, velocity: 78 })) } });
  expect(model.parts.get(110)![1].kind.Rest).toBeDefined();
});

it("drops focus and selection when a chord member's ordinal is reused", async () => {
  const chord = model.parts.get(10)![0].kind.Notes!;
  chord.pitches = [pitch(60), pitch(66)];
  store.applyPreviewSnapshot(snapshot());
  const { grid } = board();
  const first = button(/^C4 ·/);
  const second = button(/^F#4 ·/);
  fireEvent.click(first);
  first.focus();
  expect(first).toHaveAttribute("aria-pressed", "true");

  chord.pitches.shift();
  model.revision++;
  expect(store.applyExternalSnapshot(snapshot())).toBe(true);
  expect(first).not.toBeInTheDocument();
  const remaining = button(/^F#4 ·/);
  expect(remaining).not.toBe(second);
  expect(remaining).not.toHaveFocus();
  expect(remaining).toHaveAttribute("aria-pressed", "false");
  expect(remaining.tabIndex).toBe(-1);
  fireEvent.keyDown(grid, { key: "Delete" });
  expect(requests).toHaveLength(0);

  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command !== "history_undo") return fallback(command, args);
    chord.pitches.unshift(pitch(60));
    model.revision++;
    return { status: "applied", snapshot: snapshot() };
  });
  await store.undo();
  expect(button(/^C4 ·/)).not.toBe(first);
  expect(pressed(grid)).toEqual([]);
});

it("does not retain old note buttons when a replacement document reuses its event IDs", async () => {
  const { grid } = board();
  const c4 = button(/^C4 ·/);
  fireEvent.click(c4);
  const events = model.parts.get(10)!;
  events[0] = note(events[0].id, 67, "0q", { num: 1, den: 2 });
  model.revision++;
  expect(store.applyExternalSnapshot({ ...snapshot(), document_start: 4 }, true)).toBe(true);
  await waitFor(() => expect(button(/^G4 ·/)).toBeVisible());
  expect(c4).not.toBeInTheDocument();
  expect(pressed(grid)).toEqual([]);
});

it("copies, pastes at the play cursor and duplicates as one batch each", async () => {
  const { grid } = board();
  fireEvent.click(button(/^C4 ·/));
  fireEvent.pointerDown(button(/^E4 ·/), { button: 0, shiftKey: true, pointerId: 1, clientX: 110, clientY: 0 });
  expect(pressed(grid)).toEqual(["C4", "E4"]);
  fireEvent.keyDown(grid, { key: "c", metaKey: true });
  expect(requests).toEqual([]);
  // The cursor at 2.4 quarters inside the clip pastes on the grid cell under it.
  store.adoptTransport({ playing: false, position_beats: 2.4, position_seconds: 0, duration_seconds: 8 });
  fireEvent.keyDown(grid, { key: "v", ctrlKey: true });
  expect(requests[0]).toMatchObject({ instrument_id: 10, change: { action: "batch", changes: [
    { action: "insert", pitch: 60, start: "9/4q", duration: "2/4q", velocity: 80 },
    { action: "insert", pitch: 64, start: "11/4q", duration: "2/4q", velocity: 80 },
  ] } });
  await settled(2);
  expect(pressed(grid)).toEqual(["C4", "E4"]);
  expect(grid.querySelectorAll(".ce-key[aria-pressed=true]")[0].getAttribute("aria-label")).toMatch(/Clip position 2\.25q/);
  fireEvent.keyDown(grid, { key: "d", ctrlKey: true });
  // The pasted pair spans one quarter, so its duplicate starts one quarter later.
  expect(requests[1].change).toEqual({ action: "batch", changes: [
    { action: "insert", pitch: 60, start: "13/4q", duration: "2/4q", velocity: 80 },
    { action: "insert", pitch: 64, start: "15/4q", duration: "2/4q", velocity: 80 },
  ] });
  await settled(3);
  expect(model.parts.get(10)).toHaveLength(7);
  expect(model.parts.get(11)).toHaveLength(1);
  expect(pressed(grid)).toEqual(["C4", "E4"]);
  expect(grid.querySelectorAll(".ce-key[aria-pressed=true]")[0].getAttribute("aria-label")).toMatch(/Clip position 3\.25q/);
});

it("previews a gesture during a pending write and sends it afterwards on the published notes", async () => {
  const { grid, drag } = board();
  let finish!: () => void;
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementationOnce((command, args) => new Promise(resolve => { finish = () => resolve(fallback(command, args)); }));
  drag(button(/^C4 ·/), [0.1, 60], [1.1, 60]);
  expect(requests).toHaveLength(0);
  expect(store.clipMenuPending()).toBe(true);
  // The earlier move is still pending: the next drag previews at once.
  const d4 = button(/^D4 ·/);
  fireEvent.pointerDown(d4, { button: 0, pointerId: 33, clientX: 262, clientY: (127 - 62) * 20 - 1190 });
  fireEvent.pointerMove(window, { pointerId: 33, clientX: 262, clientY: (127 - 64) * 20 - 1190 });
  expect(grid.querySelectorAll(".ce-ghost")).toHaveLength(1);
  expect(d4).toHaveClass("ce-dragged");
  fireEvent.pointerUp(window, { pointerId: 33, clientX: 262, clientY: (127 - 64) * 20 - 1190 });
  expect(grid.querySelectorAll(".ce-ghost")).toHaveLength(1);
  finish();
  await settled(3);
  expect(requests.map(request => request.change)).toEqual([
    { action: "update", event_id: 20, member: 0, start: "1q" },
    { action: "update", event_id: 22, member: 0, pitch: 64 },
  ]);
  expect(upper().map(n => n.midi)).toEqual([60, 64, 64]);
  await waitFor(() => expect(grid.querySelector(".ce-ghost")).toBeNull());
  expect(grid.querySelector(".ce-dragged")).toBeNull();
});

it("applies consecutive queued drags of the same note to its new position", async () => {
  const { drag } = board();
  let finish!: () => void;
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementationOnce((command, args) => new Promise(resolve => {
    finish = () => resolve(fallback(command, args));
  }));
  const c4 = button(/^C4 ·/);
  drag(c4, [0.1, 60], [1.1, 60]);
  drag(c4, [0.1, 60], [1.1, 60]);
  finish();
  await settled(3);
  expect(requests.map(request => request.change)).toEqual([
    { action: "update", event_id: 20, member: 0, start: "1q" },
    { action: "update", event_id: 20, member: 0, start: "2q" },
  ]);
  expect(upper()[0].start).toBe("2q");
});

it.each(["active drag", "finished press", "finished press and manual scroll", "manual scroll alone"] as const)(
  "does not follow a delayed keyboard move over a newer %s",
  async mode => {
    const { grid, viewport, at } = board();
    const c4 = button(/^C4 ·/);
    const height = vi.fn(() => 240);
    Object.defineProperties(viewport, { clientWidth: { value: 132 }, clientHeight: { get: height } });
    Object.defineProperty(grid, "offsetLeft", { value: 52 });
    Object.defineProperties(c4, {
      offsetLeft: { get: () => store.documentRevision() === 1 ? 0 : 180 },
      offsetWidth: { value: 20 }, offsetTop: { value: 10 }, offsetHeight: { value: 20 },
    });
    fireEvent.click(c4);
    height.mockClear();
    let finish!: () => void;
    const command = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementationOnce((name, args) => new Promise(resolve => { finish = () => resolve(command(name, args)); }));

    fireEvent.keyDown(c4, { key: "ArrowRight", shiftKey: true });
    expect(store.clipMenuPending()).toBe(true);
    const movesPointer = mode !== "manual scroll alone";
    const scrolls = mode === "finished press and manual scroll" || mode === "manual scroll alone";
    if (movesPointer) fireEvent.pointerDown(c4, { button: 0, ...at(0.1, 60) });
    if (mode === "active drag") {
      fireEvent.pointerMove(window, at(1.1, 60));
      expect(grid.querySelectorAll(".ce-ghost")).toHaveLength(1);
    } else if (movesPointer) {
      fireEvent.pointerUp(window, { button: 0, ...at(0.1, 60) });
    }
    if (scrolls) {
      viewport.scrollLeft = 37;
      fireEvent.scroll(viewport);
    }

    finish();
    await settled(2);
    expect(viewport.scrollLeft).toBe(scrolls ? 37 : 0);
    expect(height).not.toHaveBeenCalled();
    expect(upper()[0].start).toBe("1/4q");
    if (mode === "active drag") {
      expect(grid.querySelectorAll(".ce-ghost")).toHaveLength(1);
      fireEvent.pointerUp(window, { button: 0, ...at(1.1, 60) });
      await settled(3);
      expect(upper()[0].start).toBe("5/4q");
    }
    expect(requests).toHaveLength(mode === "active drag" ? 2 : 1);
  },
);

it("drops queued gestures when the pending write is refused and leaves no ghost", async () => {
  const { grid, drag } = board();
  model.refuse = 1;
  const errors = vi.spyOn(store, "setError");
  drag(button(/^C4 ·/), [0.1, 60], [1.1, 60]);
  drag(button(/^D4 ·/), [2.1, 62], [3.1, 62]);
  expect(grid.querySelectorAll(".ce-ghost")).toHaveLength(1);
  await waitFor(() => expect(grid.querySelector(".ce-ghost")).toBeNull());
  expect(requests).toHaveLength(1);
  expect(store.documentRevision()).toBe(1);
  expect(errors).toHaveBeenCalledWith("Refused");
  expect(upper()[0].start).toBe("0q");
});

it("drops a queued drag when a chord deletion changes its member indices", async () => {
  const chord = model.parts.get(10)![0].kind.Notes!;
  chord.pitches = [pitch(60), pitch(62), pitch(65)];
  model.parts.get(10)!.splice(1);
  await store.initProject();
  store.selectPlacement(3);
  const { grid, drag } = board();
  let finish!: () => void;
  const fallback = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementationOnce((command, args) => new Promise(resolve => {
    finish = () => resolve(fallback(command, args));
  }));
  drag(button(/^C4 ·/), [0.1, 60], [0.1, 60], 2);
  drag(button(/^D4 ·/), [0.1, 62], [0.1, 64]);
  expect(grid.querySelectorAll(".ce-ghost")).toHaveLength(1);
  finish();
  await waitFor(() => expect(grid.querySelector(".ce-ghost")).toBeNull());
  expect(requests.map(request => request.change)).toEqual([
    { action: "batch", changes: [{ action: "delete", event_id: 20, member: 0 }] },
  ]);
  expect(model.parts.get(10)![0].kind.Notes!.pitches).toEqual([pitch(62), pitch(65)]);
});

it.each(["move", "resize"] as const)("keeps the pressed viewport during a grouped pointer %s", async action => {
  const { viewport, grid, at } = board();
  const c4 = button(/^C4 ·/), e4 = button(/^E4 ·/);
  const height = vi.fn(() => 240);
  Object.defineProperties(viewport, { clientWidth: { value: 352 }, clientHeight: { get: height } });
  Object.defineProperty(grid, "offsetLeft", { value: 52 });
  Object.defineProperties(c4, { offsetLeft: { value: 0 }, offsetWidth: { value: 50 },
    offsetTop: { value: 1350 }, offsetHeight: { value: 20 } });
  grid.getBoundingClientRect = () => new DOMRect(52 - viewport.scrollLeft, -1200, 400, 2560);

  fireEvent.pointerDown(c4, { button: 0, ctrlKey: true, ...at(0.1, 60) });
  fireEvent.pointerDown(e4, { button: 0, ctrlKey: true, ...at(0.6, 64) });
  expect(pressed(grid)).toEqual(["C4", "E4"]);
  viewport.scrollLeft = 25;
  viewport.scrollTop = 1240;
  height.mockClear();
  const from = action === "move" ? 0.4 : 0.48;
  const visible = (q: number) => ({ ...at(q, 60), clientX: at(q, 60).clientX - 25 });
  const target = action === "move" ? c4 : c4.querySelector(".ce-resize")!;
  fireEvent.pointerDown(target, { button: 0, ...visible(from) });
  expect([viewport.scrollLeft, viewport.scrollTop]).toEqual([25, 1240]);
  fireEvent.pointerMove(window, visible(from + 0.5));
  expect(grid.querySelectorAll(".ce-ghost:not(.ce-hover)")).toHaveLength(2);
  expect(requests).toHaveLength(0);
  fireEvent.pointerUp(window, { button: 0, ...visible(from + 0.5) });
  await settled(2);
  expect([viewport.scrollLeft, viewport.scrollTop]).toEqual([25, 1240]);
  expect(height).not.toHaveBeenCalled();
  expect(requests).toHaveLength(1);
  if (action === "move") expect(upper().slice(0, 2).map(note => note.start)).toEqual(["2/4q", "1q"]);
  else expect(upper().slice(0, 2).map(note => note.gate)).toEqual([{ num: 1, den: 1 }, { num: 1, den: 1 }]);
});

it("submits nothing when the pointer is cancelled and dims only the dragged originals", async () => {
  const { grid, at } = board();
  const c4 = button(/^C4 ·/);
  fireEvent.pointerDown(c4, { button: 0, ...at(0.1, 60) });
  fireEvent.pointerMove(window, at(1.1, 61));
  expect(c4).toHaveClass("ce-dragged");
  expect(button(/^E4 ·/)).not.toHaveClass("ce-dragged");
  fireEvent.pointerCancel(window, at(1.1, 61));
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  expect(c4).not.toHaveClass("ce-dragged");
  expect(requests).toEqual([]);
  expect(store.documentRevision()).toBe(1);
});

it("draws with the last length, stretches by dragging and shows a hover ghost only in draw mode", async () => {
  const { grid, at, drag } = board();
  fireEvent.pointerMove(grid, at(1.05, 66));
  const hover = () => grid.querySelector<HTMLElement>(".ce-hover");
  expect(hover()!.style.left).toBe("25%");
  expect(hover()!.style.width).toBe("6.25%");
  // Dragging sideways sets the length from the pressed cell to the pointer.
  drag(grid, [1.05, 66], [1.9, 66]);
  expect(requests[0].change).toEqual({ action: "insert", pitch: 66, start: "1q", duration: "1q", velocity: 96 });
  await settled(2);
  fireEvent.pointerMove(grid, at(3.05, 67));
  expect(hover()!.style.left).toBe("75%");
  expect(hover()!.style.width).toBe("25%");
  drag(grid, [3.05, 67], [3.05, 67]);
  expect(requests[1].change).toEqual({ action: "insert", pitch: 67, start: "3q", duration: "1q", velocity: 96 });
  await settled(3);
  // Pressing a note adopts its length for the next drawn note.
  fireEvent.pointerDown(button(/^E4 ·/), { button: 0, ...at(0.6, 64) });
  fireEvent.pointerUp(window, at(0.6, 64));
  fireEvent.pointerMove(grid, at(0.6, 58));
  expect(hover()!.style.width).toBe("12.5%");
  fireEvent.pointerMove(button(/^D4 ·/), at(2.1, 62));
  expect(hover()).toBeNull();
  fireEvent.click(button(/^Select tool/));
  fireEvent.pointerMove(grid, at(0.6, 58));
  expect(hover()).toBeNull();
});

it("trims a note from its left edge, keeping its end, and never below one grid step", async () => {
  const { grid, at } = board();
  const d4 = button(/^D4 ·/);
  fireEvent.pointerDown(d4.querySelector(".ce-resize-start")!, { button: 0, ...at(2.02, 62) });
  fireEvent.pointerMove(window, at(2.52, 62));
  const ghost = grid.querySelector<HTMLElement>(".ce-ghost")!;
  expect([ghost.style.left, ghost.style.width]).toEqual(["62.5%", "12.5%"]);
  fireEvent.pointerUp(window, at(2.52, 62));
  expect(requests[0].change).toEqual({ action: "update", event_id: 22, member: 0, start: "10/4q", duration: "2/4q" });
  await settled(2);
  // The trim never shortens a note below one grid step.
  fireEvent.pointerDown(button(/^D4 ·/).querySelector(".ce-resize-start")!, { button: 0, ...at(2.52, 62) });
  fireEvent.pointerMove(window, at(3.9, 62));
  fireEvent.pointerUp(window, at(3.9, 62));
  expect(requests[1].change).toEqual({ action: "update", event_id: 22, member: 0, start: "11/4q", duration: "1/4q" });
  await settled(3);
  expect(upper()[2]).toEqual({ midi: 62, start: "11/4q", gate: { num: 1, den: 4 } });
});

it("keeps a sub-grid note at clip start in place when its left edge cannot move", async () => {
  model.parts.get(10)![0].kind.Notes!.performance.duration = { num: 1, den: 16 };
  await store.initProject();
  store.selectPlacement(3);
  const { grid, drag } = board();
  drag(button(/^C4 ·/).querySelector(".ce-resize-start")!, [0.01, 60], [0.5, 60]);
  expect(grid.querySelector(".ce-ghost")).toBeNull();
  expect(requests).toHaveLength(0);
  expect(upper()[0]).toEqual({ midi: 60, start: "0q", gate: { num: 1, den: 16 } });
});

it("selects a key's notes with Shift and auditions a pressed key through the preview path", async () => {
  const noteOn = vi.spyOn(store, "openSynthNoteOn").mockResolvedValue(undefined);
  const noteOff = vi.spyOn(store, "openSynthNoteOff").mockResolvedValue(undefined);
  const pad = vi.spyOn(store, "previewDrumPad").mockResolvedValue(undefined);
  const { grid, key } = board();
  const before = invokeMock.mock.calls.length;
  fireEvent.pointerDown(key(64), { button: 0, shiftKey: true, pointerId: 4 });
  expect(pressed(grid)).toEqual(["E4"]);
  expect(noteOn).not.toHaveBeenCalled();
  fireEvent.pointerDown(key(61), { button: 0, pointerId: 5 });
  expect(noteOn).toHaveBeenCalledWith("Keys", 61);
  expect(key(61).parentElement).toHaveClass("ce-current");
  expect(noteOff).not.toHaveBeenCalled();
  fireEvent.pointerUp(window, { pointerId: 5 });
  expect(noteOff).toHaveBeenCalledWith("Keys", 61);
  expect(key(61).parentElement).not.toHaveClass("ce-current");
  fireEvent.click(button(/^Groove/));
  const rim = screen.getByTitle("Rim");
  fireEvent.pointerDown(rim, { button: 0, pointerId: 6 });
  fireEvent.pointerUp(window, { pointerId: 6 });
  expect(pad).toHaveBeenCalledWith("Kit", 62, 100);
  expect(noteOn).toHaveBeenCalledTimes(1);
  // Previews never reach the transport or the document.
  expect(invokeMock.mock.calls.slice(before)).toEqual([]);
});

it("names tool shortcuts in every locale and switches tools with D and S", () => {
  const { grid } = board();
  for (const locale of LOCALES) {
    i18n.setLocale(locale);
    for (const [name, key] of [["pianoroll.drawTool", "D"], ["pianoroll.selectTool", "S"]] as const) {
      const tool = screen.getByRole("button", { name: i18n.t(name) });
      expect(tool).toHaveAttribute("aria-keyshortcuts", key);
      expect(tool.title).toContain(key);
      expect(tool.title).not.toBe(i18n.t(name));
    }
  }
  i18n.setLocale("en");
  const draw = button(/^Draw tool/), select = button(/^Select tool/);
  fireEvent.keyDown(grid, { key: "s" });
  expect(select).toHaveAttribute("aria-pressed", "true");
  expect(grid.dataset.tool).toBe("select");
  fireEvent.keyDown(grid, { key: "d" });
  expect(draw).toHaveAttribute("aria-pressed", "true");
  fireEvent.keyDown(grid, { key: "s", metaKey: true });
  expect(draw).toHaveAttribute("aria-pressed", "true");
});

it("writes, revises and erases a four-note phrase without any form input", async () => {
  model.parts.set(10, []);
  await store.initProject();
  store.selectPlacement(3);
  const { container, grid, at, drag } = board();
  // Exact fields exist only on demand; none is shown or used here.
  const noFields = () => {
    const roll = within(container.querySelector<HTMLElement>(".ce-performance")!);
    expect([...roll.queryAllByRole("spinbutton"), ...roll.queryAllByRole("textbox")]).toEqual([]);
  };
  let revision = 1;
  for (const [q, midi] of [[0, 60], [1, 62], [2, 64], [3, 65]]) {
    drag(grid, [q + 0.05, midi], [q + 0.05, midi]);
    await settled(++revision);
    noFields();
  }
  expect(upper()).toEqual([
    { midi: 60, start: "0q", gate: { num: 1, den: 4 } }, { midi: 62, start: "1q", gate: { num: 1, den: 4 } },
    { midi: 64, start: "2q", gate: { num: 1, den: 4 } }, { midi: 65, start: "3q", gate: { num: 1, den: 4 } },
  ]);
  drag(button(/^D4 ·/), [1.1, 62], [1.6, 67]);
  await settled(++revision);
  drag(button(/^C4 ·/).querySelector(".ce-resize")!, [0.24, 60], [0.98, 60]);
  await settled(++revision);
  const eraseTarget = button(/^E4 ·/);
  const pointer = { button: 2, ...at(2.1, 64) };
  expect(grid.querySelector(".ce-erasing")).toBeNull();
  fireEvent.pointerDown(eraseTarget, pointer);
  expect(grid.querySelector(".ce-erasing")).toBe(eraseTarget);
  fireEvent.pointerMove(window, pointer);
  fireEvent.pointerUp(window, pointer);
  expect(grid.querySelector(".ce-erasing")).toBeNull();
  await settled(++revision);
  noFields();
  expect(upper()).toEqual([
    { midi: 60, start: "0q", gate: { num: 1, den: 1 } }, { midi: 67, start: "6/4q", gate: { num: 1, den: 4 } },
    { midi: 65, start: "3q", gate: { num: 1, den: 4 } },
  ]);
  expect(requests.map(request => request.change.action)).toEqual(["insert", "insert", "insert", "insert", "update", "update", "delete"]);
  expect(requests.every(request => request.instrument_id === 10)).toBe(true);
});

it.each([false, true])("erases only visible notes at the pointer (swipe: %s)", async swipe => {
  model.parts.set(10, [
    note(20, 60, "0q", { num: 2, den: 1 }),
    note(21, 60, "1q", { num: 2, den: 1 }),
    note(22, 60, "3q", { num: 1, den: 1 }),
  ]);
  await store.initProject();
  store.selectPlacement(3);
  const { grid, at } = board();
  const upper = button(/^C4 · Clip position 1q/);
  const last = button(/^C4 · Clip position 3q/);
  const hit = vi.fn((_x: number, _y: number) => last.querySelector(".ce-key-name"));
  const original = Object.getOwnPropertyDescriptor(document, "elementFromPoint");
  Object.defineProperty(document, "elementFromPoint", { configurable: true, value: hit });
  try {
    const overlap = at(1.5, 60), end = swipe ? at(3.5, 60) : overlap;
    fireEvent.pointerDown(upper.querySelector(".ce-key-name")!, { button: 2, ...overlap });
    expect(Array.from(grid.querySelectorAll(".ce-erasing"))).toEqual([upper]);
    fireEvent.pointerMove(window, end);
    expect(Array.from(grid.querySelectorAll(".ce-erasing"))).toEqual(swipe ? [upper, last] : [upper]);
    expect(requests).toHaveLength(0);
    fireEvent.pointerUp(window, { button: 2, ...end });
    await settled(2);
    expect(hit).toHaveBeenCalledTimes(swipe ? 1 : 0);
    expect(requests.map(request => request.change)).toEqual(swipe ? [{
      action: "batch", changes: [
        { action: "delete", event_id: 21, member: 0 },
        { action: "delete", event_id: 22, member: 0 },
      ],
    }] : [{ action: "delete", event_id: 21 }]);
    expect(model.parts.get(10)?.map(event => event.id)).toEqual(swipe ? [20] : [20, 22]);
    expect(model.parts.get(11)?.map(event => event.id)).toEqual([23]);
  } finally {
    if (original) Object.defineProperty(document, "elementFromPoint", original);
    else Reflect.deleteProperty(document, "elementFromPoint");
  }
});

it("trims the edited placement's end from the roll ruler as one placement edit", async () => {
  const trim = vi.spyOn(store, "trimPlacement").mockResolvedValue(true);
  const { container } = board();
  const ruler = container.querySelector<HTMLElement>(".ce-ruler")!;
  ruler.getBoundingClientRect = () => new DOMRect(52, 0, 400, 21);
  const handle = within(ruler).getByRole("separator", { name: "Clip end" });
  expect(handle.style.left).toBe("100%");
  fireEvent.pointerDown(handle, { button: 0, pointerId: 8, clientX: 452 });
  fireEvent.pointerMove(window, { pointerId: 8, clientX: 352 });
  expect(handle.style.left).toBe("75%");
  fireEvent.pointerUp(window, { pointerId: 8, clientX: 352 });
  expect(trim.mock.calls).toEqual([[3, "end", "12/4q", 1]]);
  expect(requests).toEqual([]);
});

it("shows localized piano-roll transform labels, tooltips, and horizontal zoom copy across language switches", () => {
  i18n.setLocale("zh-Hans");
  try {
    board();
    const quantise = screen.getByRole("button", { name: "对齐网格" });
    const humanise = screen.getByRole("button", { name: "随机微调" });
    const legato = screen.getByRole("button", { name: "连奏" });
    expect(quantise).toHaveAttribute("title", expect.stringContaining("将音符起点对齐到最近的网格线，保留音符长度。"));
    expect(humanise).toHaveAttribute("title", expect.stringContaining("轻微随机调整音符的起始时间和力度，让演奏更自然。"));
    expect(legato).toHaveAttribute("title", expect.stringContaining("调整音符长度，使其与下一个音符相接。"));

    expect(screen.getByRole("button", { name: /^横向缩小/ })).toHaveAttribute("title", expect.stringContaining("Ctrl/⌘"));
    expect(screen.getByRole("button", { name: /^横向放大/ })).toHaveAttribute("title", expect.stringContaining("Ctrl/⌘"));
    expect(screen.getByRole("button", { name: "横向显示完整乐段" })).toBeVisible();

    i18n.setLocale("en");
    expect(screen.getByRole("button", { name: "Quantize notes" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Humanize notes" })).toBeVisible();
    expect(screen.getByRole("button", { name: "Legato notes" })).toBeVisible();
  } finally {
    i18n.setLocale("en");
  }
});
