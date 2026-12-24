/**
 * Record Project Playthrough dialog — records a preview video of the project
 * with the playhead sweeping from beginning to end alongside rendered audio,
 * and saves the result as an MP4 file.
 */
import { Show, createMemo, createSignal, onCleanup, onMount } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import { store } from "../stores/project";
import { i18n } from "../stores/i18n";
import * as api from "../stores/api";
import { RenderAudioError } from "../stores/transportApi";
import {
  PLAYTHROUGH_FPS_OPTIONS,
  PLAYTHROUGH_RESOLUTIONS,
  type ExportPhase,
  type ExportProgress,
  type PlaythroughResult,
  type PlaythroughCapabilities,
  type PlaythroughEncoding,
} from "../types/export";
import { bytesText } from "../utils/bytesText";
import { formatDuration, stemSlug } from "../utils/exportEstimate";
import { ExportChoices, ExportDestination, ExportHeader, exportChoiceKeys } from "./ExportControls";
import { useTooltip } from "./Tooltip";

export interface PlaythroughDialogProps {
  onClose: () => void;
}

type Page = "options" | "recording" | "finished";

const RESOLUTION_IDS = [...PLAYTHROUGH_RESOLUTIONS.map((option) => option.id), "custom"] as const;
type ResolutionId = (typeof RESOLUTION_IDS)[number];
const PROGRESS_EVENT = "export-progress";

function describeFailure(cause: unknown): string {
  const message = cause instanceof Error ? cause.message : String(cause);
  if (cause instanceof RenderAudioError && cause.code === "cancelled") return message;
  return i18n.t("playthrough.failed", { error: message });
}

export function PlaythroughDialog(props: PlaythroughDialogProps) {
  const [resolutionId, setResolutionId] = createSignal<ResolutionId>(PLAYTHROUGH_RESOLUTIONS[0].id);
  const [width, setWidth] = createSignal("");
  const [height, setHeight] = createSignal("");
  const [fps, setFps] = createSignal<number>(30);
  const [path, setPath] = createSignal<string | null>(null);
  const [capabilities, setCapabilities] = createSignal<PlaythroughCapabilities | null>(null);
  const [targetMode, setTargetMode] = createSignal(false);
  const [targetKbps, setTargetKbps] = createSignal("");
  const [crf, setCrf] = createSignal<number>();
  const [aac, setAac] = createSignal<number>();
  const [unavailableReason, setUnavailableReason] = createSignal<string | null>(null);
  const [page, setPage] = createSignal<Page>("options");
  const [phase, setPhase] = createSignal<ExportPhase | null>(null);
  const [fraction, setFraction] = createSignal(0);
  const [cancelling, setCancelling] = createSignal(false);
  const [cancelled, setCancelled] = createSignal(false);
  const [result, setResult] = createSignal<PlaythroughResult | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  const [confirmReplace, setConfirmReplace] = createSignal(false);
  const [busy, setBusy] = createSignal(false);

  let dismissed = false;
  let abandonStart = false;
  let activeExportId: string | null = null;
  let closeWhenStopped = false;

  onCleanup(() => {
    dismissed = true;
    if (activeExportId && !cancelling()) {
      void api.cancelExport(activeExportId).catch(() => {});
    }
  });

  const running = () => page() === "recording";
  const resolution = createMemo(() => resolutionId() === "custom"
    ? { width: Number(width()), height: Number(height()) }
    : PLAYTHROUGH_RESOLUTIONS.find((entry) => entry.id === resolutionId()) ?? PLAYTHROUGH_RESOLUTIONS[0]);
  const chooseResolution = (id: ResolutionId) => {
    if (id === "custom" && !width() && !height()) {
      const current = resolution();
      setWidth(String(current.width));
      setHeight(String(current.height));
    }
    setResolutionId(id);
  };
  const invalidDimension = (axis: "width" | "height") => {
    const sizes = capabilities()?.sizes;
    const value = resolution()[axis];
    return !!sizes && (value % 2 !== 0 || value < sizes[`min_${axis}`] || value > sizes[`max_${axis}`]);
  };
  const suggestedName = () => `${stemSlug(store.project.name ?? "", "untitled")}-playthrough.mp4`;
  const arrangementEstimate = () =>
    store.previewTrackIndex() === null ? store.transport().duration_seconds : 0;

  const choices = () => capabilities()?.encoding;
  const defaultCrf = () => {
    const rate = choices()?.defaults.video;
    return rate?.mode === "quality" ? rate.crf : null;
  };
  const encoding = createMemo<PlaythroughEncoding | null>(() => {
    const options = choices();
    if (!options) return null;
    const preferred = options.defaults.video;
    return {
      video: targetMode()
        ? { mode: "target", kbps: Number(targetKbps()) }
        : preferred.mode === "quality"
          ? { mode: "quality", crf: crf() ?? preferred.crf }
          : preferred,
      audio_kbps: aac() ?? options.defaults.audio_kbps,
    };
  });
  const rateError = () => {
    const options = choices();
    const rate = encoding()?.video;
    if (!options || rate?.mode !== "target") return null;
    const { min_video_kbps: min, max_video_kbps: max } = options;
    return Number.isInteger(rate.kbps) && rate.kbps >= min && rate.kbps <= max
      ? null : i18n.t("playthrough.invalidRate", { min, max });
  };
  const estimate = () => {
    const request = encoding();
    const seconds = arrangementEstimate();
    if (!request || request.video.mode !== "target" || rateError() || seconds <= 0) return null;
    return bytesText(((request.video.kbps + request.audio_kbps) * 1000 * seconds) / 8);
  };
  const videoLabel = () => {
    const video = result()?.encoding.video;
    if (video?.mode === "target") return i18n.t("playthrough.targetValue", { kbps: video.kbps });
    return video?.mode === "quality" ? `CRF ${video.crf}` : i18n.t("playthrough.automatic");
  };
  const format = () => {
    const encoder = capabilities()?.encoder;
    if (!encoder) return "MP4";
    return encoder === "mpeg4" ? "MP4 · MPEG-4 + AAC" : "MP4 · H.264 + AAC";
  };

  const dismiss = () => {
    if (dismissed) return;
    dismissed = true;
    props.onClose();
  };

  const validation = createMemo(() => {
    if (unavailableReason()) return unavailableReason();
    const sizes = capabilities()?.sizes;
    if (sizes && (invalidDimension("width") || invalidDimension("height"))) {
      return i18n.t("playthrough.invalidSize", sizes);
    }
    const rate = rateError();
    if (rate) return rate;
    if (!path()) return i18n.t("playthrough.noPath");
    return null;
  });

  const canRecord = () => !dismissed && !busy() && !running() && encoding() !== null && validation() === null;

  const chooseFile = async () => {
    if (dismissed || busy()) return;
    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      if (dismissed) return;
      const chosen = await save({
        defaultPath: suggestedName(),
        filters: [{ name: "MP4", extensions: ["mp4"] }],
      });
      if (!dismissed && !busy() && typeof chosen === "string" && chosen) {
        setPath(chosen);
        setConfirmReplace(false);
        setError(null);
      }
    } catch (cause) {
      if (!dismissed) setError(i18n.t("export.audio.chooseFailed", { error: String(cause) }));
    }
  };

  const run = async (targetPath: string, settings: PlaythroughEncoding) => {
    setError(null);
    setCancelled(false);
    setConfirmReplace(false);
    setPhase("rendering");
    setFraction(0);
    setPage("recording");
    abandonStart = false;
    try {
      const exportId = await api.beginAudioExport();
      if (dismissed || abandonStart) {
        await api.cancelExport(exportId);
        if (!dismissed) setPage("options");
        return;
      }
      activeExportId = exportId;
      const res = resolution();
      const recorded = await api.exportPlaythrough({
        output_path: targetPath,
        export_id: exportId,
        width: res.width,
        height: res.height,
        fps: fps(),
        encoding: settings,
      });
      if (dismissed) return;
      setResult(recorded);
      setError(null);
      setPage("finished");
    } catch (cause) {
      if (dismissed) return;
      setError(describeFailure(cause));
      setCancelled(cause instanceof RenderAudioError && cause.code === "cancelled");
      setPage("options");
    } finally {
      activeExportId = null;
      if (!dismissed) {
        setPhase(null);
        setCancelling(false);
        const shouldClose = closeWhenStopped && cancelled();
        closeWhenStopped = false;
        if (shouldClose) dismiss();
      }
    }
  };

  const submit = async (checkTarget: boolean) => {
    if (!canRecord()) return;
    const chosenTarget = path();
    const settings = encoding();
    if (!chosenTarget || !settings) return;
    setError(null);
    setBusy(true);
    try {
      if (checkTarget) {
        const exists = await api.exportTargetExists(chosenTarget);
        if (dismissed) return;
        if (exists) {
          setConfirmReplace(true);
          return;
        }
      }
      await run(chosenTarget, settings);
    } catch (cause) {
      if (!dismissed) setError(describeFailure(cause));
    } finally {
      if (!dismissed) setBusy(false);
    }
  };

  const cancel = async () => {
    if (dismissed || !running() || cancelling()) return;
    setCancelling(true);
    setError(null);
    const exportId = activeExportId;
    if (exportId === null) {
      abandonStart = true;
      return;
    }
    try {
      const accepted = await api.cancelExport(exportId);
      if (!dismissed && activeExportId === exportId && !accepted) {
        closeWhenStopped = false;
        setCancelling(false);
      }
    } catch (cause) {
      if (dismissed || activeExportId !== exportId) return;
      closeWhenStopped = false;
      setError(describeFailure(cause));
      setCancelling(false);
    }
  };

  const showFile = async () => {
    const published = result();
    if (!published) return;
    try {
      await api.revealExport(published.path);
    } catch (cause) {
      if (!dismissed) setError(i18n.t("export.audio.revealFailed", { error: String(cause) }));
    }
  };

  const close = () => {
    if (activeExportId !== null) {
      closeWhenStopped = true;
      void cancel();
      return;
    }
    dismiss();
  };

  const phaseLabel = () => {
    switch (phase()) {
      case "encoding":
        return i18n.t("playthrough.phaseEncoding");
      case "publishing":
        return i18n.t("export.audio.phasePublishing");
      case "done":
        return i18n.t("export.audio.phaseDone");
      case "cancelled":
        return i18n.t("export.audio.phaseCancelled");
      default:
        return i18n.t("export.audio.phaseRendering");
    }
  };

  onMount(() => {
    void api
      .playthroughCapabilities()
      .then((cap) => {
        if (dismissed) return;
        if (!cap?.available || !cap.encoding) {
          setUnavailableReason(cap?.reason || i18n.t("playthrough.unavailable"));
          return;
        }
        setTargetKbps(String(cap.encoding.initial_video_kbps));
        setCapabilities(cap);
      })
      .catch((cause) => {
        if (dismissed) return;
        setUnavailableReason(String(cause));
      });
  });

  let stopListening: (() => void) | null = null;
  onMount(() => {
    void listen<ExportProgress>(PROGRESS_EVENT, ({ payload }) => {
      if (dismissed || activeExportId === null || payload?.export_id !== activeExportId) return;
      setPhase(payload.phase);
      setFraction(payload.phase === "cancelled" ? 0 : payload.fraction);
    }).then((unlisten) => {
      if (dismissed) unlisten();
      else stopListening = unlisten;
    });
    onCleanup(() => {
      stopListening?.();
      stopListening = null;
    });
  });

  onMount(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") close();
    };
    document.addEventListener("keydown", onKeyDown);
    onCleanup(() => document.removeEventListener("keydown", onKeyDown));
  });

  return (
    <div class="midi-overlay" onClick={close}>
      <div
        class="midi-dialog export-dialog export-audio-dialog playthrough-dialog"
        onKeyDown={exportChoiceKeys}
        role="dialog"
        aria-modal="true"
        aria-label={i18n.t("playthrough.title")}
        onClick={(event) => event.stopPropagation()}
      >
        <ExportHeader title={i18n.t("playthrough.title")} detail={format()} onClose={close} />

        <div class="midi-dialog-body export-audio-body" inert={page() === "options" && busy()}>
          <Show when={page() === "options"}>
            <section class="export-audio-section">
              <ExportChoices
                label={i18n.t("playthrough.resolution")}
                values={RESOLUTION_IDS}
                selected={resolutionId()}
                onSelect={chooseResolution}
                text={(value) => value === "custom" ? i18n.t("playthrough.custom") : value}
                unit={resolutionId() === "custom" ? undefined : `${resolution().width} × ${resolution().height}`}
              />
              <Show when={resolutionId() === "custom" && capabilities()?.sizes}>
                {(sizes) => (
                  <div class="export-field">
                    <span class="midi-field-label">{i18n.t("playthrough.dimensions")}</span>
                    <div class="export-choice-line">
                      <input
                        aria-label={i18n.t("playthrough.width")}
                        aria-invalid={invalidDimension("width")}
                        type="number"
                        step="2"
                        min={sizes().min_width}
                        max={sizes().max_width}
                        value={width()}
                        onInput={(event) => setWidth(event.currentTarget.value)}
                      />
                      ×
                      <input
                        aria-label={i18n.t("playthrough.height")}
                        aria-invalid={invalidDimension("height")}
                        type="number"
                        step="2"
                        min={sizes().min_height}
                        max={sizes().max_height}
                        value={height()}
                        onInput={(event) => setHeight(event.currentTarget.value)}
                      />
                      px
                    </div>
                  </div>
                )}
              </Show>
              <ExportChoices
                label={i18n.t("playthrough.frameRate")}
                values={PLAYTHROUGH_FPS_OPTIONS}
                selected={fps()}
                text={(value) => `${value} fps`}
                onSelect={setFps}
              />
            </section>

            <Show when={choices()}>
              {(options) => (
                <section class="export-audio-section">
                  <ExportChoices
                    label={i18n.t("playthrough.videoMode")}
                    values={["default", "target"] as const}
                    selected={targetMode() ? "target" : "default"}
                    text={(mode) => mode === "target" ? i18n.t("playthrough.target")
                      : options().quality_levels.length ? i18n.t("playthrough.qualityMode")
                      : i18n.t("playthrough.automatic")}
                    onSelect={(mode) => setTargetMode(mode === "target")}
                  />
                  <Show when={targetMode()}>
                    <label class="export-field">
                      <span class="midi-field-label">{i18n.t("playthrough.videoBitrate")}</span>
                      <span class="export-choice-line">
                        <input
                          class="export-video-rate"
                          aria-label={i18n.t("playthrough.videoBitrate")}
                          aria-invalid={rateError() !== null}
                          type="number"
                          step="1"
                          min={options().min_video_kbps}
                          max={options().max_video_kbps}
                          value={targetKbps()}
                          onInput={(event) => setTargetKbps(event.currentTarget.value)}
                        />
                        kbps
                      </span>
                    </label>
                    <p class="export-note">{i18n.t("playthrough.targetNote")}</p>
                  </Show>
                  <Show when={!targetMode() && defaultCrf()}>
                    {(standard) => (
                      <>
                        <ExportChoices
                          label={i18n.t("playthrough.quality")}
                          values={options().quality_levels}
                          selected={crf() ?? standard()}
                          text={(value) => {
                            const label = value > standard() ? i18n.t("playthrough.compact")
                              : value === standard() ? i18n.t("playthrough.standard")
                              : i18n.t("playthrough.high");
                            return `${label} · ${value}`;
                          }}
                          onSelect={setCrf}
                        />
                        <p class="export-note">{i18n.t("playthrough.crfNote")}</p>
                      </>
                    )}
                  </Show>
                  <ExportChoices
                    label={i18n.t("playthrough.audioBitrate")}
                    values={options().audio_kbps}
                    selected={aac() ?? options().defaults.audio_kbps}
                    onSelect={setAac}
                    unit="kbps"
                  />
                </section>
              )}
            </Show>

            <section class="export-audio-section">
              <ExportDestination
                path={path()}
                placeholder={suggestedName()}
                buttonClass="playthrough-choose-file"
                choose={() => void chooseFile()}
              />
            </section>

            <Show when={confirmReplace()}>
              <section class="export-audio-overwrite" role="alertdialog">
                <div class="export-audio-overwrite-title">
                  {i18n.t("export.audio.overwriteTitle", { file: path() ?? "" })}
                </div>
                <div class="midi-muted">{i18n.t("export.audio.overwriteBody")}</div>
                <div class="export-audio-overwrite-actions">
                  <button class="midi-btn export-audio-keep" onClick={() => setConfirmReplace(false)}>
                    {i18n.t("export.audio.cancel")}
                  </button>
                  <button
                    class="midi-btn midi-btn-primary export-audio-replace"
                    onClick={() => void submit(false)}
                  >
                    {i18n.t("export.audio.replace")}
                  </button>
                </div>
              </section>
            </Show>
          </Show>

          <Show when={page() === "recording"}>
            <section class="export-audio-progress" aria-live="polite">
              <div class="export-audio-phase">{phaseLabel()}</div>
              <div class="export-audio-track">
                <div
                  class="export-audio-track-fill"
                  classList={{ "export-audio-track-known": fraction() > 0 }}
                  style={fraction() > 0 ? { width: `${Math.round(fraction() * 100)}%` } : undefined}
                />
              </div>
              <p class="midi-muted export-audio-cancel-note">
                {cancelling()
                  ? i18n.t("export.audio.cancelling")
                  : i18n.t("export.audio.cancelHint")}
              </p>
            </section>
          </Show>

          <Show when={page() === "finished"}>
            <section class="export-audio-finished">
              <div class="midi-panel-head">{i18n.t("playthrough.finished")}</div>
              <Show when={result()}>
                {(value) => (
                  <>
                    <div class="export-audio-finished-row">
                      <span>{i18n.t("export.audio.finishedFile")}</span>
                      <strong class="selectable export-audio-finished-path">{value().path}</strong>
                    </div>
                    <div class="export-audio-finished-row">
                      <span>{i18n.t("export.audio.finishedSize")}</span>
                      <strong>{bytesText(value().bytes)}</strong>
                    </div>
                    <div class="export-audio-finished-row">
                      <span>{i18n.t("playthrough.finishedDuration")}</span>
                      <strong>{formatDuration(value().duration_seconds)}</strong>
                    </div>
                    <div class="export-audio-finished-row">
                      <span>{i18n.t("playthrough.finishedVideo")}</span>
                      <strong>
                        {value().width} × {value().height} · {value().fps} fps · {videoLabel()}
                      </strong>
                    </div>
                    <div class="export-audio-finished-row">
                      <span>{i18n.t("playthrough.audioBitrate")}</span>
                      <strong>AAC · {i18n.t("playthrough.targetValue", { kbps: value().encoding.audio_kbps })} · {value().sample_rate} Hz</strong>
                    </div>
                  </>
                )}
              </Show>
            </section>
          </Show>
        </div>

        <footer class="midi-dialog-footer">
          <div class="midi-footer-status">
            <Show when={page() === "options" && !error() && !rateError() && arrangementEstimate() > 0}>
              <div class="playthrough-estimate">
                {i18n.t("playthrough.durationHint", { duration: formatDuration(arrangementEstimate()) })}
                <Show when={estimate()}>{(size) => <strong> ≈ {size()}</strong>}</Show>
              </div>
            </Show>
            <Show when={error()}>
              <span
                class="midi-error-text selectable export-audio-error"
                classList={{ "export-audio-cancelled": cancelled() }}
                data-cancelled={cancelled() ? "true" : "false"}
              >
                {error()}
              </span>
            </Show>
            <Show when={!error() && page() === "options" && validation()}>
              <span class="midi-warn-text export-audio-validation">{validation()}</span>
            </Show>
          </div>
          <div class="midi-footer-actions">
            <Show when={page() === "options"}>
              <button class="midi-btn" onClick={close}>
                {i18n.t("export.audio.cancel")}
              </button>
              <button
                class="midi-btn midi-btn-primary playthrough-confirm"
                onClick={() => void submit(true)}
                disabled={!canRecord()}
                {...useTooltip(() => validation() ?? i18n.t("playthrough.record"))}
              >
                {busy() ? i18n.t("playthrough.recording") : i18n.t("playthrough.record")}
              </button>
            </Show>
            <Show when={page() === "recording"}>
              <button
                class="midi-btn export-audio-cancel"
                onClick={cancel}
                disabled={cancelling()}
                {...useTooltip(() => i18n.t("export.audio.cancelHint"))}
              >
                {cancelling() ? i18n.t("export.audio.cancelling") : i18n.t("export.audio.cancel")}
              </button>
            </Show>
            <Show when={page() === "finished"}>
              <button class="midi-btn" onClick={close}>
                {i18n.t("export.audio.close")}
              </button>
              <button class="midi-btn midi-btn-primary export-audio-show-file" onClick={showFile}>
                {i18n.t("export.audio.showFile")}
              </button>
            </Show>
          </div>
        </footer>
      </div>
    </div>
  );
}
