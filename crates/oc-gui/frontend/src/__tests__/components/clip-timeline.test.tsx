import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { mountExternalProjectChanges } from "../../stores/externalProjectChanges";
import { invokeMock, listenMock, makeSnapshot, TRANSPORT_STOPPED } from "../setup";
import { store } from "../../stores/project";
import { i18n } from "../../stores/i18n";
import { gridDivision } from "../../stores/grid";
import { panelStore } from "../../stores/panels";
import { ClipTimeline } from "../../components/ClipTimeline";
import { ContextMenuLayer, closeContextMenu } from "../../components/ContextMenu";
import { TooltipLayer } from "../../components/Tooltip";

function fixture(revision = 1) {
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0, authored: bar + ":1" });
  const part = (id: number) => ({
    id, name: "Part " + id, preset: "Soft bells",
    main_mix: { routes: { Explicit: [{ destination: { Bus: "Instruments" } }] } },
    events: [{ id: id + 10, kind: { Notes: { pitches: [{ note: "C", octave: 3 + id, accidental: "Natural" }],
      performance: { duration: { num: 1, den: 2 }, velocity: 80 } } } }],
  });
  const repeated = {
    id: 4, pass: { start: at(1), end: at(3) }, muted: false, name: null as string | null,
    content: { Shared: { name: "Phrase", id: 3 } },
  };
  const project = {
    tracks: [{ id: 5, name: "Opening", placements: [repeated, { ...repeated, id: 6, name: "Overlay" }] },
      { id: 7, name: "Empty", placements: [] }],
    clips: [{ id: 3, name: "Phrase", content: { Instrument: { instruments: [part(1), part(2)] } } }],
    buses: [{ id: 8, name: "Instruments" }],
  };
  return { ...makeSnapshot(), revision, content_epoch: revision, authored: { project, playback_gap: null } };
}

let snapshot: ReturnType<typeof fixture>;
beforeEach(async () => {
  snapshot = fixture();
  i18n.setLocale("en");
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "get_project") return snapshot;
    if (cmd === "get_undo_state") return { can_undo: true, can_redo: false };
    if (cmd === "clip_operation") return fixture(args.request.expected_revision + 1);
    if (cmd === "transport_seek") return { ...TRANSPORT_STOPPED(), position_beats: args.beat };
    throw new Error("Unexpected command: " + cmd);
  });
  await store.initProject();
});

afterEach(() => {
  closeContextMenu();
  cleanup();
  panelStore.closeSidebar();
  panelStore.closeBottom();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const edits = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_operation").map(([, args]) => args.request);
const placement = (id: number) => document.querySelector<HTMLButtonElement>('[data-placement="' + id + '"]')!;
function pointer(el: EventTarget, type: string, x: number, y = 10) {
  const event = new MouseEvent("pointer" + type, { bubbles: true, clientX: x, clientY: y });
  Object.defineProperty(event, "pointerId", { value: 5 });
  el.dispatchEvent(event);
}

it("keeps empty rows, combined instruments and keyboard access to an overlapping placement", async () => {
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /><TooltipLayer /></>);
  expect(root.container.querySelectorAll(".clip-row")).toHaveLength(2);
  expect(root.getByText("Empty")).toBeVisible();
  expect(placement(4).querySelectorAll("path")).toHaveLength(2);
  fireEvent.focusIn(placement(4));
  expect(await screen.findByText(/Phrase · 2 placements/)).toBeVisible();
  expect(screen.getAllByText(/Soft bells · out1 → Bus · Instruments/)).toHaveLength(2);
  fireEvent.keyDown(placement(4), { key: "F10", shiftKey: true });
  fireEvent.click(await screen.findByText(/Overlay · .*#6/));
  expect(placement(6)).toHaveAttribute("aria-pressed", "true");
  expect(placement(6)).toHaveFocus();
  fireEvent.dblClick(placement(6));
  expect(panelStore.bottomMode()).toBe("clips");
  panelStore.closeBottom();
  fireEvent.keyDown(placement(4), { key: "Enter" });
  expect(panelStore.bottomMode()).toBe("clips");
  expect(store.selectedPlacementId()).toBe(4);
  expect(edits()).toEqual([]);
});

it("seeks on ruler release and on the keyboard, respecting a cancelled drag", async () => {
  const root = render(() => <ClipTimeline />);
  const ruler = root.getByRole("slider");
  pointer(ruler, "down", 0);
  pointer(window, "move", 84);
  fireEvent.keyDown(window, { key: "Escape" });
  pointer(window, "up", 84);
  expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "transport_seek")).toHaveLength(0);
  pointer(ruler, "down", 0);
  pointer(window, "move", 28);
  pointer(window, "up", 56);
  await waitFor(() => expect(store.transport().position_beats).toBe(2));
  fireEvent.keyDown(ruler, { key: "ArrowRight" });
  await waitFor(() => expect(store.transport().position_beats).toBe(2 + 1 / gridDivision()));
  expect(edits()).toEqual([]);
});

it("moves only on release, targets the authored ID and preserves a vertical move's expression", async () => {
  snapshot = fixture();
  snapshot.authored.project.tracks[0].placements[0].pass.start.authored = "1:1+0s";
  await store.initProject();
  const root = render(() => <ClipTimeline />);
  const band = root.container.querySelector('[data-clip-row="7"] .clip-band');
  Object.defineProperty(document, "elementFromPoint", { value: () => band, configurable: true });
  try {
    pointer(placement(4), "down", 10);
    pointer(window, "move", 10, 49);
    expect(edits()).toEqual([]);
    pointer(window, "up", 10, 49);
    expect(edits()).toEqual([{ action: "move", placement_id: 4, track_id: 7, start: "1:1+0s", expected_revision: 1 }]);
    await waitFor(() => expect(store.documentRevision()).toBe(2));
  } finally {
    Reflect.deleteProperty(document, "elementFromPoint");
  }
});

it("blocks late placement drags, old menu actions and the picker shortcut during a bound edit", async () => {
  invokeMock.mockResolvedValueOnce({ ...snapshot, document_start: 1 });
  await store.initProject();
  listenMock.mockClear();
  onTestFinished(mountExternalProjectChanges(Promise.resolve()));
  await Promise.resolve();
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const check = listenMock.mock.calls.find(([event]) => event === "terminal_edit_check")![1];
  const reply = "terminal-ready-" + "a".repeat(64);
  let finish!: () => void;
  fireEvent.keyDown(placement(6), { key: "F10", shiftKey: true });
  const move = await screen.findByText(i18n.t("dsl.move"));
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(null); }));
  check({ payload: { reply, revision: 1, content_epoch: 1, document_start: 1 } });
  expect(invokeMock).toHaveBeenCalledWith("terminal_edit_answer", { reply, accept: true });
  fireEvent.click(move);
  expect(screen.queryByRole("textbox")).toBeNull();
  fireEvent.keyDown(placement(6), { key: "Tab" });
  expect(screen.queryByRole("dialog")).toBeNull();
  pointer(placement(4), "down", 10);
  pointer(window, "move", 90);
  pointer(window, "up", 90);
  expect(store.selectedPlacementId()).toBe(6);
  expect(edits()).toEqual([]);
  invokeMock.mockResolvedValueOnce({ ...snapshot, document_start: 1 });
  finish();
  await waitFor(() => expect(root.container.querySelector(".clip-arrangement")).not.toHaveAttribute("aria-busy", "true"));
  fireEvent.keyDown(placement(6), { key: "F10", shiftKey: true });
  fireEvent.click(await screen.findByText(i18n.t("dsl.move")));
  expect(screen.getByRole("textbox")).toBeVisible();
});

it("keeps a draft or a same-ID replacement safe from a pending move", async () => {
  const root = render(() => <ClipTimeline />);
  const band = root.container.querySelector(".clip-band");
  Object.defineProperty(document, "elementFromPoint", { value: () => band, configurable: true });
  try {
    for (const replace of [false, true]) {
      pointer(placement(4), "down", 0);
      pointer(window, "move", 50);
      expect(root.container.querySelector(".clip-drop")).toBeVisible();
      if (replace) await store.initProject();
      else store.editDraft("pending");
      pointer(window, "up", 50);
      store.editDraft(store.dslSource());
      expect(edits()).toEqual([]);
    }
  } finally {
    Reflect.deleteProperty(document, "elementFromPoint");
  }
});

it("discards a preview released outside a band or over a sticky row header", () => {
  const root = render(() => <ClipTimeline />);
  const band = root.container.querySelector('[data-clip-row="7"] .clip-band');
  const gutter = root.container.querySelector('[data-clip-row="7"] .clip-gutter span');
  const footer = root.container.querySelector(".clip-footer");
  let hit = band;
  Object.defineProperty(document, "elementFromPoint", { value: () => hit, configurable: true });
  try {
    for (const release of [null, footer, gutter]) {
      hit = band;
      pointer(placement(4), "down", 0);
      pointer(window, "move", 28, 48);
      expect(root.container.querySelector(".clip-drop")).toBeVisible();
      // Scrolling can change the hit under a stationary captured pointer.
      hit = release;
      pointer(window, "up", 28, 48);
      expect(root.container.querySelector(".clip-drop")).toBeNull();
      expect(edits()).toEqual([]);
    }
  } finally {
    Reflect.deleteProperty(document, "elementFromPoint");
  }
});

it("resolves both row and snapped time from release without a final pointermove", async () => {
  const root = render(() => <ClipTimeline />);
  const band = root.container.querySelector('[data-clip-row="7"] .clip-band');
  Object.defineProperty(document, "elementFromPoint", {
    value: (_x: number, y: number) => y > 40 ? band : placement(6), configurable: true,
  });
  try {
    pointer(placement(4), "down", 0);
    pointer(window, "move", 28);
    expect(root.container.querySelector('[data-clip-row="5"] .clip-drop')).toBeVisible();
    pointer(window, "up", 56, 48);
    const division = gridDivision();
    expect(edits()).toEqual([{ action: "move", placement_id: 4, track_id: 7,
      start: 2 * division + "/" + division + "q", expected_revision: 1 }]);
    await waitFor(() => expect(store.documentRevision()).toBe(2));
  } finally {
    Reflect.deleteProperty(document, "elementFromPoint");
  }
});

it("makes only the selected shared placement unique through the domain operation", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const original = placement(6);
  fireEvent.keyDown(original, { key: "F10", shiftKey: true });
  fireEvent.click(await screen.findByText(i18n.t("arrangement.unique")));
  const field = screen.getByRole("textbox");
  fireEvent.input(field, { target: { value: "Variant" } });
  const committed = fixture(2);
  const project = committed.authored.project;
  project.clips.push({ ...project.clips[0], name: "Variant", id: 9 });
  project.tracks[0].placements[1].content.Shared = { name: "Variant", id: 9 };
  invokeMock.mockResolvedValueOnce(committed);
  fireEvent.submit(field.closest("form")!);
  expect(edits()).toEqual([{ action: "make_unique", name: "Variant", placement_id: 6, expected_revision: 1 }]);
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(store.selectedPlacementId()).toBe(6);
  expect(original.isConnected).toBe(false);
  expect(store.authoredRows()[0].placements[1].clipId).toBe(9);
  expect(placement(6)).toHaveFocus();
});

async function submitMove() {
  const original = placement(4);
  fireEvent.keyDown(original, { key: "F10", shiftKey: true });
  fireEvent.click(await screen.findByText(i18n.t("dsl.move")));
  const field = screen.getByRole("textbox");
  fireEvent.input(field, { target: { value: "101:1" } });
  const committed = fixture(2);
  committed.authored.project.tracks[0].placements[0].pass = {
    start: { bar: 101, beat: 1, subdivision: 0, authored: "101:1" },
    end: { bar: 103, beat: 1, subdivision: 0, authored: "103:1" },
  };
  let finish!: () => void;
  invokeMock.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(committed); }));
  fireEvent.submit(field.closest("form")!);
  expect(edits()).toEqual([{ action: "move", placement_id: 4, track_id: 5, start: "101:1", expected_revision: 1 }]);
  expect(original).toHaveFocus();
  return { original, finish };
}

it("reveals and refocuses a keyboard move beyond the mounted range after commit", async () => {
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.click(root.getByLabelText("Zoom in"));
  const { original, finish } = await submitMove();
  finish();
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(original.isConnected).toBe(false);
  expect(store.authoredRows()[0].placements.find(p => p.id === 4)?.start).toBe(400);
  expect(root.container.querySelector(".clip-scroll")!.scrollLeft).toBeGreaterThan(0);
  expect(placement(4)).toHaveAttribute("aria-pressed", "true");
  expect(placement(4)).toHaveFocus();
});

it.each(["toolbar", "other placement", "new document"])("leaves focus with %s during a delayed move", async target => {
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const move = vi.spyOn(store, "movePlacement");
  const { finish, original } = await submitMove();
  const toolbar = root.getByLabelText("Zoom in");
  if (target === "new document") {
    snapshot = fixture();
    await store.initProject();
  } else if (target === "toolbar") toolbar.focus();
  else placement(6).focus();
  finish();
  await move.mock.results[0].value;
  expect(store.documentRevision()).toBe(target === "new document" ? 1 : 2);
  expect(original.isConnected).toBe(false);
  expect(placement(4)).not.toHaveFocus();
  if (target === "toolbar") expect(toolbar).toHaveFocus();
});

it("bounds overscan, keeps zoom anchored and remounts the whole arrangement on fit", async () => {
  snapshot = fixture();
  const row = snapshot.authored.project.tracks[0];
  row.placements.push({ ...row.placements[0], id: 11, pass: {
    start: { bar: 101, beat: 1, subdivision: 0, authored: "101:1" },
    end: { bar: 103, beat: 1, subdivision: 0, authored: "103:1" },
  } });
  await store.initProject();
  const root = render(() => <ClipTimeline />);
  const viewport = root.container.querySelector<HTMLElement>(".clip-scroll")!;
  expect(placement(11)).toBeVisible();
  fireEvent.wheel(viewport, { metaKey: true, deltaY: -1, clientX: 100 });
  expect(viewport.scrollLeft).toBeCloseTo(20);
  for (let i = 0; i < 6; i++) fireEvent.click(root.getByLabelText("Zoom in"));
  expect(placement(11)).toBeNull();
  viewport.scrollLeft = 0;
  fireEvent.scroll(viewport);
  expect(placement(4)).toBeVisible();
  fireEvent.click(root.getByLabelText(i18n.t("command.view.zoomToFit")));
  expect(placement(11)).toBeVisible();
  expect(viewport.scrollLeft).toBe(0);
});

async function scrollAwayFromFocus() {
  snapshot = fixture();
  const row = snapshot.authored.project.tracks[0];
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0, authored: bar + ":1" });
  row.placements.push(
    { ...row.placements[0], id: 11, pass: { start: at(101), end: at(105) } },
    { ...row.placements[0], id: 12, pass: { start: at(102), end: at(103) } },
  );
  await store.initProject();
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const viewport = root.container.querySelector<HTMLElement>(".clip-scroll")!;
  for (let i = 0; i < 6; i++) fireEvent.click(root.getByLabelText("Zoom in"));
  viewport.scrollLeft = 0;
  fireEvent.scroll(viewport);
  const first = placement(4);
  const left = parseFloat(first.style.width) * 50;
  expect(placement(11)).toBeNull();
  store.setSelectedPlacementId(6);
  first.focus();
  viewport.scrollLeft = left;
  fireEvent.scroll(viewport);
  return { first, viewport };
}

it.each(["menu", "move prompt", "outside click"])("manages the offscreen opener during %s dismissal", async surface => {
  const { first } = await scrollAwayFromFocus();
  fireEvent.keyDown(first, { key: "F10", shiftKey: true });
  const menu = await screen.findByRole("menu");
  expect(menu).toHaveFocus();
  expect(placement(4)).toBe(first);
  if (surface === "move prompt") {
    fireEvent.click(screen.getByText(i18n.t("dsl.move")));
    const field = screen.getByRole("textbox");
    expect(field).toHaveFocus();
    expect(placement(4)).toBe(first);
    fireEvent.keyDown(field, { key: "Escape" });
  } else if (surface === "outside click") {
    const toolbar = screen.getByLabelText("Zoom in");
    pointer(toolbar, "down", 50);
    toolbar.focus();
    await Promise.resolve();
    expect(toolbar).toHaveFocus();
  } else fireEvent.keyDown(menu, { key: "Escape" });
  await Promise.resolve();
  if (surface !== "outside click") expect(first).toHaveFocus();
  placement(11).focus();
  expect(placement(4)).toBeNull();
  expect(edits()).toEqual([]);
});

it("keeps actual keyboard focus across a jump and eagerly paints the destination", async () => {
  const { first, viewport } = await scrollAwayFromFocus();
  expect(placement(4)).toBe(first);
  expect(first).toHaveFocus();
  expect(placement(6)).toBeNull();
  for (const id of [11, 12]) expect(placement(id).querySelectorAll("path")).toHaveLength(2);
  placement(11).focus();
  expect(placement(4)).toBeNull();
  expect(placement(11)).toHaveFocus();

  const held = placement(12);
  pointer(held, "down", 50);
  viewport.scrollLeft = 0;
  fireEvent.scroll(viewport);
  expect(placement(12)).toBe(held);
  expect(placement(11)).toHaveFocus();
  pointer(window, "cancel", 50);
  expect(placement(12)).toBeNull();
  expect(placement(11)).toHaveFocus();
  expect(edits()).toEqual([]);
});

it("spreads aligned entries across scroll steps and preserves overlapping ruler nodes", async () => {
  snapshot = fixture();
  const [row] = snapshot.authored.project.tracks;
  const [part] = snapshot.authored.project.clips[0].content.Instrument.instruments;
  const events = part.events;
  const readEvents = vi.fn(() => events);
  Object.defineProperty(part, "events", { get: readEvents });
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0, authored: bar + ":1" });
  snapshot.authored.project.tracks = Array.from({ length: 8 }, (_, i) => ({
    ...row, id: 20 + i, placements: [
      { ...row.placements[0], id: 40 + i, pass: { start: at(41), end: at(43) } },
      { ...row.placements[0], id: 60 + i, pass: { start: at(99), end: at(101) } },
    ],
  }));
  await store.initProject();
  const root = render(() => <ClipTimeline />);
  const viewport = root.container.querySelector<HTMLElement>(".clip-scroll")!;
  expect(readEvents).toHaveBeenCalled();
  readEvents.mockClear();
  for (let i = 0; i < 9; i++) fireEvent.wheel(viewport, { ctrlKey: true, deltaY: -1, clientX: 0 });
  const tick = root.getByRole("slider").querySelectorAll("span")[32];
  const x = parseFloat(tick.style.left) * 40 / 32;
  const widthRead = vi.fn(() => 1024);
  Object.defineProperty(viewport, "clientWidth", { get: widthRead });
  let mounted = 0;
  for (let left = 0; left < x; left += 64) {
    viewport.scrollLeft = left;
    fireEvent.scroll(viewport);
    const entries = viewport.querySelectorAll(".clip-picture");
    if (left >= x - 1024) expect(entries).toHaveLength(8);
    expect(entries.length - mounted).toBeLessThan(8);
    mounted = entries.length;
  }
  expect(tick.isConnected).toBe(true);
  expect(mounted).toBe(8);
  expect(widthRead).not.toHaveBeenCalled();
  expect(readEvents).not.toHaveBeenCalled();
  expect(placement(40).querySelectorAll("path")).toHaveLength(2);
  snapshot = fixture(2);
  snapshot.authored.project.tracks[0].placements[0].id = 40;
  snapshot.authored.project.clips[0].content.Instrument.instruments.pop();
  await store.initProject();
  expect(placement(40).querySelectorAll("path")).toHaveLength(1);
  root.unmount();
  const scrollRead = vi.fn(() => 0);
  Object.defineProperty(viewport, "scrollLeft", { get: scrollRead });
  fireEvent.scroll(viewport);
  expect(scrollRead).not.toHaveBeenCalled();
});
