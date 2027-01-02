import { For, Show, createEffect, createMemo, createSignal, onCleanup } from "solid-js";
import { i18n } from "../../stores/i18n";
import { synthWaveformPreview, type WaveformPreview } from "../../stores/api";
export type { WaveformPreview };
import type { PresetDef } from "../../types/project";
import { paramValueToRawString } from "../../utils/authoredAdapters";
import "./SynthWaveDisplay.css";

/** Samples the backend renders; ~2.8 cycles of C3 at 48 kHz. */
export const PREVIEW_SAMPLES = 1024;
/** One request per settled edit burst, not one per slider event. */
export const PREVIEW_DEBOUNCE_MS = 70;
const MAX_TRACES = 8;
const MAX_POINTS = 256;
const TAU = Math.PI * 2;

/** Parameters that never affect isolated oscillator waveform preview. */
function isIgnoredPreviewKey(key: string): boolean {
  return key === "fx.count"
    || key.startsWith("fx.")
    || key.startsWith("fxmod.")
    || key.startsWith("filter.")
    || key.startsWith("filter2.")
    || key.startsWith("filter_env.")
    || key.startsWith("amp.")
    || key.startsWith("sub.")
    || key.startsWith("noise.")
    || key.startsWith("ring.")
    || key.startsWith("output.")
    || key.startsWith("mpe.")
    || key === "voice.glide"
    || key === "tuning.transpose"
    || key === "tuning.fine";
}

/** Stored oscillator-relevant patch values with live slider drafts layered on top. */
export function previewParams(
  preset: PresetDef,
  drafts: Record<string, number>,
): [string, string | null][] {
  const merged = new Map<string, string | null>();
  for (const [key, value] of preset.params) {
    if (!isIgnoredPreviewKey(key)) merged.set(key, paramValueToRawString(value));
  }
  for (const [key, value] of Object.entries(drafts)) {
    if (!isIgnoredPreviewKey(key)) merged.set(key, String(value));
  }
  return [...merged];
}

/** Static shape used before the first reply and when the command fails. */
function staticSample(waveform: number, phase: number): number {
  if (waveform === 0) return Math.sin(phase * TAU);
  if (waveform === 1) return phase * 2 - 1;
  if (waveform === 2) return phase < 0.5 ? 1 : -1;
  if (waveform === 3) return 1 - 4 * Math.abs(phase - 0.5);
  if (waveform === 5) {
    // Granular preview: overlapping Hann-windowed grain envelopes.
    const g1 = Math.sin(Math.PI * Math.min(1, Math.max(0, phase * 1.9))) ** 2
      * Math.sin(phase * TAU * 7);
    const g2 = Math.sin(Math.PI * Math.min(1, Math.max(0, (phase - 0.34) * 1.75))) ** 2
      * Math.sin(phase * TAU * 11 + 1.1);
    const g3 = Math.sin(Math.PI * Math.min(1, Math.max(0, (phase - 0.6) * 2.4))) ** 2
      * Math.sin(phase * TAU * 9 + 2.2);
    return Math.max(-1, Math.min(1, (g1 + g2 * 0.85 + g3 * 0.7) * 0.9));
  }
  if (waveform === 6) {
    // Spectral preview: additive harmonic formant contour.
    const env = Math.exp(-3.2 * (phase - 0.28) ** 2) + 0.55 * Math.exp(-9 * (phase - 0.68) ** 2);
    return (env * Math.sin(phase * TAU * 12) * 0.65 + (env - 0.45) * 0.55);
  }
  return (
    (Math.sin(phase * TAU) + 0.42 * Math.sin(phase * TAU * 3) + 0.2 * Math.sin(phase * TAU * 5))
    / 1.62
  );
}

function staticPoints(waveform: number): string {
  const points: string[] = [];
  for (let x = 0; x <= 100; x += 2) {
    points.push(`${x},${(25 - staticSample(waveform, x / 100) * 17).toFixed(2)}`);
  }
  return points.join(" ");
}

/** Map samples onto the 100 x 50 view box, normalised by the returned peak. */
export function tracePoints(samples: number[], peak: number): string {
  const count = samples.length;
  if (count === 0) return "";
  const scale = 17 / Math.max(Math.abs(peak), 1e-6);
  const stride = Math.max(1, Math.ceil(count / MAX_POINTS));
  const points: string[] = [];
  for (let index = 0; index < count; index += stride) {
    const x = (index / Math.max(1, count - 1)) * 100;
    points.push(`${x.toFixed(2)},${(25 - samples[index] * scale).toFixed(2)}`);
  }
  if ((count - 1) % stride !== 0) {
    points.push(`100,${(25 - samples[count - 1] * scale).toFixed(2)}`);
  }
  return points.join(" ");
}

function validPreview(value: unknown): value is WaveformPreview {
  if (!value || typeof value !== "object") return false;
  const candidate = value as Partial<WaveformPreview>;
  return (
    Array.isArray(candidate.mono)
    && candidate.mono.length > 0
    && candidate.mono.every((sample) => typeof sample === "number" && Number.isFinite(sample))
    && Array.isArray(candidate.traces)
    && typeof candidate.voices === "number"
    && typeof candidate.peak === "number"
    && typeof candidate.rms === "number"
  );
}

export function SynthWaveDisplay(props: {
  preset: PresetDef;
  drafts: Record<string, number>;
  oscillator: 0 | 1 | 2;
  waveform: number;
  label: string;
}) {
  const [preview, setPreview] = createSignal<WaveformPreview | null>(null);
  const [failed, setFailed] = createSignal(false);
  let timer: number | undefined;
  let disposed = false;
  let running = false;
  let pending = false;
  let generation = 0;
  const key = createMemo(() => JSON.stringify(previewParams(props.preset, props.drafts)));

  const request = async () => {
    if (disposed) return;
    const id = ++generation;
    try {
      const result = await synthWaveformPreview(
        previewParams(props.preset, props.drafts),
        props.oscillator,
        PREVIEW_SAMPLES,
      );
      if (disposed || id !== generation) return;
      if (!validPreview(result)) {
        setFailed(true);
        return;
      }
      setPreview(result);
      setFailed(false);
    } catch {
      // A failed preview must not take the editor down; keep the static shape.
      if (!disposed && id === generation) setFailed(true);
    }
  };

  const run = async () => {
    if (disposed) return;
    if (running) {
      pending = true;
      return;
    }
    running = true;
    do {
      pending = false;
      await request();
    } while (pending && !disposed);
    running = false;
  };

  createEffect(() => {
    key();
    // Invalidate any in-flight preview reply immediately so an earlier request
    // cannot render stale samples or flash static after parameters changed.
    generation += 1;
    if (disposed) return;
    if (timer !== undefined) window.clearTimeout(timer);
    timer = window.setTimeout(() => {
      timer = undefined;
      void run();
    }, PREVIEW_DEBOUNCE_MS);
  });

  onCleanup(() => {
    // The IPC call cannot be aborted; suppress its result instead.
    disposed = true;
    if (timer !== undefined) window.clearTimeout(timer);
  });

  const live = () => {
    const current = preview();
    return current && !failed() ? current : null;
  };
  const points = createMemo(() => {
    const current = live();
    return current ? tracePoints(current.mono, current.peak) : staticPoints(props.waveform);
  });
  const voices = createMemo(() => {
    const current = live();
    if (!current || current.voices <= 1) return [];
    return current.traces.slice(0, MAX_TRACES).map((trace) => tracePoints(trace, current.peak));
  });
  const readout = createMemo(() => {
    const current = live();
    if (!current) return "";
    const count = current.more_voices ? `${current.voices}v+` : `${current.voices}v`;
    return `pk ${current.peak.toFixed(2)} rms ${current.rms.toFixed(2)} · ${count}`;
  });

  return (
    <svg
      class="synth-wave-display"
      viewBox="0 0 100 50"
      preserveAspectRatio="none"
      role="img"
      aria-label={i18n.t("synth.waveformLabel", { name: props.label })}
      data-fallback={live() ? "false" : "true"}
    >
      <path class="synth-graph-grid" d="M0 25H100 M25 0V50 M50 0V50 M75 0V50" />
      <Show when={voices().length > 0}>
        <For each={voices()}>
          {(trace) => <polyline class="synth-wave-voice" points={trace} />}
        </For>
      </Show>
      <polyline class="synth-graph-line" points={points()} />
      <Show when={readout()}>
        <text x="2" y="6" class="synth-wave-readout">{readout()}</text>
      </Show>
      <Show when={failed()}>
        <text x="98" y="47" text-anchor="end" class="synth-wave-fallback">static</text>
      </Show>
    </svg>
  );
}
