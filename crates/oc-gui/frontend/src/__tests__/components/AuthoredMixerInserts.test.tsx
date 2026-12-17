import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { expect, it } from "vitest";
import { AuthoredMixerInserts } from "../../components/AuthoredMixerInserts";
import { store } from "../../stores/project";
import { invokeMock, makeSnapshot } from "../setup";

it.each([
  { channel: "master", owner: { kind: "master", effect_id: 10 } },
  { channel: "bus:3", owner: { kind: "bus", bus_id: 3, effect_id: 11 } },
])("uses the shared capture command on authored channel $channel", async ({ channel, owner }) => {
  const plugin = { Plugin: "clap:org.opencompose.fixture" };
  const authored = {
    project: {
      tracks: [],
      master: { effects: [{ id: 10, label: "Master room", device: plugin }] },
      buses: [{ id: 3, name: "Duck", effects: [{ id: 11, label: "Bus ducker", device: plugin }] }],
    },
    playback_gap: null,
  };
  const snap = { ...makeSnapshot(), document_start: 4, content_epoch: 1, revision: 1, authored };
  invokeMock.mockImplementation(async (command, args) => {
    switch (command) {
      case "get_project": return snap;
      case "get_undo_state": return { can_undo: true, can_redo: false };
      case "open_insert_automation_controls":
        expect(args).toMatchObject({ authored: { ...owner, base: { document_start: 4, revision: 1 } }, editor: false });
        return { session: 42, controls: [{ id: 7, title: "Threshold" }], editor_open: false };
      case "create_insert_automation_clip":
        expect(args).toMatchObject({ request: { session: 42, parameter: 7 } });
        return { ...snap, content_epoch: 2, revision: 2 };
      case "close_insert_automation_editor": return null;
      default: throw new Error("Unexpected command " + command);
    }
  });

  await store.initProject();
  render(() => <AuthoredMixerInserts />);
  const selector = screen.getByRole("combobox", { name: "Channel" });
  fireEvent.change(selector, { target: { value: channel } });
  expect(selector).toHaveValue(channel);
  screen.getByText(channel === "master" ? "Master room · 1" : "Bus ducker · 1").closest("details")!.open = true;
  fireEvent.click(screen.getByRole("button", { name: "List automation parameters" }));
  fireEvent.change(await screen.findByRole("combobox", { name: "Automation parameter" }), { target: { value: "7" } });
  fireEvent.click(screen.getByRole("button", { name: "Create automation clip" }));
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});

it("routes shared instrument outputs once and edits each selected input by authored index", async () => {
  const start = { bar: 1, beat: 1, subdivision: 0 };
  const end = { ...start, bar: 2 };
  const phrase = { id: 3, name: "Phrase", content: { Instrument: {
    instruments: [{ id: 13, name: "Voice", preset: "Keys", main_mix: { routes: { Explicit: [
      { tap: "pre", destination: { Bus: "Room" }, level: { Db: -6 } },
      { tap: "pre_fx", destination: { Sidechain: { owner: { Bus: "Room" }, effect: { Label: "Duck" }, input: 2 } }, level: { Db: -12 } },
    ] } } }],
    outputs: [{ id: 30, instrument: 13, selector: { Port: "Aux keys" }, mix: { routes: { Explicit: [
      { tap: "post", destination: { Bus: "Room" }, level: { Db: -4 } },
    ] } } }],
  } } };
  const dry = { id: 4, name: "Dry", content: { Instrument: {
    instruments: [{ id: 14, name: "Tone", preset: "Keys" }],
  } } };
  const use = (id: number, clip: typeof phrase | typeof dry) => ({
    id, content: { Shared: { id: clip.id, name: clip.name } }, pass: { start, end },
  });
  const sample = { id: 5, name: "Break", content: { Sample: { sample: "break.wav" } } };
  const project = { clips: [phrase, dry], tracks: [
    { id: 1, name: "Arrangement only", placements: [use(19, phrase), use(20, dry)] },
    { id: 2, name: "Another row", placements: [use(21, phrase), { id: 22, content: { Inline: sample }, pass: { start, end } }] },
  ], buses: [
    { id: 8, name: "Room", mix: { routes: "Omitted" }, effects: [{ id: 90, label: "Duck", device: "Compression" }] },
    { id: 9, name: "Return", mix: { routes: { Explicit: [{ destination: { Bus: "Room" } }] } } },
  ] };
  const snap = { ...makeSnapshot(), revision: 1, content_epoch: 1, document_start: 1, save_epoch: 1,
    authored: { project, playback_gap: null } };
  let revision = 1;
  let current = snap;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "get_project") return snap;
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    if (command === "clip_edit_output" || command === "clip_edit_mixer_node") {
      revision += 1;
      if (command === "clip_edit_output" && revision === 2) {
        const { request } = args as { request: { action: { index: number; db: number } } };
        const next = structuredClone(current);
        const clips = next.authored.project.clips;
        const edited = clips[0] as typeof phrase;
        edited.content.Instrument.instruments[0].main_mix.routes.Explicit[request.action.index].level.Db = request.action.db;
        current = next;
      }
      return { ...current, revision, content_epoch: revision };
    }
    throw new Error(`Unexpected command ${command}`);
  });
  await store.initProject();
  const { container } = render(() => <AuthoredMixerInserts />);
  expect(container.querySelectorAll('[data-node="output:3:13:main"]')).toHaveLength(1);
  expect(container.querySelectorAll('[data-node="output:3:13:30"]')).toHaveLength(1);
  expect(container.querySelectorAll('[data-node^="track:"]')).toHaveLength(0);
  expect(screen.queryByText("Arrangement only")).toBeNull();
  const audioEdge = container.querySelector('[data-edge-hit="output:3:13:main:0"]')!;
  const detectorEdge = container.querySelector('[data-edge-hit="output:3:13:main:1"]')!;
  expect(audioEdge.getAttribute("d")).not.toEqual(detectorEdge.getAttribute("d"));
  fireEvent.click(detectorEdge);
  const bus = screen.getByRole<HTMLSelectElement>("combobox", { name: "Channel" });
  expect(bus).toHaveValue("bus:8");
  const inputs = within(screen.getByRole("region", { name: "Incoming streams" }));
  expect(inputs.getAllByRole("slider")).toHaveLength(4);
  const audio = inputs.getByRole("slider", { name: "Phrase · Voice · out1 · PRE · Main" });
  const detector = inputs.getByRole("slider", { name: /Phrase · Voice · out1 · PRE FX.*Duck.*Input 2/ });
  expect(audio).toHaveAttribute("aria-valuetext", "-6 dB");
  expect(detector).toHaveAttribute("aria-valuetext", "-12 dB");
  expect(inputs.getByRole("slider", { name: /Phrase · Voice · Aux keys · POST/ })).toBeEnabled();
  fireEvent.keyDown(detector, { key: "ArrowRight" });
  await waitFor(() => expect(store.documentRevision()).toBe(2));
  expect(invokeMock).toHaveBeenCalledWith("clip_edit_output", { request: expect.objectContaining({
    clip_id: 3, instrument_id: 13, placement_id: 19, scope: "linked", action: { kind: "level", index: 1, db: -11.5 },
  }) });
  expect(detector).toHaveAttribute("aria-valuetext", "-11.5 dB");
  expect(audio).toHaveAttribute("aria-valuetext", "-6 dB");
  expect(phrase.content.Instrument.instruments[0].main_mix.routes.Explicit[1].level.Db).toBe(-12);

  fireEvent.keyDown(inputs.getByRole("slider", { name: /Return · out1 · POST/ }), { key: "ArrowLeft" });
  await waitFor(() => expect(store.documentRevision()).toBe(3));
  expect(invokeMock).toHaveBeenCalledWith("clip_edit_mixer_node", { request: expect.objectContaining({
    node: { kind: "bus", bus_id: 8 }, change: { kind: "input", source: { kind: "bus", bus_id: 9 }, index: 0, db: -0.5 },
  }) });
  fireEvent.keyDown(screen.getByRole("slider", { name: "Room output fader" }), { key: "ArrowRight" });
  await waitFor(() => expect(store.documentRevision()).toBe(4));
  expect(invokeMock).toHaveBeenCalledWith("clip_edit_mixer_node", { request: expect.objectContaining({
    node: { kind: "bus", bus_id: 8 }, change: { kind: "gain", db: 0.5 },
  }) });

  fireEvent.change(bus, { target: { value: "master" } });
  const masterInputs = within(screen.getByRole("region", { name: "Incoming streams" }));
  expect(masterInputs.getByRole("slider", { name: /Dry · Tone · out1 · POST/ })).toHaveAttribute("aria-valuetext", "0 dB");
  fireEvent.keyDown(masterInputs.getByRole("slider", { name: /Break · out1 · POST/ }), { key: "ArrowLeft" });
  await waitFor(() => expect(store.documentRevision()).toBe(5));
  expect(invokeMock).toHaveBeenCalledWith("clip_edit_mixer_node", { request: expect.objectContaining({
    node: { kind: "master" }, change: { kind: "input", source: { kind: "sample", clip_id: 5 }, index: 0, db: -0.5 },
  }) });
  fireEvent.keyDown(masterInputs.getByRole("slider", { name: /Dry · Tone · out1 · POST/ }), { key: "ArrowLeft" });
  await waitFor(() => expect(store.documentRevision()).toBe(6));
  expect(invokeMock).toHaveBeenCalledWith("clip_edit_output", { request: expect.objectContaining({
    clip_id: 4, instrument_id: 14, placement_id: 20, scope: "linked", action: { kind: "level", index: 0, db: -0.5 },
  }) });
});
