/**
 * Recording: the armed track, what a press will record, the take in progress,
 * and why a press is refused. Shapes mirror `record::RecordState` in the
 * backend.
 */
import { createComputed, createRoot, createSignal, on } from "solid-js";
import { invoke } from "@tauri-apps/api/core";
import { startRecording, stopRecording, type Quantise } from "./api";
import { i18n } from "./i18n";
import { onTransportSnapshot, store } from "./project";

/** What the armed track records: MIDI from its instrument, or the input. */
export type RecordMode = "audio" | "midi";

export interface MidiRecordState {
  target: string | null;
  quantise: Quantise;
  overdub: boolean;
  input: string | null;
}

export interface RecordState {
  armed: string | null;
  recording: boolean;
  seconds: number;
  report: string | null;
  disabled_reason: string | null;
  count_in_remaining_frames: number;
  mode: RecordMode;
  midi: MidiRecordState;
  audio_device: string | null;
}

const EMPTY_MIDI: MidiRecordState = {
  target: null,
  quantise: "off",
  overdub: false,
  input: null,
};

const DEFAULTS: RecordState = {
  armed: null,
  recording: false,
  seconds: 0,
  report: null,
  disabled_reason: null,
  count_in_remaining_frames: 0,
  mode: "audio",
  midi: EMPTY_MIDI,
  audio_device: null,
};

const [state, setState] = createSignal<RecordState>(DEFAULTS);
const [pending, setPending] = createSignal(false);
const [error, setError] = createSignal<string | null>(null);

/** Adopt a transport snapshot's record fields. */
export function adoptRecord(next: Partial<RecordState> | null | undefined): void {
  if (!next || typeof next.recording !== "boolean") return;
  setState({
    armed: next.armed ?? null,
    recording: next.recording,
    seconds: next.seconds ?? 0,
    report: next.report ?? null,
    disabled_reason: next.disabled_reason ?? null,
    count_in_remaining_frames: next.count_in_remaining_frames ?? 0,
    mode: next.mode === "midi" ? "midi" : "audio",
    midi: {
      target: next.midi?.target ?? null,
      quantise: next.midi?.quantise ?? "off",
      overdub: next.midi?.overdub === true,
      input: next.midi?.input ?? null,
    },
    audio_device: next.audio_device ?? null,
  });
}

// The take is drained by `get_transport_state`, so the 20 Hz poll is the
// record clock: every reply that carries `record` updates this store.
onTransportSnapshot((snapshot) => {
  if (snapshot.record) adoptRecord(snapshot.record);
});

// The input and MIDI settings belong to the session. The armed track, take
// and pending commands belong to one installation of the document.
createRoot(() => createComputed(on(store.documentIdentity, () => {
  setState(previous => ({
    ...DEFAULTS,
    audio_device: previous.audio_device,
    midi: { ...previous.midi, target: null },
  }));
  setPending(false);
  setError(null);
}, { defer: true })));

async function recordCommand<T>(
  request: () => Promise<T>,
  accept: (reply: T) => void,
  afterReplacement?: (reply: T) => void,
): Promise<T | null> {
  const generation = store.documentIdentity().generation;
  setPending(true);
  setError(null);
  try {
    const reply = await request();
    if (generation !== store.documentIdentity().generation) {
      afterReplacement?.(reply);
      return null;
    }
    accept(reply);
    return reply;
  } catch (failure) {
    if (generation === store.documentIdentity().generation) setError(String(failure));
    return null;
  } finally {
    if (generation === store.documentIdentity().generation) setPending(false);
  }
}

async function arm(track: string | null): Promise<void> {
  await recordCommand(
    () => invoke<{ record: RecordState }>("arm_track", { track }),
    snapshot => adoptRecord(snapshot.record),
  );
}

async function toggleArm(track: string): Promise<void> {
  await arm(state().armed === track ? null : track);
}

function start(): Promise<unknown> {
  if (!canToggle()) return Promise.resolve(null);
  return recordCommand(startRecording, snapshot => {
    adoptRecord(snapshot.record);
    // The take ring is drained only by the transport poll, so a record press
    // must start it; the poll adopts the running transport from here on.
    store.adoptTransport(snapshot);
    if (snapshot.playing || snapshot.record?.recording) store.startTransportPoll();
  });
}

function stop(): Promise<unknown> {
  if (pending()) return Promise.resolve(null);
  return recordCommand(stopRecording, snapshot => {
    adoptRecord(snapshot.record);
    store.adoptTransport(snapshot);
    // A committed take changes the project: adopt it so the piano roll and the
    // clip lane show the new notes at once, and open the pattern it wrote.
    if (snapshot.project) {
      store.applyTakeSnapshot(snapshot.project);
      const target = state().midi.target;
      if (state().mode === "midi" && target) store.setSelectedPatternName(target);
    }
  });
}

// Each successful settings reply confirms both session values. A later
// refusal leaves the last successful change in force.
let midiRequest = 0;
let confirmedMidiRequest = 0;

async function updateMidi(quantise: Quantise | null, overdub: boolean | null): Promise<void> {
  const request = ++midiRequest;
  const confirm = (next: MidiRecordState, sameDocument: boolean) => {
    if (!next || typeof next.overdub !== "boolean" || request < confirmedMidiRequest) return;
    confirmedMidiRequest = request;
    const settings = sameDocument ? next : { quantise: next.quantise, overdub: next.overdub };
    setState(current => ({ ...current, midi: { ...current.midi, ...settings } }));
  };
  await recordCommand(
    () => invoke<MidiRecordState>("set_midi_record_settings", { quantise, overdub }),
    next => confirm(next, true),
    next => confirm(next, false),
  );
}

/** Change the MIDI input quantise; the reply is the settings now in force. */
function setQuantise(quantise: Quantise): Promise<void> {
  return updateMidi(quantise, null);
}

/** Keep the notes already in the pattern instead of replacing the span. */
function setOverdub(overdub: boolean): Promise<void> {
  return updateMidi(null, overdub);
}

const armed = () => state().armed;
const recording = () => state().recording;
const seconds = () => state().seconds;
const report = () => state().report;
const disabledReason = () => state().disabled_reason;
const mode = () => state().mode;
const midi = () => state().midi;
const quantise = () => state().midi.quantise;
const overdub = () => state().midi.overdub;

const armedOrRecording = () => armed() !== null || recording();
const canToggle = () => !pending() && (armedOrRecording() || disabledReason() === null);

function toggle() {
  if (recording()) void stop();
  else void start();
}

/**
 * What a record press will do, as the arm chip says it: the pattern a MIDI take
 * lands in, or the device an audio take captures. `null` while nothing is armed.
 */
const armLine = (): string | null => {
  const current = state();
  if (!current.armed || current.recording) return null;
  if (current.mode === "midi") {
    return current.midi.target
      ? i18n.t("toolbar.armChipMidi", { pattern: current.midi.target })
      : i18n.t("toolbar.armChipMidiNew", { track: current.armed });
  }
  return current.audio_device
    ? i18n.t("toolbar.armChipAudio", { device: current.audio_device })
    : i18n.t("toolbar.armChipAudioUnknown");
};

/** `Recording 00:03` — the transport's pulsing status text. */
const recordingLabel = (): string => {
  const total = Math.max(0, Math.floor(state().seconds));
  const minutes = Math.floor(total / 60);
  const rest = total % 60;
  return `${String(minutes).padStart(2, "0")}:${String(rest).padStart(2, "0")}`;
};

function dispose(): void {
  setState(DEFAULTS);
  setPending(false);
  setError(null);
}

export const recordStore = {
  state,
  armed,
  recording,
  seconds,
  report,
  disabledReason,
  mode,
  midi,
  quantise,
  overdub,
  armLine,
  recordingLabel,
  pending,
  armedOrRecording,
  canToggle,
  toggle,
  error,
  adoptRecord,
  arm,
  toggleArm,
  start,
  stop,
  setQuantise,
  setOverdub,
  dispose,
};
