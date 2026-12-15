import { afterEach, beforeEach, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { ClipEditor } from "../../components/ClipEditor";
import { i18n, LOCALES } from "../../stores/i18n";
import { store } from "../../stores/project";
import { invokeMock, makeSnapshot } from "../setup";

const at = (bar: number) => ({ bar, beat: 1, subdivision: 0 });
const keyReturn = { Sidechain: { owner: { Clip: { clip: "Song", instrument: "Keys", output: "Main" } },
  effect: { Label: "comp" }, input: 1 } };
const route = (destination: unknown) => ({ routes: { Explicit: [{ destination }] } });
const fixture = (revision = 10, start = 3) => {
  const score = {
    instruments: [{ id: 21, name: "Keys", preset: "Synth", main_mix: { gain: { Db: -3.14159265359 } }, events: [] }],
    outputs: [
      { id: 33, instrument: 21, selector: { Output: 2 }, mix: { routes: { Explicit: [] } } },
      { id: 34, instrument: 21, selector: { Output: 3 }, mix: route({ Bus: "Room" }) },
    ],
  };
  const project = {
    clips: [{ id: 8, name: "Song", content: { Instrument: score } }],
    tracks: [{ id: 1, name: "Keys", placements: [1, 2].map(bar => ({
      id: bar + 1, pass: { start: at(bar), end: at(bar + 1) }, content: { Shared: { id: 8, name: "Song" } },
    })) }],
    presets: [{ id: 11, name: "Synth", source: { Device: { kind: "Clap", plugin: "Keys" } } }],
    buses: [
      { id: 12, name: "Room", mix: route({ Bus: "Return" }), effects: [
        { id: 20, label: "trim", device: "Gain" }, { id: 22, label: "duck", device: "Compression" },
      ] },
      { id: 13, name: "Return", effects: [] },
      { id: 14, name: "Feedback", mix: route(keyReturn), effects: [] },
      { id: 15, name: "Via feedback", mix: route({ Bus: "Feedback" }), effects: [] },
    ],
  };
  return { ...makeSnapshot(), revision, content_epoch: revision + 1, document_start: start,
    save_epoch: 4, authored: { project, playback_gap: null } };
};
const requests = () => invokeMock.mock.calls.filter(([cmd]) => cmd === "clip_edit_output").map(([, args]) => args.request);
const button = (name: RegExp) => screen.getByRole("button", { name });
const localScope = () => fireEvent.change(screen.getByLabelText("Edit scope"), { target: { value: "occurrence" } });
const add = () => button(/^Add send target/);
const input = () => screen.getByRole("combobox", { name: "Connection target" });
const search = (value: string) => fireEvent.input(input(), { target: { value } });
const key = (key: string) => fireEvent.keyDown(input(), { key });
let edit: () => Promise<ReturnType<typeof fixture>>;

beforeEach(async () => {
  i18n.setLocale("en");
  invokeMock.mockReset();
  edit = async () => fixture(11);
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return fixture();
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    if (command === "clip_edit_output") return edit();
    throw new Error("Unexpected command " + command);
  });
  await store.initProject();
  store.setSelectedPlacementId(2);
  render(() => <ClipEditor />);
});
afterEach(() => { cleanup(); store.editDraft(store.dslSource()); i18n.setLocale("en"); });

it("shows the existing graph, skips duplicate, feedback and unsupported inputs, and restores focus", async () => {
  const opener = add();
  fireEvent.click(opener);
  await waitFor(() => expect(input()).toHaveFocus());
  const list = within(screen.getByRole("listbox"));
  expect(screen.getByRole("dialog")).toHaveTextContent("→ Master");
  expect(list.getByRole("option", { name: /^Bus · Room · → Bus · Return/ })).toBeVisible();
  expect(list.queryByRole("option", { name: /^Master/ })).toBeNull();
  expect(list.queryByRole("option", { name: /feedback/i })).toBeNull();
  expect(list.queryByRole("option", { name: /trim/ })).toBeNull();
  key("PageDown");
  expect(list.getByRole("option", { selected: true })).toHaveAccessibleName("Bus · Return · → Master");
  key("Escape");
  expect(opener).toHaveFocus();
  expect(requests()).toEqual([]);
});

it("reconnects a disconnected auxiliary output after switching shared placement", async () => {
  fireEvent.click(button(/^out2/));
  fireEvent.change(screen.getByLabelText("Placement"), { target: { value: "3" } });
  expect(screen.getByText("Disconnected")).toBeVisible();
  fireEvent.click(add());
  await waitFor(() => expect(screen.getByRole("option", { name: /^Bus · Feedback/ })).toBeVisible());
  fireEvent.click(screen.getByRole("option", { name: /^Master/ }));
  await waitFor(() => expect(requests()).toHaveLength(1));
  expect(requests()[0]).toMatchObject({ placement_id: 3, output_id: 33, scope: "linked",
    action: { kind: "add", to: { kind: "master" } } });
});

it("keeps a rejected retarget open and retries with a single send replacement", async () => {
  edit = async () => { throw { code: "authored.routing_cycle", message: "Feedback" }; };
  fireEvent.click(button(/^out3/));
  fireEvent.click(button(/^Connection target/));
  search("Return");
  key("Enter");
  expect(await screen.findByRole("alert")).toHaveTextContent("Feedback");
  expect(store.documentRevision()).toBe(10);
  expect(button(/^out3/)).toHaveAttribute("aria-pressed", "true");
  edit = async () => fixture(11);
  key("Enter");
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()[1]).toMatchObject({ output_id: 34, action: {
    kind: "retarget", index: 0, to: { kind: "bus", bus_id: 13 },
  } });
});

it("shows and submits linked ownership after a named clip loses its other placement", async () => {
  localScope();
  const doc = fixture(11);
  doc.authored.project.tracks[0].placements.pop();
  expect(await store.scopedEdit(store.documentRevision(), async () => doc)).toBe(true);
  expect(screen.queryByLabelText("Edit scope")).toBeNull();
  expect(screen.getByText("Shared clip · 1 placement")).toBeVisible();
  fireEvent.click(add());
  expect(screen.getByRole("dialog")).toHaveAccessibleDescription("Shared clip · 1 placement");
  search("room");
  edit = async () => fixture(12);
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(12));
  expect(requests()).toMatchObject([{ scope: "linked", placement_id: 2, clip_id: 8 }]);
});

it("removes the implicit master without submitting a replacement", () => {
  fireEvent.click(button(/^Remove send to Master/));
  expect(requests()[0].action).toEqual({ kind: "remove", index: 0 });
});

it("keeps the submitted output reserved across port navigation and an empty dock", async () => {
  let finish!: () => void;
  edit = () => new Promise(resolve => { finish = () => resolve(fixture(11)); });
  fireEvent.click(button(/^Remove send to Master/));
  fireEvent.click(button(/^out3/));
  const port = button(/^out3/);
  expect(port).toHaveAttribute("aria-pressed", "true");
  expect(add()).toBeDisabled();
  fireEvent.keyDown(port, { key: "B", shiftKey: true });
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(store.acceptsTerminalEdit(10)).toBe(false);

  store.setSelectedPlacementId(null);
  expect(screen.queryByRole("button", { name: /^Add send target/ })).toBeNull();
  expect(store.acceptsTerminalEdit(10)).toBe(false);
  store.setSelectedPlacementId(3);
  expect(add()).toBeDisabled();
  finish();
  await waitFor(() => expect(store.documentRevision()).toBe(11));
  expect(store.selectedPlacementId()).toBe(3);
  expect(add()).toBeEnabled();
  expect(store.acceptsTerminalEdit(11)).toBe(true);
  expect(requests()).toMatchObject([{ placement_id: 2, action: { kind: "remove", index: 0 } }]);
});

it("keeps a replacement document independent even when it recycles the revision and placement", async () => {
  let reject!: (reason: unknown) => void;
  edit = () => new Promise((_, fail) => { reject = fail; });
  fireEvent.click(button(/^Remove send to Master/));
  const generation = store.documentIdentity().generation;
  await store.initProject();
  expect(store.documentIdentity().generation).not.toBe(generation);
  expect(store.selectedPlacementId()).toBe(2);
  expect(add()).toBeEnabled();
  expect(store.acceptsTerminalEdit(10)).toBe(true);

  let finish!: () => void;
  edit = () => new Promise(resolve => { finish = () => resolve(fixture(11)); });
  fireEvent.click(button(/^Remove send to Master/));
  reject({ message: "Old output" });
  // Drain the previous IPC promise and all its continuations before inspecting the new owner.
  await new Promise<void>(resolve => setTimeout(resolve, 0));
  expect(store.error()).toBeNull();
  expect(add()).toBeDisabled();
  expect(store.acceptsTerminalEdit(10)).toBe(false);
  finish();
  await waitFor(() => expect(add()).toBeEnabled());
  expect(store.acceptsTerminalEdit(11)).toBe(true);
  expect(requests()).toHaveLength(2);
});

it("opens destinations from the editor, keeps selectors local and returns to the opener", async () => {
  const open = (target: Element) => fireEvent.keyDown(target, { key: "B", shiftKey: true });
  const origin = button(/^Main/);
  expect(add()).toHaveAttribute("aria-keyshortcuts", "Shift+B");
  open(screen.getByLabelText("Placement"));
  expect(screen.queryByRole("dialog")).toBeNull();
  origin.focus();
  open(origin);
  await waitFor(() => expect(input()).toHaveFocus());
  for (const modifiers of [{ repeat: true }, { altKey: true }, { isComposing: true }])
    fireEvent.keyDown(input(), { key: "Enter", ...modifiers });
  expect(requests()).toHaveLength(0);
  key("Escape");
  expect(origin).toHaveFocus();
});

it("restores focus on the replacement route control after committing from the keyboard", async () => {
  const opener = add();
  fireEvent.click(opener);
  await waitFor(() => expect(input()).toHaveFocus());
  search("room");
  key("Enter");
  await waitFor(() => expect(add()).toHaveFocus());
  expect(opener.isConnected).toBe(false);
  expect(requests()).toHaveLength(1);
});

const newBus = () => {
  fireEvent.click(button(/^Create bus$/));
  return screen.getByRole("textbox", { name: "New bus name" });
};
const connect = () => button(/^Create and connect$/);
const connection = () => screen.getByRole("combobox", { name: "Connection" });

it("creates the first bus from search without doubling the implicit Master path", async () => {
  const doc = fixture(11);
  doc.authored.project.buses = [];
  doc.authored.project.clips[0].content.Instrument.outputs = [];
  store.applyExternalSnapshot(doc, true);
  store.setSelectedPlacementId(2);
  edit = async () => {
    const updated = fixture(12);
    Object.assign(updated.authored.project.clips[0].content.Instrument.instruments[0].main_mix, route({ Bus: "Room" }));
    return updated;
  };
  localScope();
  const origin = button(/^Add send target/);
  origin.focus();
  fireEvent.keyDown(origin, { key: "B", shiftKey: true });
  await waitFor(() => expect(input()).toHaveFocus());
  expect(within(screen.getByRole("listbox")).queryByRole("option")).toBeNull();
  search(" Room ");
  const field = newBus();
  expect(field).toHaveFocus();
  expect(field).toHaveValue(" Room ");
  expect(connection()).toHaveValue("0");
  const panel = screen.getByRole("dialog");
  expect(panel).toHaveTextContent("This occurrence");
  expect(panel).toHaveTextContent("Project bus → Master");
  expect(panel).not.toHaveTextContent(/Parallel paths/);
  for (const modifiers of [{ repeat: true }, { altKey: true }, { isComposing: true }])
    fireEvent.keyDown(field, { key: "Enter", ...modifiers });
  expect(requests()).toEqual([]);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(button(/^Connection target · Bus · Room/)).toHaveFocus());
  expect(requests()).toEqual([{
    base: { document_start: 3, revision: 11, save_epoch: 4, content_epoch: 12 },
    placement_id: 2, clip_id: 8, scope: "occurrence", instrument_id: 21,
    action: { kind: "retarget", index: 0, to: { kind: "new_bus", name: "Room" } },
  }]);
});

it("offers an explicit parallel send and blocks repeats until the linked edit settles", async () => {
  let finish!: () => void;
  edit = () => new Promise(resolve => { finish = () => resolve(fixture(11)); });
  expect(screen.getByLabelText("Edit scope")).toHaveValue("linked");
  fireEvent.click(add());
  const field = newBus();
  fireEvent.input(field, { target: { value: "Hall" } });
  fireEvent.change(connection(), { target: { value: "-1" } });
  expect(screen.getByRole("dialog")).toHaveTextContent("All 2 placements");
  expect(screen.getByRole("dialog")).toHaveTextContent("Parallel paths can raise the level");
  fireEvent.click(connect());
  fireEvent.keyDown(field, { key: "Enter" });
  fireEvent.keyDown(field, { key: "Escape" });
  expect(connect()).toBeDisabled();
  expect(button(/^Cancel$/)).toBeDisabled();
  expect(requests()).toMatchObject([{ scope: "linked", placement_id: 2,
    action: { kind: "add", to: { kind: "new_bus", name: "Hall" } } }]);
  finish();
  await waitFor(() => expect(add()).toHaveFocus());
});

it("keeps the exact auxiliary send fixed on refusal and retries with a fresh bus name", async () => {
  localScope();
  fireEvent.click(button(/^out3/));
  fireEvent.click(button(/^Connection target/));
  const field = newBus();
  expect(screen.getByRole("dialog")).toHaveTextContent("Replace · Bus · Room");
  expect(screen.queryByRole("combobox", { name: "Connection" })).toBeNull();
  expect(connect()).toBeDisabled();
  for (const value of ["  ", "master", " Room "]) {
    fireEvent.input(field, { target: { value } });
    expect(field).toHaveAttribute("aria-invalid", "true");
    expect(connect()).toBeDisabled();
    fireEvent.keyDown(field, { key: "Enter" });
  }
  expect(requests()).toEqual([]);
  edit = async () => { throw { code: "clip.duplicate", message: "native duplicate" }; };
  fireEvent.input(field, { target: { value: "Hall" } });
  fireEvent.click(connect());
  expect(await screen.findByRole("alert")).toHaveTextContent("That name is already in use");
  expect(field).toHaveFocus();
  expect(store.documentRevision()).toBe(10);
  edit = async () => fixture(11);
  fireEvent.input(field, { target: { value: "Hall 2" } });
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.click(connect());
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()).toHaveLength(2);
  expect(requests()[1]).toMatchObject({ output_id: 34, instrument_id: 21, scope: "occurrence",
    action: { kind: "retarget", index: 0, to: { kind: "new_bus", name: "Hall 2" } } });
});

it("connects a disconnected port directly without offering a nonexistent replacement", async () => {
  fireEvent.click(button(/^out2/));
  fireEvent.click(add());
  search("Hall");
  newBus();
  expect(screen.queryByRole("combobox", { name: "Connection" })).toBeNull();
  fireEvent.click(connect());
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(requests()).toMatchObject([{ output_id: 33, action: { kind: "add", to: { kind: "new_bus", name: "Hall" } } }]);
});

it("cancels to the original search and invalidates stale drafts on scope or document switch", () => {
  const opener = add();
  fireEvent.click(opener);
  search("Hall");
  const field = newBus();
  fireEvent.input(field, { target: { value: "Discard" } });
  fireEvent.keyDown(field, { key: "Escape" });
  expect(input()).toHaveFocus();
  expect(input()).toHaveValue("Hall");
  key("Escape");
  expect(opener).toHaveFocus();
  fireEvent.click(add());
  search("Hall");
  const old = newBus();
  localScope();
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(old, { key: "Enter" });
  fireEvent.click(add());
  search("Hall");
  const stale = newBus();
  store.applyExternalSnapshot(fixture(12, 22), true);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(stale, { key: "Enter" });
  expect(requests()).toEqual([]);
});

it("withholds existing buses for control links while retaining a new bus and Master", () => {
  const snap = fixture(11);
  Object.assign(snap.authored.project, { controls: { links: [{ name: "Duck" }] } });
  store.applyExternalSnapshot(snap, true);
  fireEvent.click(button(/^out2/));
  fireEvent.click(add());
  expect(screen.getByRole("dialog")).toHaveTextContent(/control links/);
  expect(within(screen.getByRole("listbox")).getAllByRole("option")).toHaveLength(1);
  expect(screen.getByRole("option", { name: /^Master/ })).toBeVisible();
  newBus();
  expect(requests()).toEqual([]);
});

it("traces a bus key through an unplaced definition before offering destinations", () => {
  const snap = fixture(11);
  const project = snap.authored.project;
  const relay = { id: 71, name: "Relay", main_mix: route(keyReturn), events: [], preset: "Synth" };
  Object.assign(project, { clips: [...project.clips, {
    id: 70, name: "Dormant", content: { Instrument: { instruments: [relay] } },
  }] });
  project.buses[0].mix = route({ Sidechain: { ...keyReturn.Sidechain, owner: {
    Clip: { clip: "Dormant", instrument: "Relay", output: { Output: 1 } },
  } } });
  store.applyExternalSnapshot(snap, true);
  fireEvent.click(add());
  expect(screen.queryByRole("option", { name: /^Bus · Room/ })).toBeNull();
  expect(screen.getByRole("option", { name: /^Bus · Return/ })).toBeVisible();
});

it("distinguishes Master from a same-name bus and prioritizes target matches over paths", async () => {
  const snap = fixture(11);
  snap.authored.project.buses.push({ id: 42, name: "Master", effects: [] });
  store.applyExternalSnapshot(snap, true);
  fireEvent.click(button(/^out2/));
  fireEvent.click(add());
  expect(screen.getByRole("option", { name: /^Master ·/ })).toBeVisible();
  expect(screen.getByRole("option", { name: /^Bus · Master ·/ })).toBeVisible();
  search("return");
  expect(within(screen.getByRole("listbox")).getByRole("option", { selected: true })).toHaveAccessibleName(/^Bus · Return ·/);
  search("bus master");
  edit = async () => fixture(12);
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(12));
  expect(requests()).toMatchObject([{ output_id: 33, action: { kind: "add", to: { kind: "bus", bus_id: 42 } } }]);
});

it("retires a picker after Save As publishes a new path and uses the new save epoch", async () => {
  const saved = { path: "/copy.ocp", revision: 10, save_epoch: 5, snapshot: null };
  fireEvent.click(add());
  await waitFor(() => expect(input()).toHaveFocus());
  const stale = input();
  invokeMock.mockResolvedValueOnce({ ...saved, published: false });
  expect(await store.saveFile(saved.path)).toBe(false);
  expect(input()).toBe(stale);
  invokeMock.mockResolvedValueOnce({ ...saved, published: true });
  expect(await store.saveFile(saved.path)).toBe(true);
  expect(screen.queryByRole("dialog")).toBeNull();
  fireEvent.keyDown(stale, { key: "Enter" });
  expect(requests()).toEqual([]);
  edit = async () => ({ ...fixture(11), file_path: saved.path, save_epoch: 5 });
  fireEvent.click(add());
  search("room");
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(11));
  expect(requests()).toMatchObject([{ base: { save_epoch: 5 }, action: { kind: "add", to: { kind: "bus", bus_id: 12 } } }]);
});

it("reports the original source on rejection without taking focus from another port", async () => {
  let reject!: (error: unknown) => void;
  edit = () => new Promise((_, fail) => { reject = fail; });
  fireEvent.click(button(/^Remove send to Master/));
  const port = button(/^out3/);
  port.focus();
  fireEvent.click(port);
  reject({ message: "Route unavailable" });
  await waitFor(() => expect(store.error()).toMatch(/Song .* Keys .* out1 .* Route unavailable/));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(port).toHaveFocus();
  expect(add()).toBeEnabled();
});

it("does not offer a placement-specific key as a replacement when creating a bus", () => {
  const snap = fixture(11);
  const part = snap.authored.project.clips[0].content.Instrument.instruments[0];
  Object.assign(part.main_mix, { routes: { Explicit: [
    { destination: keyReturn, scope: { kind: "placement", name: "Verse" }, name: "Pump" },
    { destination: "Master" },
  ] } });
  store.applyExternalSnapshot(snap, true);
  expect(button(/^Connection target · Pump .* Verse/)).toBeDisabled();
  fireEvent.click(add());
  newBus();
  const modes = within(connection());
  expect(modes.getAllByRole("option")).toHaveLength(2);
  expect(modes.queryByRole("option", { name: /Pump/ })).toBeNull();
  expect(modes.getByRole("option", { name: /Master/ })).toHaveValue("1");
});

it("keeps the search, new bus and scope visible across locale changes", () => {
  fireEvent.click(add());
  search("North");
  const field = newBus();
  for (const locale of LOCALES) {
    i18n.setLocale(locale);
    expect(field).toHaveAccessibleName(i18n.t("routing.newBusName"));
    expect(field).toHaveValue("North");
    expect(screen.getByRole("dialog")).toHaveAccessibleDescription(i18n.t("clipEditor.linked", { n: 2 }));
    expect(screen.getByRole("button", { name: i18n.t("clipEditor.connectBus") })).toBeEnabled();
  }
  fireEvent.keyDown(field, { key: "Escape" });
  expect(screen.getByRole("combobox", { name: i18n.t("routing.targetLabel") })).toHaveValue("North");
  expect(requests()).toEqual([]);
});

it.each([true, false])("distinguishes literal Bus Master and Master in either declaration order (%s)", async reverse => {
  const snap = fixture(11);
  const buses = [
    { id: 42, name: "Master", effects: [] },
    { id: 43, name: "Bus Master", effects: [] },
    { id: 44, name: "Hall", effects: [], mix: route({ Bus: "Master" }) },
    { id: 45, name: "Key", effects: [], mix: route({ Bus: "Bus Master" }) },
  ];
  snap.authored.project.buses = reverse ? buses.reverse() : buses;
  Object.assign(snap.authored.project.clips[0].content.Instrument.instruments[0].main_mix, { routes: {
    Explicit: [{ destination: "Master" }, { destination: { Bus: "Master" } }, { destination: { Bus: "Bus Master" } }],
  } });
  store.applyExternalSnapshot(snap, true);
  for (const label of ["Master", "Bus · Master", "Bus · Bus Master"]) {
    expect(screen.getByRole("button", { name: "Connection target · " + label })).toBeVisible();
    expect(screen.getByRole("button", { name: "Remove send to " + label })).toBeEnabled();
  }
  fireEvent.click(button(/^out2/));
  fireEvent.click(add());
  const list = within(screen.getByRole("listbox"));
  expect(list.getByRole("option", { name: "Bus · Hall · → Bus · Master" })).toBeVisible();
  expect(list.getByRole("option", { name: "Bus · Key · → Bus · Bus Master" })).toBeVisible();
  search("master");
  expect(list.getByRole("option", { selected: true })).toHaveAccessibleName("Master · Main");
  search("bus · master");
  expect(list.getByRole("option", { selected: true })).toHaveAccessibleName("Bus · Master · → Master");
  search("bus master");
  expect(list.getByRole("option", { selected: true })).toHaveAccessibleName("Bus · Bus Master · → Master");
  edit = async () => fixture(12);
  key("Enter");
  await waitFor(() => expect(store.documentRevision()).toBe(12));
  expect(requests()).toMatchObject([{ output_id: 33, action: { kind: "add", to: { kind: "bus", bus_id: 43 } } }]);
});
