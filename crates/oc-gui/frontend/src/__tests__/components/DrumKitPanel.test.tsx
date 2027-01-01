import { beforeEach, describe, expect, it } from "vitest";
import { fireEvent, render, waitFor } from "@solidjs/testing-library";
import { createOwnedUndoFixture, invokeMock, openDialogMock, makeSnapshot, makeTrack } from "../setup";
import { store } from "../../stores/project";
import { DrumKitPanel } from "../../components/DrumKitPanel";
import type { ParamValue, PresetDef } from "../../types/project";

const KIT_NAME = "Basic Kit";

function kitPreset(): PresetDef {
  const params: [string, ParamValue][] = [
    ["pad.kick.note", { Number: 36 }],
    ["pad.kick.gain", { Db: 0 }],
    ["pad.kick.one_shot", { Bool: true }],
    ["pad.snare.note", { Number: 38 }],
    ["pad.snare.one_shot", { Bool: true }],
    ["layer.kick.0.low", { Number: 1 }],
    ["layer.kick.0.high", { Number: 127 }],
    ["layer.kick.0.sample", { String: "samples/kick.wav" }],
    ["layer.snare.0.low", { Number: 1 }],
    ["layer.snare.0.high", { Number: 127 }],
    ["layer.snare.0.sample", { String: "samples/snare.wav" }],
  ];
  return {
    name: KIT_NAME,
    source: "builtin",
    plugin: "builtin.drumkit",
    program: null,
    patch: null,
    file: null,
    root_note: null,
    extends: null,
    params,
    effects: [],
  };
}

function snapshot() {
  const track = {
    ...makeTrack("Drums", 0),
    instrument: { category: "drums", name: "drumkit" },
    preset: KIT_NAME,
    phrases: [],
  };
  return makeSnapshot({ presets: [kitPreset()], tracks: [track] });
}

beforeEach(async () => {
  invokeMock.mockClear();
  const owned = createOwnedUndoFixture();
  invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
    const ownership = owned.route(cmd, args);
    if (ownership) return ownership.value;
    cmd = owned.mutation(cmd, args);
    if (cmd === "scan_plugins") return [];
    if (cmd === "get_transport_state") {
      return { playing: false, position_beats: 0, position_seconds: 0, duration_seconds: 0 };
    }
    if (cmd === "get_midi_activity") {
      return { running: false, events: 0, last: null, error: null, audition_active: false };
    }
    if (cmd === "get_project" || cmd === "set_preset_params") return snapshot();
    if (cmd === "set_loop_region" || cmd === "preview_drum_pad" || cmd === "release_web_audio") return undefined;
    if (cmd === "get_undo_state") return { can_undo: false, can_redo: false,    };
    throw new Error(`Unexpected drum-panel fixture command: ${cmd}`);
  });
  await store.initProject();
  store.setSelectedTrackIndex(0);
});

describe("DrumKitPanel", () => {
  it("renders a 16-slot grid with names and samples", () => {
    const { container, getByText } = render(() => <DrumKitPanel />);
    expect(container.querySelectorAll(".drum-pad").length).toBe(16);
    expect(getByText("kick")).toBeInTheDocument();
    expect(getByText("snare")).toBeInTheDocument();
    const sample = getByText("kick.wav");
    fireEvent.click(getByText("List"));
    expect(sample.closest(".drumkit-grid")).toHaveClass("drumkit-list");
    fireEvent.keyDown(getByText("kick"), { key: "ArrowRight" });
    expect(container.querySelector('[data-pad-slot="1"]')).toHaveFocus();
    expect(invokeMock.mock.calls.some(([cmd]) => cmd === "preview_drum_pad")).toBe(false);
  });

  it("auditions a pad through the backend and flashes it", async () => {
    const { getByText, container } = render(() => <DrumKitPanel />);
    fireEvent.click(getByText("kick"));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("preview_drum_pad", {
        presetName: KIT_NAME,
        note: 36,
        velocity: 110,
        startPaused: true,
      }),
    );
    const pad = container.querySelector('[data-pad-slot="0"]');
    expect(pad?.classList.contains("flashing")).toBe(true);
  });

  it("edits a pad through the preset mutation path", async () => {
    const { getByText, getByLabelText } = render(() => <DrumKitPanel />);
    fireEvent.click(getByText("kick"));
    const gain = getByLabelText("Gain dB") as HTMLInputElement;
    fireEvent.change(gain, { target: { value: "-6" } });
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(([cmd]) => cmd === "set_preset_params_owned");
      expect(call).toBeTruthy();
      expect(call![1].token).toEqual(expect.any(String));
      const params = call![1].params as [string, string | null][];
      expect(call![1].name).toBe(KIT_NAME);
      expect(params).toEqual([["pad.kick.gain", "-6dB"]]);
    });
  });

  it("creates a named kit through the preset owner", async () => {
    const { getByText, getByRole } = render(() => <DrumKitPanel />);
    fireEvent.click(getByText("+ New kit"));
    const input = getByRole("textbox");
    fireEvent.input(input, { target: { value: "Room" } });
    fireEvent.click(getByText("New kit"));
    await waitFor(() => expect(invokeMock.mock.calls.some(([cmd, args]) =>
      cmd === "add_preset" && args.name === "Room" && args.plugin === "builtin.drumkit")).toBe(true));
  });

  it("adds a sample on the displayed free note without replacing a matching name", async () => {
    openDialogMock.mockResolvedValueOnce("/media/kick.wav");
    const { container } = render(() => <DrumKitPanel />);
    const slot = container.querySelector<HTMLButtonElement>('[data-pad-slot="3"]')!;
    fireEvent.click(slot);
    await waitFor(() => {
      const args = invokeMock.mock.calls.find(([cmd]) => cmd === "set_preset_params_owned")?.[1];
      expect(args?.params).toContainEqual(["pad.kick_2.note", "37"]);
      expect(args?.params).toContainEqual(["layer.kick_2.0.sample", "/media/kick.wav"]);
    });
  });

  it("loads a dropped sample onto the pad under the cursor", async () => {
    const { container } = render(() => <DrumKitPanel />);
    fireEvent.input(container.querySelector("input[type=search]")!, { target: { value: "snAre.wav" } });
    expect(container.querySelectorAll(".drum-pad")).toHaveLength(1);
    const snareSlot = container.querySelector('[data-pad-slot="1"]')!;
    const file = new File(["x"], "snare_hit.wav", { type: "audio/wav" });
    fireEvent.drop(snareSlot, { dataTransfer: { files: [file] } });
    await waitFor(() => {
      const call = invokeMock.mock.calls.find(([cmd]) => cmd === "set_preset_params_owned");
      expect(call).toBeTruthy();
      expect(call![1].token).toEqual(expect.any(String));
      const params = call![1].params as [string, string | null][];
      expect(params).toContainEqual(["layer.snare.0.sample", "snare_hit.wav"]);
    });
  });
});
