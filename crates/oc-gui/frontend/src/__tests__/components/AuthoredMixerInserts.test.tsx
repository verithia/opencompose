import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { expect, it, onTestFinished, vi } from "vitest";
import { AuthoredMixerInserts } from "../../components/AuthoredMixerInserts";
import { store } from "../../stores/project";
import { applyChange, type Change } from "../../stores/editSubtree";
import * as mixer from "../../utils/authoredMixer";
import { outputPortRequests } from "../../stores/clipOutputPorts";
import { invokeMock, makeSnapshot } from "../setup";

it("retains topology across consecutive exact event edits and rebuilds for changed mixer inputs", async () => {
  const note = (id: number) => ({ id, kind: { Notes: {
    pitches: [{ note: "C", accidental: "Natural", octave: 4 }], performance: {},
  } } });
  const clip = (id: number, name: string) => ({ id, name, content: { Instrument: { instruments: [
    { id: id + 10, name: "Voice", preset: "Keys", events: [note(id + 20), note(id + 30)] },
  ] } } });
  const shared = clip(10, "Shared"), inline = clip(11, "Inline");
  const start = { bar: 1, beat: 1, subdivision: 0 };
  const pass = { start, end: { ...start, bar: 2 } };
  const project = {
    revision: 1, buses: [], clips: [shared], presets: [],
    tracks: [{ id: 1, name: "Sound", placements: [
      { id: 30, pass, content: { Inline: inline } },
      { id: 31, pass, content: { Shared: { id: 10, name: "Shared" } } },
    ] }, { id: 2, name: "Other Track", placements: [] }],
  };
  const snapshot = { ...makeSnapshot(), document_start: 4, content_epoch: 1, revision: 1,
    authored: { project, playback_gap: null } };
  invokeMock.mockImplementation(async command => {
    if (command === "get_project") return snapshot;
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    throw new Error("Unexpected command " + command);
  });
  await store.initProject();
  const topology = vi.spyOn(mixer, "authoredMixerTopology");
  onTestFinished(() => topology.mockRestore());
  const { container } = render(() => <AuthoredMixerInserts />);
  expect(container.querySelectorAll("[data-node]")).toHaveLength(1);
  expect(container.querySelector('[data-node="master"]')).not.toBeNull();
  const direct = within(screen.getByRole("region", { name: "Incoming streams" }));
  expect(direct.getAllByRole("button")).toHaveLength(2);
  expect(topology).toHaveBeenCalledTimes(1);
  const field = (key: string, change: Change): Change => ({ Fields: { remove: [], put: [[key, change]] } });
  const atFirst = (change: Change, len = 2): Change => ({ Items: { len, put: [[0, change]] } });
  const part = (change: Change) => field("content", field("Instrument", field("instruments", atFirst(change, 1))));
  const sharedEdit = (change: Change) => field("clips", atFirst(part(change), 1));
  const inlineEdit = (change: Change) => field("tracks", atFirst(field("placements",
    atFirst(field("content", field("Inline", part(change)))))));
  const gain = field("main_mix", { Set: { gain: { Db: -6 } } });
  let current = project;
  let revision = 1;
  const publish = (next: typeof project) => {
    current = { ...next, revision: ++revision };
    expect(store.applyPreviewSnapshot({ ...snapshot, revision, content_epoch: revision,
      authored: { ...snapshot.authored, project: current } })).toBe(true);
  };
  const patch = (change: Change) => publish(applyChange(current, change) as typeof project);
  patch(sharedEdit(field("events", atFirst({ Set: note(301) }))));
  patch(sharedEdit(field("events", atFirst({ Set: note(302) }))));
  patch(inlineEdit(field("events", atFirst({ Set: note(303) }))));
  expect(topology).toHaveBeenCalledTimes(1);

  patch(sharedEdit(gain));
  expect(topology).toHaveBeenCalledTimes(2);
  patch(sharedEdit(field("main_mix", field("routes", { Set: { Explicit: [] } }))));
  expect(topology).toHaveBeenCalledTimes(3);
  patch(field("tracks", atFirst(field("muted", { Set: true }))));
  expect(topology).toHaveBeenCalledTimes(4);
  publish({ ...current, clips: [...current.clips] });
  expect(topology).toHaveBeenCalledTimes(5);
});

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

it.each([{ Output: 2 }, { Port: "Aux keys" }])(
  "uses the secondary output's authored ID for insert capture (%j)", async selector => {
    const clip = { id: 3, name: "Phrase", content: { Instrument: {
      instruments: [{ id: 13, name: "Voice", preset: "Keys", main_mix: {} }],
      outputs: [{ id: 30, instrument: 13, selector, mix: {} }],
    } } };
    const pass = { start: { bar: 1, beat: 1, subdivision: 0 }, end: { bar: 2, beat: 1, subdivision: 0 } };
    const use = (id: number, muted: boolean) => ({ id, muted, pass, content: { Shared: { id: clip.id, name: clip.name } } });
    const snap = { ...makeSnapshot(), document_start: 4, content_epoch: 1, revision: 1, authored: {
      playback_gap: null,
      project: {
        clips: [clip], buses: [],
        presets: [{ id: 7, name: "Keys", effects: [
          { selector: "Main", chain: [{ id: 81, label: "Main filter", device: { Plugin: "clap:org.opencompose.main" } }] },
          { selector, chain: [{ id: 82, label: "Aux filter", device: { Plugin: "clap:org.opencompose.aux" } }] },
        ] }],
        tracks: [
          { id: 1, name: "Muted first", placements: [use(19, true)] },
          { id: 2, name: "Active second", placements: [use(20, false)] },
        ],
      },
    } };
    invokeMock.mockImplementation(async (command, args) => {
      switch (command) {
        case "get_project": return snap;
        case "get_undo_state": return { can_undo: true, can_redo: false };
        case "open_insert_automation_controls":
          expect(args).toMatchObject({ editor: false, authored: {
            kind: "clip", preset_id: 7, effect_id: 82, output_id: 30,
            target: { base: { document_start: 4, revision: 1 }, placement_id: 20, clip_id: 3, instrument_id: 13 },
          } });
          return { session: 42, controls: [{ id: 7, title: "Cutoff" }], editor_open: false };
        case "close_insert_automation_editor": return null;
        default: throw new Error("Unexpected command " + command);
      }
    });
    await store.initProject();
    render(() => <AuthoredMixerInserts />);
    fireEvent.change(screen.getByRole("combobox", { name: "Channel" }), { target: { value: "output:3:13:30" } });
    expect(screen.queryByText("Main filter · 1")).toBeNull();
    const slot = screen.getByText("Aux filter · 1").closest("details")!;
    slot.open = true;
    fireEvent.click(within(slot).getByRole("button", { name: "List automation parameters" }));
    expect(await within(slot).findByRole("option", { name: "Cutoff" })).toBeInTheDocument();
  },
);

it("routes shared instrument outputs once and edits every fader through the mixer node command", async () => {
  const start = { bar: 1, beat: 1, subdivision: 0 };
  const end = { ...start, bar: 2 };
  const phrase = { id: 3, name: "Phrase", content: { Instrument: {
    instruments: [{ id: 13, name: "Voice", preset: "Keys", main_mix: { gain: { Db: 30 }, routes: { Explicit: [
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
  const spare = { id: 6, name: "Spare", content: { Instrument: { instruments: [{ id: 16, name: "Pad", preset: "Keys" }] } } };
  const use = (id: number, clip: typeof phrase | typeof dry) => ({
    id, content: { Shared: { id: clip.id, name: clip.name } }, pass: { start, end },
  });
  const sample = { id: 5, name: "Break", content: { Sample: { sample: "break.wav", mix: { gain: { Db: -1 } } } } };
  const detector = (clip: string, instrument: string, scope?: object) => ({ destination: { Sidechain: {
    owner: { Clip: { clip, instrument, output: "Main" } }, effect: { Position: 1 }, input: 1 } }, level: { Db: -9 }, scope });
  const project = { clips: [phrase, dry, spare], tracks: [
    { id: 1, name: "Arrangement only", placements: [use(19, phrase), use(20, dry)] },
    { id: 2, name: "Another row", placements: [use(21, phrase), { id: 22, content: { Inline: sample }, pass: { start, end } }] },
  ], buses: [
    { id: 8, name: "Room", mix: { routes: "Omitted" }, effects: [{ id: 90, label: "Duck", device: "Compression" }] },
    { id: 9, name: "Return", mix: { routes: { Explicit: [{ destination: { Bus: "Room" } },
      detector("Dry", "Tone", { kind: "placement", name: "first" }), detector("Spare", "Pad")] } } },
  ] };
  const snap = { ...makeSnapshot(), revision: 1, content_epoch: 1, document_start: 1, save_epoch: 1,
    authored: { project, playback_gap: null } };
  let revision = 1;
  let refuse = false;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command) => {
    if (command === "get_project") return snap;
    if (command === "get_undo_state") return { can_undo: true, can_redo: false };
    if (command === "clip_edit_mixer_node") {
      if (refuse) throw { code: "clip.level_range", message: "untranslated backend text" };
      revision += 1;
      return { ...snap, revision, content_epoch: revision };
    }
    throw new Error(`Unexpected command ${command}`);
  });
  const edits = () => invokeMock.mock.calls.filter(([command]) => command === "clip_edit_mixer_node")
    .map(([, args]) => (args as { request: object }).request);
  const step = async (dial: HTMLElement, key: string, expected: object) => {
    const before = store.documentRevision();
    fireEvent.keyDown(dial, { key });
    await waitFor(() => expect(store.documentRevision()).toBe(before + 1));
    await waitFor(() => expect(store.clipEditBlocked()).toBe(false));
    expect(edits().at(-1)).toMatchObject(expected);
  };
  await store.initProject();
  const { container } = render(() => <AuthoredMixerInserts />);
  expect(Array.from(container.querySelectorAll("[data-node]"), node => node.getAttribute("data-node")).sort())
    .toEqual(["bus:8", "bus:9", "master"]);
  expect(Array.from(container.querySelectorAll("[data-edge-hit]"), edge => edge.getAttribute("data-edge-hit")).sort())
    .toEqual(["bus:8:0", "bus:9:0"]);
  expect(screen.queryByText("Arrangement only")).toBeNull();
  // A sidechain into a clip without a placement has no receiving node; say why.
  const unplaced = screen.getByRole("region", { name: "Sidechains to unplaced clips" });
  expect(unplaced).toHaveTextContent("Return feeds a sidechain in Spare, which is not on the timeline.");
  expect(within(unplaced).getAllByRole("note")).toHaveLength(1);
  fireEvent.click(container.querySelector('[data-node="bus:8"]')!);
  const channel = screen.getByRole<HTMLSelectElement>("combobox", { name: "Channel" });
  expect(channel).toHaveValue("bus:8");
  const inputs = within(screen.getByRole("region", { name: "Incoming streams" }));
  expect(inputs.getAllByRole("button")).toHaveLength(4);
  const audio = inputs.getByRole("button", { name: "Phrase · Voice · out1 · PRE · Main" });
  const sidechain = inputs.getByRole("button", { name: /Phrase · Voice · out1 · PRE FX.*Duck.*Input 2/ });
  expect(audio).toHaveAccessibleDescription("-6 dB");
  expect(sidechain).toHaveAccessibleDescription("-12 dB");
  expect(inputs.getByRole("button", { name: /Phrase · Voice · Aux keys · POST/ })).toBeEnabled();
  await step(sidechain, "ArrowRight", { node: { kind: "bus", bus_id: 8 }, change: { kind: "input",
    source: { kind: "instrument", clip_id: 3, instrument_id: 13, output_id: null }, index: 1, db: -11.5 } });
  expect(invokeMock.mock.calls.some(([command]) => command === "clip_edit_output")).toBe(false);
  await step(inputs.getByRole("button", { name: /Phrase · Voice · Aux keys · POST/ }), "ArrowLeft", { change: {
    kind: "input", source: { kind: "instrument", clip_id: 3, instrument_id: 13, output_id: 30 }, index: 0, db: -4.5 } });
  const returnFader = inputs.getByRole("button", { name: /Return · out1 · POST/ });
  const outputFader = screen.getByRole("button", { name: "Room output fader" });
  for (const fader of [returnFader, outputFader]) {
    expect(fader.parentElement?.style.getPropertyValue("--dial-position")).toBe("0.5");
  }
  await step(returnFader, "ArrowLeft", {
    node: { kind: "bus", bus_id: 8 }, change: { kind: "input", source: { kind: "bus", bus_id: 9 }, index: 0, db: -0.5 } });
  await step(outputFader, "ArrowRight", {
    node: { kind: "bus", bus_id: 8 }, change: { kind: "gain", db: 0.5 } });

  // A typed refusal is localized from its code, never from its message.
  refuse = true;
  fireEvent.doubleClick(outputFader);
  const field = screen.getByRole("spinbutton", { name: "Room output fader" });
  fireEvent.input(field, { target: { value: "-8.125" } });
  expect(returnFader).toBeDisabled();
  const before = edits().length;
  fireEvent.keyDown(returnFader, { key: "ArrowRight" });
  expect(edits()).toHaveLength(before);
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(store.error()).toBe("Choose a level within the fader's range."));
  expect(field).toHaveValue(-8.125);
  expect(returnFader).toBeDisabled();
  refuse = false;
  await waitFor(() => expect(field).not.toHaveAttribute("readonly"));
  fireEvent.keyDown(field, { key: "Enter" });
  await waitFor(() => expect(field).not.toBeInTheDocument());
  expect(edits().at(-1)).toMatchObject({ change: { kind: "gain", db: -8.125 } });
  expect(returnFader).toBeEnabled();

  fireEvent.click(container.querySelector('[data-node="master"]')!);
  const masterInputs = within(screen.getByRole("region", { name: "Incoming streams" }));
  expect(masterInputs.getByRole("button", { name: /Dry · Tone · out1 · POST/ })).toHaveAccessibleDescription("0 dB");
  await step(masterInputs.getByRole("button", { name: /Break · out1 · POST/ }), "ArrowLeft", {
    node: { kind: "master" }, change: { kind: "input", source: { kind: "sample", clip_id: 5 }, index: 0, db: -0.5 } });
  await step(masterInputs.getByRole("button", { name: /Dry · Tone · out1 · POST/ }), "ArrowLeft", {
    node: { kind: "master" }, change: { kind: "input",
      source: { kind: "instrument", clip_id: 4, instrument_id: 14, output_id: null }, index: 0, db: -0.5 } });

  // Instrument and sample outputs have their own output faders.
  fireEvent.change(channel, { target: { value: "output:3:13:main" } });
  const voice = screen.getByRole("button", { name: "Phrase · Voice · out1 output fader" });
  // An authored 30 dB gain stays as written; stepping up never pushes it further out.
  expect(voice).toHaveAccessibleDescription("30 dB");
  const count = edits().length;
  fireEvent.keyDown(voice, { key: "ArrowUp" });
  expect(edits()).toHaveLength(count);
  await step(voice, "ArrowDown", { node: { kind: "instrument", clip_id: 3, instrument_id: 13, output_id: null },
    change: { kind: "gain", db: 24 } });
  fireEvent.change(channel, { target: { value: "sample:5" } });
  await step(screen.getByRole("button", { name: "Break · out1 output fader" }), "ArrowDown", {
    node: { kind: "sample", clip_id: 5 }, change: { kind: "gain", db: -1.5 } });
  expect(screen.queryByRole("region", { name: "Incoming streams" })).toBeNull();

  // A placement-scoped sidechain into an instrument output is one of its inputs.
  fireEvent.change(channel, { target: { value: "output:4:14:main" } });
  const dryInputs = within(screen.getByRole("region", { name: "Incoming streams" }));
  const scoped = dryInputs.getByRole("button", { name: "Return · out1 · POST · Audio sidechain · FX 1 · Input 1 · first" });
  expect(scoped).toHaveAccessibleDescription("-9 dB");
  await step(scoped, "ArrowRight", { node: { kind: "instrument", clip_id: 4, instrument_id: 14, output_id: null },
    change: { kind: "input", source: { kind: "bus", bus_id: 9 }, index: 1, db: -8.5 } });
});

it("keeps an unverified authored sidechain selectable until current port facts bind its fader", async () => {
  const start = { bar: 1, beat: 1, subdivision: 0 };
  const named = { Port: "Snare" };
  const clip = { id: 3, name: "Phrase", content: { Instrument: {
    instruments: [{ id: 13, name: "Drums", preset: "Kit" }],
    outputs: [{ id: 30, instrument: 13, selector: named, mix: {} }],
  } } };
  const snap = { ...makeSnapshot(), workspace_epoch: 4, document_start: 3, revision: 10, content_epoch: 11,
    save_epoch: 4, authored: { playback_gap: null, project: {
      clips: [clip],
      presets: [{ id: 7, name: "Kit", effects: [
        { selector: { Output: 2 }, chain: [{ id: 82, label: "Named duck", device: "Compression" }] },
      ] }],
      tracks: [{ id: 1, name: "Drums", placements: [{ id: 19,
        content: { Shared: { id: clip.id, name: clip.name } }, pass: { start, end: { ...start, bar: 2 } },
      }] }],
      buses: [{ id: 8, name: "Key", mix: { routes: { Explicit: [{ tap: "pre_fx", level: { Db: -8 },
        scope: { kind: "placement", name: "first" },
        destination: { Sidechain: { owner: { Clip: { clip: "Phrase", instrument: "Drums", output: { Output: 2 } } },
          effect: { Label: "Named duck" }, input: 1 } },
      }] } } }, { id: 9, name: "Dry" }],
    } } };
  let read = 0;
  let release = () => {};
  let releaseRender = () => {};
  invokeMock.mockImplementation(async (command, args) => {
    if (command === "get_project") return snap;
    if (command === "get_undo_state") return { can_undo: false, can_redo: false };
    if (command === "clip_read_output_ports") {
      const { base, presets } = args.request;
      expect(presets).toEqual([{ slot: 0, preset_id: 7, selectors: [named] }]);
      const facts = { base, presets: [{ preset_id: 7, ports: [{ selector: named, number: 2 }] }] };
      if (++read === 1) await new Promise<void>(done => { release = done; });
      if (read === 3) throw { code: "clip.route_facts_stale" };
      return facts;
    }
    if (command === "render_audio") {
      await new Promise<void>(done => { releaseRender = done; });
      return { scope: "mix", path: "silent.wav", files: [], stems: 0 };
    }
    if (command === "clip_edit_mixer_node") {
      expect(args.request).toMatchObject({
        base: { document_start: 3, revision: 11, content_epoch: 12 },
        node: { kind: "instrument", clip_id: 3, instrument_id: 13, output_id: 30 },
        change: { kind: "input", source: { kind: "bus", bus_id: 8 }, index: 0, db: -7.5 },
      });
      return { ...snap, revision: 12, content_epoch: 13, dsl_source: "// level edit" };
    }
    throw new Error(`Unexpected command ${command}`);
  });

  const unrelated = (container: HTMLElement) => container.querySelectorAll('[data-edge-hit="bus:9:0"]');
  const fader = () => screen.queryByRole("button", { name: /^Key · out1 · PRE FX.*Named duck.*first/ });
  await store.initProject();
  const first = render(() => <AuthoredMixerInserts />);
  await waitFor(() => expect(read).toBe(1));
  const channel = screen.getByRole<HTMLSelectElement>("combobox", { name: "Channel" });
  const unresolved = Array.from(channel.options).find(option => option.value.startsWith("unverified:"))!;
  fireEvent.change(channel, { target: { value: unresolved.value } });
  expect(first.container.querySelector('[data-edge-hit="bus:8:0"]')).toBeNull();
  expect(screen.getByLabelText("Authored send level")).toHaveTextContent("-8 dB");
  expect(fader()).toBeNull();
  expect(unrelated(first.container)).toHaveLength(1);

  // The prior response arrives after another edit with the same port selectors.
  store.applyPreviewSnapshot({ ...snap, revision: 11, content_epoch: 12, dsl_source: "// note edit" });
  release();
  await Promise.resolve();
  await Promise.resolve();
  expect(read).toBe(1);
  expect(fader()).toBeNull();
  expect(screen.getByLabelText("Authored send level")).toHaveTextContent("-8 dB");

  expect(screen.getByText("Playback or rendering can discover the output mapping.")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Refresh output mapping" }));
  await waitFor(() => expect(read).toBe(2));
  await waitFor(() => expect(fader()).toHaveAccessibleDescription("-8 dB"));
  expect(screen.getByRole("combobox", { name: "Channel" })).toHaveValue("output:3:13:30");
  expect(unrelated(first.container)).toHaveLength(1);
  expect(first.container.querySelector('[data-edge-hit="bus:8:0"]')).toBeNull();
  const chain = within(screen.getByRole("region", { name: "Effects Chain" }));
  expect(chain.getByText("Named duck")).toBeInTheDocument();

  const rendering = store.renderAudio({ export_id: "export-1", scope: "mix", options: {} });
  expect(read).toBe(2);
  releaseRender();
  await rendering;
  await waitFor(() => expect(read).toBe(3));
  expect(fader()).toBeNull();
  expect(screen.getByLabelText("Authored send level")).toHaveTextContent("-8 dB");

  fireEvent.click(screen.getByRole("button", { name: "Refresh output mapping" }));
  await waitFor(() => expect(fader()).toHaveAccessibleDescription("-8 dB"));
  fireEvent.keyDown(fader()!, { key: "ArrowRight" });
  await waitFor(() => expect(store.documentRevision()).toBe(12));
  expect(read).toBe(4);
  expect(fader()).toBeNull();
  expect(screen.getByLabelText("Authored send level")).toBeInTheDocument();
});

it("bounds port requests by UTF-8 name bytes and deduplicates the ordered selectors", () => {
  const requests = outputPortRequests();
  const large = { Port: "🎵".repeat(16_382) };
  requests.add(2, 9, [large, large, { Port: "unverified" }]);
  requests.add(1, 7, [{ Port: "B" }, { Port: "A" }, { Port: "A" }]);
  expect(requests.list()).toEqual([
    { slot: 1, preset_id: 7, selectors: [{ Port: "A" }, { Port: "B" }] },
    { slot: 2, preset_id: 9, selectors: [large] },
  ]);
});
