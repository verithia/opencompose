import { afterEach, beforeEach, expect, it, onTestFinished, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { mountExternalProjectChanges } from "../../stores/externalProjectChanges";
import { holdDocumentWrite } from "../../stores/documentAdmission";
import { invokeMock, listenMock, makeSnapshot, TRANSPORT_STOPPED } from "../setup";
import { store } from "../../stores/project";
import { i18n } from "../../stores/i18n";
import { dispatchKeydown, resetBinding, setBinding } from "../../stores/keymap";
import { parseBinding } from "../../stores/commands";
import { gridDivision, setGridDivision } from "../../stores/grid";
import { closeNewClip, newClipRequest } from "../../stores/clipResources";
import { panelStore } from "../../stores/panels";
import { ClipTimeline } from "../../components/ClipTimeline";
import { ClipEditor } from "../../components/ClipEditor";
import { Toolbar } from "../../components/Toolbar";
import { ContextMenuLayer, closeContextMenu } from "../../components/ContextMenu";
import { TooltipLayer } from "../../components/Tooltip";
import { ClipSpanIndex } from "../../utils/clipSpanIndex";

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
  return { ...makeSnapshot(), document_start: 1, save_epoch: 0, revision, content_epoch: revision, authored: { project, playback_gap: null } };
}

let snapshot: ReturnType<typeof fixture>;
beforeEach(async () => {
  snapshot = fixture();
  i18n.setLocale("en");
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "get_project") return snapshot;
    if (cmd === "get_undo_state") return { can_undo: true, can_redo: false };
    if (cmd === "clip_label") return fixture(args.base.revision + 1);
    if (cmd === "clip_operation") return fixture(args.request.expected_revision + 1);
    if (cmd === "transport_seek") return { ...TRANSPORT_STOPPED(), position_beats: args.beat };
    throw new Error("Unexpected command: " + cmd);
  });
  await store.initProject();
});

afterEach(() => {
  closeContextMenu();
  closeNewClip();
  cleanup();
  panelStore.closeSidebar();
  panelStore.closeBottom();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("snaps the track menu's new clip position from a fractional transport cursor", async () => {
  store.adoptTransport({ ...TRANSPORT_STOPPED(), position_beats: 1.23456789 });
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const track = screen.getByRole("button", { name: "01 Opening" });
  fireEvent.contextMenu(track);
  fireEvent.click(await screen.findByRole("menuitem", { name: "New clip" }));
  const division = gridDivision();
  expect(newClipRequest()?.target).toEqual({ trackId: 5, start: `${Math.round(1.23456789 * division)}/${division}q` });
});

const edits = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_operation").map(([, args]) => args.request);
const placement = (id: number) => document.querySelector<HTMLButtonElement>('[data-placement="' + id + '"]')!;
function pointer(el: EventTarget, type: string, x: number, y = 10) {
  const event = new MouseEvent("pointer" + type, { bubbles: true, clientX: x, clientY: y });
  Object.defineProperty(event, "pointerId", { value: 5 });
  el.dispatchEvent(event);
}

it("retains row, placement and thumbnail nodes through selection and metadata edits", () => {
  render(() => <ClipTimeline />);
  const header = screen.getByRole("button", { name: "01 Opening" });
  const row = header.closest(".clip-row");
  const first = placement(4), overlay = placement(6);
  const thumbnail = first.querySelector("svg path");
  first.focus();
  const query = vi.spyOn(ClipSpanIndex.prototype, "query");
  const uses = store.authoredClipUses();
  fireEvent.click(overlay, { detail: 1 });
  expect(overlay).toHaveAttribute("aria-pressed", "true");
  expect(overlay).toHaveFocus();
  expect(store.authoredClipUses()).toBe(uses);
  first.focus();

  const { project } = snapshot.authored;
  const [track, unaffected] = project.tracks;
  const after = {
    ...project, tracks: [{ ...track, name: "Verse", placements: [
      { ...track.placements[0], name: "Lead" }, { ...track.placements[1], muted: true },
    ] }, unaffected],
  };
  expect(store.applyExternalSnapshot({ ...snapshot, revision: 2, content_epoch: 2,
    authored: { ...snapshot.authored, project: after } })).toBe(true);
  expect(screen.getByRole("button", { name: "01 Verse" })).toBe(header);
  expect(header.closest(".clip-row")).toBe(row);
  expect(placement(4)).toBe(first);
  expect(placement(6)).toBe(overlay);
  expect(first.querySelector("svg path")).toBe(thumbnail);
  expect(first).toHaveAccessibleName(/Lead/);
  expect(first).toHaveFocus();
  expect(overlay).toHaveAttribute("data-muted", "true");
  expect(query).not.toHaveBeenCalled();
});

it("lifts only the authored edge dot at a clean join with a selected clip", () => {
  const at = (q: number) => ({
    bar: 1, beat: 1, subdivision: 0, authored: `${q}q`,
    exact: { anchored: false, musical: { num: q, den: 1 }, has_time: false },
  });
  const before = snapshot.authored.project;
  const track = {
    ...before.tracks[0],
    placements: [
      { id: 4, pass: { start: at(0), end: at(4) }, muted: false, name: null,
        content: { Shared: { id: 9, name: "Curve" } } },
      { ...before.tracks[0].placements[1], pass: { start: at(4), end: at(8) } },
    ],
  };
  const project = { ...before, tracks: [track], clips: [...before.clips, {
    id: 9, name: "Curve", authored_length: { num: 4, den: 1 },
    content: { Automation: { target: { MasterMix: { control: "Vol" } }, step: "Follow",
      points: [{ id: 11, position: at(0), value: { Number: 0 } },
        { id: 12, position: at(4), value: { Number: 1 } }],
    } },
  }] };
  const publish = (next: typeof project, revision: number) => store.applyExternalSnapshot({
    ...snapshot, revision, content_epoch: revision, authored: { ...snapshot.authored, project: next },
  });
  expect(publish(project, 2)).toBe(true);
  const { container } = render(() => <ClipTimeline />);
  const clip = placement(4), neighbour = placement(6);
  const main = clip.querySelector(".clip-automation-anchors")!;
  const dots = main.getAttribute("d")!.match(/M[^h]+h0/g)!;
  expect(dots).toHaveLength(2);
  expect(container.querySelector(".clip-automation-seam")).toBeNull();

  fireEvent.click(neighbour, { detail: 1 });
  const seam = container.querySelector(".clip-automation-seam")!;
  expect(seam.closest(".clip-placements")).toBe(clip.parentElement);
  expect(seam.closest("button")).toBeNull();
  expect(neighbour).toHaveAttribute("aria-pressed", "true");
  expect(main).toHaveAttribute("d", dots[0]);
  expect(seam).toHaveAttribute("width", "1");
  expect(seam.querySelector("path")).toHaveAttribute("d", dots[1].replace(/^M[\d.]+/, "M0.000"));

  const overlap = { ...track, placements: [...track.placements, {
    ...track.placements[1], id: 10, pass: { start: at(3), end: at(7) },
  }] };
  expect(publish({ ...project, tracks: [overlap] }, 3)).toBe(true);
  expect(placement(6)).toBe(neighbour);
  expect(neighbour).toHaveAttribute("aria-pressed", "true");
  expect(container.querySelector(".clip-automation-seam")).toBeNull();
  expect(main).toHaveAttribute("d", dots.join(""));
});

it("coalesces viewport resize measurements into a frame and cancels them on unmount", () => {
  let resize!: ResizeObserverCallback;
  const disconnect = vi.fn();
  vi.stubGlobal("ResizeObserver", function (callback: ResizeObserverCallback) {
    resize = callback;
    return { observe() {}, disconnect };
  });
  let frameId = 0;
  const request = vi.fn((_callback: FrameRequestCallback) => ++frameId);
  const cancel = vi.fn();
  vi.stubGlobal("requestAnimationFrame", request);
  vi.stubGlobal("cancelAnimationFrame", cancel);
  const { container, unmount } = render(() => <ClipTimeline />);
  const viewport = container.querySelector(".clip-scroll")!;
  const clientWidth = vi.fn(() => 750);
  Object.defineProperty(viewport, "clientWidth", { get: clientWidth });
  const signalResize = () => resize([], {} as ResizeObserver);

  request.mockClear();
  signalResize();
  signalResize();
  expect(request).toHaveBeenCalledTimes(1);
  expect(clientWidth).not.toHaveBeenCalled();
  request.mock.calls[0][0](0);
  expect(clientWidth).toHaveBeenCalledTimes(1);

  signalResize();
  unmount();
  expect(disconnect).toHaveBeenCalledOnce();
  expect(cancel).toHaveBeenCalledWith(frameId);
});

it.each(["commit", "refusal", "stale"] as const)("shows local pending mute without changing audio state before %s", async outcome => {
  render(() => <ClipTimeline />);
  const mute = screen.getByRole("button", { name: "Opening · Mute" });
  const other = screen.getByRole("button", { name: "Empty · Mute" });
  const clip = placement(4);
  const preview = screen.getByRole("button", { name: "Opening · Preview" });
  let resolve!: (value: ReturnType<typeof fixture>) => void;
  let reject!: (reason: Error) => void;
  invokeMock.mockImplementationOnce(() => new Promise((done, fail) => { resolve = done; reject = fail; }));

  fireEvent.click(mute);
  expect(mute).toHaveFocus();
  expect(mute).toHaveAttribute("aria-busy", "true");
  expect(mute).toHaveAttribute("aria-disabled", "true");
  expect(mute).toHaveAttribute("aria-pressed", "false");
  expect(other).not.toHaveAttribute("aria-busy");
  expect(clip).not.toHaveClass("inactive");
  expect(preview).toBeEnabled();
  fireEvent.click(mute);
  expect(labels()).toHaveLength(1);

  if (outcome === "refusal") reject(new Error("Mute refused"));
  else {
    if (outcome === "stale") {
      expect(store.applyExternalSnapshot({ ...snapshot, revision: 3, content_epoch: 3 })).toBe(true);
      expect(mute).not.toHaveAttribute("aria-busy");
      expect(mute).toHaveAttribute("aria-pressed", "false");
    }
    const { project } = snapshot.authored;
    const [track, unaffected] = project.tracks;
    const after = { ...project, tracks: [{ ...track, muted: true }, unaffected] };
    resolve({ ...snapshot, revision: 2, content_epoch: 2, authored: { ...snapshot.authored, project: after } });
  }
  await waitFor(() => expect(mute).not.toHaveAttribute("aria-disabled"));
  const committed = outcome === "commit";
  expect(mute).not.toHaveAttribute("aria-busy");
  expect(mute).toHaveAttribute("aria-pressed", String(committed));
  expect(mute).toHaveFocus();
  expect(placement(4)).toBe(clip);
  expect(clip.classList.contains("inactive")).toBe(committed);
  expect(preview).toHaveProperty("disabled", committed);
});

it("keeps empty rows, combined instruments and keyboard access to an overlapping placement", async () => {
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /><TooltipLayer /></>);
  expect(root.container.querySelectorAll(".clip-row")).toHaveLength(2);
  expect(root.getByText("Empty")).toBeVisible();
  expect(placement(4).querySelectorAll("path")).toHaveLength(2);
  fireEvent.focusIn(placement(4));
  expect(await screen.findByText(/Phrase · 2 placements/)).toBeVisible();
  expect(screen.getAllByText(/Soft bells · out1 → Bus · Instruments/)).toHaveLength(2);
  fireEvent.keyDown(placement(4), { key: "F10", shiftKey: true });
  expect(screen.getByRole("menu")).not.toHaveTextContent("#6");
  fireEvent.click(await screen.findByText(/Overlay · .*2\/2/));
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

it("keeps Space on transport after pointer selection and zoom but respects keyboard focus", () => {
  const { container } = render(() => <ClipTimeline />);
  const toggle = vi.spyOn(store, "togglePlayPause").mockResolvedValue(undefined);
  const space = () => dispatchKeydown(new KeyboardEvent("keydown", { key: " ", code: "Space", cancelable: true }));
  const clip = placement(4);
  fireEvent.click(clip, { detail: 1 });
  expect(clip).toHaveFocus();
  expect(space()).toBe(true);
  expect(toggle).toHaveBeenCalledTimes(1);
  const controls = container.querySelectorAll<HTMLButtonElement>(".zoom-step");
  expect(controls).toHaveLength(3);
  for (const button of controls) {
    button.focus();
    fireEvent.click(button, { detail: 1 });
    expect(container.querySelector(".clip-scroll")).toHaveFocus();
    expect(space()).toBe(true);
    button.focus();
    fireEvent.click(button, { detail: 0 });
    expect(button).toHaveFocus();
    expect(space()).toBe(false);
  }
  clip.focus();
  expect(space()).toBe(false);
  expect(toggle).toHaveBeenCalledTimes(4);
  fireEvent.click(clip, { detail: 1 });
  fireEvent.click(clip, { detail: 0 });
  expect(space()).toBe(false);
  try {
    expect(setBinding("transport.playPause", parseBinding("Mod+Shift+Y")!).ok).toBe(true);
    expect(setBinding("edit.delete", parseBinding("Space")!).ok).toBe(true);
    fireEvent.click(clip, { detail: 1 });
    expect(space()).toBe(false);
  } finally {
    resetBinding("edit.delete");
    resetBinding("transport.playPause");
  }
});

it("previews a row from its earliest unmuted placement, regardless of authored order", () => {
  const project = snapshot.authored.project;
  const [row, empty] = project.tracks;
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0, authored: bar + ":1" });
  const [first, next] = row.placements;
  const updated = {
    ...snapshot, revision: 2, content_epoch: 2,
    authored: { ...snapshot.authored, project: { ...project, tracks: [
      { ...row, placements: [
        { ...first, pass: { start: at(3), end: at(4) } },
        { ...next, pass: { start: at(2), end: at(3) } },
        { ...first, id: 10, muted: true },
      ] }, empty,
    ] } },
  };
  expect(store.applyExternalSnapshot(updated)).toBe(true);
  const preview = vi.spyOn(store, "previewAuthored").mockImplementation(() => undefined);
  render(() => <ClipTimeline />);
  expect(screen.getByRole("button", { name: "Empty · Preview" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Opening · Preview" }));
  expect(preview).toHaveBeenCalledWith({ kind: "track", id: 5 }, 4, "Opening");
});

it("auditions stable authored placement and row IDs through the same paused handoff", async () => {
  const regular = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "preview_authored" || cmd === "stop_audition") return;
    if (cmd === "pause_audition" || cmd === "resume_audition" || cmd === "get_transport_state" || cmd === "transport_stop") {
      return TRANSPORT_STOPPED();
    }
    return regular(cmd, args);
  });
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const pauseFromTimeline = async (count: number) => {
    expect(document.activeElement).toBe(root.container.querySelector(".clip-scroll"));
    const event = new KeyboardEvent("keydown", { key: " ", code: "Space", bubbles: true, cancelable: true });
    expect(dispatchKeydown(event)).toBe(true);
    expect(event.defaultPrevented).toBe(true);
    await waitFor(() => expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "pause_audition")).toHaveLength(count));
    expect(screen.queryByRole("menu")).toBeNull();
  };
  try {
    fireEvent.contextMenu(placement(6));
    fireEvent.click(screen.getByText("Preview this placement"));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("preview_authored", {
      selection: { kind: "placement", id: 6 }, base, startPaused: true,
    }));
    await waitFor(() => expect(placement(4)).toHaveClass("inactive"));
    expect(placement(6)).not.toHaveClass("inactive");
    await pauseFromTimeline(1);
    fireEvent.contextMenu(root.getByRole("button", { name: /Opening$/ }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Preview" }));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("preview_authored", {
      selection: { kind: "track", id: 5 }, base, startPaused: true,
    }));
    await waitFor(() => expect(placement(4)).not.toHaveClass("inactive"));
    expect(root.container.querySelector('[data-clip-row="7"]')).toHaveAttribute("data-isolation-muted", "true");
    await pauseFromTimeline(2);
  } finally {
    await store.stop();
  }
});

it.each(["end", "before", "after"] as const)("adds an authored track at %s and transfers focus after publication", async kind => {
  const regular = invokeMock.getMockImplementation()!;
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const position = kind === "end" ? { kind } : { kind, track: kind === "before" ? 5 : 7 };
  const next = fixture(2);
  next.authored.project.tracks.splice(kind === "before" ? 0 : 2, 0, { id: 51, name: "Track", placements: [] });
  invokeMock.mockImplementation(async (command, args) => command === "clip_create"
    ? { snapshot: next, track_id: 51, placement_id: null }
    : regular(command, args));
  if (kind === "end") fireEvent.click(root.getByRole("button", { name: "+ Add Track" }));
  else {
    const row = root.getByRole("button", { name: kind === "before" ? /Opening$/ : /Empty$/ });
    fireEvent.keyDown(row, { key: "F10", shiftKey: true });
    fireEvent.click(screen.getByRole("menuitem", { name: "Insert track " + kind }));
  }
  await waitFor(() => expect(root.getByRole("button", { name: /\d Track$/ })).toHaveFocus());
  expect(invokeMock).toHaveBeenCalledWith("clip_create", { request: { base, source: { kind: "track", position, label: "Track" } } });
  expect([...root.container.querySelectorAll(".clip-row")].map(row => row.getAttribute("data-clip-row")))
    .toEqual(kind === "before" ? ["51", "5", "7"] : ["5", "7", "51"]);
  expect(store.selectedPlacementId()).toBe(4);
});

it("creates the first track from the empty authored arrangement", async () => {
  const empty = fixture(2);
  empty.authored.project.tracks = [];
  store.applyPreviewSnapshot(empty);
  const regular = invokeMock.getMockImplementation()!;
  const next = fixture(3);
  next.authored.project.tracks = [{ id: 51, name: "Track", placements: [] }];
  invokeMock.mockImplementation(async (command, args) => command === "clip_create"
    ? { snapshot: next, track_id: 51, placement_id: null }
    : regular(command, args));
  render(() => <ClipTimeline />);
  fireEvent.click(screen.getByRole("button", { name: "+ Add Track" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "01 Track" })).toHaveFocus());
  expect(store.selectedPlacementId()).toBeNull();
});

it("offers New clip on an empty arrangement and opens one creation request at the snapped cursor", async () => {
  const empty = fixture(2);
  empty.authored.project.tracks = [{ id: 7, name: "Empty", placements: [] }];
  empty.authored.project.clips = [];
  store.applyPreviewSnapshot(empty);
  store.setSelectedTrackIndex(0);
  store.adoptTransport({ ...TRANSPORT_STOPPED(), position_beats: 2.5 });
  render(() => <ClipTimeline />);
  const empties = document.querySelectorAll(".clip-empty");
  expect(empties).toHaveLength(1);
  const create = within(empties[0] as HTMLElement).getByRole("button", { name: "New clip" });
  fireEvent.click(create);
  const division = gridDivision();
  expect(newClipRequest()?.target).toEqual({ trackId: 7, start: `${Math.round(2.5 * division)}/${division}q` });
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_create")).toBe(false);
  closeNewClip();
  const release = holdDocumentWrite(() => true, "clip");
  try {
    expect(create).toBeDisabled();
    fireEvent.click(create);
    expect(newClipRequest()).toBeUndefined();
  } finally { release(); }
  expect(create).toBeEnabled();
});

it("pauses and resumes the same track preview from the header", async () => {
  store.adoptTransport({ ...TRANSPORT_STOPPED(), position_beats: 2.5 });
  const regular = invokeMock.getMockImplementation()!;
  const audition = (paused: boolean) => ({ ...TRANSPORT_STOPPED(),
    audition: { paused, label: "Opening", status: "playing", position_seconds: 0.5, duration_seconds: 1 } });
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "preview_authored" || command === "stop_audition") return;
    if (command === "resume_audition") return audition(false);
    if (command === "pause_audition") return audition(true);
    if (command === "transport_stop" || command === "get_transport_state") return TRANSPORT_STOPPED();
    return regular(command, args);
  });
  const root = render(() => <ClipTimeline />);
  const control = (row: string, name: string) => root.getByRole("button", { name: row + " · " + name });
  try {
    expect(control("Empty", "Preview")).toBeDisabled();
    const line = root.container.querySelector<HTMLElement>(".clip-lines b")!;
    const parked = line.style.left;
    fireEvent.click(control("Opening", "Preview"));
    await waitFor(() => expect(control("Opening", "Pause preview")).toHaveAttribute("aria-pressed", "true"));
    expect(dispatchKeydown(new KeyboardEvent("keydown", { key: " ", code: "Space", bubbles: true, cancelable: true }))).toBe(true);
    await waitFor(() => expect(control("Opening", "Resume preview")).toHaveAttribute("aria-pressed", "false"));
    expect(line.style.left).not.toBe(parked);
    expect(root.container.querySelector<HTMLElement>(".clip-cursor-head")!.style.left).toBe(line.style.left);
    expect(store.transport().position_beats).toBe(2.5);
    fireEvent.click(control("Opening", "Resume preview"));
    await waitFor(() => expect(control("Opening", "Pause preview")).toHaveAttribute("aria-pressed", "true"));
    expect(invokeMock.mock.calls.filter(([command]) => command === "preview_authored")).toHaveLength(1);
  } finally {
    await store.stop();
    expect(root.container.querySelector<HTMLElement>(".clip-lines b")!.style.left).toBe("0px");
  }
});

it("toggles temporary track isolation by mouse and keyboard independently of persistent mute", async () => {
  const regular = invokeMock.getMockImplementation()!;
  let isolated: number[] = [];
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "clip_track_solo") {
      isolated = args.enabled ? [...isolated, args.track] : isolated.filter(id => id !== args.track);
      return isolated;
    }
    if (command === "clip_label") {
      const next = fixture(2);
      Object.assign(next.authored.project.tracks[0], { muted: true });
      return { ...next, clip_solo_tracks: isolated };
    }
    return regular(command, args);
  });
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const openingMute = screen.getByRole("button", { name: "Opening · Mute" });
  const emptyMute = screen.getByRole("button", { name: "Empty · Mute" });
  const emptyHeader = screen.getByRole("button", { name: "02 Empty" });
  const toggle = () => screen.getByRole("menuitemcheckbox", { name: "Mute other tracks" });
  const openingRow = openingMute.closest(".clip-row");

  expect(screen.queryByRole("button", { name: / · Solo$/ })).toBeNull();
  fireEvent.contextMenu(emptyMute, { button: 2, clientX: 84, clientY: 107 });
  const menu = screen.getByRole("menu", { name: "Empty mute options" });
  await waitFor(() => expect(menu).toHaveFocus());
  expect(toggle()).toHaveAttribute("aria-checked", "false");
  fireEvent.keyDown(menu, { key: "Escape" });
  expect(emptyMute).toHaveFocus();
  expect(store.clipSoloTracks()).toEqual([]);
  fireEvent.contextMenu(emptyMute, { button: 2 });
  fireEvent.click(toggle());
  await waitFor(() => expect(emptyMute).toHaveAttribute("data-isolated", "true"));
  expect(openingRow).toHaveAttribute("data-isolation-muted", "true");
  expect(openingMute).toHaveAttribute("aria-pressed", "false");
  expect(placement(4)).toHaveAttribute("aria-description", "Muted by track isolation");
  expect(screen.getByRole("button", { name: "Opening · Preview" })).toBeEnabled();

  fireEvent.keyDown(openingMute, { key: "F10", shiftKey: true });
  const keyboardMenu = screen.getByRole("menu", { name: "Opening mute options" });
  await waitFor(() => expect(keyboardMenu).toHaveFocus());
  fireEvent.keyDown(keyboardMenu, { key: "Enter" });
  await waitFor(() => expect(store.clipSoloTracks()).toEqual([7, 5]));
  expect(openingMute).toHaveFocus();
  expect(openingMute).toHaveAttribute("data-isolated", "true");
  expect(openingRow).not.toHaveAttribute("data-isolation-muted");
  expect(store.documentRevision()).toBe(1);
  expect(labels()).toEqual([]);

  fireEvent.click(openingMute);
  const unmute = await screen.findByRole("button", { name: "Opening · Unmute" });
  await waitFor(() => expect(unmute).toHaveFocus());
  expect(unmute).toHaveAttribute("aria-pressed", "true");
  expect(unmute).toHaveAttribute("data-isolated", "true");
  expect(labels()).toEqual([{ base, edit: { action: "track_mute", id: 5, muted: true } }]);

  fireEvent.click(emptyHeader);
  expect(toggle()).toHaveAttribute("aria-checked", "true");
  fireEvent.click(toggle());
  await waitFor(() => expect(store.clipSoloTracks()).toEqual([5]));
  fireEvent.keyDown(unmute, { key: "ContextMenu" });
  expect(toggle()).toHaveAttribute("aria-checked", "true");
  fireEvent.click(toggle());
  await waitFor(() => expect(store.clipSoloTracks()).toEqual([]));
  expect(unmute).toHaveAttribute("aria-pressed", "true");
  expect(unmute).not.toHaveAttribute("data-isolated");
  expect(labels()).toHaveLength(1);

  fireEvent.contextMenu(unmute);
  fireEvent.click(toggle());
  await waitFor(() => expect(unmute).toHaveAttribute("data-isolated", "true"));
  await store.initProject();
  expect(screen.getByRole("button", { name: "Opening · Mute" })).not.toHaveAttribute("data-isolated");
});

it("marks the isolated track busy until its reply and ignores a reply for older content", async () => {
  const regular = invokeMock.getMockImplementation()!;
  const replies: ((tracks: number[]) => void)[] = [];
  invokeMock.mockImplementation(async (command, args) => command === "clip_track_solo"
    ? new Promise<number[]>(resolve => replies.push(resolve)) : regular(command, args));
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const emptyMute = screen.getByRole("button", { name: "Empty · Mute" });
  const openingMute = screen.getByRole("button", { name: "Opening · Mute" });
  const toggle = () => screen.getByRole("menuitemcheckbox", { name: "Mute other tracks" });
  fireEvent.contextMenu(emptyMute, { button: 2 });
  fireEvent.click(toggle());
  await waitFor(() => expect(emptyMute).toHaveAttribute("aria-busy", "true"));
  expect(emptyMute).toHaveAccessibleDescription(i18n.t("project.waitForEdit"));
  expect(openingMute).not.toHaveAttribute("aria-busy");
  // A second request waits for the first.
  fireEvent.contextMenu(openingMute, { button: 2 });
  expect(toggle()).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(toggle());
  closeContextMenu();
  expect(replies).toHaveLength(1);

  // An edit lands before the reply; the reply describes the older content.
  expect(store.applyExternalSnapshot(fixture(2))).toBe(true);
  replies[0]([7]);
  await waitFor(() => expect(emptyMute).not.toHaveAttribute("aria-busy"));
  expect(store.clipSoloTracks()).toEqual([]);
  expect(emptyMute).not.toHaveAttribute("data-isolated");
  expect(screen.getByRole("button", { name: "Opening · Mute" }).closest(".clip-row"))
    .not.toHaveAttribute("data-isolation-muted");
});

it.each(["Preview", "Mute"])("never opens the track menu from the %s button", async control => {
  const regular = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "preview_authored" || command === "stop_audition") return;
    if (command === "transport_stop" || command === "get_transport_state") return TRANSPORT_STOPPED();
    if (command === "clip_label") return fixture(args.base.revision + 1);
    return regular(command, args);
  });
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const names = control === "Preview" ? "Preview|Pause preview|Resume preview" : "Mute|Unmute";
  const button = () => screen.getByRole("button", { name: new RegExp(`^Opening · (${names})$`) });
  try {
    for (const press of [
      () => fireEvent.click(button()),
      () => { fireEvent.keyDown(button(), { key: "Enter" }); fireEvent.click(button(), { detail: 0 }); },
      () => { fireEvent.keyDown(button(), { key: " " }); fireEvent.keyUp(button(), { key: " " }); fireEvent.click(button(), { detail: 0 }); },
    ]) {
      press();
      await Promise.resolve();
      expect(screen.queryByRole("menu")).toBeNull();
    }
    expect(invokeMock.mock.calls.some(([command]) => command === (control === "Preview" ? "preview_authored" : "clip_label")))
      .toBe(true);
  } finally {
    await store.stop();
  }
});

it("seeks on ruler release and on the keyboard, respecting a cancelled drag", async () => {
  const root = render(() => <ClipTimeline />);
  const ruler = root.getByRole("slider");
  const head = ruler.querySelector<HTMLElement>(".clip-cursor-head")!;
  const line = root.container.querySelector<HTMLElement>(".clip-lines b")!;
  const expectPlayhead = (x: number) => {
    expect(head.style.left).toBe(`${x}px`);
    expect(line.style.left).toBe(head.style.left);
  };
  pointer(ruler, "down", 0);
  expectPlayhead(0);
  pointer(window, "move", 84);
  expectPlayhead(84);
  fireEvent.keyDown(window, { key: "Escape" });
  pointer(window, "up", 84);
  expectPlayhead(0);
  expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "transport_seek")).toHaveLength(0);
  pointer(ruler, "down", 0);
  pointer(window, "move", 28);
  pointer(window, "up", 56);
  await waitFor(() => expect(store.transport().position_beats).toBe(2));
  expectPlayhead(56);
  fireEvent.keyDown(ruler, { key: "ArrowRight" });
  await waitFor(() => expect(store.transport().position_beats).toBe(2 + 1 / gridDivision()));
  expectPlayhead((2 + 1 / gridDivision()) * 28);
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
    invokeMock.mockResolvedValueOnce({ edit: fixture(2), selected: [4] });
    pointer(window, "up", 10, 49);
    expect(selectionCalls()).toMatchObject([{ ids: [4], action: {kind: "move", anchor: 4, track: 7} }]);
    expect(selectionCalls()[0].action.start).toBeUndefined();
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
      expect(store.acceptsTerminalEdit(1)).toBe(false);
      if (replace) await store.initProject();
      else store.editDraft("pending");
      pointer(window, "up", 50);
      store.editDraft(store.dslSource());
      expect(edits()).toEqual([]);
      expect(store.acceptsTerminalEdit(1)).toBe(true);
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

it.each(["dsl.move", "arrangement.unique"] as const)("protects the %s prompt until canceled or replaced", async name => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  for (const replace of [false, true]) {
    fireEvent.keyDown(placement(6), { key: "F10", shiftKey: true });
    fireEvent.click(await screen.findByText(i18n.t(name)));
    const field = screen.getByRole("textbox");
    expect(store.acceptsTerminalEdit(1)).toBe(false);
    fireEvent.input(field, { target: { value: " " } });
    expect(store.acceptsTerminalEdit(1)).toBe(false);
    if (replace) await store.initProject();
    else fireEvent.keyDown(field, { key: "Escape" });
    expect(screen.queryByRole("textbox")).toBeNull();
    expect(store.acceptsTerminalEdit(1)).toBe(true);
  }
  expect(edits()).toEqual([]);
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
  expect(placement(6)).toBe(original);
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
  await waitFor(() => expect(root.container.querySelector(".clip-scroll")!.scrollLeft).toBeGreaterThan(0));
  expect(placement(4)).toBe(original);
  expect(store.authoredRows()[0].placements.find(p => p.id === 4)?.start).toBe(400);
  expect(placement(4)).toHaveAttribute("aria-pressed", "true");
  expect(placement(4)).toHaveFocus();
});

it("keeps the new document's move protected when the old move returns with the same IDs", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const move = vi.spyOn(store, "movePlacement");
  const old = await submitMove();
  snapshot = fixture();
  await store.initProject();
  expect(store.acceptsTerminalEdit(1)).toBe(true);
  invokeMock.mockClear();
  const current = await submitMove();
  old.finish();
  expect(await move.mock.results[0].value).toBe(false);
  expect(store.acceptsTerminalEdit(1)).toBe(false);
  current.finish();
  await waitFor(() => expect(store.acceptsTerminalEdit(2)).toBe(true));
});

it.each(["toolbar", "other placement", "new document"])("leaves focus with %s during a delayed move", async target => {
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const move = vi.spyOn(store, "movePlacement");
  const { finish, original } = await submitMove();
  expect(store.acceptsTerminalEdit(1)).toBe(false);
  const toolbar = root.getByLabelText("Zoom in");
  if (target === "new document") {
    snapshot = fixture();
    await store.initProject();
    expect(store.acceptsTerminalEdit(1)).toBe(true);
  } else if (target === "toolbar") toolbar.focus();
  else placement(6).focus();
  finish();
  await move.mock.results[0].value;
  expect(store.documentRevision()).toBe(target === "new document" ? 1 : 2);
  expect(store.acceptsTerminalEdit(store.documentRevision())).toBe(true);
  if (target === "new document") expect(original.isConnected).toBe(false);
  else expect(placement(4)).toBe(original);
  expect(placement(4)).not.toHaveFocus();
  if (target === "toolbar") expect(toolbar).toHaveFocus();
});

it("zooms over the playhead even when its left wing is above the track header", async () => {
  await store.seek(0);
  const layer = document.createElement("div");
  document.body.append(layer);
  onTestFinished(() => layer.remove());
  const root = render(() => <ClipTimeline cursorLayer={layer} />);
  const head = layer.querySelector<HTMLElement>(".clip-cursor-head")!;
  const lane = placement(4)!.parentElement!;
  const width = parseFloat(lane.style.width);
  fireEvent.wheel(head, { ctrlKey: true, deltaY: -1, clientX: -3 });
  expect(parseFloat(lane.style.width)).toBeCloseTo(width * 1.2);
  expect(root.container.querySelector(".clip-scroll")!.scrollLeft).toBe(0);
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
  const first = placement(4);
  const lane = first.parentElement as HTMLElement;
  const width = parseFloat(lane.style.width);
  const geometry = first.getAttribute("style");
  fireEvent.wheel(viewport, { metaKey: true, deltaY: -1, clientX: 100 });
  expect(viewport.scrollLeft).toBeCloseTo(20);
  expect(placement(4)).toBe(first);
  expect(first.getAttribute("style")).toBe(geometry);
  expect(parseFloat(lane.style.width)).toBeCloseTo(width * 1.2);
  for (let i = 0; i < 6; i++) fireEvent.click(root.getByLabelText("Zoom in"));
  expect(placement(11)).toBeNull();
  viewport.scrollLeft = 0;
  fireEvent.scroll(viewport);
  expect(placement(4)).toBeVisible();
  fireEvent.click(root.getByLabelText(i18n.t("command.view.zoomToFit")));
  expect(placement(11)).toBeVisible();
  expect(viewport.scrollLeft).toBe(0);
});

it("aligns ruler and track beats through meter changes and hides crowded ticks without changing snap", async () => {
  snapshot = fixture(2);
  snapshot.project.properties.time_sig_map = [
    { position: { bar: 2, beat: 1, subdivision: 0 }, numerator: 3, denominator: 4 },
    { position: { bar: 3, beat: 1, subdivision: 0 }, numerator: 6, denominator: 8 },
  ];
  await store.initProject();
  const { container } = render(() => <ClipTimeline />);
  const snap = gridDivision();
  const viewport = container.querySelector<HTMLElement>(".clip-scroll")!;
  const ticks = (layer: string) => Array.from(container.querySelectorAll<HTMLElement>(layer + " .clip-beat-tick"),
    el => parseFloat(el.style.left) * 16 / 100);
  expect(ticks(".clip-ticks").slice(0, 10)).toEqual([1, 2, 3, 5, 6, 7.5, 8, 8.5, 9, 9.5]);
  expect(ticks(".clip-lines")).toEqual(ticks(".clip-ticks"));
  const zoomOut = () => fireEvent.wheel(viewport, { ctrlKey: true, deltaY: 1, clientX: 0 });
  zoomOut();
  expect(ticks(".clip-lines")).toEqual([1, 2, 3, 5, 6]);
  for (let i = 0; i < 4; i++) zoomOut();
  expect(ticks(".clip-lines")).toEqual([]);
  expect(ticks(".clip-ticks")).toEqual([]);
  expect(gridDivision()).toBe(snap);
});

it("bounds beat ticks to the scrolled window and keeps them on beats through pointer-centred zoom", async () => {
  snapshot = fixture();
  const row = snapshot.authored.project.tracks[0];
  row.placements.push({ ...row.placements[0], id: 11, pass: {
    start: { ...row.placements[0].pass.start, bar: 901, authored: "901:1" },
    end: { ...row.placements[0].pass.end, bar: 1001, authored: "1001:1" },
  } });
  await store.initProject();
  const root = render(() => <ClipTimeline />);
  const viewport = root.container.querySelector<HTMLElement>(".clip-scroll")!;
  const ruler = root.getByRole("slider");
  // The ruler scrolls with the sheet, so its box moves left as the sheet scrolls.
  vi.spyOn(ruler, "getBoundingClientRect").mockImplementation(() => new DOMRect(-viewport.scrollLeft, 0, 0, 0));
  const total = 4000, size = 1024;
  const layer = root.container.querySelector<HTMLElement>(".clip-ticks .clip-grid-span")!;
  const scale = () => parseFloat(layer.style.width) / total;
  const ticks = (selector: string) => Array.from(root.container.querySelectorAll<HTMLElement>(selector + " .clip-beat-tick"),
    tick => parseFloat(tick.style.left) * total / 100);
  const expectWindowedBeats = () => {
    const beats = ticks(".clip-ticks");
    expect(beats.length).toBeGreaterThan(0);
    expect(ticks(".clip-lines")).toEqual(beats);
    const left = (viewport.scrollLeft - size) / scale(), right = (viewport.scrollLeft + 2 * size) / scale();
    for (const beat of beats) {
      expect(beat).toBeGreaterThanOrEqual(left - 1e-6);
      expect(beat).toBeLessThanOrEqual(right + 1e-6);
      // In 4/4, a beat tick sits on a whole quarter that is not a bar line.
      expect(Math.abs(beat - Math.round(beat))).toBeLessThan(1e-6);
      expect(Math.round(beat) % 4).not.toBe(0);
    }
    return beats;
  };
  for (let i = 0; i < 25; i++) fireEvent.wheel(viewport, { ctrlKey: true, deltaY: -1, clientX: 0 });
  expect(scale()).toBeGreaterThanOrEqual(14);

  viewport.scrollLeft = 50_000;
  fireEvent.scroll(viewport);
  const scrolled = expectWindowedBeats();
  expect(scrolled[0]).toBeGreaterThan(40_000 / scale());

  const pointer = 300;
  const before = { scale: scale(), at: (viewport.scrollLeft + pointer) / scale() };
  fireEvent.wheel(viewport, { ctrlKey: true, deltaY: -1, clientX: pointer });
  expect(scale()).toBeCloseTo(before.scale * 1.2);
  expect((viewport.scrollLeft + pointer) / scale()).toBeCloseTo(before.at, 6);
  expectWindowedBeats();
  fireEvent.wheel(viewport, { ctrlKey: true, deltaY: 1, clientX: pointer });
  expect((viewport.scrollLeft + pointer) / scale()).toBeCloseTo(before.at, 6);
  expect(expectWindowedBeats()).toEqual(scrolled);
});

it("rescales the ruler and grid without rewriting retained bar positions", async () => {
  snapshot = fixture();
  const row = snapshot.authored.project.tracks[0];
  row.placements.push({ ...row.placements[0], id: 11, pass: {
    start: { ...row.placements[0].pass.start, bar: 901, authored: "901:1" },
    end: { ...row.placements[0].pass.end, bar: 1001, authored: "1001:1" },
  } });
  await store.initProject();
  const root = render(() => <ClipTimeline />);
  const viewport = root.container.querySelector<HTMLElement>(".clip-scroll")!;
  const selectors = [".clip-ticks span", ".clip-lines i"];
  const grid = selectors.map(selector => Array.from(viewport.querySelectorAll<HTMLElement>(selector)).slice(1, 700));
  expect(grid.map(marks => marks.length)).toEqual([699, 699]);
  const styles = grid.map(marks => marks.map(mark => mark.style.left));
  const layers = grid.map(marks => marks[0].parentElement!);
  const width = parseFloat(layers[0].style.width);
  fireEvent.wheel(viewport, { ctrlKey: true, deltaY: -1, clientX: 0 });
  for (const [i, marks] of grid.entries()) {
    const afterZoom = viewport.querySelectorAll(selectors[i]);
    expect(parseFloat(layers[i].style.width)).toBeCloseTo(width * 1.2);
    expect(marks.every((mark, index) => afterZoom[index + 1] === mark)).toBe(true);
    expect(marks.map(mark => mark.style.left)).toEqual(styles[i]);
  }
  expect(styles[0]).toEqual(styles[1]);
  expect(parseFloat(styles[0][0]) / 100 * width).toBeCloseTo(4 * width / 4000);
});

it("shows decoration at each zoom threshold while retaining equal-length placement controls", async () => {
  snapshot = fixture();
  const row = snapshot.authored.project.tracks[0];
  row.placements.push({ ...row.placements[0], id: 11, pass: {
    start: { ...row.placements[0].pass.start, bar: 901, authored: "901:1" },
    end: { ...row.placements[0].pass.end, bar: 1001, authored: "1001:1" },
  } });
  await store.initProject();
  const root = render(() => <ClipTimeline />);
  const viewport = root.container.querySelector<HTMLElement>(".clip-scroll")!;
  const controls = [placement(4), placement(6)];
  const width = () => parseFloat(controls[0].parentElement!.style.width) * parseFloat(controls[0].style.width) / 100;
  const zoomPast = (threshold: number) => {
    for (let step = 0; step < 30 && width() <= threshold; step++)
      fireEvent.wheel(viewport, { ctrlKey: true, deltaY: -1, clientX: 0 });
    expect(width()).toBeGreaterThan(threshold);
  };
  const present = (selector: string, expected: boolean) => {
    expect(controls.map(control => !!control.querySelector(selector))).toEqual([expected, expected]);
  };
  controls[1].focus();
  expect(width()).toBeLessThan(8);
  present("svg", false);
  zoomPast(8);
  present("svg", true);
  present("span", false);
  zoomPast(24);
  present("span", true);
  present("small", false);
  zoomPast(105);
  present("small", true);
  fireEvent.click(root.getByLabelText(i18n.t("command.view.zoomToFit")));
  present("svg", false);
  present("span", false);
  expect(placement(4)).toBe(controls[0]);
  expect(placement(6)).toBe(controls[1]);
  expect(controls[1]).toHaveFocus();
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
  const parent = first.parentElement as HTMLElement;
  const left = parseFloat(parent.style.width) * parseFloat(first.style.width) / 2;
  expect(placement(11)).toBeNull();
  store.setSelectedPlacementId(6);
  first.focus();
  viewport.scrollLeft = left;
  fireEvent.scroll(viewport);
  return { first, viewport };
}

it.each(["menu", "move prompt", "rename", "outside click"])("manages the offscreen opener during %s dismissal", async surface => {
  const { first } = await scrollAwayFromFocus();
  fireEvent.keyDown(first, { key: "F10", shiftKey: true });
  const menu = await screen.findByRole("menu");
  expect(menu).toHaveFocus();
  expect(placement(4)).toBe(first);
  if (surface === "move prompt" || surface === "rename") {
    fireEvent.click(screen.getByText(i18n.t(surface === "rename" ? "arrangement.placementLabel" : "dsl.move")));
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
  const x = parseFloat(tick.parentElement!.style.width) * parseFloat(tick.style.left) / 100 * 40 / 32;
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

const labels = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_label").map(([, args]) => args);
const base = { document_start: 1, revision: 1, content_epoch: 1, save_epoch: 0 };

it("keeps the keyboard rename local, cancels on Escape and restores focus after commit", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  for (const key of ["Escape", "Enter"]) {
    fireEvent.keyDown(placement(6), { key: "F10", shiftKey: true });
    const menu = await screen.findByRole("menu");
    await waitFor(() => expect(menu).toHaveFocus());
    fireEvent.keyDown(menu, { key: "Enter" });
    const field = await screen.findByRole("textbox", { name: i18n.t("arrangement.placementLabel") });
    expect(field).toHaveFocus();
    expect(field).toHaveValue("Overlay");
    fireEvent.input(field, { target: { value: "Bridge" } });
    fireEvent.keyDown(field, { key });
    if (key === "Escape") expect(labels()).toEqual([]);
    else await waitFor(() => expect(store.documentRevision()).toBe(2));
    await waitFor(() => expect(placement(6)).toHaveFocus());
  }
  expect(labels()).toEqual([{ base, edit: { action: "placement_name", id: 6, name: "Bridge" } }]);
  expect(store.selectedPlacementId()).toBe(6);
});

it("retains the typed placement label when Open moves focus and is cancelled", async () => {
  render(() => <><Toolbar /><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.keyDown(placement(6), { key: "F10", shiftKey: true });
  fireEvent.click(await screen.findByRole("menuitem", { name: i18n.t("arrangement.placementLabel") }));
  const field = screen.getByRole("textbox", { name: i18n.t("arrangement.placementLabel") });
  fireEvent.input(field, { target: { value: "Bridge" } });
  const open = screen.getByLabelText(i18n.t("toolbar.openFile"));
  open.focus();
  expect(field).toBeInTheDocument();
  field.focus();
  fireEvent.click(open);
  const prompt = await screen.findByRole("dialog", { name: i18n.t("dialog.unsavedTitle") });
  expect(prompt.querySelector(".quit-btn-save")).toBeDisabled();
  fireEvent.click(prompt.querySelector(".quit-btn-cancel")!);
  await waitFor(() => expect(store.documentDecisionActive()).toBe(false));
  expect(field).toHaveFocus();
  expect(field).toHaveValue("Bridge");
  expect(labels()).toEqual([]);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(labels()).toEqual([{ base, edit: { action: "placement_name", id: 6, name: "Bridge" } }]));
});

it("submits an inline label with the new publication stamp after a same-path save", async () => {
  const path = "/project.ocp";
  snapshot = { ...fixture(), file_path: path };
  await store.initProject();
  render(() => <><Toolbar /><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.contextMenu(placement(6));
  fireEvent.click(await screen.findByRole("menuitem", { name: i18n.t("arrangement.placementLabel") }));
  const field = screen.getByRole("textbox", { name: i18n.t("arrangement.placementLabel") });
  fireEvent.input(field, { target: { value: "Bridge" } });
  invokeMock.mockResolvedValueOnce({ published: true, path, revision: 1, save_epoch: 1, snapshot: null });
  const save = screen.getByLabelText(i18n.t("toolbar.save"));
  save.focus();
  fireEvent.click(save);
  await waitFor(() => expect(store.clockTarget().save_epoch).toBe(1));
  expect(field).toHaveValue("Bridge");

  const updated = { ...fixture(2), file_path: path, save_epoch: 1 };
  updated.authored.project.tracks[0].placements[1].name = "Bridge";
  invokeMock.mockResolvedValueOnce(updated);
  field.focus();
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(placement(6)).toHaveAccessibleName(/^Bridge\b/));
  expect(labels()).toEqual([{ base: { ...base, save_epoch: 1 }, edit: { action: "placement_name", id: 6, name: "Bridge" } }]);
  expect(field).not.toBeInTheDocument();
  await waitFor(() => expect(placement(6)).toHaveFocus());
});

it("keeps an inline label editable after a same-revision change invalidates its content base", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.contextMenu(placement(6));
  fireEvent.click(await screen.findByRole("menuitem", { name: i18n.t("arrangement.placementLabel") }));
  const field = screen.getByRole("textbox", { name: i18n.t("arrangement.placementLabel") });
  fireEvent.input(field, { target: { value: "Bridge" } });
  expect(store.applyExternalSnapshot({ ...snapshot, content_epoch: 2 })).toBe(true);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(store.error()).toBe(i18n.t("arrangement.labelError")));
  expect(labels()).toEqual([]);
  expect(field).toHaveValue("Bridge");
  expect(field).toHaveFocus();
});

it("keeps the timeline move prompt open during composing Escape", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.contextMenu(placement(6));
  fireEvent.click(await screen.findByRole("menuitem", { name: i18n.t("dsl.move") }));
  const field = screen.getByRole("textbox", { name: i18n.t("dsl.start") });
  fireEvent.input(field, { target: { value: "4:1" } });
  expect(fireEvent.keyDown(field, { key: "Escape", isComposing: true })).toBe(true);
  expect(field).toHaveValue("4:1");
  expect(field).toHaveFocus();
  expect(store.acceptsTerminalEdit(1)).toBe(false);
  fireEvent.keyDown(field, { key: "Escape" });
  expect(field).not.toBeInTheDocument();
  expect(placement(6)).toHaveFocus();
  expect(store.acceptsTerminalEdit(1)).toBe(true);
});

it("keeps an inline rename while other clip edits wait, then admits Enter", async () => {
  render(() => <><Toolbar /><ClipTimeline /><ContextMenuLayer /><ClipEditor /></>);
  // Exact note fields describe an explicit selection.
  fireEvent.click(document.querySelector<HTMLButtonElement>(".ce-grid .ce-key")!);
  const captured = store.captureLabelEdit();
  fireEvent.contextMenu(placement(6));
  fireEvent.click(await screen.findByRole("menuitem", { name: i18n.t("arrangement.placementLabel") }));
  const field = screen.getByRole("textbox", { name: i18n.t("arrangement.placementLabel") });
  fireEvent.input(field, { target: { value: "Bridge" } });
  expect(screen.getByLabelText("Velocity")).toBeDisabled();
  expect(screen.getByRole("button", { name: i18n.t("clipEditor.insert") })).toBeDisabled();
  expect(screen.getByLabelText(i18n.t("toolbar.tempo"))).toHaveAttribute("readonly");
  expect(await captured({ action: "track_mute", id: 5, muted: true })).toBe(false);
  expect(await store.movePlacement(6, 7, "1:1", 1)).toBe(false);
  await store.undo();
  expect(invokeMock.mock.calls.some(([command]) => command === "history_undo")).toBe(false);
  expect([...labels(), ...edits()]).toEqual([]);
  expect(field).toHaveValue("Bridge");

  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(labels()).toEqual([{ base, edit: { action: "placement_name", id: 6, name: "Bridge" } }]);
  expect(screen.getByLabelText("Velocity")).toBeEnabled();
});

it("identifies the shared clip before a keyboard colour change without forking the placement", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.keyDown(placement(4), { key: "ContextMenu" });
  const menu = await screen.findByRole("menu");
  expect(menu).toHaveTextContent(i18n.t("arrangement.definition", { n: 2, name: "Phrase" }));
  await waitFor(() => expect(menu).toHaveFocus());
  for (const key of ["ArrowDown", "ArrowDown", "ArrowDown", "ArrowRight"]) fireEvent.keyDown(menu, { key });
  const current = document.getElementById(menu.getAttribute("aria-activedescendant")!);
  expect(current).toHaveAttribute("aria-label", i18n.t("menu.colour.mint"));
  fireEvent.keyDown(menu, { key: "Enter" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(labels()).toEqual([{ base, edit: { action: "clip_color", id: 3, color: "#5cc9a0" } }]);
  expect(edits()).toEqual([]);
  await waitFor(() => expect(placement(4)).toHaveFocus());
});

it("targets the empty authored row for both swatches and mute and restores the row button", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const row = () => screen.getByText("Empty").closest("button")!;
  fireEvent.contextMenu(row());
  fireEvent.click(await screen.findByLabelText(i18n.t("menu.colour.rose")));
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  await waitFor(() => expect(row()).toHaveFocus());
  fireEvent.keyDown(row(), { key: "ContextMenu" });
  fireEvent.click(await screen.findByText(i18n.t("menu.track.mute")));
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  expect(labels()).toEqual([
    { base, edit: { action: "track_color", id: 7, color: "#d98e8e" } },
    { base: { ...base, revision: 2, content_epoch: 2 }, edit: { action: "track_mute", id: 7, muted: true } },
  ]);
});

it("never sends label changes from a stale menu, a replaced owner or a draft", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.contextMenu(placement(4));
  const rose = await screen.findByLabelText(i18n.t("menu.colour.rose"));
  await store.initProject();
  fireEvent.click(rose);
  expect(labels()).toEqual([]);
  fireEvent.contextMenu(placement(6));
  fireEvent.click(await screen.findByText(i18n.t("arrangement.renameClip")));
  const input = await screen.findByRole("textbox");
  expect(input).toHaveValue("Phrase");
  await store.initProject();
  expect(input).not.toBeInTheDocument();
  fireEvent.contextMenu(placement(4));
  const mute = await screen.findByText(i18n.t("arrangement.muteUse"));
  store.editDraft("pending");
  fireEvent.click(mute);
  store.editDraft(store.dslSource());
  expect(labels()).toEqual([]);
});

it("distinguishes a shared rename from a use label and localizes a rejected duplicate", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.contextMenu(placement(6));
  fireEvent.click(await screen.findByText(i18n.t("arrangement.renameClip")));
  const field = await screen.findByRole("textbox");
  expect(field).toHaveValue("Phrase");
  fireEvent.input(field, { target: { value: "Chorus" } });
  invokeMock.mockRejectedValueOnce({ code: "clip.duplicate" });
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(store.error()).toBe(i18n.t("arrangement.duplicateName")));
  expect(labels()).toEqual([{ base, edit: { action: "clip_name", id: 3, name: "Chorus" } }]);
  expect(store.documentRevision()).toBe(1);
  expect(store.selectedPlacementId()).toBe(6);
  expect(field).toHaveValue("Chorus");
  expect(field).toHaveFocus();
  fireEvent.input(field, { target: { value: "Bridge" } });
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(labels()[1]).toEqual({ base, edit: { action: "clip_name", id: 3, name: "Bridge" } });
  await waitFor(() => expect(placement(6)).toHaveFocus());
});

it("ignores a label reply after another document opens with the same IDs", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const submit = vi.fn(store.captureLabelEdit());
  vi.spyOn(store, "captureLabelEdit").mockReturnValue(submit);
  const row = screen.getByText("Opening").closest("button")!;
  fireEvent.click(row);
  fireEvent.click(await screen.findByText(i18n.t("menu.track.rename")));
  const input = await screen.findByRole("textbox");
  expect(input).toHaveValue("Opening");
  fireEvent.input(input, { target: { value: "Verse" } });
  let resolve!: (value: ReturnType<typeof fixture>) => void;
  invokeMock.mockImplementationOnce(() => new Promise(done => { resolve = done; }));
  fireEvent.keyDown(input, { key: "Enter" });
  expect(labels()).toEqual([{ base, edit: { action: "track_name", id: 5, name: "Verse" } }]);
  snapshot = fixture();
  snapshot.authored.project.tracks[0].name = "Replacement";
  await store.initProject();
  resolve(fixture(2));
  expect(await submit.mock.results[0].value).toBe(false);
  expect(store.documentRevision()).toBe(1);
  expect(store.authoredRows()[0].name).toBe("Replacement");
});

it("groups four overlaps, preserves check state and reveals the keyboard choice", async () => {
  snapshot = fixture();
  const entries = snapshot.authored.project.tracks[0].placements;
  entries.push({ ...entries[0], id: 31, name: "Third" }, { ...entries[0], id: 32, name: "Fourth" });
  await store.initProject();
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.keyDown(placement(4), { key: "ContextMenu" });
  const menu = screen.getByRole("menu");
  await waitFor(() => expect(menu).toHaveFocus());
  const group = screen.getByRole("menuitem", { name: i18n.t("arrangement.overlaps", { n: 4 }) });
  expect(group).toHaveAttribute("aria-expanded", "false");
  expect(menu).not.toHaveTextContent("Fourth");
  const key = (key: string) => fireEvent.keyDown(menu, { key });
  key("End");
  key("Enter");
  expect(screen.getAllByRole("menuitemradio", { name: /[1-4]\/4/ })).toHaveLength(4);
  expect(screen.getByRole("menuitemradio", { checked: true, name: /1\/4/ })).toHaveTextContent("1/4");
  key("ArrowLeft");
  expect(group).toHaveAttribute("aria-expanded", "false");
  key("ArrowRight");
  key("End");
  key("Enter");
  expect(placement(32)).toHaveFocus();
  expect(store.selectedPlacementId()).toBe(32);
  expect(edits()).toEqual([]);
});

it("mutes only the chosen overlap and reflects the authored state after publishing", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.contextMenu(placement(4));
  fireEvent.click(screen.getByText(/Overlay · .*2\/2/));
  fireEvent.keyDown(placement(6), { key: "ContextMenu" });
  const updated = fixture(2);
  updated.authored.project.tracks[0].placements[1].muted = true;
  invokeMock.mockResolvedValueOnce(updated);
  fireEvent.click(screen.getByText(i18n.t("arrangement.muteUse")));
  await waitFor(() => expect(placement(6)).toHaveClass("inactive"));
  await waitFor(() => expect(placement(6)).toHaveFocus());
  expect(placement(4)).not.toHaveClass("inactive");
  expect(labels()).toEqual([{ base, edit: { action: "placement_mute", id: 6, muted: true } }]);
  fireEvent.contextMenu(placement(6));
  fireEvent.click(screen.getByText(i18n.t("arrangement.unmuteUse")));
  await waitFor(() => expect(placement(6)).not.toHaveClass("inactive"));
  expect(labels()[1].edit).toEqual({ action: "placement_mute", id: 6, muted: false });
});

it("allows correction of an empty name and waits for composition before renaming every use", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.contextMenu(placement(6));
  fireEvent.click(screen.getByText(i18n.t("arrangement.renameClip")));
  const input = await screen.findByRole("textbox");
  fireEvent.input(input, { target: { value: "   " } });
  fireEvent.keyDown(input, { key: "Enter" });
  expect(input).toHaveAttribute("aria-invalid", "true");
  expect(input).toHaveProperty("validationMessage", i18n.t("arrangement.nameRequired"));
  fireEvent.input(input, { target: { value: "鈴声" } });
  expect(input).not.toHaveAttribute("aria-invalid");
  fireEvent.keyDown(input, { key: "Enter", isComposing: true });
  expect(labels()).toEqual([]);
  expect(input).toHaveFocus();
  const updated = fixture(2);
  updated.authored.project.clips[0].name = "鈴声";
  for (const use of updated.authored.project.tracks[0].placements) use.content.Shared.name = "鈴声";
  invokeMock.mockResolvedValueOnce(updated);
  fireEvent.keyDown(input, { key: "Enter" });
  await waitFor(() => expect(placement(6)).toHaveFocus());
  expect(placement(4)).toHaveAccessibleName(/鈴声/);
  expect(placement(6)).toHaveAccessibleName(/Overlay/);
  expect(labels()).toEqual([{ base, edit: { action: "clip_name", id: 3, name: "鈴声" } }]);
});

it.each(["save_epoch", "content_epoch"] as const)("rejects an otherwise identical menu after %s changes", async field => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.contextMenu(placement(4));
  const mute = screen.getByText(i18n.t("arrangement.muteUse"));
  expect(store.applyAiSnapshot({ ...snapshot, [field]: snapshot[field] + 1 })).toBe(true);
  fireEvent.click(mute);
  await waitFor(() => expect(store.error()).toBe(i18n.t("arrangement.labelError")));
  expect(labels()).toEqual([]);
  expect(placement(4)).not.toHaveClass("inactive");
});

it("keeps the replacement timeline editable while a previous project awaits a reply", async () => {
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  async function mute() {
    fireEvent.contextMenu(placement(4));
    const action = await screen.findByRole("menuitem", { name: i18n.t("arrangement.muteUse") });
    expect(action).not.toHaveAttribute("aria-disabled", "true");
    let resolve!: (reply: ReturnType<typeof fixture>) => void;
    invokeMock.mockImplementationOnce(() => new Promise(done => { resolve = done; }));
    fireEvent.click(action);
    return resolve;
  }
  const pending = vi.fn(store.captureLabelEdit());
  vi.spyOn(store, "captureLabelEdit").mockReturnValueOnce(pending);
  const old = await mute();
  snapshot = fixture();
  snapshot.authored.project.tracks[0].name = "Other project";
  await store.initProject();
  const active = vi.fn(store.captureLabelEdit());
  vi.mocked(store.captureLabelEdit).mockReturnValueOnce(active);
  const current = await mute();
  expect(labels()).toHaveLength(2);
  old(fixture(2));
  expect(await pending.mock.results[0].value).toBe(false);
  await Promise.resolve();
  expect(store.authoredRows()[0].name).toBe("Other project");
  fireEvent.contextMenu(placement(6));
  const disabled = await screen.findByRole("menuitem", { name: i18n.t("arrangement.muteUse") });
  expect(disabled).toHaveAttribute("aria-disabled", "true");
  closeContextMenu();
  current(fixture(2));
  expect(await active.mock.results[0].value).toBe(true);
  await Promise.resolve();
  expect(store.documentRevision()).toBe(2);
  fireEvent.contextMenu(placement(6));
  expect(await screen.findByRole("menuitem", { name: i18n.t("arrangement.muteUse") }))
    .not.toHaveAttribute("aria-disabled", "true");
});

it("keeps the inline name and target when Follow scrolls past the selected placement", async () => {
  const { first, viewport } = await scrollAwayFromFocus();
  viewport.scrollLeft = 0;
  fireEvent.scroll(viewport);
  fireEvent.contextMenu(first);
  fireEvent.click(screen.getByText(i18n.t("arrangement.placementLabel")));
  const field = screen.getByRole("textbox");
  fireEvent.input(field, { target: { value: "While playing" } });
  try {
    store.adoptTransport({ ...TRANSPORT_STOPPED(), playing: true, position_beats: 400 });
    expect(viewport.scrollLeft).toBeGreaterThan(0);
    fireEvent.scroll(viewport);
    await Promise.resolve();
    expect(field).toHaveFocus();
    expect(field).toHaveValue("While playing");
    expect(placement(4)).toBe(first);
    fireEvent.keyDown(field, { key: "Enter" });
    await waitFor(() => expect(store.documentRevision()).toBe(2));
    expect(labels()).toEqual([{ base, edit: { action: "placement_name", id: 4, name: "While playing" } }]);
  } finally {
    store.adoptTransport(TRANSPORT_STOPPED());
  }
});

it("keeps stable swatch IDs and announces and reveals each focused option separately from the current colour", async () => {
  snapshot = fixture();
  Object.assign(snapshot.authored.project.clips[0], { color: "#6bc0e8" });
  await store.initProject();
  render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  fireEvent.keyDown(placement(4), { key: "ContextMenu" });
  const menu = await screen.findByRole("menu");
  const sky = screen.getByRole("menuitemradio", { name: i18n.t("menu.colour.sky"), checked: true });
  const mint = screen.getByRole("menuitemradio", { name: i18n.t("menu.colour.mint"), checked: false });
  const id = sky.id, next = mint.id;
  expect(id).not.toBe("");
  expect(next).not.toBe(id);
  const key = (key: string) => fireEvent.keyDown(menu, { key });
  for (let i = 0; i < 3; i++) key("ArrowDown");
  await Promise.resolve();
  expect(menu).toHaveAttribute("aria-activedescendant", id);
  const reveal = vi.fn();
  Object.defineProperty(mint, "scrollIntoView", { value: reveal });
  key("ArrowRight");
  await Promise.resolve();
  expect(reveal).toHaveBeenCalledWith({ block: "nearest" });
  expect(menu).toHaveAttribute("aria-activedescendant", next);
  expect(sky.id).toBe(id);
  expect(sky).toHaveAttribute("aria-checked", "true");
  expect(mint).toHaveAttribute("aria-checked", "false");
  key("ArrowLeft");
  expect(menu).toHaveAttribute("aria-activedescendant", id);
  expect(mint.id).toBe(next);
  expect(labels()).toEqual([]);
});

it("protects the edited note from placement commands until the field is clean", async () => {
  store.setSelectedPlacementId(4);
  render(() => <><ClipTimeline /><ContextMenuLayer /><ClipEditor /></>);
  // Exact note fields describe an explicit selection.
  fireEvent.click(document.querySelector<HTMLButtonElement>(".ce-grid .ce-key")!);
  const captured = store.captureLabelEdit();
  const field = screen.getByLabelText("Velocity");
  fireEvent.input(field, { target: { value: "86" } });
  fireEvent.contextMenu(placement(4));
  const mute = screen.getByRole("menuitem", { name: i18n.t("arrangement.muteUse") });
  expect(mute).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(mute);
  expect(await captured({ action: "placement_mute", id: 4, muted: true })).toBe(false);
  expect(await store.movePlacement(4, 7, "1:1", 1)).toBe(false);
  expect([...labels(), ...edits()]).toEqual([]);
  closeContextMenu();
  fireEvent.contextMenu(placement(6));
  expect(store.selectedPlacementId()).toBe(4);
  expect(screen.getByLabelText("Velocity")).toHaveValue(86);
  expect(screen.getByRole("menuitem", { name: i18n.t("arrangement.muteUse") })).toHaveAttribute("aria-disabled", "true");
  const open = screen.getByRole("menuitem", { name: i18n.t("clipEditor.open") });
  const overlap = screen.getByRole("menuitemradio", { name: /Overlay.*2\/2/ });
  expect(open).toHaveAttribute("aria-disabled", "true");
  expect(overlap).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(open);
  fireEvent.click(overlap);
  expect(store.selectedPlacementId()).toBe(4);
  closeContextMenu();
  const band = document.querySelector('[data-clip-row="7"] .clip-band');
  Object.defineProperty(document, "elementFromPoint", { value: () => band, configurable: true });
  try {
    pointer(placement(6), "down", 10);
    pointer(window, "move", 10, 49);
    pointer(window, "up", 10, 49);
    expect(store.selectedPlacementId()).toBe(4);
    expect(screen.getByLabelText("Velocity")).toHaveValue(86);
    expect(edits()).toEqual([]);
  } finally {
    Reflect.deleteProperty(document, "elementFromPoint");
  }
  fireEvent.click(placement(6));
  fireEvent.dblClick(placement(6));
  fireEvent.keyDown(placement(6), { key: "Enter" });
  expect(store.selectedPlacementId()).toBe(4);
  expect(screen.getByLabelText("Velocity")).toBe(field);
  expect(field).toHaveValue(86);
  expect(panelStore.bottomMode()).not.toBe("clips");
  fireEvent.input(field, { target: { value: "80" } });
  fireEvent.contextMenu(placement(4));
  fireEvent.click(screen.getByText(i18n.t("arrangement.muteUse")));
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(labels()).toEqual([{ base, edit: { action: "placement_mute", id: 4, muted: true } }]);
});

it("keeps an immediate note edit reserved across navigation", async () => {
  store.setSelectedPlacementId(4);
  render(() => <><ClipTimeline /><ContextMenuLayer /><ClipEditor /></>);
  const note = document.querySelector<HTMLButtonElement>(".ce-grid .ce-key")!;
  let finish!: () => void;
  invokeMock.mockImplementationOnce(() => new Promise(done => { finish = () => done(fixture(2)); }));
  fireEvent.keyDown(note, { key: "Delete" });
  expect(invokeMock).toHaveBeenCalledWith("clip_notes", expect.anything());
  fireEvent.contextMenu(placement(6));
  expect(store.selectedPlacementId()).toBe(6);
  expect(screen.getByRole("menuitem", { name: i18n.t("arrangement.muteUse") })).toHaveAttribute("aria-disabled", "true");
  expect(await store.captureLabelEdit()({ action: "track_mute", id: 5, muted: true })).toBe(false);
  expect(labels()).toEqual([]);
  closeContextMenu();
  finish();
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(store.selectedPlacementId()).toBe(6);
  expect(store.clipMenuPending()).toBe(false);
});

it("keeps label edits out of a pending route change, including a captured menu action", async () => {
  store.setSelectedPlacementId(4);
  render(() => <><ClipTimeline /><ContextMenuLayer /><ClipEditor /></>);
  const captured = store.captureLabelEdit();
  let finish!: () => void;
  invokeMock.mockImplementationOnce(() => new Promise(done => { finish = () => done(fixture(2)); }));
  fireEvent.click(screen.getByRole("button", { name: /^Remove send to Bus · Instruments/ }));
  expect(invokeMock).toHaveBeenCalledWith("clip_edit_output", expect.anything());
  fireEvent.keyDown(placement(6), { key: "ContextMenu" });
  const rename = await screen.findByRole("menuitem", { name: i18n.t("arrangement.placementLabel") });
  expect(rename).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(rename);
  expect(screen.queryByRole("textbox", { name: i18n.t("arrangement.placementLabel") })).toBeNull();
  expect(await captured({ action: "track_mute", id: 5, muted: true })).toBe(false);
  expect(labels()).toEqual([]);
  closeContextMenu();
  finish();
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  fireEvent.contextMenu(placement(6));
  fireEvent.click(await screen.findByText(i18n.t("arrangement.placementLabel")));
  expect(await screen.findByRole("textbox", { name: i18n.t("arrangement.placementLabel") })).toHaveFocus();
});

it("prevents Shift+B and send changes while a submitted rename can replace the bus picker", async () => {
  store.setSelectedPlacementId(4);
  render(() => <><ClipTimeline /><ContextMenuLayer /><ClipEditor /></>);
  fireEvent.contextMenu(placement(4));
  fireEvent.click(await screen.findByText(i18n.t("arrangement.renameClip")));
  const name = await screen.findByRole("textbox", { name: i18n.t("arrangement.renameClip") });
  fireEvent.input(name, { target: { value: "New phrase" } });
  let reject!: () => void;
  invokeMock.mockImplementationOnce(() => new Promise((_, fail) => { reject = () => fail({ code: "clip.duplicate" }); }));
  fireEvent.keyDown(name, { key: "Enter" });
  expect(labels()).toHaveLength(1);
  const part = screen.getByRole("button", { name: /^Part 2/ });
  part.focus();
  fireEvent.click(part);
  expect(part).toHaveAttribute("aria-pressed", "true");
  fireEvent.keyDown(part, { key: "B", shiftKey: true });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.getByRole("button", { name: /^Add send target/ })).toBeDisabled();
  const remove = screen.getByRole("button", { name: /^Remove send to Bus · Instruments/ });
  expect(remove).toBeDisabled();
  fireEvent.click(remove);
  expect(invokeMock.mock.calls.some(([cmd]) => cmd === "clip_edit_output")).toBe(false);
  reject();
  await waitFor(() => expect(name).not.toHaveAttribute("readonly"));
  expect(name).toHaveValue("New phrase");
  expect(part).toHaveFocus();
  name.focus();
  fireEvent.keyDown(name, { key: "Escape" });
  await waitFor(() => expect(remove).toBeEnabled());
  fireEvent.keyDown(part, { key: "B", shiftKey: true });
  expect(await screen.findByRole("dialog")).toBeVisible();
});

function rowsObserver() {
  let callback: IntersectionObserverCallback | undefined;
  vi.stubGlobal("IntersectionObserver", function (next: IntersectionObserverCallback) {
    callback = next;
    return { observe() {}, unobserve() {}, disconnect() {}, takeRecords: () => [] };
  });
  return (element: Element, visible: boolean) => callback?.([
    { target: element, isIntersecting: visible } as IntersectionObserverEntry,
  ], {} as IntersectionObserver);
}

it("mounts placement controls only near the viewport and keeps row ownership through gestures", async () => {
  snapshot = fixture();
  const show = rowsObserver();
  await store.initProject();
  const root = render(() => <><ClipTimeline /><ContextMenuLayer /></>);
  const viewport = root.container.querySelector<HTMLElement>(".clip-scroll")!;
  const row = viewport.querySelector<HTMLElement>('[data-clip-row="5"]')!;
  expect(root.container.querySelectorAll(".clip-use")).toHaveLength(0);
  show(row, true);
  await waitFor(() => expect(placement(4)).toBeVisible());

  const first = placement(4);
  first.focus();
  show(row, false);
  expect(placement(4)).toBe(first);
  first.blur();
  show(row, true);
  await waitFor(() => expect(placement(4)).toBeVisible());

  const held = placement(4);
  pointer(held, "down", 50);
  show(row, false);
  expect(placement(4)).toBe(held);
  pointer(window, "up", 50);

  show(row, true);
  await waitFor(() => expect(placement(4)).toBeVisible());
  fireEvent.keyDown(placement(4), { key: "F10", shiftKey: true });
  await screen.findByRole("menu");
  show(row, false);
  expect(placement(4)).toBeVisible();
  closeContextMenu();
  await waitFor(() => expect(placement(4)).toHaveFocus());
  placement(4).blur();
  await waitFor(() => expect(placement(4)).toBeNull());
});

it("retains the exact focused placement when the viewport reports its row remote", async () => {
  const show = rowsObserver();
  const { container } = render(() => <ClipTimeline />);
  const viewport = container.querySelector<HTMLElement>(".clip-scroll")!;
  const row = viewport.querySelector<HTMLElement>('[data-clip-row="5"]')!;
  show(row, true);
  const focused = placement(4);
  // Deliver local focus even if the viewport listener hasn't observed focusin.
  focused.addEventListener("focusin", event => event.stopPropagation(), { once: true });
  focused.focus();
  expect(focused).toHaveFocus();
  viewport.scrollTop = 500;
  show(row, false);
  expect(placement(4)).toBe(focused);
  expect(focused).toHaveFocus();

  focused.blur();
  expect(placement(4)).toBeNull();
});

it("selects the exact occurrence of a shared definition on another authored row", async () => {
  const show = rowsObserver();
  snapshot = fixture(2);
  const [opening, refrain] = snapshot.authored.project.tracks;
  refrain.name = "Refrain";
  refrain.placements.push({ ...opening.placements[0], id: 9 });
  await store.initProject();
  const { container } = render(() => <ClipTimeline />);
  const firstRow = container.querySelector('[data-clip-row="5"]')!;
  const secondRow = container.querySelector('[data-clip-row="7"]')!;
  show(firstRow, true);
  show(secondRow, true);

  await waitFor(() => expect(placement(9)).toBeVisible());
  const occurrence = placement(9);
  expect(secondRow).toContainElement(occurrence);
  fireEvent.click(occurrence);
  expect(occurrence).toHaveFocus();
  show(secondRow, false);
  expect(placement(9)).toBe(occurrence);
  expect(occurrence).toHaveFocus();
  expect(placement(4)).toHaveAttribute("aria-pressed", "false");
  expect(occurrence).toHaveAttribute("aria-pressed", "true");
  fireEvent.keyDown(occurrence, { key: "Enter" });
  expect(store.selectedPlacementId()).toBe(9);
  expect(panelStore.bottomMode()).toBe("clips");
});

it("pins a revealed row before the observer reports it", async () => {
  snapshot = fixture();
  const row = snapshot.authored.project.tracks[0];
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0, authored: bar + ":1" });
  row.placements.push({ ...row.placements[0], id: 11, pass: { start: at(101), end: at(105) } });
  rowsObserver();
  await store.initProject();
  const root = render(() => <ClipTimeline />);
  expect(root.container.querySelector('[data-placement="11"]')).toBeNull();
  store.setSelectedPlacementId(11);
  window.dispatchEvent(new CustomEvent("oc:reveal-placement", { detail: { id: 11 } }));
  await waitFor(() => expect(placement(11)).toBeVisible());
});

it("reveals a transferred occurrence in its new row while retaining other uses of the same clip", async () => {
  const show = rowsObserver();
  const { container } = render(() => <ClipTimeline />);
  const firstRow = container.querySelector('[data-clip-row="5"]')!;
  const secondRow = container.querySelector('[data-clip-row="7"]')!;
  show(firstRow, true);
  await waitFor(() => expect(placement(4)).toBeVisible());
  const overlay = placement(6);
  const { project } = snapshot.authored;
  const [opening, target] = project.tracks;
  const [moved, other] = opening.placements;
  const tracks = [{ ...opening, placements: [other] }, {
    ...target, placements: [{ ...moved, name: "Transferred" }],
  }];
  expect(store.applyExternalSnapshot({ ...snapshot, revision: 2, content_epoch: 2,
    authored: { ...snapshot.authored, project: { ...project, tracks } },
  })).toBe(true);
  expect(placement(4)).toBeNull();
  expect(placement(6)).toBe(overlay);

  store.setSelectedPlacementId(4);
  window.dispatchEvent(new CustomEvent("oc:reveal-placement", { detail: { id: 4 } }));
  await waitFor(() => expect(secondRow).toContainElement(placement(4)));
  expect(placement(4)).toHaveAccessibleName(/Transferred/);
  expect(placement(4)).toHaveAttribute("aria-pressed", "true");
  expect(overlay).toHaveAttribute("aria-pressed", "false");
});

it("does not read a remote placement's span while scrolling the row window", async () => {
  snapshot = fixture();
  const row = snapshot.authored.project.tracks[0];
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0, authored: bar + ":1" });
  row.placements.push({ ...row.placements[0], id: 11, pass: { start: at(801), end: at(805) } });
  await store.initProject();
  const far = store.authoredRows()[0].placements.find(p => p.id === 11)!;
  let reads = 0;
  const start = far.start, end = far.end;
  Object.defineProperty(far, "start", { configurable: true, get() { reads++; return start; } });
  Object.defineProperty(far, "end", { configurable: true, get() { reads++; return end; } });
  const root = render(() => <ClipTimeline />);
  const viewport = root.container.querySelector<HTMLElement>(".clip-scroll")!;
  for (let i = 0; i < 6; i++) fireEvent.click(root.getByLabelText("Zoom in"));
  viewport.scrollLeft = 0;
  fireEvent.scroll(viewport);
  await Promise.resolve();
  reads = 0;
  viewport.scrollLeft = 100;
  fireEvent.scroll(viewport);
  expect(reads).toBe(0);
});

it("keeps dense remote rows unmounted across a scroll jump and fit", async () => {
  snapshot = fixture();
  const show = rowsObserver();
  const { tracks } = snapshot.authored.project;
  const source = tracks[0].placements[0];
  tracks.splice(0, tracks.length, ...Array.from({ length: 12 }, (_, row) => ({
    id: 100 + row, name: "Track " + row,
    placements: Array.from({ length: 100 }, (_, clip) => {
      const bar = 4 * clip + 1;
      return { ...source, id: 200 + row * 100 + clip,
        pass: { start: { ...source.pass.start, bar }, end: { ...source.pass.end, bar: bar + 1 } } };
    }),
  })));
  await store.initProject();
  const { container, getByRole } = render(() => <ClipTimeline />);
  const viewport = container.querySelector<HTMLElement>(".clip-scroll")!;
  const row = (id: number) => container.querySelector<HTMLElement>('[data-clip-row="' + id + '"]')!;
  const mounted = () => Array.from(container.querySelectorAll(".clip-row"))
    .filter(row => row.querySelector(".clip-use")).map(row => row.getAttribute("data-clip-row"));
  show(row(100), true);
  await waitFor(() => expect(mounted()).toEqual(["100"]));
  expect(placement(200)).toBeVisible();

  viewport.scrollTop = 500;
  viewport.scrollLeft = 850;
  fireEvent.scroll(viewport);
  show(row(100), false);
  show(row(111), true);
  await waitFor(() => expect(mounted()).toEqual(["111"]));
  expect(placement(200)).toBeNull();

  fireEvent.click(getByRole("button", { name: i18n.t("command.view.zoomToFit") }));
  await waitFor(() => expect(mounted()).toEqual(["111"]));
  expect(container.querySelectorAll(".clip-row")).toHaveLength(12);
});

it.each(["start", "end"])("previews a placement %s trim, cancels, then commits one boundary", async edge => {
  const root = render(() => <ClipTimeline />);
  const grip = placement(4).querySelector<HTMLElement>(`[data-trim="${edge}"]`)!;
  const band = root.container.querySelector('[data-clip-row="5"] .clip-band');
  Object.defineProperty(document, "elementFromPoint", { value: () => band, configurable: true });
  try {
    const x = edge === "start" ? 0 : 224;
    const end = edge === "start" ? 28 : 196;
    for (const finish of ["cancel", "up"]) {
      pointer(grip, "down", x);
      pointer(window, "move", end);
      expect(root.container.querySelector<HTMLElement>(".clip-drop")?.style.width).toBe("196px");
      expect(edits()).toEqual([]);
      pointer(window, finish, end);
    }
    expect(edits()).toEqual([{ action: "trim", placement_id: 4, edge,
      position: edge === "start" ? "4/4q" : "28/4q", expected_revision: 1 }]);
    await waitFor(() => expect(store.documentRevision()).toBe(2));
  } finally { Reflect.deleteProperty(document, "elementFromPoint"); }
});

it("keeps a compact caption and both trim grips on a 14px placement", async () => {
  // Two sixteenths over the shared placements: half a quarter, 14 px at the default zoom.
  const short = { ...snapshot.authored.project.tracks[0].placements[0], id: 9,
    pass: { start: { bar: 1, beat: 1, subdivision: 0, authored: "1:1" }, end: { bar: 1, beat: 1, subdivision: 2, authored: "1:1:2" } } };
  const { project } = snapshot.authored;
  const tracks = [{ ...project.tracks[0], placements: [...project.tracks[0].placements, short] }, project.tracks[1]];
  expect(store.applyExternalSnapshot({ ...snapshot, revision: 2, content_epoch: 2,
    authored: { ...snapshot.authored, project: { ...project, tracks } } })).toBe(true);
  const root = render(() => <ClipTimeline />);
  const block = placement(9);
  expect(block.querySelector("span.compact")?.textContent).toHaveLength(1);
  const grips = [...block.querySelectorAll<HTMLElement>(".clip-trim")].map(grip => grip.dataset.trim);
  expect(grips).toEqual(["start", "end"]);
  const band = root.container.querySelector('[data-clip-row="5"] .clip-band');
  Object.defineProperty(document, "elementFromPoint", { value: () => band, configurable: true });
  try {
    pointer(block.querySelector('[data-trim="end"]')!, "down", 14);
    pointer(window, "move", 56);
    const ghost = root.container.querySelector<HTMLElement>('[data-clip-row="5"] .clip-drop');
    expect(ghost?.style.left).toBe("0px");
    expect(ghost?.style.width).toBe("56px");
    pointer(window, "up", 56);
    const [edit] = edits();
    expect(edit).toMatchObject({ action: "trim", placement_id: 9, edge: "end", expected_revision: 2 });
    const [num, den] = edit.position.slice(0, -1).split("/").map(Number);
    expect(num / den).toBe(2);
  } finally { Reflect.deleteProperty(document, "elementFromPoint"); }
});

it("snaps a resource drop to its destination track and rejects a stale drag", async () => {
  const { dragResource, endResourceDrag } = await import("../../stores/clipResources");
  onTestFinished(endResourceDrag);
  const root = render(() => <ClipTimeline />);
  const previous = invokeMock.getMockImplementation()!;
  const next = fixture(2);
  next.authored.project.tracks[1].placements.push({ ...next.authored.project.tracks[0].placements[0], id: 54 });
  invokeMock.mockImplementation(async (command, args) => command === "clip_create"
    ? { snapshot: next, track_id: 7, placement_id: 54 } : previous(command, args));
  const begin = () => dragResource({ dataTransfer: { setData: vi.fn() } } as unknown as DragEvent,
    { kind: "clip", label: "Phrase", clipId: 3, duration: 8 });
  const band = () => root.container.querySelector('[data-clip-row="7"] .clip-band')!;
  const send = (type: string) => fireEvent(band(), new MouseEvent(type, { bubbles: true, cancelable: true, clientX: 0 }));
  begin();
  send("dragover");
  expect(root.container.querySelector('[data-clip-row="7"] .clip-drop')).toHaveTextContent("Phrase");
  send("drop");
  await waitFor(() => expect(store.selectedPlacementId()).toBe(54));
  expect(invokeMock).toHaveBeenCalledWith("clip_create", { request: {
    source: { kind: "reuse", clip_id: 3 }, track_id: 7, start: "0/" + gridDivision() + "q", base: expect.anything(),
  } });
  begin();
  store.applyPreviewSnapshot(fixture(3));
  send("drop");
  expect(invokeMock.mock.calls.filter(([command]) => command === "clip_create")).toHaveLength(1);
});

it("rehydrates only changed slots, retaining unrelated rows and source comments", async () => {
  const source = "// 🎵\nold\n// 音";
  const before = fixture(2);
  const definitions = before.authored.project.clips;
  Object.assign(before.authored.project, { presets: [] });
  store.applyPreviewSnapshot({ ...before, dsl_source: source });
  const first = store.authoredRows()[0];
  const other = store.authoredRows()[1];
  const after = fixture(3);
  after.authored.project.tracks[0].placements[0].name = "Renamed";
  after.authored.project.tracks.length = 1;
  Object.assign(after.authored.project, { clips: [], buses: [], presets: [] });
  const empty = { length: 0, changed: [] };
  const retained = { length: 1, changed: [] };
  const delta = {
    base: { revision: 2, content_epoch: 2, document_start: 1, save_epoch: 0 },
    prefix: source.indexOf("old"), suffix: source.length - source.indexOf("\n//"),
    authored: { tracks: { length: 2, changed: [0] }, definitions: retained, presets: empty, buses: retained },
    score: { tracks: empty, definitions: empty, presets: { length: 1, changed: [0] }, buses: empty },
    audio: empty, audio_clips: [],
  };
  const previous = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (cmd, args) => cmd === "clip_operation"
    ? { ...after, dsl_source: "new", edit_patch: delta } : previous(cmd, args));
  expect(await store.movePlacement(4, 5, "0q", 2)).toBe(true);
  expect(store.authoredRows()[0].placements[0].label).toBe("Renamed");
  expect(store.authoredRows()[0].placements[1]).toBe(first.placements[1]);
  expect(store.authoredRows()[1]).toBe(other);
  expect(store.authored()?.project).toHaveProperty("clips", definitions);
  expect(store.dslSource()).toBe(source.replace("old", "new"));
});

function stalePlacementReply(key = "content_epoch") {
  return {
    ...fixture(2), dsl_source: "fragment", edit_patch: {
      base: { revision: 1, content_epoch: 1, document_start: 1, save_epoch: 0, [key]: 33 },
      prefix: 0, suffix: 0,
    },
  };
}

it.each(["revision", "content_epoch", "save_epoch", "document_start"])(
  "reconciles a stale %s patch without resubmitting or publishing fragments", async key => {
    const old = invokeMock.getMockImplementation()!;
    const committed = fixture(2);
    committed.authored.project.tracks[0].name = "Committed";
    invokeMock.mockClear();
    invokeMock.mockImplementation(async (cmd, args) => {
      if (cmd === "clip_operation") return stalePlacementReply(key);
      return cmd === "get_project" ? committed : old(cmd, args);
    });
    await store.movePlacement(4, 5, "2q", 1);
    expect(edits()).toHaveLength(1);
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "get_project")).toHaveLength(1);
    expect(store.authoredRows()[0].name).toBe("Committed");
    expect(store.dslSource()).toBe(committed.dsl_source);
  });

it.each([
  { content_epoch: 3, transaction_id: 8 },
  { content_epoch: 1 },
  { document_start: 9 },
])("rejects an unrelated recovery read and allows the next edit through (%j)", async stamps => {
  const old = invokeMock.getMockImplementation()!;
  const committed = fixture(2);
  committed.authored.project.tracks[0].name = "Committed";
  const unrelated = { ...fixture(2), ...stamps };
  unrelated.authored.project.tracks[0].name = "Unrelated";
  let read: ReturnType<typeof fixture> = unrelated;
  invokeMock.mockClear();
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "clip_operation") return stalePlacementReply();
    return cmd === "get_project" ? read : old(cmd, args);
  });

  expect(await store.movePlacement(4, 5, "2q", 1)).toBe(false);
  expect(store.authoredRows()[0].name).toBe("Opening");
  expect(store.documentRevision()).toBe(1);
  expect(edits()).toHaveLength(1);
  read = committed;
  expect(await store.movePlacement(4, 5, "2q", 1)).toBe(true);
  expect(store.authoredRows()[0].name).toBe("Committed");
  expect(edits()).toHaveLength(2);
  expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "get_project")).toHaveLength(2);
});

it("reconciles the selected part when recovery adopts a later committed clip publication", async () => {
  const old = invokeMock.getMockImplementation()!;
  const later = { ...fixture(2), content_epoch: 3, dsl_source: snapshot.dsl_source + "// Later\n" };
  later.authored.project.tracks[0].name = "Later";
  later.authored.project.clips[0].content.Instrument.instruments.shift();
  store.setSelectedClipPart({ clip: 3, placement: 4, part: 1, name: "Part 1" });
  invokeMock.mockClear();
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "clip_operation") return stalePlacementReply();
    return cmd === "get_project" ? later : old(cmd, args);
  });

  expect(await store.movePlacement(4, 5, "2q", 1)).toBe(false);
  expect(store.authoredRows()[0].name).toBe("Later");
  expect(store.selectedPlacementId()).toBe(4);
  expect(store.authoredClipDefinitions().has(3)).toBe(true);
  expect(store.selectedClipPart()).toBeUndefined();
  expect(store.documentRevision()).toBe(2);
  expect(edits()).toHaveLength(1);
});

it("detaches on user pan, follows a scrub temporarily, and reattaches on fresh Play", async () => {
  const { viewport } = await scrollAwayFromFocus();
  const follow = screen.getByLabelText(i18n.t("command.view.followPlayhead"));
  const play = (position_beats: number) => store.adoptTransport({ ...TRANSPORT_STOPPED(), playing: true, position_beats });
  try {
    play(400);
    fireEvent.scroll(viewport);
    expect(follow).toHaveAttribute("aria-pressed", "true");
    viewport.scrollLeft = 100;
    fireEvent.scroll(viewport);
    play(390);
    expect(viewport.scrollLeft).toBe(100);
    expect(follow).toHaveAttribute("aria-pressed", "false");
    store.setScrubPosition(380);
    expect(viewport.scrollLeft).toBeGreaterThan(100);
    fireEvent.scroll(viewport);
    store.setScrubPosition(null);
    expect(follow).toHaveAttribute("aria-pressed", "false");
    store.adoptTransport(TRANSPORT_STOPPED());
    play(0);
    expect(follow).toHaveAttribute("aria-pressed", "true");
    expect(viewport.scrollLeft).toBe(0);
  } finally {
    store.setScrubPosition(null);
    store.adoptTransport(TRANSPORT_STOPPED());
  }
});

function withSections() {
  const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
  const lead = { name: "Lead", label: "Full band", pass: { start: at(2), end: at(4) } };
  const breakdown = { name: "Break", pass: { start: at(4), end: at(7) } };
  const frame = fixture(2);
  const markers = [{ name: "Cue", position: { ...at(1), exact: {
    anchored: false, musical: { num: 3, den: 2 }, has_time: false,
  } } }];
  const authored = { ...frame.authored, project: { ...frame.authored.project, markers, sections: [lead, breakdown] } };
  const properties = { ...frame.project.properties,
    time_sig_map: [{position: at(2), numerator: 3, denominator: 4}],
    key_map: [{ position: at(2), root: "D" as const, accidental: "Flat" as const, mode: "Minor" }] };
  expect(store.applyExternalSnapshot({ ...frame, authored, project: { ...frame.project, properties } })).toBe(true);
  const original = invokeMock.getMockImplementation()!;
  invokeMock.mockImplementation(async (cmd, args) => {
    if (cmd === "set_loop_region") return { start_beats: args.startBeats, end_beats: args.endBeats, enabled: args.enabled };
    if (cmd === "clip_edit_sections" || cmd === "clip_edit_markers") return fixture(3);
    return original(cmd, args);
  });
  return render(() => <><ClipTimeline /><ContextMenuLayer /></>);
}

const sectionEdits = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_edit_sections").map(([, args]) => args.request);

it("aligns sections with meter changes, key events and the rehearsal range without editing the project", async () => {
  const { container } = withSections();
  const lead = screen.getByRole("button", {name: /^Lead 2:1:0/});
  expect(lead.parentElement?.style.left).toBe("112px");
  expect(lead.parentElement?.style.width).toBe("168px");
  expect(screen.getByText("D♭m").style.left).toBe("112px");
  expect(screen.getByText("Full band")).toBeVisible();
  fireEvent.click(lead);
  await waitFor(() => expect(store.loopRegion()).toEqual({start: 4, end: 10}));
  expect(container.querySelector<HTMLElement>("[data-loop-band]")?.style.width).toBe("168px");
  expect(lead).toHaveAttribute("aria-pressed", "true");
  expect(sectionEdits()).toHaveLength(0);
  await store.clearLoopRegion();
});

it("commits one section edge on release, cancels on Escape and never writes a crossed edge", async () => {
  withSections();
  const handle = screen.getByRole("button", {name: "End of Lead"});
  pointer(handle, "down", 280);
  pointer(document, "move", 224);
  expect(handle.parentElement?.style.width).toBe("112px");
  fireEvent.keyDown(document, {key: "Escape"});
  expect(handle.parentElement?.style.width).toBe("168px");
  pointer(handle, "down", 280);
  pointer(document, "move", 28);
  pointer(document, "up", 28);
  expect(sectionEdits()).toHaveLength(0);
  pointer(handle, "down", 280);
  pointer(document, "move", 245);
  pointer(document, "move", 224);
  expect(sectionEdits()).toHaveLength(0);
  pointer(document, "up", 224);
  await waitFor(() => expect(sectionEdits()).toHaveLength(1));
  expect(sectionEdits()[0]).toMatchObject({base:{revision:2},action:{
    kind:"resize",index:0,edge:"end",position: (8 * gridDivision()) + "/" + gridDivision() + "q",
  }});
});

it("renames the authored section", async () => {
  withSections();
  fireEvent.dblClick(screen.getByRole("button", {name:/^Lead 2:/}));
  const field = screen.getByRole("textbox", {name:"Rename section"});
  fireEvent.input(field, {target:{value:"Chorus"}});
  fireEvent.submit(field.closest("form")!);
  await waitFor(() => expect(sectionEdits()[0]?.action).toEqual({kind:"rename",index:0,name:"Chorus"}));
});

it("turns the drawn rehearsal span into a section through the ruler menu", async () => {
  const { container } = withSections();
  const strip = container.querySelector("[data-loop-strip]")!;
  pointer(strip, "down", 224);
  pointer(document, "move", 112);
  pointer(document, "up", 112);
  await waitFor(() => expect(store.loopRegion()).toEqual({start:4,end:8}));
  fireEvent.contextMenu(strip);
  fireEvent.click(await screen.findByRole("menuitem", {name:"Create section from range"}));
  const field = screen.getByRole("textbox", {name:"Add section here"});
  fireEvent.input(field, {target:{value:"Theme"}});
  fireEvent.submit(field.closest("form")!);
  await waitFor(() => expect(sectionEdits()[0]?.action).toMatchObject({kind:"add",name:"Theme",start:"4q",end:"8q"}));
  await store.clearLoopRegion();
});

it("drops stale section edits when another author replaces the arrangement", () => {
  withSections();
  fireEvent.dblClick(screen.getByRole("button", {name:/^Lead 2:/}));
  expect(screen.getByRole("textbox", {name:"Rename section"})).toBeVisible();
  expect(store.applyExternalSnapshot(fixture(3))).toBe(true);
  expect(screen.queryByRole("textbox", {name:"Rename section"})).toBeNull();
  expect(sectionEdits()).toHaveLength(0);
});

it("places exact marker positions and punch ranges on the same axis as the sections", () => {
  const { container } = withSections();
  const cue = container.querySelector<HTMLElement>('[data-marker="Cue"]')!;
  expect(cue.style.left).toBe("42px");
  pointer(cue, "down", 42);
  pointer(document, "move", 112);
  expect(cue.style.left).toBe("112px");
  fireEvent.keyDown(document, {key: "Escape"});
  expect(cue.style.left).toBe("42px");
  store.adoptPunch({start_beats:1, end_beats:3, enabled:true});
  const band = container.querySelector<HTMLElement>("[data-punch-band]")!;
  expect(band.style.left).toBe("28px");
  expect(band.style.width).toBe("56px");
  store.adoptPunch({start_beats:null,end_beats:null,enabled:false});
});

it("commits a marker at a triplet position without rounding it down to a sixteenth", async () => {
  const previous = gridDivision();
  onTestFinished(() => { setGridDivision(previous); });
  setGridDivision(3);
  const { container } = withSections();
  const cue = container.querySelector<HTMLElement>('[data-marker="Cue"]')!;
  pointer(cue, "down", 42);
  pointer(document, "move", 9);
  pointer(document, "up", 9);
  await waitFor(() => {
    const change = invokeMock.mock.calls.find(([cmd]) => cmd === "clip_edit_markers");
    expect(change?.[1].request.action).toMatchObject({kind: "move", name: "Cue", position: {authored: "1/3q"}});
  });
});

function linkedFixture() {
  const next = fixture(2);
  Object.assign(next.authored.project, { placement_groups: [
    { id: 18, name: "Duo", members: [4, 6], linked_operations: ["Selection", "Move", "Duplicate"] },
  ] });
  expect(store.applyExternalSnapshot(next)).toBe(true);
  panelStore.setActiveRegion("timeline");
  render(() => <ClipTimeline />);
}

const selectionCalls = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_edit_selection")
  .map(([, args]) => args.request);

it("highlights linked placements but sends only the explicit anchor to a remapped duplicate", async () => {
  linkedFixture();
  fireEvent.click(placement(6));
  expect(placement(4)).toHaveAttribute("aria-pressed", "true");
  expect(placement(6)).toHaveAttribute("aria-description", "Duo");
  invokeMock.mockResolvedValueOnce({ edit: fixture(3), selected: [4, 6] });
  try {
    expect(setBinding("edit.duplicate", parseBinding("Mod+Shift+Y")!).ok).toBe(true);
    expect(dispatchKeydown(new KeyboardEvent("keydown", { key: "y", ctrlKey: true, shiftKey: true }))).toBe(true);
    await waitFor(() => expect(selectionCalls()).toMatchObject([{ action: { kind: "duplicate" }, ids: [6], single: false }]));
    await waitFor(() => expect(store.documentRevision()).toBe(3));
  } finally { resetBinding("edit.duplicate"); }
});

it("keeps a single-member override and leaves text and inactive panels alone", async () => {
  linkedFixture();
  fireEvent.click(placement(6), { altKey: true });
  expect(placement(4)).toHaveAttribute("aria-pressed", "false");
  const copy = () => dispatchKeydown(new KeyboardEvent("keydown", { key: "c", ctrlKey: true }));
  const input = document.createElement("input");
  document.body.appendChild(input);
  input.focus();
  try { expect(copy()).toBe(false); } finally { input.remove(); }
  panelStore.setActiveRegion("bottom");
  expect(copy()).toBe(false);
  expect(selectionCalls()).toEqual([]);
  panelStore.setActiveRegion("timeline");
  invokeMock.mockResolvedValueOnce({ edit: null, selected: [6] });
  expect(copy()).toBe(true);
  await waitFor(() => expect(selectionCalls()).toMatchObject([{ action: { kind: "copy" }, ids: [6], single: true }]));
  expect(store.documentRevision()).toBe(2);
});

it("toggles explicit picks and groups once through the registered command", async () => {
  render(() => <ClipTimeline />);
  panelStore.setActiveRegion("timeline");
  fireEvent.click(placement(4));
  fireEvent.click(placement(6), { shiftKey: true });
  expect(placement(4)).toHaveAttribute("aria-pressed", "true");
  expect(placement(6)).toHaveAttribute("aria-pressed", "true");
  invokeMock.mockResolvedValueOnce({ edit: fixture(2), selected: [4, 6] });
  expect(dispatchKeydown(new KeyboardEvent("keydown", { key: "g", ctrlKey: true }))).toBe(true);
  await waitFor(() => expect(selectionCalls()).toMatchObject([{ action: { kind: "group" }, ids: [4, 6] }]));
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it("previews the entire linked move and cancels without a write", () => {
  linkedFixture();
  const band = document.querySelector('[data-clip-row="7"] .clip-band');
  Object.defineProperty(document, "elementFromPoint", { value: () => band, configurable: true });
  try {
    pointer(placement(4), "down", 10);
    pointer(window, "move", 66, 100);
    expect(band?.querySelectorAll(".clip-drop")).toHaveLength(2);
    pointer(window, "cancel", 66, 100);
    expect(document.querySelector(".clip-drop")).toBeNull();
    expect(selectionCalls()).toEqual([]);
  } finally { Reflect.deleteProperty(document, "elementFromPoint"); }
});

it("does not delete or duplicate the previous placement after choosing a section", async () => {
  withSections();
  panelStore.setActiveRegion("timeline");
  fireEvent.click(placement(4));
  fireEvent.click(screen.getByRole("button", {name: /^Lead 2:1:0/}));
  await waitFor(() => expect(store.loopRegion()).toEqual({start: 4, end: 10}));
  expect(placement(4)).toHaveAttribute("aria-pressed", "false");
  dispatchKeydown(new KeyboardEvent("keydown", { key: "Backspace" }));
  dispatchKeydown(new KeyboardEvent("keydown", { key: "d", ctrlKey: true }));
  expect(selectionCalls()).toEqual([]);
  expect(edits()).toEqual([]);
  await store.clearLoopRegion();
});

it("explains why a partial group cannot be cut without changing the selection", async () => {
  linkedFixture();
  fireEvent.click(placement(4), { altKey: true });
  invokeMock.mockRejectedValueOnce({code: "clip.partial_group", message: "refused"});
  expect(dispatchKeydown(new KeyboardEvent("keydown", {key: "x", ctrlKey: true}))).toBe(true);
  await waitFor(() => expect(store.error()).toBe(i18n.t("arrangement.partialGroup")));
  expect(placement(4)).toHaveAttribute("aria-pressed", "true");
  expect(placement(6)).toHaveAttribute("aria-pressed", "false");
  expect(store.documentRevision()).toBe(2);
});

it("box-selects across rows and keeps the last picks when another box is cancelled", async () => {
  const next = fixture(2);
  const [upper, lower] = next.authored.project.tracks;
  lower.placements.push(upper.placements.pop()!);
  expect(store.applyExternalSnapshot(next)).toBe(true);
  const { container } = render(() => <ClipTimeline />);
  const rows = container.querySelectorAll(".clip-row");
  rows.forEach((row, i) => Object.defineProperties(row, {
    offsetTop: { value: 60 + i * 54 }, offsetHeight: { value: 54 },
  }));
  const band = rows[0].querySelector(".clip-band")!;
  const begin = () => {
    const down = new MouseEvent("pointerdown", { bubbles: true, shiftKey: true, clientX: 300, clientY: 75 });
    Object.defineProperty(down, "pointerId", { value: 5 });
    band.dispatchEvent(down);
    pointer(window, "move", 40, 151);
  };
  begin();
  expect(container.querySelector(".clip-selection-box")).not.toBeNull();
  pointer(window, "up", 40, 151);
  expect(placement(4)).toHaveAttribute("aria-pressed", "true");
  expect(placement(6)).toHaveAttribute("aria-pressed", "true");
  begin();
  fireEvent.keyDown(window, {key: "Escape"});
  expect(container.querySelector(".clip-selection-box")).toBeNull();
  expect(placement(6)).toHaveAttribute("aria-pressed", "true");
  expect(selectionCalls()).toEqual([]);
});
