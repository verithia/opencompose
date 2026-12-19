/**
 * The floating clip gain window: one instance, Basic sliders and the optional
 * point envelope. Backend writes go through set_audio_clip_envelope.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import {
  TRANSPORT_STOPPED,
  getLastCallArgs,
  invokeMock,
  makeAudioClip,
  makeSnapshot,
  makeTrack,
} from "../setup";
import { GainEnvelopeWindow } from "../../components/GainEnvelopeWindow";
import { gainEnvelopeWindow } from "../../stores/gainEnvelopeWindow";
import { store } from "../../stores/project";
import { resetPeaks } from "../../stores/audioPeaks";
import type { AudioClip } from "../../types/project";

function peakPayload(frames: number, rate = 48_000): string {
  const bytes = new Uint8Array(50);
  const view = new DataView(bytes.buffer);
  bytes.set([0x4f, 0x43, 0x50, 0x4b], 0);
  view.setUint8(4, 1);
  view.setUint32(14, rate, true);
  view.setBigUint64(18, BigInt(frames), true);
  view.setUint32(26, 20, true);
  view.setUint32(30, 256, true);
  view.setUint32(34, 1, true);
  view.setFloat32(38, -0.5, true);
  view.setFloat32(42, 0.5, true);
  view.setFloat32(46, 0.25, true);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

function snapshot(
  points?: { position: number; gain_db: number }[],
  overrides?: Partial<AudioClip>,
) {
  const clip = makeAudioClip({
    track: "tape",
    gain_db: -3,
    fade_in_seconds: 0.08,
    fade_out_seconds: 0.25,
    crossfade_seconds: 0,
    ...(points ? { gain_envelope: points } : {}),
    ...overrides,
  });
  return makeSnapshot({
    tracks: [makeTrack("tape", 0)],
    patterns: [],
    properties: {
      ...makeSnapshot().project.properties,
      audio_clips: [clip],
    },
  });
}

async function mount(
  points?: { position: number; gain_db: number }[],
  overrides?: Partial<AudioClip>,
  peakFrames?: number,
) {
  let current = snapshot(points, overrides);
  invokeMock.mockImplementation(async (command: string, args?: unknown) => {
    if (command === "get_project") return JSON.parse(JSON.stringify(current));
    if (command === "get_transport_state") return { ...TRANSPORT_STOPPED(), position_beats: 0 };
    if (command === "audio_clip_peaks") return peakFrames ? peakPayload(peakFrames) : "";
    if (command === "preview_audio_clip_source") return { audio: { mime: "audio/wav", base64: "UklGRg==" } };
    if (command === "audio_clip_transients") return {
      source_duration_seconds: 4,
      analyzed_end_seconds: 0.325,
      resolution_seconds: 0.005,
      transients: [
        { source_seconds: 0.29, strength: 0.9 },
        { source_seconds: 0.24, strength: 0.2 },
      ],
    };
    if (command === "set_audio_clip_envelope") {
      const typed = args as {
        clipIndex: number;
        gainDb?: number;
        fadeInSeconds?: number;
        fadeOutSeconds?: number;
        crossfadeSeconds?: number;
        gainEnvelope?: unknown;
      };
      const clip = current.project.properties.audio_clips![typed.clipIndex];
      if (typed.gainDb !== undefined) clip.gain_db = typed.gainDb;
      if (typed.fadeInSeconds !== undefined) clip.fade_in_seconds = typed.fadeInSeconds;
      if (typed.fadeOutSeconds !== undefined) clip.fade_out_seconds = typed.fadeOutSeconds;
      if (typed.crossfadeSeconds !== undefined) clip.crossfade_seconds = typed.crossfadeSeconds;
      if (typed.gainEnvelope !== undefined) {
        clip.gain_envelope = typed.gainEnvelope as typeof clip.gain_envelope;
      }
      current = { ...current, project: { ...current.project } };
      return JSON.parse(JSON.stringify(current));
    }
    return JSON.parse(JSON.stringify(current));
  });
  await store.initProject();
  gainEnvelopeWindow.open(0, "basic");
  const view = render(() => <GainEnvelopeWindow />);
  await waitFor(() => expect(document.querySelector(".gain-envelope-window")).toBeTruthy());
  return view;
}

function dbPercent(db: number): number {
  const clamped = Math.max(-60, Math.min(24, db));
  return ((24 - clamped) / 84) * 100;
}

function envelopePolyline(): { x: number; y: number }[] {
  const points = document.querySelector(".gain-env-line polyline")?.getAttribute("points") ?? "";
  return points.trim().split(/\s+/).filter(Boolean).map((pair) => {
    const [x, y] = pair.split(",").map(Number);
    return { x, y };
  });
}

beforeEach(() => {
  invokeMock.mockClear();
  resetPeaks();
  gainEnvelopeWindow.close();
});

afterEach(() => {
  cleanup();
  resetPeaks();
  gainEnvelopeWindow.close();
  vi.useRealTimers();
});

describe("gain envelope window", () => {
  it("protects typed gain-window placement input during a project decision", async () => {
    await mount();
    const start = screen.getByLabelText<HTMLInputElement>("Start time (s)");
    const nudge = screen.getByLabelText<HTMLInputElement>("Nudge (ms)");
    fireEvent.input(start, { target: { value: "2.125" } });
    fireEvent.input(nudge, { target: { value: "3.5" } });
    expect(store.hasPendingInput()).toBe(true);
    expect(store.acceptsTerminalEdit(store.projectRevision)).toBe(false);

    const answer = store.confirmDiscardChanges();
    expect(store.unsavedPrompt()).not.toBeNull();
    store.answerUnsavedPrompt("cancel");
    await expect(answer).resolves.toBe(false);
    expect(start.value).toBe("2.125");
    expect(nudge.value).toBe("3.5");
    expect(getLastCallArgs("audio_clip_set_placement")).toBeUndefined();

    fireEvent.input(start, { target: { value: "0" } });
    expect(store.hasPendingInput()).toBe(true);
    fireEvent.input(nudge, { target: { value: "1" } });
    expect(store.hasPendingInput()).toBe(false);
  });

  it("sets an exact start and nudges placement through the shared operation", async () => {
    await mount();
    const start = screen.getByLabelText("Start time (s)");
    fireEvent.input(start, { target: { value: "1.234567" } });
    fireEvent.click(screen.getByRole("button", { name: "Set start" }));
    await waitFor(() => expect(getLastCallArgs("audio_clip_set_placement")).toMatchObject({
      clipIndex: 0, startSeconds: 1.234567,
    }));
    await waitFor(() => expect((screen.getByRole("button", { name: "Earlier" }) as HTMLButtonElement).disabled).toBe(false));
    const nudge = screen.getByLabelText("Nudge (ms)");
    fireEvent.input(nudge, { target: { value: "2.5" } });
    await waitFor(() => expect((screen.getByRole("button", { name: "Earlier" }) as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "Earlier" }));
    await waitFor(() => expect(getLastCallArgs("audio_clip_set_placement")).toMatchObject({
      clipIndex: 0, nudgeMs: -2.5,
    }));
    expect(getLastCallArgs("set_audio_clip_offset")).toBeUndefined();
  });

  it("prepares a stereo source excerpt without applying clip edits", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    const details = document.querySelector<HTMLDetailsElement>(".clip-source-preview")!;
    details.open = true;
    fireEvent(details, new Event("toggle"));
    const start = screen.getByLabelText("Source start (s)");
    fireEvent.input(start, { target: { value: "1.25" } });
    expect(fireEvent.keyDown(start, { key: "Enter" })).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Load audio" }));
    await waitFor(() => expect(details.querySelector("audio")?.getAttribute("src")).toBe("data:audio/wav;base64,UklGRg=="));
    expect(getLastCallArgs("preview_audio_clip_source")).toMatchObject({
      clipIndex: 0, sourceStartSeconds: 1.25, durationSeconds: 5,
    });
    expect(getLastCallArgs("set_audio_clip_playback")).toBeUndefined();
    const audio = details.querySelector("audio")!;
    const pause = vi.spyOn(audio, "pause").mockImplementation(() => {});
    Object.defineProperty(audio, "paused", { value: false });
    details.open = false;
    fireEvent(details, new Event("toggle"));
    expect(details.querySelector("audio")).toBeNull();
    expect(pause).toHaveBeenCalledOnce();
  });

  it("bypasses processing while submitting the existing warp settings", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    fireEvent.click(screen.getByRole("button", { name: "Add marker" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Bypass processing" }));
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    await waitFor(() => expect(getLastCallArgs("set_audio_clip_playback")).toMatchObject({
      playback: {
        bypass_processing: true,
        stretch_mode: "musical",
        warp_markers: [{ source_seconds: 0.25, target_seconds: 0.25 }],
      },
    }));
  });

  it("snaps only the source time to the nearest measured attack", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    fireEvent.click(screen.getByRole("button", { name: "Add marker" }));
    fireEvent.click(screen.getByRole("button", { name: "Snap source to nearby transient" }));
    await waitFor(() => expect((screen.getByLabelText("Source (s)") as HTMLInputElement).value).toBe("0.24"));
    expect(getLastCallArgs("audio_clip_transients")).toMatchObject({
      clipIndex: 0, sourceStartSeconds: 0.175, durationSeconds: expect.closeTo(0.15),
    });
    expect(getLastCallArgs("set_audio_clip_playback")).toBeUndefined();
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    await waitFor(() => expect(getLastCallArgs("set_audio_clip_playback")).toMatchObject({
      playback: { warp_markers: [{ source_seconds: 0.24, target_seconds: 0.25 }] },
    }));
  });

  it("applies the speed and pitch together to the opened audio clip", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    fireEvent.input(screen.getByLabelText("Speed (×)"), { target: { value: "2" } });
    fireEvent.input(screen.getByLabelText("Pitch (semitones)"), { target: { value: "-3.5" } });
    fireEvent.input(screen.getByLabelText("Formant shift (semitones)"), { target: { value: "2" } });
    fireEvent.click(screen.getByLabelText("Preserve formants when pitching"));
    fireEvent.click(screen.getByRole("button", { name: "Add marker" }));
    fireEvent.change(screen.getByLabelText("Target (s)"), { target: { value: "0.5" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    await waitFor(() => expect(getLastCallArgs("set_audio_clip_playback")).toMatchObject({
      clipIndex: 0,
      playback: {
        stretch: 0.5, pitch: -3.5, stretch_mode: "musical", tempo_follow: undefined,
        formant: 2, preserve_formants: true,
        warp_markers: [{ source_seconds: 0.25, target_seconds: 0.5 }],
      },
    }));
  });

  it("sends the tempo follow flag only when the checkbox changed", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    await waitFor(() => expect(getLastCallArgs("set_audio_clip_playback")).toBeDefined());
    const first = getLastCallArgs("set_audio_clip_playback")!.playback as Record<string, unknown>;
    expect(first.tempo_follow).toBeUndefined();
    expect(first.stretch).toBe(1);
    await waitFor(() => expect((screen.getByRole("button", { name: "Apply" }) as HTMLButtonElement).disabled).toBe(false));
    const follow = screen.getByRole("checkbox", { name: "Fit entire source to clip" }) as HTMLInputElement;
    fireEvent.click(follow);
    await waitFor(() => expect(follow.checked).toBe(true));
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    await waitFor(() => expect((getLastCallArgs("set_audio_clip_playback")!.playback as Record<string, unknown>).tempo_follow).toBe(true));
    const second = getLastCallArgs("set_audio_clip_playback")!.playback as Record<string, unknown>;
    expect(second.stretch).toBeUndefined();
  });

  it("fits the cropped audio instead of restating the speed", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    fireEvent.click(screen.getByRole("button", { name: "Fit cropped audio to clip" }));
    await waitFor(() => expect(getLastCallArgs("set_audio_clip_playback")).toMatchObject({
      playback: { fit_crop: true, stretch: undefined },
    }));
  });

  it("keeps pitch and warp anchors editable in varispeed", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    fireEvent.input(screen.getByLabelText("Pitch (semitones)"), { target: { value: "3" } });
    fireEvent.click(screen.getByRole("button", { name: "Add marker" }));
    fireEvent.click(screen.getByRole("checkbox", { name: "Keep Pitch" }));
    // Tape speed changes the pitch; the pitch field transposes on top of it.
    expect(screen.getByLabelText("Pitch (semitones)")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Add marker" })).toBeTruthy();
    fireEvent.input(screen.getByLabelText("Speed (×)"), { target: { value: "0.5" } });
    fireEvent.click(screen.getByRole("button", { name: "Apply" }));
    await waitFor(() => expect(getLastCallArgs("set_audio_clip_playback")).toMatchObject({
      playback: {
        stretch_mode: "varispeed", stretch: 2, pitch: 3,
        warp_markers: [{ source_seconds: 0.25, target_seconds: 0.25 }],
      },
    }));
  });

  it("keeps one window even when opened again", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "env");
    expect(document.querySelectorAll(".gain-envelope-window")).toHaveLength(1);
  });

  it("keeps the editor for an edit to the same clip and closes it when another clip takes its index", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    const updated = snapshot();
    updated.revision = store.projectRevision + 1;
    const clips = updated.project.properties.audio_clips!;
    clips[0].pitch = 4;
    clips.push(makeAudioClip({ name: "Another clip", track: "tape" }));
    expect(store.applyAiSnapshot(updated)).toBe(true);
    expect((screen.getByLabelText("Pitch (semitones)") as HTMLInputElement).value).toBe("4");

    const shifted = structuredClone(updated);
    shifted.revision += 1;
    shifted.project.properties.audio_clips!.shift();
    expect(store.applyAiSnapshot(shifted)).toBe(true);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("closes the editor when opening a project with a clip of the same name", async () => {
    await mount();
    gainEnvelopeWindow.open(0, "playback");
    fireEvent.input(screen.getByLabelText("Pitch (semitones)"), { target: { value: "5" } });
    const replacement = snapshot();
    replacement.file_path = "/another/project.ocp";
    invokeMock.mockImplementation(async (command: string) =>
      command === "get_transport_state" ? TRANSPORT_STOPPED() : replacement);

    await store.openFile(replacement.file_path);

    expect(store.filePath()).toBe(replacement.file_path);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(getLastCallArgs("set_audio_clip_playback")).toBeUndefined();
  });

  it("closes from its close button", async () => {
    await mount();
    fireEvent.click(document.querySelector(".gain-envelope-close") as HTMLElement);
    expect(document.querySelector(".gain-envelope-window")).toBeNull();
  });

  it("moves the window by dragging its title", async () => {
    await mount();
    const panel = document.querySelector(".gain-envelope-window") as HTMLElement;
    const title = document.querySelector(".gain-envelope-title") as HTMLElement;
    const before = panel.style.left;
    fireEvent.pointerDown(title, { button: 0, pointerId: 1, clientX: 500, clientY: 110 });
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 560, clientY: 150 });
    fireEvent.pointerUp(window, { pointerId: 1, clientX: 560, clientY: 150 });
    expect(panel.style.left).not.toBe(before);
  });

  it("drags an interior envelope point", async () => {
    const initialPoints = [
      { position: 0, gain_db: 0 },
      { position: 1.875, gain_db: -6 },
      { position: 3.75, gain_db: 0 },
    ];
    await mount(initialPoints);
    const revision = store.projectRevision;
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    const plot = document.querySelector(".gain-env-plot") as HTMLElement;
    plot.getBoundingClientRect = () =>
      ({ left: 0, top: 0, width: 200, height: 200, right: 200, bottom: 200, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;
    const points = document.querySelectorAll("[data-envelope-point]");
    expect(points).toHaveLength(3);
    const target = points[1] as HTMLElement;
    fireEvent.pointerDown(target, { button: 0, pointerId: 1, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 100, clientY: 160 });
    const newer = snapshot(initialPoints);
    newer.revision = revision + 1;
    expect(store.applyAiSnapshot(newer)).toBe(true);
    fireEvent.pointerUp(window, { pointerId: 1, clientX: 100, clientY: 160 });
    await waitFor(() => {
      expect(getLastCallArgs("set_audio_clip_envelope")?.expectedRevision).toBe(revision);
      const envelope = getLastCallArgs("set_audio_clip_envelope")?.gainEnvelope as
        | { position: number; gain_db: number }[]
        | undefined;
      expect(envelope?.[1].gain_db).toBeLessThan(-20);
    });
  });

  it("removes an interior point on double-click", async () => {
    await mount([
      { position: 0, gain_db: 0 },
      { position: 1.875, gain_db: -6 },
      { position: 3.75, gain_db: 0 },
    ]);
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    const points = document.querySelectorAll("[data-envelope-point]");
    expect(points).toHaveLength(3);
    fireEvent.dblClick(points[1]);
    await waitFor(() => expect(document.querySelectorAll("[data-envelope-point]")).toHaveLength(2));
    await waitFor(() => {
      const envelope = getLastCallArgs("set_audio_clip_envelope")?.gainEnvelope as
        | { position: number; gain_db: number }[]
        | undefined;
      expect(envelope).toHaveLength(2);
    });
  });

  it("commits a fade from the Basic tab", async () => {
    await mount();
    const sliders = document.querySelectorAll<HTMLInputElement>(".gain-env-param input");
    expect(sliders).toHaveLength(3);
    fireEvent.input(sliders[0], { target: { value: "0.5" } });
    fireEvent.change(sliders[0], { target: { value: "0.5" } });
    await waitFor(() =>
      expect(getLastCallArgs("set_audio_clip_envelope")).toMatchObject({ fadeInSeconds: 0.5 }),
    );
  });

  it("adds an envelope from an empty Env tab", async () => {
    await mount();
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    await waitFor(() => expect(document.querySelector(".gain-env-add")).toBeTruthy());
    fireEvent.click(document.querySelector(".gain-env-add") as HTMLElement);
    await waitFor(() => expect(document.querySelectorAll("[data-envelope-point]")).toHaveLength(2));
    expect(getLastCallArgs("set_audio_clip_envelope")).toMatchObject({
      gainEnvelope: [
        { position: 0, gain_db: 0 },
        { position: 3.75, gain_db: 0 },
      ],
    });
  });

  it("drives the crossfade slider", async () => {
    await mount();
    const sliders = document.querySelectorAll<HTMLInputElement>(".gain-env-param input");
    fireEvent.input(sliders[2], { target: { value: "0.3" } });
    fireEvent.change(sliders[2], { target: { value: "0.3" } });
    await waitFor(() =>
      expect(getLastCallArgs("set_audio_clip_envelope")).toMatchObject({ crossfadeSeconds: 0.3 }),
    );
  });

  it("maps the plot through a non-zero offset and stretch", async () => {
    const mediaSeconds = 8;
    const initialPoints = [
      { position: 0.25, gain_db: 0 },
      { position: 1.1875, gain_db: -6 },
      { position: 2.125, gain_db: 0 },
    ];
    await mount(initialPoints, {
      offset_seconds: 0.5,
      stretch: 2,
      stretch_mode: "musical",
    }, mediaSeconds * 48_000);
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    await waitFor(() => expect(document.querySelectorAll("[data-envelope-point]")).toHaveLength(3));
    const points = document.querySelectorAll<HTMLElement>("[data-envelope-point]");
    expect(points[0].style.left).toBe("0%");
    expect(points[1].style.left).toBe("50%");
    expect(points[2].style.left).toBe("100%");
    const plot = document.querySelector(".gain-env-plot") as HTMLElement;
    plot.getBoundingClientRect = () =>
      ({ left: 0, top: 0, width: 200, height: 200, right: 200, bottom: 200, x: 0, y: 0, toJSON: () => ({}) }) as DOMRect;
    fireEvent.pointerDown(points[1], { button: 0, pointerId: 1, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 150, clientY: 160 });
    fireEvent.pointerUp(window, { pointerId: 1, clientX: 150, clientY: 160 });
    await waitFor(() => {
      const envelope = getLastCallArgs("set_audio_clip_envelope")?.gainEnvelope as
        | { position: number; gain_db: number }[]
        | undefined;
      expect(envelope?.[1].position).toBeCloseTo(1.65625, 6);
      expect(envelope?.[1].gain_db).toBeLessThan(-20);
    });
  });

  it("creates the full source-time window for an offset stretched clip", async () => {
    await mount(undefined, {
      offset_seconds: 0.5,
      stretch: 2,
      stretch_mode: "musical",
    }, 8 * 48_000);
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    const add = document.querySelector(".gain-env-add") as HTMLButtonElement;
    await waitFor(() => expect((document.querySelector(".gain-env-add") as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(add);
    await waitFor(() =>
      expect(getLastCallArgs("set_audio_clip_envelope")?.gainEnvelope).toEqual([
        { position: 0.25, gain_db: 0 },
        { position: 2.125, gain_db: 0 },
      ]),
    );
  });

  it("does not write an envelope window for a zero-length clip", async () => {
    await mount(undefined, {
      time_range: {
        start: { bar: 1, beat: 1, subdivision: 0 },
        end: { bar: 1, beat: 1, subdivision: 0 },
      },
    }, 8 * 48_000);
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    const add = document.querySelector(".gain-env-add") as HTMLButtonElement;
    expect(add.disabled).toBe(true);
    fireEvent.click(add);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(getLastCallArgs("set_audio_clip_envelope")).toBeUndefined();
  });

  it("draws held segments from the clip edges to the first and last points", async () => {
    await mount([
      { position: 0.5, gain_db: -6 },
      { position: 1.5, gain_db: -12 },
    ]);
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    await waitFor(() => expect(envelopePolyline().length).toBeGreaterThan(1));
    const path = envelopePolyline();
    expect(path[0].x).toBeCloseTo(0, 6);
    expect(path[0].y).toBeCloseTo(dbPercent(-6), 6);
    expect(path.at(-1)?.x).toBeCloseTo(100, 6);
    expect(path.at(-1)?.y).toBeCloseTo(dbPercent(-12), 6);
  });

  it("evaluates edge gains from the envelope and keeps outside points non-draggable", async () => {
    await mount(
      [
        { position: 0, gain_db: 12 },
        { position: 1, gain_db: -6 },
        { position: 2, gain_db: -12 },
        { position: 5, gain_db: 12 },
        { position: 6, gain_db: -24 },
      ],
      { offset_seconds: 0.5 },
      8 * 48_000,
    );
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    await waitFor(() =>
      expect(document.querySelectorAll("[data-envelope-outside-point]")).toHaveLength(3));
    expect(document.querySelectorAll("[data-envelope-point]")).toHaveLength(2);
    const outside = document.querySelectorAll("[data-envelope-outside-point]");
    expect(outside[0].tagName).toBe("SPAN");
    fireEvent.pointerDown(outside[0], { button: 0, pointerId: 1, clientX: 0, clientY: 0 });
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 50, clientY: 50 });
    fireEvent.pointerUp(window, { pointerId: 1, clientX: 50, clientY: 50 });
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(getLastCallArgs("set_audio_clip_envelope")).toBeUndefined();
    const path = envelopePolyline();
    // Window starts at source 0.5: between @0 (12 dB) and @1 (-6 dB) = 3 dB.
    expect(path[0].x).toBeCloseTo(0, 6);
    expect(path[0].y).toBeCloseTo(dbPercent(3), 5);
    expect(path[0].y).not.toBeCloseTo(dbPercent(12), 3);
    // Window ends at source 4.25: between @2 (-12 dB) and @5 (12 dB) = 6 dB.
    expect(path.at(-1)?.x).toBeCloseTo(100, 6);
    expect(path.at(-1)?.y).toBeCloseTo(dbPercent(6), 5);
    expect(path.at(-1)?.y).not.toBeCloseTo(dbPercent(12), 3);
  });

  it("uses interpolation at the clip end when an outside point follows the window", async () => {
    await mount([
      { position: 0.5, gain_db: -6 },
      { position: 1.5, gain_db: -12 },
      { position: 5, gain_db: 12 },
    ]);
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    await waitFor(() =>
      expect(document.querySelectorAll("[data-envelope-outside-point]")).toHaveLength(1));
    const path = envelopePolyline();
    expect(path[0].y).toBeCloseTo(dbPercent(-6), 6);
    const endDb = -12 + ((3.75 - 1.5) / (5 - 1.5)) * 24;
    expect(path.at(-1)?.y).toBeCloseTo(dbPercent(endDb), 5);
    expect(path.at(-1)?.y).not.toBeCloseTo(dbPercent(12), 3);
  });

  it("keeps tempo-follow editing disabled until peaks are available", async () => {
    await mount(undefined, { tempo_follow: true, stretch: 1 });
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    const add = document.querySelector(".gain-env-add") as HTMLButtonElement;
    expect(add.disabled).toBe(true);
    fireEvent.click(add);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(getLastCallArgs("set_audio_clip_envelope")).toBeUndefined();
  });

  it("enables tempo-follow editing once peaks provide the media length", async () => {
    await mount(undefined, { tempo_follow: true, stretch: 1 }, 8 * 48_000);
    fireEvent.click(document.querySelector('[data-tab="env"]') as HTMLElement);
    await waitFor(() =>
      expect((document.querySelector(".gain-env-add") as HTMLButtonElement).disabled).toBe(false));
  });
});
