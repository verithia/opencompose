import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@solidjs/testing-library";
import { synthPointer } from "../helpers/synthRange";
import { OpenSynthEditor } from "../../components/OpenSynthEditor";
import { PresetEditor } from "../../components/PresetEditor";
import { authoredPresetsToDefs, authoredPresetToDef } from "../../utils/authoredAdapters";
import { decodeExactDecimal } from "../../utils/clipRows";
import { store } from "../../stores/project";
import { resetAutomationWriteForTests, setAutomationWriteArmed } from "../../stores/automationWrite";
import type { ParameterTargetStamp, PresetDef, ProjectSnapshot } from "../../types/project";
import { invokeMock, makeSnapshot, makeTrack, TRANSPORT_STOPPED } from "../setup";

const FIRST = "synth-menu-first" as ParameterTargetStamp;
const SECOND = "synth-menu-second" as ParameterTargetStamp;
const PRESET: PresetDef = { name: "Lead", source: "builtin", plugin: "builtin.open_synth", program: null,
  patch: null, file: null, root_note: null, extends: null, params: [], effects: [] };
let current: ProjectSnapshot;
let nextToken: number;
const members = new Set<string>();
function replaceStamp() {
  members.clear();
  current = { ...current, parameter_target_stamp: SECOND, revision: current.revision + 1 };
  store.applyAiSnapshot(current);
}
function calls(command: string) { return invokeMock.mock.calls.filter(([name]) => name === command); }
function setParameter(key: string, raw: string) {
  const preset = current.project.presets[0];
  current = { ...current, revision: current.revision + 1, project: { ...current.project,
    presets: [{ ...preset, params: [...preset.params.filter(([name]) => name !== key), [key, { Number: Number(raw) }]] }] } };
}
function mount() {
  return render(() => <OpenSynthEditor preset={store.project.presets[0]}
    setParam={(name, value, token) => store.setPresetParam("Lead", name, value, token)}
    setParams={(params, replace, token) => store.setPresetParams("Lead", params, replace, token)}
    macroLearn={async () => ({ error: null, result: null })} loadPatch={async () => null}
    noteOn={async () => {}} noteOff={async () => {}} auditionPatch={async () => {}} stopAudition={async () => {}}
    auditioning={() => null} auditionStatus={() => null} libraryPatches={() => []} libraryWarnings={() => []}
    refreshLibrary={async () => null} patchActions={{ rename: async () => null, duplicate: async () => null,
      saveAs: async () => null, saveToLibrary: async () => null, randomize: async () => null }} />);
}
function trigger(key: string) {
  return document.querySelector<HTMLButtonElement>(`[data-param="${key}"] .oc-dropdown-trigger`)!;
}
async function openMenu(key: string) {
  const button = trigger(key);
  if (button.getAttribute("aria-expanded") === "true") fireEvent.click(button);
  fireEvent.click(button);
  // Placement is measured in a microtask; the portal is hidden until it settles.
  return screen.findAllByRole("option");
}
function mono() { return document.querySelector<HTMLInputElement>('[data-param="voice.mono"] input[type="checkbox"]')!; }
function openVoice() { fireEvent.click(screen.getByRole("button", { name: "VOICE" })); }

beforeEach(async () => {
  resetAutomationWriteForTests(); members.clear(); nextToken = 0;
  current = { ...makeSnapshot({ groups: [], markers: [], presets: [PRESET], tracks: [{ ...makeTrack("Lead", 0), preset: "Lead" }] }), parameter_target_stamp: FIRST };
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
    if (command === "scan_plugins") return [];
    if (command === "get_project") return current;
    if (command === "get_transport_state") return TRANSPORT_STOPPED();
    if (command === "get_undo_state") return { can_undo: false, can_redo: false,    };
    if (command === "begin_parameter_gesture" || command === "begin_guarded_synth_param_gesture") {
      if (args?.expectedStamp !== current.parameter_target_stamp) throw new Error("Parameter target changed before gesture admission");
      const token = `synth-owner-${++nextToken}`; members.add(token); return token;
    }
    if (command === "end_owned_undo_gesture") return members.delete(String(args?.token));
    if (command === "begin_preset_macro_preview") return "macro-preview-1";
    if (command === "update_preset_macro_preview") return true;
    if (command === "end_preset_macro_preview") return undefined;
    if (command === "set_preset_param_owned") {
      if (!members.has(String(args?.token))) throw new Error("Expired owner");
      setParameter(String(args?.paramName), String(args?.paramValue)); return current;
    }
    if (command === "update_owned_synth_param_gesture") {
      if (!members.has(String(args?.token))) throw new Error("Expired owner");
      setParameter(String(args?.paramKey), String(args?.physical)); return current;
    }
    if (command === "end_owned_synth_param_gesture") return { closed: members.delete(String(args?.token)), snapshot: current };
    return current;
  });
  await store.initProject();
});
afterEach(() => { cleanup(); resetAutomationWriteForTests(); });

describe("synth discrete parameter admission", () => {
  it.each(["pointerup", "pointercancel", "lostpointercapture"] as const)(
    "ignores hover before %s and saves the last held macro value only on release", async event => {
      current = { ...current, revision: current.revision + 1, project: { ...current.project,
        properties: { ...current.project.properties, control_links: [{
          name: "echo", source: { kind: "preset_macro", preset: "Lead", index: 8 },
          targets: [{ track: "Lead", param: "fx1.factor", formula: "linear", smoothing_ms: 0 }],
        }] } } };
      await store.initProject();
      expect(store.project.properties.control_links?.[0].source.kind).toBe("preset_macro");
      mount();
      fireEvent.click(screen.getByRole("button", { name: /open.*mod/i }));
      const knob = document.getElementById("open-synth-macro-8-button")!;
      synthPointer(knob, "pointerdown", 7, 100);
      expect(calls("begin_preset_macro_preview")).toHaveLength(1);
      synthPointer(window, "pointermove", 7, 20);
      await vi.waitFor(() => expect(calls("update_preset_macro_preview")).toHaveLength(1));
      expect(calls("update_preset_macro_preview")[0][1])
        .toMatchObject({ preset: "Lead", index: 8, value: 0.5, token: "macro-preview-1" });
      expect(calls("set_preset_param_owned")).toHaveLength(0);
      synthPointer(window, "pointermove", 7, 140, { buttons: 0 });
      synthPointer(event === "lostpointercapture" ? knob : window, event, 7, 140);
      await vi.waitFor(() => expect(calls("end_preset_macro_preview")).toHaveLength(1));
      expect(calls("update_preset_macro_preview")).toHaveLength(1);
      const committed = event === "pointerup";
      expect(calls("end_preset_macro_preview")[0][1]).toMatchObject({ committed });
      expect(calls("set_preset_param_owned")).toHaveLength(committed ? 1 : 0);
      expect(current.project.presets[0].params)
        .toEqual(committed ? [["macro.8", { Number: 0.5 }]] : []);
    },
  );

  it.each(["osc.a.waveform", "osc.b.unison"])("retains the menu-open owner for %s and permits a fresh choice", async key => {
    mount();
    const button = trigger(key); const original = button.textContent;
    const oldChoice = (await openMenu(key))[2];
    replaceStamp();
    fireEvent.click(oldChoice);
    for (let index = 0; index < 5; index += 1) await Promise.resolve();
    expect(calls("begin_parameter_gesture")).toHaveLength(0);
    expect(calls("set_preset_param_owned")).toHaveLength(0);
    expect(current.project.presets[0].params).toEqual([]);
    expect(trigger(key).textContent).toBe(original);
    fireEvent.click((await openMenu(key))[2]);
    await vi.waitFor(() => expect(calls("set_preset_param_owned")).toHaveLength(1));
    expect(calls("begin_parameter_gesture")[0][1]).toMatchObject({ expectedStamp: SECOND });
    expect(calls("set_preset_param_owned")[0][1]).toMatchObject({ paramName: key });
  });

  it("does not select into a replacement document that keeps the preset name", async () => {
    mount(); const button = trigger("osc.a.waveform"); const original = button.textContent;
    const choice = (await openMenu("osc.a.waveform"))[2];
    current = { ...current, parameter_target_stamp: SECOND, project: { ...current.project,
      properties: { ...current.project.properties, tempo: 155 } } };
    await store.initProject();
    fireEvent.click(choice);
    for (let index = 0; index < 5; index += 1) await Promise.resolve();
    expect(calls("begin_parameter_gesture")).toHaveLength(0);
    expect(calls("set_preset_param_owned")).toHaveLength(0);
    expect(store.project.properties.tempo).toBe(155);
    expect(store.project.presets[0].params).toEqual([]);
    expect(trigger("osc.a.waveform").textContent).toBe(original);
  });

  it("does not recapture a retired menu for armed automation", async () => {
    mount(); setAutomationWriteArmed(true);
    const oldChoice = (await openMenu("osc.a.waveform"))[2];
    replaceStamp(); fireEvent.click(oldChoice);
    for (let index = 0; index < 5; index += 1) await Promise.resolve();
    expect(calls("begin_guarded_synth_param_gesture")).toHaveLength(0);
    expect(calls("begin_owned_synth_param_gesture")).toHaveLength(0);
    expect(calls("set_preset_param_owned")).toHaveLength(0);
    expect(current.project.presets[0].params).toEqual([]);
    fireEvent.click((await openMenu("osc.a.waveform"))[2]);
    await vi.waitFor(() => expect(calls("end_owned_synth_param_gesture")).toHaveLength(1));
    expect(calls("begin_guarded_synth_param_gesture")[0][1]).toMatchObject({ expectedStamp: SECOND, paramKey: "osc.a.waveform" });
    expect(calls("update_owned_synth_param_gesture")).toHaveLength(1);
  });

  it.each(["pointer", "keyboard", "input"])("rejects a stale checkbox %s and restores its rendered canonical value", async kind => {
    mount(); openVoice(); const input = mono(); expect(input.checked).toBe(false);
    if (kind === "pointer") fireEvent.pointerDown(input, { button: 0 });
    else if (kind === "keyboard") { input.focus(); fireEvent.keyDown(input, { key: " " }); }
    else fireEvent.input(input, { target: { checked: true } });
    replaceStamp(); fireEvent.change(input, { target: { checked: true } });
    for (let index = 0; index < 5; index += 1) await Promise.resolve();
    expect(input.checked).toBe(false);
    expect(calls("begin_parameter_gesture")).toHaveLength(0);
    expect(calls("set_preset_param_owned")).toHaveLength(0);
    expect(current.project.presets[0].params).toEqual([]);
    fireEvent.input(input, { target: { checked: true } }); fireEvent.change(input, { target: { checked: true } });
    await vi.waitFor(() => expect(calls("end_owned_undo_gesture")).toHaveLength(1));
    expect(input.checked).toBe(true);
    expect(calls("set_preset_param_owned")).toHaveLength(1);
    expect(calls("begin_parameter_gesture")[0][1]).toMatchObject({ expectedStamp: SECOND });
    expect(current.project.presets[0].params).toContainEqual(["voice.mono", { Number: 1 }]);
  });

  it("accepts a fresh checkbox AX change without a preceding pointer or key", async () => {
    mount(); openVoice(); const input = mono();
    fireEvent.change(input, { target: { checked: true } });
    await vi.waitFor(() => expect(calls("end_owned_undo_gesture")).toHaveLength(1));
    expect(input.checked).toBe(true);
    expect(calls("begin_parameter_gesture")[0][1]).toMatchObject({ expectedStamp: FIRST });
    expect(current.project.presets[0].params).toContainEqual(["voice.mono", { Number: 1 }]);
  });

  it("does not dispatch a queued checkbox mutation after its source unmounts", async () => {
    const view = mount(); openVoice(); const input = mono();
    fireEvent.change(input, { target: { checked: true } });
    view.unmount();
    for (let index = 0; index < 8; index += 1) await Promise.resolve();
    expect(calls("set_preset_param_owned")).toHaveLength(0);
    expect(current.project.presets[0].params).toEqual([]);
  });
});

describe("authored OpenSynth parameter edits", () => {
  const SCORE_ONLY_ERROR = "This operation edits a score. Use a clip document edit instead.";
  let authoredSnapshot: ProjectSnapshot;
  let stampCounter = 0;

  function makeAuthoredPreset(params: [string, unknown][]): ProjectSnapshot {
    const preset: PresetDef = {
      ...PRESET,
      name: "Tone",
      params: params as PresetDef["params"],
    };
    const authoredParams = params.map(([key, val]) => {
      const segments = key.split(".");
      const authoredVal = typeof val === "object" && val !== null && "String" in val
        ? { Text: (val as { String: string }).String }
        : typeof val === "object" && val !== null && "Array" in val
          ? { Array: (val as { Array: number[] }).Array }
          : typeof val === "object" && val !== null && "Number" in val
            ? { Number: (val as { Number: number }).Number }
            : typeof val === "object" && val !== null && "Bool" in val
              ? { Bool: (val as { Bool: boolean }).Bool }
              : typeof val === "object" && val !== null && "Time" in val
                ? { Seconds: (val as { Time: number }).Time }
                : typeof val === "object" && val !== null && "Percentage" in val
                  ? { Level: { Percent: (val as { Percentage: number }).Percentage } }
                  : { Number: 0 };
      return [{ SchemaPath: segments }, authoredVal];
    });
    const base = makeSnapshot({
      groups: [],
      markers: [],
      presets: [preset],
      tracks: [{ ...makeTrack("Synth", 0), preset: "Tone" }],
    });
    return {
      ...base,
      revision: 1,
      document_start: 1,
      content_epoch: 1,
      save_epoch: 0,
      parameter_target_stamp: `authored-stamp-${++stampCounter}` as ParameterTargetStamp,
      authored: {
        project: {
          presets: [{
            id: 1,
            name: "Tone",
            source: {
              Device: {
                kind: "Builtin",
                plugin: "builtin.open_synth",
                program: null,
                file: null,
                root_note: null,
              },
            },
            params: authoredParams,
            effects: [],
          }],
          clips: [],
          tracks: [],
        },
        playback_gap: null,
        dormant_hosted_automation: [],
      } as unknown as ProjectSnapshot["authored"],
    };
  }

  function applyAuthoredParams(updates: [string, string | null][]) {
    const currentParams = new Map<string, unknown>(authoredSnapshot.project.presets[0].params);
    for (const [key, raw] of updates) {
      if (raw === null) {
        currentParams.delete(key);
      } else if (raw.startsWith("[") && raw.endsWith("]")) {
        currentParams.set(key, { Array: JSON.parse(raw) });
      } else if (raw.startsWith("\"") && raw.endsWith("\"")) {
        currentParams.set(key, { String: JSON.parse(raw) });
      } else if (raw === "true" || raw === "false") {
        currentParams.set(key, { Bool: raw === "true" });
      } else if (/^-?\d+(\.\d+)?%$/.test(raw)) {
        currentParams.set(key, { Percentage: Number(raw.slice(0, -1)) });
      } else if (/^-?\d+(\.\d+)?s$/.test(raw)) {
        currentParams.set(key, { Time: Number(raw.slice(0, -1)) });
      } else if (!Number.isNaN(Number(raw))) {
        currentParams.set(key, { Number: Number(raw) });
      } else {
        currentParams.set(key, { String: raw });
      }
    }
    const next = makeAuthoredPreset([...currentParams.entries()]);
    authoredSnapshot = {
      ...next,
      revision: authoredSnapshot.revision + 1,
      content_epoch: (authoredSnapshot.content_epoch ?? 0) + 1,
    };
    return authoredSnapshot;
  }

  function mountAuthored() {
    return render(() => <OpenSynthEditor
      preset={store.project.presets[0]}
      setParam={(name, value, token) => store.setPresetParam("Tone", name, value, token)}
      setParams={(params, replace, token) => store.setPresetParams("Tone", params, replace, token)}
      macroLearn={(macro, control, token) => store.macroLearn("Tone", macro, control, token)}
      loadPatch={(target, label, params, effects, token) => store.loadSynthPatch(target, label, params, effects, token)}
      noteOn={async () => {}}
      noteOff={async () => {}}
      auditionPatch={async () => {}}
      stopAudition={async () => {}}
      auditioning={() => null}
      auditionStatus={() => null}
      libraryPatches={() => []}
      libraryWarnings={() => []}
      refreshLibrary={async () => null}
      patchActions={{
        rename: async () => null,
        duplicate: async () => null,
        saveAs: async () => null,
        saveToLibrary: async () => null,
        randomize: (token) => store.randomizePreset("Tone", token),
      }}
    />);
  }

  beforeEach(async () => {
    stampCounter = 0;
    authoredSnapshot = makeAuthoredPreset([
      ["fx.count", { Number: 2 }],
      ["fx.1.type", { String: "delay" }],
      ["fx.1.time", { Number: 0.375 }],
      ["fx.2.type", { String: "conv" }],
      ["fx.2.ir_file", { String: "assets/Impulse.wav" }],
    ]);
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "scan_plugins") return [];
      if (command === "get_project") return authoredSnapshot;
      if (command === "get_transport_state") return TRANSPORT_STOPPED();
      if (command === "get_undo_state") return { can_undo: true, can_redo: false };
      if (command === "begin_parameter_gesture" || command === "end_owned_undo_gesture") {
        throw new Error(SCORE_ONLY_ERROR);
      }
      if (command === "clip_edit_preset") {
        const request = args?.request as { action: { kind: string; params?: [string, string | null][] } };
        if (request.action.kind === "set_params" && request.action.params) {
          applyAuthoredParams(request.action.params);
        }
        return authoredSnapshot;
      }
      if (command === "clip_macro_learn") {
        return {
          reply: authoredSnapshot,
          result: { status: "bound", slot: 1, destination: 2, source: 1 },
        };
      }
      return authoredSnapshot;
    });
    await store.initProject();
  });

  it("commits filter routing, FX route batch, IR clear, and macro learn via clip IPCs without score gestures", async () => {
    mountAuthored();

    // 1. Single discrete edit: Sound -> Filter -> Routing -> Reverse serial.
    fireEvent.click(screen.getByRole("button", { name: "FILTER" }));
    const routingOptions = await openMenu("filter.routing");
    const reverseSerial = routingOptions.find((option) => /reverse serial/i.test(option.textContent ?? ""));
    expect(reverseSerial).toBeTruthy();
    fireEvent.click(reverseSerial!);
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(1));
    expect(calls("clip_edit_preset")[0][1]).toMatchObject({
      request: {
        preset_name: "Tone",
        action: { kind: "set_params", params: [["filter.routing", "2"]] },
      },
    });
    expect(calls("begin_parameter_gesture")).toHaveLength(0);

    // 2. Clear convolution impulse and add an FX modulation route (even as parameter_target_stamp rotates).
    fireEvent.click(screen.getByRole("button", { name: "FX" }));
    const clearIr = await screen.findByRole("button", { name: /clear/i });
    fireEvent.click(clearIr);
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(2));
    expect(calls("clip_edit_preset")[1][1]).toMatchObject({
      request: {
        preset_name: "Tone",
        action: { kind: "set_params", params: [["fx.2.ir_file", null]] },
      },
    });

    const addFxRoute = screen.getByRole("button", { name: /add fx route/i });
    fireEvent.click(addFxRoute);
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(3));
    expect(calls("clip_edit_preset")[2][1]).toMatchObject({
      request: {
        preset_name: "Tone",
        action: {
          kind: "set_params",
          params: expect.arrayContaining([["fxmod.1.source", "0"], ["fxmod.1.fx_index", "0"]]),
        },
      },
    });

    // 3. Macro learn uses clip_macro_learn and never touches score gestures.
    fireEvent.click(screen.getByRole("button", { name: "SOUND" }));
    fireEvent.click(screen.getByRole("button", { name: "FILTER" }));
    const learnButton = document.querySelector<HTMLButtonElement>("[data-learn-ui] button.synth-learn-toggle")
      ?? document.querySelector<HTMLButtonElement>("[data-learn-ui] button")!;
    fireEvent.click(learnButton);
    const cutoff = document.querySelector<HTMLElement>('[data-param="filter.cutoff"]')!;
    fireEvent.click(cutoff);
    await vi.waitFor(() => expect(calls("clip_macro_learn")).toHaveLength(1));
    expect(calls("clip_macro_learn")[0][1]).toMatchObject({
      presetName: "Tone",
      macroIndex: 1,
      control: "filter.cutoff",
    });
    expect(calls("begin_parameter_gesture")).toHaveLength(0);
    expect(calls("end_owned_undo_gesture")).toHaveLength(0);
    expect(store.error()).toBeNull();
  });

  it("decodes authored enum labels and percentages, hides score-only automation UI, and ignores write arm", async () => {
    authoredSnapshot = makeAuthoredPreset([
      ["osc.a.waveform", { String: "Triangle" }],
      ["osc.a.level", { Percentage: 70 }],
      ["filter.routing", { String: "reverse_serial" }],
      ["voice.mono", { Bool: false }],
    ]);
    await store.initProject();
    // Even if score write-arm was previously armed, authored mode must never
    // invoke score-only track-lane automation gestures.
    setAutomationWriteArmed(true);
    mountAuthored();

    expect(document.querySelector(".synth-automation-bar")).toBeNull();
    expect(document.querySelector(".control-link-editor")).toBeNull();
    expect(document.querySelector('[data-param="osc.a.waveform"] .oc-dropdown-trigger')?.textContent)
      .toContain("Triangle");
    expect(document.querySelector('[data-param="osc.a.level"] .synth-param-value')?.textContent)
      .toContain("70");

    fireEvent.click(screen.getByRole("button", { name: "FILTER" }));
    expect(document.querySelector('[data-param="filter.routing"] .oc-dropdown-trigger')?.textContent)
      .toContain("Reverse serial");

    // Toggle commits via clip_edit_preset even after parameter_target_stamp rotates.
    openVoice();
    const monoCheckbox = mono();
    expect(monoCheckbox.checked).toBe(false);
    fireEvent.pointerDown(monoCheckbox, { button: 0 });
    authoredSnapshot = {
      ...authoredSnapshot,
      parameter_target_stamp: `authored-stamp-${++stampCounter}` as ParameterTargetStamp,
      revision: authoredSnapshot.revision + 1,
    };
    store.applyAiSnapshot(authoredSnapshot);
    fireEvent.click(monoCheckbox);
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(1));
    expect(calls("clip_edit_preset")[0][1]).toMatchObject({
      request: {
        preset_name: "Tone",
        action: { kind: "set_params", params: [["voice.mono", "1"]] },
      },
    });
    expect(calls("begin_guarded_synth_param_gesture")).toHaveLength(0);
    expect(calls("begin_parameter_gesture")).toHaveLength(0);
  });

  it("displays dimensioned FX params, symbolic FX mod routes, and preserves units on rack rebuild", async () => {
    authoredSnapshot = makeAuthoredPreset([
      ["fx.count", { Number: 3 }],
      ["fx.1.type", { String: "delay" }],
      ["fx.1.time", { Time: 0.375 }],
      ["fx.1.mix", { Percentage: 50 }],
      ["fx.2.type", { String: "compressor" }],
      ["fx.2.attack", { Time: 0.01 }],
      ["fx.2.limiter", { Bool: false }],
      ["fx.3.type", { String: "multiband" }],
      ["fx.3.phase_mode", { String: "dynamic" }],
      ["fxmod.1.source", { String: "LFO 2" }],
      ["fxmod.1.fx_index", { Number: 0 }],
      ["fxmod.1.parameter", { String: "Mix" }],
      ["fxmod.1.amount", { Percentage: 50 }],
    ]);
    await store.initProject();
    mountAuthored();

    fireEvent.click(screen.getByRole("button", { name: "FX" }));
    expect(document.querySelector('[data-param="fx.1.mix"] output')?.textContent).toContain("50");
    expect(document.querySelector('[data-param="fx.2.attack"] output')?.textContent).toContain("10");
    expect(document.querySelector<HTMLInputElement>('[data-param="fx.2.limiter"] input')?.checked)
      .toBe(false);
    expect(document.querySelector('[data-param="fx.3.phase_mode"] .oc-dropdown-trigger')?.textContent)
      .toContain("Dynamic");
    expect(document.querySelector('[data-param="fxmod.1.source"] .oc-dropdown-trigger')?.textContent)
      .toContain("LFO 2");
    expect(document.querySelector('[data-param="fxmod.1.parameter"] .oc-dropdown-trigger')?.textContent)
      .toContain("Mix");

    // Adding another FX module rebuilds the rack batch while keeping units intact.
    const addFxButton = document.querySelector<HTMLButtonElement>(".synth-fx-rack .synth-fx-add-button")!;
    fireEvent.click(addFxButton);
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(1));
    const batch = (calls("clip_edit_preset")[0][1] as { request: { action: { params: [string, string | null][] } } })
      .request.action.params;
    expect(batch).toContainEqual(["fx.1.time", "0.375s"]);
    expect(batch).toContainEqual(["fx.1.mix", "50%"]);
    expect(batch).toContainEqual(["fx.2.attack", "0.01s"]);
  });

  it("shows authored clip usage in PresetEditor detail instead of score track usage", async () => {
    authoredSnapshot = {
      ...makeAuthoredPreset([]),
      project: { ...makeAuthoredPreset([]).project, tracks: [] },
      authored: {
        project: {
          presets: [{
            id: 1,
            name: "Tone",
            source: {
              Device: {
                kind: "Builtin",
                plugin: "builtin.open_synth",
                program: null,
                file: null,
                root_note: null,
              },
            },
            params: [],
            effects: [],
          }],
          clips: [{
            name: "Hook",
            content: { Instrument: { instruments: [{ name: "Lead", preset: "Tone" }] } },
          }],
          tracks: [],
        },
        playback_gap: null,
        dormant_hosted_automation: [],
      } as unknown as ProjectSnapshot["authored"],
    };
    await store.initProject();
    render(() => <PresetEditor />);
    fireEvent.click(screen.getByText("Tone"));
    await vi.waitFor(() => {
      expect(document.body.textContent).toContain("Hook · Lead");
    });
  });

  it("decodes Rust ExactDecimal Seconds wire payloads for Amp ADSR, FX time, and rack reorder", async () => {
    authoredSnapshot = {
      ...makeAuthoredPreset([]),
      authored: {
        project: {
          presets: [{
            id: 1,
            name: "Tone",
            source: {
              Device: {
                kind: "Builtin",
                plugin: "builtin.open_synth",
                program: null,
                file: null,
                root_note: null,
              },
            },
            params: [
              [{ SchemaPath: ["amp", "attack"] }, { Seconds: { mantissa: 12, scale: 2 } }],
              [{ SchemaPath: ["amp", "decay"] }, { Seconds: { exact_mantissa: "400", scale: 3 } }],
              [{ SchemaPath: ["amp", "release"] }, { Seconds: { mantissa: 35, scale: 2 } }],
              [{ SchemaPath: ["fx", "count"] }, { Number: 2 }],
              [{ SchemaPath: ["fx", "1", "type"] }, { Symbol: "delay" }],
              [{ SchemaPath: ["fx", "1", "time"] }, { Seconds: { mantissa: 375, scale: 3 } }],
              [{ SchemaPath: ["fx", "2", "type"] }, { Symbol: "conv" }],
              [{ SchemaPath: ["fx", "2", "ir_file"] }, { Text: "assets/Impulse.wav" }],
            ],
            effects: [],
          }],
          clips: [],
          tracks: [],
        },
        playback_gap: null,
        dormant_hosted_automation: [],
      } as unknown as ProjectSnapshot["authored"],
    };
    await store.initProject();

    render(() => <OpenSynthEditor
      preset={authoredPresetsToDefs(store.authored())[0]}
      setParam={(name, value, token) => store.setPresetParam("Tone", name, value, token)}
      setParams={(params, replace, token) => store.setPresetParams("Tone", params, replace, token)}
      macroLearn={(macro, control, token) => store.macroLearn("Tone", macro, control, token)}
      loadPatch={(target, label, params, effects, token) => store.loadSynthPatch(target, label, params, effects, token)}
      noteOn={async () => {}}
      noteOff={async () => {}}
      auditionPatch={async () => {}}
      stopAudition={async () => {}}
      auditioning={() => null}
      auditionStatus={() => null}
      libraryPatches={() => []}
      libraryWarnings={() => []}
      refreshLibrary={async () => null}
      patchActions={{
        rename: async () => null,
        duplicate: async () => null,
        saveAs: async () => null,
        saveToLibrary: async () => null,
        randomize: (token) => store.randomizePreset("Tone", token),
      }}
    />);

    // Sound -> Amp shows decoded 120ms / 400ms / 350ms rather than catalog defaults.
    fireEvent.click(screen.getByRole("button", { name: "AMP" }));
    expect(document.querySelector('[data-param="amp.attack"] .synth-param-value')?.textContent).toContain("120");
    expect(document.querySelector('[data-param="amp.decay"] .synth-param-value')?.textContent).toContain("400");
    expect(document.querySelector('[data-param="amp.release"] .synth-param-value')?.textContent).toContain("350");

    // FX view shows Delay at 0.375 s; moving Delay down deletes fx.1.time and writes fx.2.time: "0.375s".
    fireEvent.click(screen.getByRole("button", { name: "FX" }));
    expect(document.querySelector('[data-param="fx.1.time"] output')?.textContent).toContain("0.375");
    const moveDown = document.querySelectorAll<HTMLButtonElement>(".synth-fx-module .synth-fx-module-actions button")[1]!;
    fireEvent.click(moveDown);
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(1));
    const batch = (calls("clip_edit_preset")[0][1] as { request: { action: { params: [string, string | null][] } } })
      .request.action.params;
    expect(batch).toContainEqual(["fx.1.time", null]);
    expect(batch).toContainEqual(["fx.2.time", "0.375s"]);
    expect(batch).toContainEqual(["fx.1.type", "conv"]);
    expect(batch).toContainEqual(["fx.2.type", "delay"]);
  });

  it("inspects inherited state-file FX racks, locks destructive edits while pending, and decodes aliases and fxmod percentages", async () => {
    let resolveInspect!: (slots: unknown) => void;
    const inspectPromise = new Promise(resolve => { resolveInspect = resolve; });
    const baseImpl = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "inspect_synth_fx_rack") return inspectPromise;
      return baseImpl(command, args);
    });

    authoredSnapshot = makeAuthoredPreset([
      ["open_synth_state_file", { String: "delay.json" }],
      ["osc.a.unison", { Number: 7 }],
      ["fx.1.time", { Time: 0.375 }],
      ["fxmod.1.source", { String: "LFO 1" }],
      ["fxmod.1.fx_index", { Number: 0 }],
      ["fxmod.1.parameter", { String: "Mix" }],
      ["fxmod.1.amount", { Percentage: 75 }],
    ]);
    await store.initProject();
    mountAuthored();

    // Canonical `osc.a.unison: 7` resolves on the `unison.voices` dropdown control.
    expect(document.querySelector('[data-param="unison.voices"] .oc-dropdown-trigger')?.textContent)
      .toContain("7v");

    // FX tab stays locked while inherited rack inspection is pending.
    fireEvent.click(screen.getByRole("button", { name: "FX" }));
    await vi.waitFor(() => expect(calls("inspect_synth_fx_rack")).toHaveLength(1));
    expect(document.querySelector<HTMLButtonElement>(".synth-fx-rack .synth-fx-add-button")?.disabled).toBe(true);
    // Linear [-1, 1] percentage decoding: 75% -> +0.50 (formatted as +50%, not +75%).
    expect(document.querySelector(".synth-fxmod-amount output")?.textContent).toContain("+50%");

    // Once inspection resolves, Delay displays with live 0.375 s override and Add FX route unlocks.
    resolveInspect([
      { index: 1, kind: "delay", enabled: true, params: [["time", { Number: 0.25 }], ["feedback", { Number: 0.45 }]] },
    ]);
    await vi.waitFor(() => {
      expect(document.querySelector('[data-param="fx.1.time"] output')?.textContent).toContain("0.375");
    });
    expect(document.querySelector<HTMLButtonElement>(".synth-fx-rack .synth-fx-add-button")?.disabled).toBe(false);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: /add fx route/i }).disabled).toBe(false);
  });

  it("adapts hosted parameter identities, bend_range, kit pad levels, and rejects empty exact decimals", () => {
    expect(decodeExactDecimal("")).toBeUndefined();
    expect(decodeExactDecimal("   ")).toBeUndefined();
    expect(decodeExactDecimal({ mantissa: 375, scale: 3 })).toBeCloseTo(0.375, 9);
    expect(decodeExactDecimal({ exact_mantissa: "1250", scale: 3 })).toBeCloseTo(1.25, 9);

    const hosted = authoredPresetToDef({
      name: "Hosted",
      bend_range: 24,
      source: { Device: { kind: "Clap", plugin: "vendor.synth" } },
      params: [[{ Hosted: { label: "Cutoff", id: 7 } }, { Number: 0.5 }]],
      effects: [],
    });
    expect(hosted.bend_range).toBe(24);
    expect(hosted.params).toContainEqual(['"Cutoff"#7', { Number: 0.5 }]);

    const kit = authoredPresetToDef({
      name: "Drums",
      source: {
        Kit: {
          pads: [
            { name: "kick", note: { note: "C", accidental: "Natural", octave: 2 }, gain: { Percent: 50 }, decay: { mantissa: 25, scale: 2 } },
            { name: "ghost", note: { note: "D", accidental: "Natural", octave: 2 }, gain: "Silence" },
          ],
        },
      },
      params: [],
      effects: [],
    });
    const kickGain = kit.params.find(([k]) => k === "pad.kick.gain")?.[1];
    expect(kickGain && "Db" in kickGain ? kickGain.Db : NaN).toBeCloseTo(20 * Math.log10(0.5), 4);
    expect(kit.params).toContainEqual(["pad.kick.decay", { Time: 0.25 }]);
    expect(kit.params).toContainEqual(["pad.ghost.gain", { Db: -120 }]);

    // Implicit `source: builtin` without `plugin:` defaults to OpenSynth, and
    // `Semitones` values convert cleanly to `Cents` (* 100).
    const implicit = authoredPresetToDef({
      name: "Implicit",
      source: { Device: { kind: "Builtin", plugin: null } },
      params: [[{ SchemaPath: ["osc", "a", "detune"] }, { Semitones: 0.5 }]],
      effects: [],
    });
    expect(implicit.plugin).toBe("builtin.open_synth");
    expect(implicit.params).toContainEqual(["osc.a.detune", { Cents: 50 }]);
  });

  it("defers inherited FX inspection to the FX tab, skips re-inspect on scalar edits/undo, and honors sparse slots and fx.count", async () => {
    const baseImpl = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: Record<string, unknown>) => {
      if (command === "inspect_synth_fx_rack") {
        return [
          { index: 1, kind: "delay", enabled: true, params: [["time", { Number: 0.25 }], ["feedback", { Number: 0.45 }]] },
          { index: 3, kind: "reverb", enabled: true, params: [["mix", { Number: 0.3 }]] },
        ];
      }
      return baseImpl(command, args);
    });

    authoredSnapshot = makeAuthoredPreset([
      ["open_synth_state_file", { String: "delay.json" }],
      ["fx.3.type", { String: "verb" }],
    ]);
    await store.initProject();
    mountAuthored();

    // 1. On SOUND tab, no FX rack inspection is issued.
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(calls("inspect_synth_fx_rack")).toHaveLength(0);

    // 2. Switching to FX tab inspects once and maps sparse slot index 3 to `fx.3.*`.
    fireEvent.click(screen.getByRole("button", { name: "FX" }));
    await vi.waitFor(() => expect(calls("inspect_synth_fx_rack")).toHaveLength(1));
    await vi.waitFor(() => {
      expect(document.querySelector('[data-param="fx.1.time"] output')?.textContent).toContain("0.25");
      expect(document.querySelector('[data-param="fx.3.mix"] output')?.textContent).toContain("30");
    });

    // 3. Scalar edit on `fx.1.time` updates display immediately with 0 extra inspections,
    //    and undoing reverts to the base 0.25 s with 0 extra inspections.
    const nextSnapshot = applyAuthoredParams([["fx.1.time", "0.375s"]]);
    store.applyAiSnapshot(nextSnapshot);
    await vi.waitFor(() => {
      expect(document.querySelector('[data-param="fx.1.time"] output')?.textContent).toContain("0.375");
    });
    expect(calls("inspect_synth_fx_rack")).toHaveLength(1);

    const undoneSnapshot = applyAuthoredParams([["fx.1.time", null]]);
    store.applyAiSnapshot(undoneSnapshot);
    await vi.waitFor(() => {
      expect(document.querySelector('[data-param="fx.1.time"] output')?.textContent).toContain("0.25");
    });
    expect(calls("inspect_synth_fx_rack")).toHaveLength(1);
  });

  it("honors fx.count: 0 and resolves FX type aliases and numeric strings", async () => {
    authoredSnapshot = makeAuthoredPreset([
      ["fx.count", { Number: 0 }],
      ["fx.1.mix", { Percentage: 50 }],
    ]);
    await store.initProject();
    mountAuthored();
    fireEvent.click(screen.getByRole("button", { name: "FX" }));
    expect(document.querySelectorAll(".synth-fx-module")).toHaveLength(0);

    // Updating to alias/numeric `fx.1.type: "echo"` and `fx.2.type: "4"` renders both slots.
    const updated = applyAuthoredParams([
      ["fx.count", "2"],
      ["fx.1.type", "\"echo\""],
      ["fx.2.type", "\"4\""],
    ]);
    store.applyAiSnapshot(updated);
    await vi.waitFor(() => {
      expect(document.querySelectorAll(".synth-fx-module")).toHaveLength(2);
    });
  });

  it("commits LFO preset stamp batch (Mod -> LFOs -> Triangle) via clip IPC without score gestures", async () => {
    authoredSnapshot = makeAuthoredPreset([
      ["lfo.shape", { Number: 1 }],
      ["lfo.shape.points", { Number: 5 }],
      ["lfo.shape.x", { Array: [0, 0.25, 0.5, 0.75, 1] }],
      ["lfo.shape.y", { Array: [0, 0.75, 1, 0.35, 0] }],
      ["lfo.shape.curve", { Array: [0.5, 0.5, 0.5, 0.5, 0.5] }],
    ]);
    await store.initProject();
    mountAuthored();

    fireEvent.click(screen.getByRole("button", { name: "MOD" }));
    fireEvent.click(screen.getByRole("button", { name: "LFOS" }));
    expect(document.querySelectorAll(".synth-lfo-curve-editor .curve-canvas-node")).toHaveLength(5);

    const triangle = document.querySelector<HTMLButtonElement>('[data-curve-preset="triangle"]')!;
    expect(triangle).toBeTruthy();
    fireEvent.click(triangle);

    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(1));
    expect(calls("clip_edit_preset")[0][1]).toMatchObject({
      request: {
        preset_name: "Tone",
        action: {
          kind: "set_params",
          params: expect.arrayContaining([
            ["lfo.shape.points", "3"],
            ["lfo.shape.x", expect.stringContaining("[")],
            ["lfo.shape.y", expect.stringContaining("[")],
            ["lfo.shape.curve", expect.stringContaining("[")],
          ]),
        },
      },
    });
    await vi.waitFor(() =>
      expect(document.querySelectorAll(".synth-lfo-curve-editor .curve-canvas-node")).toHaveLength(3),
    );
    expect(calls("begin_parameter_gesture")).toHaveLength(0);
    expect(calls("end_owned_undo_gesture")).toHaveLength(0);
    expect(store.error()).toBeNull();
  });

  it("infers LFO point count when shape.points is omitted and clears competing lfo*.waveform on edit", async () => {
    authoredSnapshot = makeAuthoredPreset([
      ["lfo.waveform", { Number: 2 }],
      ["lfo.shape.x", { Array: [0, 0.2, 0.5, 0.8, 1] }],
      ["lfo.shape.y", { Array: [0, 1, 0.15, 0.85, 0] }],
      ["lfo.shape.curve", { Array: [0.5, 0.5, 0.5, 0.5, 0.5] }],
      ["lfo2.waveform", { Number: 2 }],
      ["lfo2.shape.x", { Array: [0, 0.25, 0.5, 0.75, 1] }],
      ["lfo2.shape.y", { Array: [0, 0.9, 0.2, 0.8, 0] }],
    ]);
    await store.initProject();
    mountAuthored();

    // Amp page LFO 1 infers all 5 breakpoints instead of truncating to default 3.
    fireEvent.click(screen.getByRole("button", { name: "AMP" }));
    const ampNodes = document.querySelectorAll<HTMLButtonElement>(".synth-lfo-curve-editor .curve-canvas-node");
    expect(ampNodes).toHaveLength(5);

    // Nudging point 2 preserves all 5 breakpoints and atomically clears competing `lfo.waveform`.
    fireEvent.keyDown(ampNodes[1], { key: "ArrowUp" });
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(1));
    const batch1 = (calls("clip_edit_preset")[0][1] as { request: { action: { params: [string, string | null][] } } })
      .request.action.params;
    expect(batch1).toContainEqual(["lfo.shape.points", "5"]);
    expect(batch1).toContainEqual(["lfo.waveform", null]);

    // Mod -> LFOs -> LFO 2 also infers 5 points and clears `lfo2.waveform` on preset stamp.
    fireEvent.click(screen.getByRole("button", { name: "MOD" }));
    fireEvent.click(screen.getByRole("button", { name: "LFOS" }));
    const picker = document.querySelector<HTMLButtonElement>(".synth-lfo-picker .oc-dropdown-trigger")!;
    fireEvent.click(picker);
    const lfo2Option = await screen.findByRole("option", { name: "LFO 2" });
    fireEvent.click(lfo2Option);
    await vi.waitFor(() => {
      expect(document.querySelectorAll(".synth-lfo-curve-editor .curve-canvas-node")).toHaveLength(5);
    });
    const pluck = document.querySelector<HTMLButtonElement>('[data-curve-preset="pluck"]')!;
    fireEvent.click(pluck);
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(2));
    const batch2 = (calls("clip_edit_preset")[1][1] as { request: { action: { params: [string, string | null][] } } })
      .request.action.params;
    expect(batch2).toContainEqual(["lfo2.waveform", null]);
    expect(batch2).toContainEqual(["lfo2.shape.points", "2"]);
  });

  it("renders legacy lfo.waveform Smooth as Path mode, preserves shape=1 on node edit, and clears waveform on shape select", async () => {
    authoredSnapshot = makeAuthoredPreset([
      ["lfo.waveform", { String: "Smooth" }],
      ["lfo.shape.x", { Array: [0, 0.25, 0.5, 0.75] }],
      ["lfo.shape.y", { Array: [0, 1, 0.2, 0.8] }],
      ["lfo2.waveform", { Number: 3 }],
    ]);
    await store.initProject();
    mountAuthored();

    fireEvent.click(screen.getByRole("button", { name: "AMP" }));
    // Smooth implies Path mode (shapeType=1), hiding midpoint bend diamonds and showing Path in dropdown.
    expect(document.querySelectorAll(".synth-lfo-curve-editor .curve-canvas-midpoint")).toHaveLength(0);
    expect(document.querySelector('[data-param="lfo.shape"] .oc-dropdown-trigger')?.textContent)
      .toContain("Path");

    // Nudging a node keeps Path mode (`lfo.shape: "1"`) while clearing legacy `lfo.waveform`.
    const ampNodes = document.querySelectorAll<HTMLButtonElement>(".synth-lfo-curve-editor .curve-canvas-node");
    fireEvent.keyDown(ampNodes[1], { key: "ArrowDown" });
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(1));
    const batch1 = (calls("clip_edit_preset")[0][1] as { request: { action: { params: [string, string | null][] } } })
      .request.action.params;
    expect(batch1).toContainEqual(["lfo.shape", "1"]);
    expect(batch1).toContainEqual(["lfo.waveform", null]);

    // LFO 2 with legacy Square waveform (3) and no shape arrays displays 4 Square nodes,
    // and switching its shape dropdown clears `lfo2.waveform`.
    fireEvent.click(screen.getByRole("button", { name: "MOD" }));
    fireEvent.click(screen.getByRole("button", { name: "LFOS" }));
    const picker = document.querySelector<HTMLButtonElement>(".synth-lfo-picker .oc-dropdown-trigger")!;
    fireEvent.click(picker);
    fireEvent.click(await screen.findByRole("option", { name: "LFO 2" }));
    await vi.waitFor(() => {
      expect(document.querySelectorAll(".synth-lfo-curve-editor .curve-canvas-node")).toHaveLength(4);
    });
    const shapePicker = document.querySelector<HTMLButtonElement>('[data-param="lfo2.shape"] .oc-dropdown-trigger')!;
    fireEvent.click(shapePicker);
    fireEvent.click(await screen.findByRole("option", { name: "Chaos A" }));
    await vi.waitFor(() => expect(calls("clip_edit_preset")).toHaveLength(2));
    const batch2 = (calls("clip_edit_preset")[1][1] as { request: { action: { params: [string, string | null][] } } })
      .request.action.params;
    expect(batch2).toContainEqual(["lfo2.shape", "2"]);
    expect(batch2).toContainEqual(["lfo2.waveform", null]);
  });
});
