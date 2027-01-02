import { afterEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, waitFor } from "@solidjs/testing-library";
import { invoke } from "@tauri-apps/api/core";
import { AiToolResult } from "../components/AiToolResult";
import { i18n } from "../stores/i18n";
import { invokeMock } from "./setup";
import { store } from "../stores/project";

const baseInvoke = invokeMock.getMockImplementation()!;
const measurementSchema = "oc.audio_measurement_validity.v1";
const exact = <T,>(value: T) => ({ valid: true, value });
const unavailable = (reason: string) => ({ valid: false, reason, value: null });

function mount(tool: string, value: unknown, sessionId?: string, resultSha?: string) {
  return render(() => <AiToolResult tool={tool} content={JSON.stringify(value)} sessionId={sessionId} resultSha={resultSha} />);
}

function testWav() {
  const bytes = new Uint8Array(60);
  const view = new DataView(bytes.buffer);
  for (const [offset, tag] of [[0, "RIFF"], [8, "WAVE"], [12, "fmt "], [36, "data"]] as const) {
    bytes.set(new TextEncoder().encode(tag), offset);
  }
  view.setUint32(4, 52, true);
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, 4, true);
  view.setUint32(28, 8, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  view.setUint32(40, 16, true);
  view.setInt16(44, 16384, true);
  return btoa(String.fromCharCode(...bytes));
}

afterEach(() => {
  i18n.setLocale("en");
  invokeMock.mockReset();
  invokeMock.mockImplementation(baseInvoke);
});

describe("rich tool results", () => {
  it("shows stable keys and physical units in a ranked control result", () => {
    const builtIn = mount("devices_catalog", {
      device: "delay", total: 13, offset: 0, next_offset: 1,
      controls: [{ key: "quarters_l", label: "Left Quarter Notes", unit: "quarter_notes", value: 0.75, activity: "active" }],
    });
    const row = builtIn.getByText("quarters_l").closest("tr");
    expect(row?.textContent).toContain("0.75");
    expect(row?.textContent).toContain("quarter_notes");
    expect(row?.textContent).toContain("active");

    const hosted = mount("plugins_params", {
      preset: "Lead", total: 12, offset: 0, next_offset: 1,
      controls: [{ id: 47, name: "Macro A", display: "40%", current: 0.4, writable: true }],
    });
    const external = hosted.getByText("Macro A").closest("tr");
    expect(external?.textContent).toContain("47");
    expect(external?.textContent).toContain("40%");
  });

  it("shows signed stereo evidence and leaves unsupported bands blank", () => {
    const report = {
      schema: "oc.audio_stereo_evidence.v1",
      source: { sample_rate_hz: 44100, source_channels: 2, channel_content: "stereo_pair" },
      bands: {
        high_12_16_khz: { nominal_hz: [12000, 16000], coverage: 1 },
        octave_16_khz: { nominal_hz: [11313.7, 22627.4], coverage: 0.95 },
      },
      frames: [{ center_s: 0.4, measurements: {
        high_12_16_khz: { ild_db: exact(-12.0412), phase: exact({ sin: -1, cos: 0 }), mono_fold_loss_db: { ...unavailable("below_floor"), lower_bound_db: 60 } },
        octave_16_khz: { ild_db: unavailable("partial_band") },
      } }],
    };
    const view = mount("audio_analyze", { stereo_evidence: report });
    expect(view.getByText("44100 Hz")).toBeTruthy();
    const full = view.getByText("12000–16000").closest("tr")?.textContent;
    expect(full).toContain("-12.04");
    expect(full).toContain("-90°");
    expect(full).toContain("≥ 60");
    const partial = view.getByText("11313.7–22627.4").closest("tr")?.textContent;
    expect(partial).toContain("0.95");
    expect(partial).toContain("—");
    expect(partial).not.toContain("-12.04");
    const preview = mount("audio_analyze", {
      result_truncated: true,
      stereo_evidence_preview: { ...report, frames: undefined, example_frame: report.frames[0] },
    });
    expect(preview.container.querySelector("table")?.textContent).toContain("-12.04");
  });

  it("shows each comparison passage in its own source time", () => {
    const view = mount("audio_compare", {
      reference: { path: "song.wav" }, candidate: { path: "take.wav" },
      window: { reference_start_s: 40, reference_end_s: 42, candidate_start_s: 0, candidate_end_s: 2 },
    });
    expect(view.getByText("song.wav · 40–42 s")).toBeTruthy();
    expect(view.getByText("take.wav · 0–2 s")).toBeTruthy();
  });

  it("shows the measured listening pair without zero-valued analysis placeholders", () => {
    const view = mount("audio_compare", {
      listening_only: true,
      reference: { path: "song.wav" }, candidate: { path: "take.wav" },
      listening: { status: "matched", delta_lu: 0.012, reference_lufs: -23, candidate_lufs: -22.988 },
    });
    expect(view.getByText("0.012 LU")).toBeTruthy();
    expect(view.getByText("song.wav")).toBeTruthy();
    expect(view.queryByText("0 ms")).toBeNull();
  });

  it("requests the independent source windows from comparison cards", async () => {
    const ipc = vi.mocked(invoke);
    ipc.mockClear();
    const excerpt = { mime: "audio/wav", clip_duration_s: 2, truncated: false, base64: testWav() };
    ipc.mockResolvedValueOnce({ ...excerpt, start_s: 40, end_s: 42 });
    ipc.mockResolvedValueOnce({ ...excerpt, start_s: 1, end_s: 3 });
    const view = mount("audio_compare", {
      reference: { path: "song.wav" }, candidate: { path: "take.wav" },
      window: { reference_start_s: 40, reference_end_s: 42, candidate_start_s: 1, candidate_end_s: 3 },
    });
    expect(ipc).not.toHaveBeenCalled();
    for (const load of view.getAllByRole("button", { name: "Load audio preview" })) fireEvent.click(load);
    await waitFor(() => expect(view.getByText("Source 40.000–42.000 s")).toBeTruthy());
    expect(view.getByText("Source 1.000–3.000 s")).toBeTruthy();
    expect(ipc.mock.calls).toEqual([
      ["audio_file_preview", { path: "song.wav", startSeconds: 40, durationSeconds: 2 }],
      ["audio_file_preview", { path: "take.wav", startSeconds: 1, durationSeconds: 2 }],
    ]);
  });

  it("shows playback verification separately from the comparison metrics", () => {
    const view = mount("audio_compare", {
      reference: { path: "a.wav" }, candidate: { path: "b.wav" },
      listening: { status: "matched", delta_lu: 0.012, reference_lufs: -18, candidate_lufs: -17.988 },
    });
    expect(view.getByText("Listening comparison")).toBeTruthy();
    expect(view.getByText("Playback levels matched")).toBeTruthy();
    expect(view.getByText("0.012 LU")).toBeTruthy();
  });

  it("shows score coverage and supported zero readings in a masked comparison", () => {
    const view = mount("audio_compare", {
      score: { value: 100 },
      alignment: { lag_ms: 0, spectral_corr: 1 },
      level: { reference: { integrated_lufs: -18 }, candidate: { integrated_lufs: null } },
      third_octave: { bands: [{ delta_db: 0 }] },
      measurement_validity: {
        schema: measurementSchema,
        metrics: {
          alignment: { lag_ms: exact(0), spectral_corr: unavailable("insufficient_frames") },
          level: {
            reference: { integrated_lufs: unavailable("below_floor") },
            candidate: { integrated_lufs: exact(0) },
            delta: { rms_dbfs: exact(-6.0206) },
          },
          third_octave: { bands: [{ delta: exact(0) }, { delta: unavailable("partial_band") }] },
        },
        score: { value: 0, eligible_weight: 0.25, total_weight: 1, eligible_count: 2 },
      },
    });
    const stat = (label: string) => view.getByText(label).nextElementSibling?.textContent;
    expect(view.getByText("0%")).toBeTruthy();
    expect(view.queryByText("100%")).toBeNull();
    expect(view.getByText("25% of score weight measured")).toBeTruthy();
    expect(stat("Time offset")).toBe("0 ms");
    expect(stat("Spectral correlation")).toBe("—");
    expect(stat("Reference (LUFS)")).toBe("—");
    expect(stat("Candidate (LUFS)")).toBe("0");
    expect(stat("RMS difference")).toBe("-6.02 dB");
    expect(stat("Third-octave coverage")).toBe("1 of 2 bands measured");
    expect(view.queryByText("measurement validity")).toBeNull();
    fireEvent.click(view.getByRole("button", { name: "Raw JSON" }));
    expect(view.container.querySelector("pre")?.textContent).toContain('"reason": "partial_band"');
  });

  it("uses the compact score when a truncated comparison cannot be recovered", () => {
    const view = mount("audio_compare", {
      result_truncated: true,
      measurement_validity_preview: {
        schema: measurementSchema,
        metrics: { level: { delta: { rms_dbfs: unavailable("below_floor") } } },
        score: { value: null, eligible_weight: 0, total_weight: 1, eligible_count: 0 },
      },
    });
    expect(view.getByText("Unavailable")).toBeTruthy();
    expect(view.getByText("0% of score weight measured")).toBeTruthy();
    expect(view.getByText("Measurement summary. The full result is unavailable here.")).toBeTruthy();
    expect(view.container.querySelector(".ai-tool-score-track")).toBeNull();
  });

  it("labels the score in a saved comparison without measurement metadata", () => {
    const view = mount("audio_compare", {
      score: { value: 90 },
      alignment: { lag_ms: 0, spectral_corr: 1 },
      level: { reference: { integrated_lufs: null }, candidate: { integrated_lufs: -20 } },
    });
    expect(view.getByText("Historical comparison score")).toBeTruthy();
    expect(view.getByText("90%")).toBeTruthy();
    expect(view.getByText("Measurement support is unknown for this result.")).toBeTruthy();
    expect(view.getByText("Reference (LUFS)").nextElementSibling?.textContent).toBe("—");
    expect(view.container.querySelector(".ai-tool-score-track")).toBeNull();
  });

  it("renders a track list as a table and keeps the raw result one click away", () => {
    i18n.setLocale("en");
    const view = mount("tracks_list", {
      count: 2,
      tracks: [
        { index: 0, name: "kick", preset: "Kit", instrument: { category: "drums", name: "kit" }, volume_db: -3, pan: 0, mute: false, solo: false, output: "master" },
        { index: 1, name: "bass", preset: null, instrument: { category: "synth", name: "bass" }, volume_db: -6, pan: -0.2, mute: true, solo: false, output: "bus" },
      ],
    });
    expect(view.container.querySelectorAll(".ai-tool-table tbody tr")).toHaveLength(2);
    expect(view.getByText("kick")).toBeTruthy();
    (view.container.querySelector(".ai-tool-table tbody tr") as HTMLElement).click();
    expect(store.selectedTrackIndex()).toBe(0);
    fireEvent.click(view.container.querySelector(".ai-tool-raw-toggle") as HTMLElement);
    expect(view.container.querySelector(".ai-tool-table")).toBeNull();
    expect(view.container.querySelector("pre")?.textContent).toContain('"tracks"');
  });

  it("draws sections on a timeline", () => {
    const view = mount("sections_list", {
      count: 2,
      sections: [
        { index: 0, name: "intro", start: "1:1", end: "9:1", bars: 8, repeat: 1 },
        { index: 1, name: "chorus", start: "9:1", end: "17:1", bars: 8, repeat: 2 },
      ],
      rendered_end: "33:1",
      rendered_bars: 32,
      rendered_seconds: 64,
    });
    expect(view.container.querySelectorAll(".ai-tool-timeline-span")).toHaveLength(2);
    expect(view.getAllByText("chorus").length).toBeGreaterThan(0);
  });

  it("shows analysis metrics, a spectrum, and the segment timeline", () => {
    const peaks = [{ frequency_hz: 440, level_db: -12, relative_db: 0 }];
    const sections = [{ start_s: 0, end_s: 2, peak_dbfs: -1, rms_dbfs: -12 }];
    const silence = [{ start_s: 2, end_s: 4, duration_s: 2 }];
    const view = mount("audio_analyze", {
      path: "/tmp/mix.wav", sample_rate: 48000, channels: 2, duration_s: 4,
      level: { peak_dbfs: -1, rms_dbfs: -12, crest_db: 11, integrated_lufs: -14 },
      true_peak_dbfs: -0.8,
      octave: { centers_hz: [31.5, 63, 8000, 16000], energy_db: [-40, -120, -20, -10] },
      spectral_peaks: { peaks },
      stereo: { correlation: 0.8, mid_side_ratio_db: 6 },
      sections,
      silence, warnings: [],
      measurement_validity: {
        schema: measurementSchema,
        metrics: {
          peak_dbfs: exact(-1), true_peak_dbfs: exact(-0.8), rms_dbfs: exact(-12), crest_db: exact(11),
          integrated_lufs: exact(-14), stereo: { correlation: exact(0.8), mid_side_ratio_db: exact(6) },
          octave: { bands: [
            { center_hz: 31.5, ...exact(-40) },
            { center_hz: 63, ...unavailable("below_floor"), upper_bound_db: -120 },
            { center_hz: 8000, ...exact(0) },
            { center_hz: 16000, ...unavailable("partial_band"), coverage: 0.96 },
          ] },
          spectral_peaks: exact(peaks), silence: exact(silence.length), sections: exact(sections.length),
        },
      },
    });
    expect(view.getByText("-14 LUFS")).toBeTruthy();
    expect(view.container.querySelectorAll(".ai-tool-spectrum-bar > span")).toHaveLength(2);
    expect(view.getByTitle("8000 Hz · 0 dB").querySelector("span")).toBeTruthy();
    expect(view.getByTitle("16000 Hz · Unavailable").querySelector("span")).toBeNull();
    expect(view.getByText("2 of 4 bands measured")).toBeTruthy();
    expect(view.container.querySelectorAll(".ai-tool-timeline-span")).toHaveLength(1);
    expect(view.getByText("Silent regions")).toBeTruthy();
    expect(view.getByText("440")).toBeTruthy();
  });

  it("keeps a short-file level while skipping unsupported spectra", () => {
    const view = mount("audio_analyze", {
      path: "short.wav", sample_rate: 48000, channels: 2, duration_s: 0.2,
      level: { rms_dbfs: -24.73 }, octave: { centers_hz: [31.5], energy_db: [-120] },
      measurement_validity: {
        schema: measurementSchema,
        pcm_frames: 9600,
        metrics: {
          rms_dbfs: exact(-24.73),
          octave: { ...unavailable("insufficient_frames"), bands: [{ center_hz: 31.5, ...unavailable("insufficient_frames") }] },
        },
      },
    });
    expect(view.getByText("-24.73 dBFS")).toBeTruthy();
    expect(view.getByText("0 of 1 bands measured")).toBeTruthy();
    expect(view.container.querySelector(".ai-tool-spectrum")).toBeNull();
    expect(view.getByRole("button", { name: "Load audio preview" })).toBeTruthy();
  });

  it("does not treat an unknown schema as measured spectrum data", () => {
    const view = mount("audio_analyze", {
      octave: { centers_hz: [31.5], energy_db: [-120] },
      measurement_validity: { schema: "oc.audio_measurement_validity.v2", metrics: { octave: { bands: [{ center_hz: 31.5, ...exact(0) }] } } },
    });
    expect(view.getByText("Measurement support is unknown for this result.")).toBeTruthy();
    expect(view.container.querySelector(".ai-tool-spectrum")).toBeNull();
  });

  it("summarizes the aligned stem import and retains its warnings", () => {
    const view = mount("import_aligned_stems", {
      revision: 6, stem_count: 2, timestamped_stem_count: 2, midi_track_count: 1,
      midi: { warnings: ["Skipped one MIDI controller."] },
      project_file_error: "The project file could not be written.",
    });
    expect(view.getByText("Stems")).toBeTruthy();
    expect(view.getByText("MIDI tracks (muted)")).toBeTruthy();
    expect(view.getByText("2")).toBeTruthy();
    expect(view.getByText("1")).toBeTruthy();
    expect(view.getByText("Broadcast WAV start timestamps agree.")).toBeTruthy();
    expect(view.getByText("Skipped one MIDI controller.")).toBeTruthy();
    expect(view.getByText("The project file could not be written.")).toBeTruthy();
  });

  it("shows pulse evidence and its source anchors without assuming a downbeat", () => {
    const view = mount("audio_analyze", {
      path: "song.wav", downbeat_confirmed: false, time_signature: null,
      beat_grid: {
        start_s: 40, end_s: 50, attack_count: 20,
        candidates: [{ tempo_bpm: 120, score: 0.8, pulse_origin_s: 40.25, anchors_s: [40.25, 45.25] }],
      },
    });
    expect(view.getByText("40.000–50.000 s")).toBeTruthy();
    expect(view.getByText("120 BPM")).toBeTruthy();
    const anchors = view.getByRole("img", { name: "Observed attack times" });
    expect(anchors.querySelector("line")?.getAttribute("x1")).toBe("2.5");
    expect(view.getByText("Confirm the pulse, meter, and downbeat before applying a grid.")).toBeTruthy();
    expect(view.queryByText("4/4")).toBeNull();
  });

  it("shows raw levels for a short file window", () => {
    const view = mount("audio_analyze", {
      path: "warp.wav",
      level_window: { start_s: 1.96, end_s: 2 },
      level: { peak_dbfs: -6, rms_dbfs: -9.5, crest_db: 3.5 },
    });
    expect(view.getByText("1.960–2.000 s")).toBeTruthy();
    expect(view.getByText("-9.5 dBFS")).toBeTruthy();
    expect(view.getByText("-6 dBFS")).toBeTruthy();
    expect(view.queryByRole("button", { name: "Load audio preview" })).toBeNull();
  });

  it("uses level-window support and exposes a mono-fold loss bound", () => {
    const level = mount("audio_analyze", {
      level_window: { start_s: 0, end_s: 0.04 },
      level: { peak_dbfs: -120, rms_dbfs: -120, crest_db: 0 },
      measurement_validity: { schema: measurementSchema, metrics: {
        peak_dbfs: unavailable("below_floor"), rms_dbfs: unavailable("below_floor"), crest_db: unavailable("below_floor"),
      } },
    });
    expect(level.getByText("Crest factor").nextElementSibling?.textContent).toBe("—");
    expect(level.queryByText("-120 dBFS")).toBeNull();
    const fold = mount("audio_analyze", {
      window: { start_s: 0, end_s: 0.5 }, mono_fold: {},
      measurement_validity: { schema: measurementSchema, metrics: { mono_fold: { bands: [
        { center_hz: 125, delta: { ...unavailable("below_floor"), lower_bound_db: 96 } },
        { center_hz: 16000, delta: unavailable("partial_band") },
      ] } } },
    });
    expect(fold.getByText("125").nextElementSibling?.textContent).toBe("≥ 96");
    expect(fold.getByText("16000").nextElementSibling?.textContent).toBe("—");
  });

  it("shows close file attacks with their timing resolution and paused preview", () => {
    const ipc = vi.mocked(invoke);
    ipc.mockClear();
    const view = mount("audio_analyze", {
      path: "processed.wav",
      transients: {
        start_s: 0.25, end_s: 0.5, resolution_seconds: 64 / 48000, effective_gap_ms: 5.3333,
        attacks: [{ file_seconds: 0.3618, strength: 0.8 }, { file_seconds: 0.3499, strength: 0.6 }],
      },
    });
    expect(view.getByText("0.250–0.500 s")).toBeTruthy();
    expect(view.getByText("1.33 ms")).toBeTruthy();
    expect(view.getByText("5.33 ms")).toBeTruthy();
    expect(view.getByRole("columnheader", { name: "File time (s)" })).toBeTruthy();
    expect(view.getByText("0.3618")).toBeTruthy();
    expect(view.getByText("0.3499")).toBeTruthy();
    expect(view.getByRole("button", { name: "Load audio preview" })).toBeTruthy();
    expect(ipc).not.toHaveBeenCalled();
  });

  it("draws note events on a piano roll", () => {
    const view = mount("analyze_notes", {
      path: "/tmp/vocal.wav", start_s: 0, end_s: 2, tempo_bpm: 120, time_signature: "4/4",
      notes: [
        { name: "C4", midi: 60, start_s: 0, end_s: 0.5, confidence: 0.9 },
        { name: "E4", midi: 64, start_s: 0.5, end_s: 1, confidence: 0.8 },
      ],
      polyphonic: false, warnings: [],
    });
    expect(view.container.querySelectorAll(".ai-tool-roll-note")).toHaveLength(2);
    expect(view.container.querySelector(".ai-tool-roll")?.getAttribute("aria-label")).toContain("2");
  });

  it("lets a long note-analysis card preview later in its analyzed interval", async () => {
    const ipc = vi.mocked(invoke);
    ipc.mockClear();
    ipc.mockResolvedValueOnce({
      mime: "audio/wav", start_s: 68, end_s: 70, clip_duration_s: 2, truncated: false, base64: testWav(),
    });
    const view = mount("analyze_notes", { path: "song.wav", start_s: 12, end_s: 70, notes: [] });
    const start = view.getByRole("spinbutton", { name: "Source start (s)" });
    expect(start).toHaveValue(12);
    fireEvent.input(start, { target: { value: "68" } });
    fireEvent.click(view.getByRole("button", { name: "Load audio preview" }));
    await waitFor(() => expect(view.getByText("Source 68.000–70.000 s")).toBeTruthy());
    expect(ipc).toHaveBeenCalledWith("audio_file_preview", {
      path: "song.wav", startSeconds: 68, durationSeconds: 2,
    });
  });

  it("renders a diff result instead of raw JSON", () => {
    const view = mount("project_edit", {
      snapshot: { track_count: 2, revision: 7, dirty: true, file_path: "/tmp/a.ocp" },
      diff: { hunks: [{ lines: [{ kind: "Removed", text: "gain 0" }, { kind: "Added", text: "gain -3" }] }] },
    });
    expect(view.container.querySelectorAll(".ai-diff-line.removed")).toHaveLength(1);
    expect(view.container.querySelectorAll(".ai-diff-line.added")).toHaveLength(1);
  });

  it("falls back to an automatic table for an unknown tool", () => {
    const view = mount("some_new_tool", { items: [{ name: "a", value: 1 }, { name: "b", value: 2 }] });
    expect(view.container.querySelectorAll(".ai-tool-table tbody tr")).toHaveLength(2);
  });

  it("recovers a bounded snapshot result from this session's full copy", async () => {
    const full = {
      project: {
        name: "Session", properties: { tempo: 120, time_signature: { numerator: 4, denominator: 4 } },
        tracks: [{ name: "pad", preset: "Warm", instrument: { category: "synth", name: "pad" }, mix: { volume_db: -2, pan: 0 } }],
        presets: [], sections: [],
      },
      dsl_source: '@project "Session"\n tempo: 120\n', file_path: "/tmp/session.ocp",
      dirty: true, track_count: 1, revision: 9, duration_seconds: 12,
    };
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_tool_result") return JSON.stringify(full);
      return baseInvoke(command, args);
    });
    const sha = "c".repeat(64);
    const view = mount("tracks_add", {
      result_truncated: true, tool_call_id: "call-snapshot", original_characters: 12000,
      preview: '{"project":{"tracks":[{"name":"pad"', tool_failed: false,
    }, "s1", sha);
    await waitFor(() => expect(view.getByText("pad")).toBeTruthy());
    expect(view.container.querySelector(".ai-tool-table tbody tr")).toBeTruthy();
    expect(invokeMock).toHaveBeenCalledWith("ai_tool_result", { sessionId: "s1", callId: "call-snapshot", resultSha: sha });
  });

  it("keeps a bounded result's preview when the full copy is gone", () => {
    const view = mount("tracks_list", {
      result_truncated: true, tool_call_id: "evicted", original_characters: 12000,
      preview: '{"tracks":[{"name":"pad"', tool_failed: false,
    });
    expect(view.getByText(i18n.t("ai.tool.truncated"))).toBeTruthy();
    expect(view.container.querySelector("pre")?.textContent).toContain('"tracks"');
  });

  it("shows recovered validity in a bounded comparison and its raw JSON", async () => {
    const full = {
      score: { value: 100 },
      measurement_validity: {
        schema: measurementSchema,
        score: { value: 60, eligible_weight: 0.5, total_weight: 1, eligible_count: 4 },
      },
    };
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_tool_result") return JSON.stringify(full);
      return baseInvoke(command, args);
    });
    const view = mount("audio_compare", {
      result_truncated: true, tool_call_id: "call-compare", original_characters: 16000,
    }, "s1", "e".repeat(64));
    await waitFor(() => expect(view.getByText("60%")).toBeTruthy());
    expect(view.container.querySelector<HTMLElement>(".ai-tool-score-track span")?.style.width).toBe("60%");
    expect(view.getByText("50% of score weight measured")).toBeTruthy();
    fireEvent.click(view.getByRole("button", { name: "Raw JSON" }));
    expect(view.container.querySelector("pre")?.textContent).toBe(JSON.stringify(full));
    expect(invokeMock.mock.calls.filter(([command]) => command === "ai_tool_result")).toHaveLength(1);
  });

  it("shows snapshot metadata without an internal serialization notice", () => {
    const view = mount("tracks_mix", { project_ast_omitted: true, track_count: 3, revision: 11, dirty: true, duration_seconds: 20 });
    expect(view.container.querySelector(".ai-tool-warning")).toBeNull();
    expect(view.container.querySelectorAll(".ai-tool-stat")).toHaveLength(4);
    fireEvent.click(view.getByRole("button", { name: "Raw JSON" }));
    expect(view.container.querySelector("pre")?.textContent).toContain('"project_ast_omitted": true');
  });

  it("recovers a bounded top-level array from this session's full copy", async () => {
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_tool_result") return JSON.stringify([{ id: 0, name: "Gain", current: -6, display: "-6 dB" }]);
      return baseInvoke(command, args);
    });
    const sha = "d".repeat(64);
    const view = mount("plugins_params", {
      result_truncated: true, tool_call_id: "call-params", original_characters: 12000,
      preview: '[{"id":0,"name":"Gain"', tool_failed: false,
    }, "s1", sha);
    await waitFor(() => expect(view.getByText("Gain")).toBeTruthy());
    expect(view.container.querySelectorAll(".ai-tool-table tbody tr")).toHaveLength(1);
    expect(invokeMock).toHaveBeenCalledWith("ai_tool_result", { sessionId: "s1", callId: "call-params", resultSha: sha });
  });

  it("renders a top-level array as a table", () => {
    const view = mount("plugins_params", [{ id: 0, name: "Gain", min: -60, max: 12, current: -6, display: "-6 dB" }]);
    expect(view.container.querySelectorAll(".ai-tool-table tbody tr")).toHaveLength(1);
    expect(view.getByText("Gain")).toBeTruthy();
  });

  it("formats preset parameter pairs without dumping JSON", () => {
    const view = mount("presets_list", {
      presets: [{ name: "Warm", source: "synth", params: [["cutoff", { Number: 1200 }], ["resonance", { Number: 0.2 }]] }],
      soundfonts: [], soundfonts_dir: "/tmp",
    });
    expect(view.getByText("Warm")).toBeTruthy();
    expect(view.container.querySelector(".ai-tool-table")?.textContent).not.toContain("cutoff");
  });

  it("renders a project snapshot as a dashboard with a track table", () => {
    const view = mount("project_get", {
      project: {
        name: "Song", properties: { tempo: 96, time_signature: { numerator: 3, denominator: 4 } },
        tracks: [{ name: "keys", preset: "Piano", instrument: { category: "piano", name: "grand" }, mix: { volume_db: -4, pan: 0.2, mute: false, solo: false, output: "master" } }],
        presets: [{ name: "Piano" }], sections: [{ name: "verse", time_range: { start: { bar: 1, beat: 1 }, end: { bar: 9, beat: 1 } }, repeat: 2 }],
      },
      dsl_source: '@project "Song"', file_path: "/tmp/song.ocp", dirty: false,
      track_count: 1, revision: 3, duration_seconds: 30,
    });
    expect(view.getByText("Song")).toBeTruthy();
    expect(view.getByText("96 BPM")).toBeTruthy();
    expect(view.container.querySelector(".ai-tool-table tbody tr")).toBeTruthy();
    expect(view.container.querySelectorAll(".ai-tool-timeline-span")).toHaveLength(1);
  });

  it("plays an audition clip with a custom player and its waveform", () => {
    i18n.setLocale("en");
    const view = mount("audition_range", {
      path: "/tmp/audition.wav", start_s: 0, end_s: 4, duration_s: 4, tracks: [0],
      audio: { mime: "audio/wav", base64: testWav() },
    });
    expect(view.container.querySelector(".ai-tool-waveform")).toBeTruthy();
    const audio = view.container.querySelector("audio");
    expect(audio).toBeTruthy();
    expect(audio!.hasAttribute("controls")).toBe(false);
    expect(view.container.querySelector(".ai-tool-audio-toggle")?.getAttribute("aria-label")).toBe("Play");
    expect(view.container.querySelector(".ai-tool-audio-seek")?.getAttribute("type")).toBe("range");
    expect(view.container.querySelector(".ai-tool-audio-seek")?.getAttribute("max")).toBe("2");
    expect(view.container.querySelector(".ai-tool-waveform path")?.getAttribute("d")).toContain("M0.5,-0.500");
  });

  it("applies the latest seek chosen before audio metadata is ready", () => {
    const view = mount("audition_range", {
      path: "/tmp/audition.wav", start_s: 0, end_s: 4, duration_s: 4, tracks: [0],
      audio: { mime: "audio/wav", base64: testWav() },
    });
    const audio = view.container.querySelector("audio")!;
    const slider = view.container.querySelector<HTMLInputElement>(".ai-tool-audio-seek")!;
    let ready = 0;
    Object.defineProperty(audio, "readyState", { get: () => ready });
    Object.defineProperty(audio, "duration", { value: 1.5 });
    fireEvent.input(slider, { target: { value: "1.25" } });
    fireEvent.input(slider, { target: { value: "1.9" } });
    fireEvent.timeUpdate(audio);
    expect(audio.currentTime).toBe(0);
    expect(slider.value).toBe("1.9");
    ready = 1;
    fireEvent.loadedMetadata(audio);
    expect(audio.currentTime).toBe(1.5);
    expect(slider.value).toBe("1.5");
  });

  it("loads a path-only excerpt on request, supports retry and uses the excerpt clock", async () => {
    const ipc = vi.mocked(invoke);
    ipc.mockClear();
    ipc.mockRejectedValueOnce(new Error("missing")).mockResolvedValueOnce({
      mime: "audio/wav", start_s: 0, end_s: 2, clip_duration_s: 2, truncated: true, base64: testWav(),
    });
    const view = mount("render_range", { path: "/tmp/mix.wav", start_s: 120, duration_s: 120 });
    expect(ipc).not.toHaveBeenCalled();
    expect(view.container.querySelector("audio, .ai-tool-waveform")).toBeNull();

    fireEvent.click(view.getByRole("button", { name: "Load audio preview" }));
    await waitFor(() => expect(view.getByRole("status")).toHaveTextContent("Audio preview unavailable"));
    fireEvent.click(view.getByRole("button", { name: "Load audio preview" }));
    await waitFor(() => expect(view.getByText("Source 0.000–2.000 s")).toBeTruthy());
    expect(ipc.mock.calls).toEqual([
      ["audio_file_preview", { path: "/tmp/mix.wav", startSeconds: 0, durationSeconds: undefined }],
      ["audio_file_preview", { path: "/tmp/mix.wav", startSeconds: 0, durationSeconds: undefined }],
    ]);
    expect(view.container.querySelector(".ai-tool-audio-seek")?.getAttribute("max")).toBe("2");
    expect(view.container.querySelector(".ai-tool-waveform path")?.getAttribute("d")).toContain("M0.5,-0.500");
    const firstPlayer = view.container.querySelector("audio");
    ipc.mockResolvedValueOnce({
      mime: "audio/wav", start_s: 75.5, end_s: 77.5, clip_duration_s: 2, truncated: true, base64: testWav(),
    });
    fireEvent.input(view.getByRole("spinbutton", { name: "Source start (s)" }), { target: { value: "75.5" } });
    fireEvent.click(view.getByRole("button", { name: "Load audio preview" }));
    await waitFor(() => expect(view.getByText("Source 75.500–77.500 s")).toBeTruthy());
    expect(ipc).toHaveBeenLastCalledWith("audio_file_preview", {
      path: "/tmp/mix.wav", startSeconds: 75.5, durationSeconds: undefined,
    });
    expect(view.container.querySelector("audio")).not.toBe(firstPlayer);
    expect(view.container.querySelector("audio")?.paused).toBe(true);
  });

  it("shows a refused edit's errors instead of a diff", () => {
    const view = mount("project_edit", { ok: false, valid: false, errors: ["track 'lead' does not exist"], parsed_dsl: null, error: "track 'lead' does not exist" });
    expect(view.getByText("track 'lead' does not exist")).toBeTruthy();
    expect(view.container.querySelector(".ai-diff")).toBeNull();
  });

  it("keeps malformed results as the existing code view", () => {
    const view = render(() => <AiToolResult tool="tracks_list" content={"not json"} />);
    expect(view.getByText("Text")).toBeTruthy();
  });
});


describe("localized result presentation", () => {
  it.each([
    ["en", "Playing", "Paused", "No"],
    ["zh-Hans", "播放中", "已暂停", "否"],
    ["zh-Hant", "播放中", "已暫停", "否"],
    ["ja", "再生中", "一時停止中", "いいえ"],
    ["es", "En reproducción", "En pausa", "No"],
  ] as const)("renders transport labels in %s without rewriting the raw result", (locale, playing, paused, no) => {
    i18n.setLocale(locale);
    const view = mount("transport_state", { status: "paused", playing: false });
    const stat = [...view.container.querySelectorAll(".ai-tool-stat")].find(row =>
      row.querySelector(".ai-tool-stat-label")?.textContent === playing,
    );
    expect(stat?.querySelector(".ai-tool-stat-value")).toHaveTextContent(no);
    expect(view.getByText(paused)).toBeTruthy();
    fireEvent.click(view.getByRole("button", { name: i18n.t("ai.tool.raw") }));
    expect(view.container.querySelector("pre")?.textContent).toContain('"status": "paused"');
    expect(view.container.querySelector("pre")?.textContent).toContain('"playing": false');
  });

  it("updates track headings on locale change without translating preset or track names", () => {
    const view = mount("tracks_list", { tracks: [{ name: "Track One", preset: "Warm Lead", volume_db: -3 }] });
    expect(view.getByRole("columnheader", { name: "Volume (dB)" })).toBeTruthy();
    i18n.setLocale("zh-Hans");
    expect(view.getByRole("columnheader", { name: "轨道" })).toBeTruthy();
    expect(view.getByRole("columnheader", { name: "音量（dB）" })).toBeTruthy();
    expect(view.getByText("Track One")).toBeTruthy();
    expect(view.getByText("Warm Lead")).toBeTruthy();
  });

  it("localizes render warnings and reuse state without rewriting the audio path", () => {
    i18n.setLocale("zh-Hans");
    const view = mount("render_range", {
      path: "/tmp/Warm Lead.wav", start_s: 0, end_s: 5, duration_s: 4,
      cache_hit: true, truncated: true,
      audio: { mime: "audio/wav", base64: "AAAA" },
    });
    expect(view.getByText("本次试听只返回了所选范围的一部分。")).toBeTruthy();
    expect(view.getByText("已复用")).toBeTruthy();
    expect(view.getByText("/tmp/Warm Lead.wav")).toBeTruthy();
  });

  it("keeps unknown tool fields and status text readable", () => {
    i18n.setLocale("zh-Hans");
    const view = mount("third_party_tool", { status: "custom_state", third_party_parameter: "Keep this value" });
    expect(view.getByText("third party parameter")).toBeTruthy();
    expect(view.getByText("Keep this value")).toBeTruthy();
    expect(view.getAllByText("custom_state").length).toBeGreaterThan(0);
  });
});
