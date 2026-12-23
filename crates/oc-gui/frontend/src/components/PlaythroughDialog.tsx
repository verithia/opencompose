/**
 * Record Project Playthrough dialog — records a preview video of the project
 * with the playhead sweeping from beginning to end alongside rendered audio,
 * and saves the result as an MP4 file.
 */
import { For, Show, createMemo, createSignal, onCleanup, onMount } from "solid-js";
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
} from "../types/export";
import { bytesText } from "../utils/bytesText";
import { formatDuration, stemSlug } from "../utils/exportEstimate";
import { useTooltip } from "./Tooltip";

export interface PlaythroughDialogProps {
  onClose: () => void;
}

type Page = "options" | "recording" | "finished";

const PROGRESS_EVENT = "export-progress";

function describeFailure(cause: unknown): string {
  const message = cause instanceof Error ? cause.message : String(cause);
  if (cause instanceof RenderAudioError && cause.code === "cancelled") return message;
  return i18n.t("playthrough.failed", { error: message });
}

export function PlaythroughDialog(props: PlaythroughDialogProps) {
  const [resolutionId, setResolutionId] = createSignal<(typeof PLAYTHROUGH_RESOLUTIONS)[number]["id"]>("720p");
  const [fps, setFps] = createSignal<number>(30);
  const [path, setPath] = createSignal<string | null>(null);
  const [available, setAvailable] = createSignal<boolean | null>(null);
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
  const resolution = createMemo(
    () => PLAYTHROUGH_RESOLUTIONS.find((entry) => entry.id === resolutionId()) ?? PLAYTHROUGH_RESOLUTIONS[0],
  );
  const suggestedName = () => `${stemSlug(store.project.name ?? "", "untitled")}-playthrough.mp4`;
  const arrangementEstimate = () =>
    store.previewTrackIndex() === null ? store.transport().duration_seconds : 0;

  const dismiss = () => {
    if (dismissed) return;
    dismissed = true;
    props.onClose();
  };

  const validation = createMemo(() => {
    if (available() === false) {
      return unavailableReason() ?? i18n.t("playthrough.unavailable");
    }
    if (!path()) return i18n.t("playthrough.noPath");
    return null;
  });

  const canRecord = () => !dismissed && !busy() && !running() && available() !== false && validation() === null;

  const chooseFile = async () => {
    if (dismissed || busy()) return;
    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      if (dismissed) return;
      const chosen = await save({
        defaultPath: suggestedName(),
        filters: [{ name: "MP4 video", extensions: ["mp4"] }],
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

  const run = async (targetPath: string) => {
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
    if (!chosenTarget) return;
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
      await run(chosenTarget);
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
        setAvailable(cap?.available === true);
        setUnavailableReason(cap?.reason ?? null);
      })
      .catch((cause) => {
        if (dismissed) return;
        setAvailable(false);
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
        class="midi-dialog export-audio-dialog playthrough-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={i18n.t("playthrough.title")}
        onClick={(event) => event.stopPropagation()}
      >
        <header class="midi-dialog-header">
          <div>
            <div class="midi-dialog-title">{i18n.t("playthrough.title")}</div>
            <div class="midi-dialog-subtitle">{i18n.t("playthrough.subtitle")}</div>
          </div>
          <button
            class="midi-icon-btn export-audio-close"
            onClick={close}
            {...useTooltip(() => i18n.t("export.audio.close"))}
          >
            ×
          </button>
        </header>

        <div class="midi-dialog-body export-audio-body" inert={page() === "options" && busy()}>
          <Show when={page() === "options"}>
            <section class="export-audio-section">
              <div class="midi-field-label">{i18n.t("playthrough.resolution")}</div>
              <div class="midi-segmented" role="radiogroup" aria-label={i18n.t("playthrough.resolution")}>
                <For each={PLAYTHROUGH_RESOLUTIONS}>
                  {(entry) => (
                    <button
                      class="midi-segment"
                      classList={{ active: resolutionId() === entry.id }}
                      role="radio"
                      aria-checked={resolutionId() === entry.id}
                      onClick={() => setResolutionId(entry.id)}
                    >
                      {entry.label}
                    </button>
                  )}
                </For>
              </div>
            </section>

            <section class="export-audio-section">
              <div class="midi-field-label">{i18n.t("playthrough.frameRate")}</div>
              <div class="midi-segmented" role="radiogroup" aria-label={i18n.t("playthrough.frameRate")}>
                <For each={PLAYTHROUGH_FPS_OPTIONS}>
                  {(rate) => (
                    <button
                      class="midi-segment"
                      classList={{ active: fps() === rate }}
                      role="radio"
                      aria-checked={fps() === rate}
                      onClick={() => setFps(rate)}
                    >
                      {rate} fps
                    </button>
                  )}
                </For>
              </div>
            </section>

            <section class="export-audio-section">
              <div class="midi-field-label">{i18n.t("export.audio.file")}</div>
              <div class="export-audio-path-row">
                <span class="export-audio-path selectable" classList={{ "midi-muted": !path() }}>
                  {path() ?? suggestedName()}
                </span>
                <button class="midi-btn playthrough-choose-file" onClick={() => void chooseFile()}>
                  {i18n.t("export.audio.choose")}
                </button>
              </div>
              <Show when={arrangementEstimate() > 0}>
                <p class="midi-muted">
                  {i18n.t("playthrough.durationHint", {
                    duration: formatDuration(arrangementEstimate()),
                  })}
                </p>
              </Show>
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
                        {value().width} × {value().height} · {value().fps} fps
                      </strong>
                    </div>
                  </>
                )}
              </Show>
            </section>
          </Show>
        </div>

        <footer class="midi-dialog-footer">
          <div class="midi-footer-status">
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
