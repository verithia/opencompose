import { scoreEdit, scoreEditTransport } from "./scoreEditApi";
/**
 * Transport, audition, export and picture-clock commands.
 *
 * Shared result types that still live in the API barrel are imported as types;
 * `api.ts` re-exports this module for existing callers.
 */
import { invoke } from "@tauri-apps/api/core";
import type { ClipBase } from "./projectApi";
import { pauseWebAudio, startNativeAudio, type NativeAudioBlocker } from "./webAudioFocus";
import type { BuildSnapshot, AbSnapshot, LoopState, PunchState, Quantise, TransportSnapshot } from "../types/transport";
import type {
  BarBeat,
  Effect,
  ExportSettings,
  PictureClock,
  PictureRate,
} from "../types/project";
import type {
  ExportCapabilities,
  PlaythroughCapabilities,
  PlaythroughRequest,
  PlaythroughResult,
  RenderAudioRequest,
  RenderAudioResult,
} from "../types/export";

// ============================================================================
// Audio / Transport
// ============================================================================

export const previewPreset = (presetName: string, startPaused?: boolean) => startNativeAudio(() => invoke<void>("preview_preset", { presetName, startPaused }));
export const auditionFactoryPatch = (
  params: [string, string | null][],
  label: string,
  effects?: Effect[],
  startPaused?: boolean,
) => startNativeAudio(() => invoke<void>("audition_factory_patch", {
  params,
  label,
  startPaused,
  ...(effects && effects.length ? { effects } : {}),
}));
/** Render the same segment for two candidates; B comes back aligned to A. */
export const compareFactoryPatches = (
  a: { label: string; params: [string, string | null][]; effects: Effect[] },
  b: { label: string; params: [string, string | null][]; effects: Effect[] },
  startPaused?: boolean,
) => startNativeAudio(() => invoke<AbSnapshot>("compare_factory_patches", {
  aLabel: a.label,
  aParams: a.params,
  aEffects: a.effects,
  bLabel: b.label,
  bParams: b.params,
  bEffects: b.effects,
  startPaused,
}));
export const switchAb = () => startNativeAudio(() => invoke<AbSnapshot>("switch_ab"));
export const getAbAuditionState = () => invoke<AbSnapshot | null>("get_ab_audition_state");

/** What the render thread is preparing now; null when nothing is being built. */
export const projectBuildProgress = () =>
  invoke<BuildSnapshot | null>("project_build_progress");
export const previewPattern = (patternName: string, startPaused?: boolean) => startNativeAudio(() => invoke<void>("preview_pattern", { patternName, startPaused }));
export const stopAudition = () => invoke<void>("stop_audition");
export const pauseAudition = () => scoreEditTransport("pause_audition");
export const resumeAudition = () => startNativeAudio(() => scoreEditTransport("resume_audition"));
// The first press can open a native device. Keep its release and any retrigger
// behind it while allowing other notes in a chord to start independently.
const pendingSynthKeys = new Map<string, Promise<unknown>>();

function sendSynthKey<T>(presetName: string, note: number, send: () => Promise<T>) {
  const key = JSON.stringify([presetName, note]);
  const pending = pendingSynthKeys.get(key);
  const request = pending ? pending.then(send, send) : send();
  pendingSynthKeys.set(key, request);
  const clear = () => {
    if (pendingSynthKeys.get(key) === request) pendingSynthKeys.delete(key);
  };
  void request.then(clear, clear);
  return request;
}

export const openSynthNoteOn = (
  presetName: string, note: number, velocity = 108,
  beforeStart?: () => Promise<boolean> | undefined,
) => startNativeAudio(() => sendSynthKey(presetName, note, () => {
  const start = () => invoke<TransportSnapshot | null>("open_synth_note_on", { presetName, note, velocity });
  const parking = beforeStart?.();
  return parking ? parking.then(ready => ready ? start() : null) : start();
}));
export const openSynthNoteOff = (presetName: string, note: number) =>
  sendSynthKey(presetName, note, () => invoke<void>("open_synth_note_off", { presetName, note }));
export const warmOpenSynthKeyboard = (presetName: string) =>
  invoke<void>("warm_open_synth_keyboard", { presetName });
export const resumeTrackPreview = (trackIndex: number) => startNativeAudio(() => invoke<TransportSnapshot>("resume_track_preview", { trackIndex }));
export const previewTrack = (trackIndex: number, startPaused?: boolean) =>
  startNativeAudio(() => invoke<TransportSnapshot>("preview_track", { trackIndex, startPaused }));
export const previewBlock = (
  trackIndex: number,
  start: BarBeat,
  end: BarBeat,
  startPaused?: boolean,
  audioClipName?: string,
) => startNativeAudio(() => invoke<string[]>("preview_block", {
  trackIndex, start, end, startPaused, audioClipName,
}));
export type AuthoredPreviewSelection = { kind: "track" | "placement" | "clip"; id: number };
export const previewAuthored = (selection: AuthoredPreviewSelection, base: ClipBase, startPaused: boolean) =>
  startNativeAudio(() => invoke<void>("preview_authored", { selection, base, startPaused }));
export const setClipAuditionFocus = (clipId: number | null, base: ClipBase) =>
  invoke<void>("set_clip_audition_focus", { clipId, base });
export class RenderAudioError extends Error {
  readonly code: "cancelled" | "failed";

  constructor(code: "cancelled" | "failed", message: string) {
    super(message);
    this.code = code;
  }
}

export async function renderAudio(request: RenderAudioRequest): Promise<RenderAudioResult> {
  try {
    return await invoke<RenderAudioResult>("render_audio", { request });
  } catch (cause) {
    const error = cause as { code?: unknown; message?: unknown } | null;
    const code = error?.code === "cancelled" ? "cancelled" : "failed";
    const message = typeof error?.message === "string" ? error.message : String(cause);
    throw new RenderAudioError(code, message);
  }
}
export const beginAudioExport = () => invoke<string>("begin_audio_export");
export const cancelExport = (exportId: string) => invoke<boolean>("cancel_export", { exportId });
export const exportTargetExists = (path: string) =>
  invoke<boolean>("export_target_exists", { path });
/** Containers this build can encode; the dialog disables the rest. */
export const exportCapabilities = () => invoke<ExportCapabilities>("export_capabilities");
/** Whether FFmpeg is available on this system to record a project playthrough MP4. */
export const playthroughCapabilities = () =>
  invoke<PlaythroughCapabilities>("playthrough_capabilities");
export async function exportPlaythrough(request: PlaythroughRequest): Promise<PlaythroughResult> {
  try {
    return await invoke<PlaythroughResult>("export_playthrough", { request });
  } catch (cause) {
    const error = cause as { code?: unknown; message?: unknown } | null;
    const code = error?.code === "cancelled" ? "cancelled" : "failed";
    const message = typeof error?.message === "string" ? error.message : String(cause);
    throw new RenderAudioError(code, message);
  }
}
export const revealExport = (path: string) => invoke<void>("reveal_export", { path });
export const setExportSettings = (settings: ExportSettings) =>
  scoreEdit("set_export_settings", { settings });
export const transportPlay = () => startNativeAudio(() => invoke<TransportSnapshot>("transport_play"));
export const transportPause = () => invoke<TransportSnapshot>("transport_pause");
export const transportStop = () => {
  pauseWebAudio();
  return scoreEditTransport("transport_stop");
};
export type { PictureRate } from "../types/project";

export const setPictureClock = (clock: PictureClock | null, expectedRevision: number) =>
  scoreEdit("set_picture_clock", { clock, expectedRevision });

export interface PicturePoint {
  timecode: string;
  frame_offset: number;
  project_seconds: number;
  frame_seconds: number;
  offset_to_frame_ms: number;
  quarter: number | null;
  nearest_position: BarBeat | null;
  offset_to_grid_ms: number | null;
}

export const pictureTimecode = (
  rate: PictureRate,
  origin: string,
  points: ({ timecode: string } | { seconds: number } | { position: BarBeat })[],
) => invoke<{ points: PicturePoint[] }>("picture_timecode", { request: { rate, origin, points } });

export const transportSeek = (beat: number) => invoke<TransportSnapshot>("transport_seek", { beat });
export const transportMute = () => invoke<void>("transport_mute");
export const transportUnmute = () => invoke<void>("transport_unmute");
export const startRecording = () =>
  startNativeAudio(() => invoke<TransportSnapshot>("start_recording"));


export async function nativePlaybackBlocker(): Promise<NativeAudioBlocker | null> {
  const state = await getTransportState();
  if (state.playing || state.starting || state.audition_active
      || state.audition?.status === "loading" || state.record?.recording) return "busy";
  if (state.native_monitoring) return "monitoring";
  return state.live_synth_sounding ? "synth" : null;
}

export const getTransportState = () => scoreEditTransport("get_transport_state");
export const setLoopRegion = (
  startBeats: number | null, endBeats: number | null, enabled: boolean, prepareAudition = false,
) => invoke<LoopState>("set_loop_region", {
  startBeats, endBeats, enabled, ...(prepareAudition ? { prepareAudition } : {}),
});
export const setPunchRegion = (
  startBeats: number | null,
  endBeats: number | null,
  enabled: boolean,
) => invoke<PunchState>("set_punch_region", { startBeats, endBeats, enabled });
export const setMidiRecordSettings = (quantise: Quantise | null, overdub: boolean | null) =>
  invoke<{ target: string | null; quantise: Quantise; overdub: boolean; input: string | null }>(
    "set_midi_record_settings",
    { quantise, overdub },
  );
export const addMarker = (name: string, position: BarBeat) =>
  scoreEdit("add_marker", { name, position });
export const moveMarker = (name: string, position: BarBeat) =>
  scoreEdit("move_marker", { name, position });
export const renameMarker = (name: string, newName: string) =>
  scoreEdit("rename_marker", { name, newName });
export const removeMarker = (name: string) =>
  scoreEdit("remove_marker", { name });
