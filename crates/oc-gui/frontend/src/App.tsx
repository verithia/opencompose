import { mountExternalProjectChanges, retryTerminalRefresh, terminalAttached, terminalEditing, terminalRefreshNeeded, terminalSynchronizing } from "./stores/externalProjectChanges";
import { hasQueuedProject, mountOsProjectOpen } from "./stores/osProjectOpen";
import { mountNativeMenu } from "./stores/nativeMenu";
import { ClipDetailView } from "./components/ClipDetailView";
import { onMount, onCleanup, Show, Switch, Match, For, createEffect, createSignal, createMemo, on, ErrorBoundary, type JSX } from "solid-js";
import { store, type DocumentDecision } from "./stores/project";
import { captureDocumentDrafts } from "./stores/documentAdmission";
import { prepareWebAudioHandoff } from "./stores/webAudioFocus";
import { adoptRecord, recordStore } from "./stores/record";
import { bounceStore } from "./stores/bounce";
import { automationWriteReport } from "./stores/automationWrite";

import {
  panelStore,
  BOTTOM_MODES,
  BOTTOM_KEYS,
  SIDEBAR_PANEL_IDS,
  type PanelId,
  type BottomMode,
  type SidebarPanelId,
} from "./stores/panels";
import { log } from "./stores/log";
import { i18n } from "./stores/i18n";
import { midiStore } from "./stores/midiLive";
import { Arrangement, ArrangementHeader } from "./components/Arrangement";
import { WindowResizeEdges } from "./components/WindowControls";
import { BuildProgressChip } from "./components/BuildProgressChip";
import { showClipSource } from "./components/ClipTimeline";
import { ClipEditor } from "./components/ClipEditor";
import { ResourcesDock } from "./components/ResourcesPanel";
import { AuthoredMixerInserts } from "./components/AuthoredMixerInserts";
import { Mixer } from "./components/Mixer";
import { DslEditor } from "./components/DslEditor";
import { PianoRoll } from "./components/PianoRoll";
import { PatternPanel } from "./components/PatternPanel";
import { FloatingPanel } from "./components/FloatingPanel";
import { PluginBrowser } from "./components/PluginBrowser";
import { PresetEditor } from "./components/PresetEditor";
import { DrumKitPanel } from "./components/DrumKitPanel";
import { SampleMarketPanel } from "./components/SampleMarketPanel";
import { AiPanel } from "./components/AiPanel";
import { StoreBrowser } from "./components/StoreBrowser";
import { CodeIcon, PlugIcon, SparkIcon, StoreIcon } from "./components/icons";
import { MidiImportDialog } from "./components/MidiImportDialog";
import { MidiExportDialog } from "./components/MidiExportDialog";
import { ExportAudioDialog } from "./components/ExportAudioDialog";
import { PlaythroughDialog } from "./components/PlaythroughDialog";
import { playthroughStore } from "./stores/playthrough";
import { HistoryPanel } from "./components/HistoryPanel";
import { briefText } from "./stores/historyText";
import { bytesText } from "./utils/bytesText";
import { historyStorage } from "./stores/historyStorage";
import { WorkspaceChooser, WorkspaceChooserDialog } from "./components/WorkspaceChooser";
import { LanguagePrompt } from "./components/LanguagePrompt";
import { Onboarding, SetupInstallNotice, Splash } from "./components/Onboarding";
import { TooltipLayer, useTooltip } from "./components/Tooltip";
import { ContextMenuLayer } from "./components/ContextMenu";
import { GainEnvelopeWindow } from "./components/GainEnvelopeWindow";
import { midiDialogStore } from "./stores/midiUi";
import { recoveryStore } from "./stores/recovery";
import { RecoveryDialog } from "./components/RecoveryDialog";
import { exportAudioStore } from "./stores/exportAudio";
import { preferencesStore } from "./stores/preferencesBundle";
import { onboardingStore } from "./stores/onboarding";
import { PreferencesDialog } from "./components/PreferencesDialog";
import { uiScaleStore } from "./stores/uiScale";
import { workspaceStore } from "./stores/workspace";
import { dispatchKeydown } from "./stores/keymap";
import { spacePlaybackCommand } from "./stores/commands";
import { prepareQuit, projectBuildProgress, quitNow, stopRecording } from "./stores/api";
import type { BuildSnapshot } from "./types/transport";
import { QuitDialog } from "./components/QuitDialog";
import { TextPromptDialog } from "./components/TextPromptDialog";
import { ProxySuggestion } from "./components/ProxySuggestion";
import { dialogOpen } from "./components/modalEscape";
import { CommandPalette } from "./components/CommandPalette";
import { ShortcutEditor } from "./components/ShortcutEditor";
import { projectClock } from "./utils/projectClock";
import { beginPointerDrag } from "./utils/pointerDrag";
import type { MidiImportResult } from "./stores/midi";

// Scale the prompts with the user's bindings while the editor is behind them.
const setupCommands = new Set(["view.uiScaleUp", "view.uiScaleDown", "view.uiScaleReset"]);
const externalAgentStates = ["status.externalConnected", "status.externalEditing", "status.externalSyncing", "status.terminalRetry"] as const;

export default function App() {
  // Asked once per machine; the stored choice is what later launches read.
  const [languageChosen, setLanguageChosen] = createSignal(i18n.hasStoredLocale());
  const [startupChecked, setStartupChecked] = createSignal(false);
  const [splashDone, setSplashDone] = createSignal(!onboardingStore.pending());
  const [quitPrompt, setQuitPrompt] = createSignal(false);
  const [quitRecording, setQuitRecording] = createSignal(false);
  const [quitBusy, setQuitBusy] = createSignal(false);
  // Where the request came from: a window close leaves the window, a quit
  // leaves the process.
  /**
   * What the render thread is preparing. Two polls report it: the dedicated
   * one, which runs at all times, and the transport poll during playback. The
   * newest answer from either wins, so a report the transport carried before
   * a pause cannot come back after the dedicated poll has seen the load end.
   */
  const [buildReport, setBuildProgress] = createSignal<BuildSnapshot | null>(null);
  // A report on its way while an edit replaced the document describes the
  // replaced load; the edit's reply names the generation the current one has.
  const buildProgress = createMemo(() => {
    const report = buildReport();
    if (!report || typeof report.generation !== "number") return report;
    return report.generation >= store.buildFloor() ? report : null;
  });
  /** The project name the operator is editing; the webview has no prompt. */
  const [renameProject, setRenameProject] = createSignal<string | null>(null);
  let buildPollFastUntil = 0;
  let dividerRef: HTMLDivElement | undefined;
  let clipCursorLayer!: HTMLDivElement;
  let appRef: HTMLDivElement | undefined;
  let splitContainerRef: HTMLDivElement | undefined;

  const statusProject = () => store.authored()?.project ?? store.project;
  const statusSelection = createMemo(() => {
    if (store.authored()) {
      const selected = store.selectedPlacementId();
      const use = selected === null ? undefined : store.authoredClipUses().byPlacement.get(selected);
      return use ? use.row.name + " / " + use.item.label : i18n.t("status.noSelection");
    }
    const track = store.selectedTrack();
    const pattern = store.selectedPattern();
    if (pattern && track) return `${track.name} / ${pattern.name}`;
    if (pattern) return pattern.name;
    if (track) return track.name;
    return i18n.t("status.noSelection");
  });

  const statusKey = createMemo(() => {
    const key = store.project.properties.key;
    if (!key) return i18n.t("status.keyUnset");
    const accidental = key.accidental === "Sharp" ? "#" : key.accidental === "Flat" ? "b" : "";
    return i18n.t("status.key", { key: `${key.root}${accidental} ${key.mode}` });
  });

  const displaySeconds = createMemo(() => {
    const scrub = store.scrubPosition();
    if (scrub !== null) return projectClock(store.project.properties).secondsAt(scrub);
    const placedAudition = store.auditionArrangementBeats();
    if (placedAudition !== null) return projectClock(store.project.properties).secondsAt(placedAudition);
    const privateSeconds = store.auditionPositionSeconds();
    if (privateSeconds !== null) return privateSeconds;
    const displayedBeat = store.previewCursorBeats();
    if (displayedBeat !== null) return projectClock(store.project.properties).secondsAt(displayedBeat);
    const transport = store.transport();
    if (!transport.playing) return transport.position_seconds;
    // The time follows the playhead, which runs on between two polls and
    // while a plug-in start keeps the app from answering one.
    const seconds = projectClock(store.project.properties).secondsAt(store.smoothPositionBeats());
    const end = transport.duration_seconds > 0 ? transport.duration_seconds : Infinity;
    return Math.min(Math.max(0, seconds), end);
  });

  const statusTime = createMemo(() => {
    const preview = store.scrubPosition() === null && store.auditionArrangementBeats() === null &&
      store.auditionPositionSeconds() !== null;
    const time = formatTime(displaySeconds());
    return preview ? i18n.t("status.localPreviewTime", { time })
      : time + " / " + formatTime(store.transport().duration_seconds);
  });

  const transportLabel = createMemo(() => {
    const t = store.transport();
    if (store.playbackPlaying()) return i18n.t("transport.play");
    if (store.auditionActive()) return i18n.t("transport.paused");
    if (t.position_seconds > 0) return i18n.t("transport.paused");
    return i18n.t("transport.stop");
  });

  const panelLabel = (id: PanelId) => store.authored() && id === "clips" ? i18n.t("clipEditor.title")
    : i18n.t(`panel.${id}` as Parameters<typeof i18n.t>[0]);

  // Keep the Space target visible: the status bar names what the next press hits.
  const spaceTarget = createMemo(() => {
    const command = spacePlaybackCommand();
    switch (command.kind) {
      case "audition-preset":
        return i18n.t("status.spacePreset", { preset: command.preset });
      case "audition-pattern":
        return i18n.t("status.spaceClip", { clip: command.pattern });
      case "audition-clip":
        return i18n.t("status.spaceClip", { clip: command.clip.label });
      case "toggle-audition":
        return i18n.t("status.spaceAudition");
      default:
        return i18n.t("status.spaceTimeline");
    }
  });

  onMount(() => {
    // A structural edit rebuilds every instrument while stopped, so the chip
    // needs its own poll: the transport poll only runs during playback.
    let buildPollStopped = false;
    let buildPollTimer: number | undefined;
    const pollBuild = async () => {
      if (buildPollStopped) return;
      let next: BuildSnapshot | null = null;
      try {
        const snapshot = await projectBuildProgress();
        // An older backend or a test double answers with another shape.
        next = snapshot && typeof snapshot.stage === "string" ? snapshot : null;
      } catch {
        next = null;
      }
      if (buildPollStopped) return;
      setBuildProgress(next);
      const fast = next !== null || performance.now() < buildPollFastUntil;
      buildPollTimer = window.setTimeout(pollBuild, fast ? 120 : 1200);
    };
    buildPollTimer = window.setTimeout(pollBuild, 300);
    onCleanup(() => {
      buildPollStopped = true;
      if (buildPollTimer !== undefined) window.clearTimeout(buildPollTimer);
    });
    // Each transport snapshot is a fresh object, while local transport edits
    // (an optimistic Play, a seek, a new document) copy the previous one: only
    // a snapshot the backend just sent changes this reference. The effect still
    // runs on every transport change, so an unchanged reference is skipped.
    createEffect(on(() => store.transport().build, (build, previous) => {
      if (build !== previous) setBuildProgress(build ?? null);
    }, { defer: true }));
    // Any document revision may start a build; ask quickly afterwards.
    createEffect(on(() => store.projectRevision, () => {
      buildPollFastUntil = performance.now() + 8000;
    }));
    // Another project has another history; its size decides the notice.
    createEffect(on(() => [store.documentIdentity().generation, store.filePath(), store.documentLoadPending, store.documentRevision() >= 0],
      () => void historyStorage.refresh()));
    onCleanup(mountNativeMenu({
      blocked: () => dialogOpen() || onboardingStore.pending() || !languageChosen() || quitPrompt(),
      onQuit: () => void askToQuit(),
    }));
    if (!splashDone()) {
      const timer = window.setTimeout(() => setSplashDone(true), 1400);
      onCleanup(() => window.clearTimeout(timer));
    }
    // A launch file and its native workspace enter the UI together.
    let disposed = false;
    const startupReady = store.initStartupProject(workspaceStore.publishScope).then(async supplied => {
      const direct = supplied || !!store.filePath()
        || ((onboardingStore.pending() || !languageChosen()) && await hasQueuedProject());
      if (!disposed) {
        // A document opened at launch takes priority for this window only.
        if (direct) {
          onboardingStore.defer();
          setLanguageChosen(true);
          setSplashDone(true);
        }
        setStartupChecked(true);
      }
      return workspaceStore.init();
    });
    onCleanup(mountExternalProjectChanges(startupReady));
    onCleanup(mountOsProjectOpen(startupReady,
      () => dialogOpen() || onboardingStore.pending() || !languageChosen() || quitPrompt()));
    uiScaleStore.init();
    void midiStore.init();
    appRef?.addEventListener("pointerdown", handleRegionInteraction, true);
    appRef?.addEventListener("focusin", handleRegionInteraction, true);
    log.info("app", "OpenCompose DAW started");

    // Close ends the document window (and the app when it is the last one).
    // The OS must not destroy it before the asynchronous Save/Discard decision.
    const listeners: (() => void)[] = [];
    const ownListener = (release: () => void) => {
      if (disposed) release();
      else listeners.push(release);
    };
    onCleanup(() => { disposed = true; listeners.forEach(release => release()); });
    void prepareWebAudioHandoff().catch((error) => log.warn("audio", String(error)));
    void import("@tauri-apps/api/window").then(({ getCurrentWindow }) => {
      const win = getCurrentWindow();
      return win.onCloseRequested(async (event) => {
        event.preventDefault();
        await askToQuit();
      });
    }).then(ownListener).catch(error => log.warn("app", String(error)));
    // Quit from the menu/platform uses the same guarded document decision.
    void import("@tauri-apps/api/event").then(({ listen }) =>
      listen("quit_requested", () => void askToQuit()),
    ).then(ownListener).catch(error => log.warn("app", String(error)));
  });

  // ── Quit handlers ──
  let quitDecision: DocumentDecision | null = null;
  let sameQuitInput = () => true;
  const [quitBackendDirty, setQuitBackendDirty] = createSignal(false);
  const quitCanSave = () => store.canSaveAlongsideDrafts() &&
    (quitRecording() || quitBackendDirty() || store.dirty());

  function releaseQuitDecision() {
    setQuitPrompt(false);
    setQuitRecording(false);
    setQuitBackendDirty(false);
    quitDecision?.release();
    quitDecision = null;
  }

  createEffect(on(store.documentIdentity, (identity, previous) => {
    if (identity.generation !== previous?.generation) releaseQuitDecision();
  }, { defer: true }));
  onCleanup(releaseQuitDecision);

  async function askToQuit() {
    if (quitDecision) return;
    const owner = store.beginDocumentDecision({ reportBusy: true });
    if (!owner) return;
    quitDecision = owner;
    try {
      const result = await prepareQuit();
      if (!owner.current()) return;
      setQuitRecording(result.recording);
      setQuitBackendDirty(result.dirty);
      if (quitCanSave() || store.hasPendingInput()) {
        const sameFields = captureDocumentDrafts();
        const source = store.dslDraft();
        sameQuitInput = () => sameFields() && (store.dslDraft() === null || store.dslDraft() === source);
        setQuitPrompt(true);
      } else await leave();
    } catch (error) {
      if (owner.current()) store.setError(String(error));
    } finally {
      if (quitDecision === owner && !quitPrompt()) releaseQuitDecision();
    }
  }

  async function finishQuitTake(owner: DocumentDecision): Promise<boolean> {
    if (!quitRecording()) return true;
    try {
      const result = await stopRecording();
      if (!owner.current()) return false;
      if (result.project) store.applyTakeSnapshot(result.project);
      adoptRecord(result.record);
      store.adoptTransport(result);
      owner.refreshAfterWrite();
      setQuitRecording(false);
      return true;
    } catch (error) {
      if (owner.current()) store.setError(String(error));
      return false;
    }
  }

  async function confirmQuit(saveChanges: boolean) {
    const owner = quitDecision;
    if (quitBusy() || !owner?.current() || (saveChanges ? !quitCanSave() : !sameQuitInput())) return;
    setQuitBusy(true);
    try {
      if (!await finishQuitTake(owner) || !owner.current()) return;
      if (saveChanges) {
        const saved = store.filePath() ? await store.saveFile(undefined, owner)
          : await store.saveAsFile(() => quitPrompt(), owner);
        if (!saved) return;
        setQuitBackendDirty(false);
        if (store.dirty() || store.hasPendingInput() || !owner.current()) return;
      } else {
        if (!sameQuitInput() || !await store.discardUnsaved()) return;
        if (!sameQuitInput()) return;
        owner.refreshAfterWrite();
      }
      if (owner.current()) await leave();
    } catch (error) {
      if (owner.current()) store.setError(String(error));
    } finally {
      setQuitBusy(false);
      if (quitDecision === owner && !quitPrompt()) releaseQuitDecision();
    }
  }

  const handleQuitCancel = () => {
    if (!quitBusy()) releaseQuitDecision();
  };

  /** There is one document window. After its decision, exit the process so
   * a window destroy cannot leave an invisible single-instance owner behind. */
  async function leave() {
    try {
      await quitNow();
      setQuitPrompt(false);
    } catch (error) {
      store.setError(String(error));
    }
  }

  const handleMidiImported = (result: MidiImportResult, firstNewTrack: number | null) => {
    store.applyMidiImportSnapshot(result.snapshot, firstNewTrack);
  };


  // ── Divider drag ──
  // Moves are coalesced into one ratio update per frame: the panel height is the
  // live pointer position, so writing it per event buys nothing and re-lays-out
  // the docked panel for every pointer sample.
  const handleDividerPointerDown = (e: PointerEvent & { currentTarget: HTMLDivElement }) => {
    if (e.button !== 0 || !splitContainerRef) return;
    e.preventDefault();

    const containerRect = splitContainerRef.getBoundingClientRect();
    const containerHeight = containerRect.height;
    let pendingY: number | null = null;
    let frame = 0;

    const flush = () => {
      frame = 0;
      if (pendingY === null || containerHeight <= 0) return;
      const y = pendingY - containerRect.top;
      pendingY = null;
      panelStore.updateSplitRatio(y / containerHeight);
    };
    beginPointerDrag({
      element: e.currentTarget,
      pointerId: e.pointerId,
      cursor: "row-resize",
      onMove: (_x, clientY) => {
        pendingY = clientY;
        if (frame === 0) frame = requestAnimationFrame(flush);
      },
      onEnd: () => {
        if (frame !== 0) cancelAnimationFrame(frame);
        flush();
        panelStore.endDividerDrag();
      },
    });
    panelStore.startDividerDrag();
  };

  // ── Sidebar drag ──
  // The width is measured on the sidebar, not read from the store: the store
  // holds the requested width, while the CSS may have clamped the rendered one.
  const handleSidebarPointerDown = (e: PointerEvent & { currentTarget: HTMLDivElement }) => {
    if (e.button !== 0) return;
    e.preventDefault();
    const startX = e.clientX;
    const sidebar = e.currentTarget.nextElementSibling;
    const startWidth = sidebar?.getBoundingClientRect().width || panelStore.sidebarWidth();
    beginPointerDrag({
      element: e.currentTarget,
      pointerId: e.pointerId,
      cursor: "col-resize",
      onMove: (clientX) => {
        const delta = startX - clientX;
        panelStore.setSidebarWidth(Math.max(220, Math.min(600, startWidth + delta)));
      },
    });
  };

  // ── Active editing region (capture: clip handlers may stop bubbling) ──
  const handleRegionInteraction = (event: Event) => {
    const target = event.target as HTMLElement | null;
    if (target?.closest(".clip-editor")) panelStore.setActiveRegion("clip-editor");
    else if (target?.closest(".split-bottom")) panelStore.setActiveRegion("bottom");
    else if (target?.closest(".split-top")) panelStore.setActiveRegion("timeline");
  };

  // ── Global keyboard shortcuts ──
  // Every shortcut is a command; Escape stays here because it belongs to the
  // surface that is open (a take, a dialog, the bottom panel), not to a command.
  const handleKeyDown = (e: KeyboardEvent) => {
    if (quitPrompt() || store.unsavedPrompt()) return;
    if (onboardingStore.pending() || !languageChosen()) {
      dispatchKeydown(e, setupCommands);
      return;
    }
    const isMod = e.metaKey || e.ctrlKey;
    const active = document.activeElement as HTMLElement | null;
    const tag = active?.tagName?.toLowerCase();
    const inInput = tag === "input" || tag === "textarea" || tag === "select";
    if (!isMod && !inInput && e.key === "Escape") {
      // An open dialog owns the key: its own handler cancels it, and the take
      // and the bottom panel stay untouched behind it.
      if (e.defaultPrevented || dialogOpen()) return;
      // Escape = stop the take before anything else.
      if (recordStore.recording()) {
        e.preventDefault();
        void recordStore.stop();
        return;
      }
      if (panelStore.bottomPanel() !== null) {
        panelStore.closeBottom();
        return;
      }
    }
    dispatchKeydown(e);
  };

  onMount(() => document.addEventListener("keydown", handleKeyDown));
  onCleanup(() => document.removeEventListener("keydown", handleKeyDown));
  // A smaller window can leave a floating panel's title bar outside it.
  onMount(() => window.addEventListener("resize", panelStore.reclampFloatingPanels));
  onCleanup(() => window.removeEventListener("resize", panelStore.reclampFloatingPanels));
  onCleanup(() => {
    appRef?.removeEventListener("pointerdown", handleRegionInteraction, true);
    appRef?.removeEventListener("focusin", handleRegionInteraction, true);
  });

  // ── Split ratio CSS ──
  const topHeight = () => {
    if (panelStore.bottomPanel() === null) return "100%";
    return `${panelStore.splitRatio() * 100}%`;
  };
  const bottomHeight = () => {
    if (panelStore.bottomPanel() === null) return "0%";
    return `${(1 - panelStore.splitRatio()) * 100}%`;
  };

  return (
    <ErrorBoundary fallback={(err, reset) => (
      <div class="daw-root" style={{ display: "flex", "flex-direction": "column", "align-items": "center", "justify-content": "center", height: "100vh", gap: "12px", padding: "24px" }}>
        <div style={{ "font-size": "18px", "font-weight": "600", color: "var(--stop-red, #ef4444)" }}>{i18n.t("dialog.errorTitle")}</div>
        <pre class="selectable" style={{ "font-size": "12px", color: "var(--text-muted, #888)", "max-width": "600px", overflow: "auto", "white-space": "pre-wrap" }}>{String(err)}</pre>
        <button onClick={reset} style={{ padding: "8px 16px", background: "var(--accent, #7c3aed)", color: "white", border: "none", "border-radius": "6px", cursor: "pointer" }}>{i18n.t("dialog.retry")}</button>
      </div>
    )}>
    <div class="daw-root" ref={appRef} data-clip-write={(store.clipMenuPending() && !terminalEditing()) || undefined}>
      <ArrangementHeader layer={el => { clipCursorLayer = el; }}>
        <ProxySuggestion />
        <WindowResizeEdges />
      </ArrangementHeader>

      <div class="daw-body">
        <Show when={!workspaceStore.startSurface()}><ResourcesDock /></Show>
        {/* ── Main content: split top/bottom ── */}
        <div
          class="daw-main"
          classList={{ resizing: panelStore.isDividerDragging() }}
          ref={splitContainerRef}
        >
          {/* Top: the start surface until a workspace is open, then the timeline */}
          <div
            class="split-top"
            classList={{ "region-active": panelStore.activeRegion() === "timeline" }}
            style={{ height: topHeight(), "min-height": "120px" }}
          >
            <Show
              when={!workspaceStore.startSurface()}
              fallback={<div class="workspace-start"><WorkspaceChooser /></div>}
            >
              <Arrangement cursorLayer={clipCursorLayer} />
            </Show>
          </div>

          {/* Divider + Bottom (visible only when bottom is open) */}
          <Show when={panelStore.bottomPanel() !== null}>
            {/* Thin drag divider */}
            <div
              ref={dividerRef}
              class="split-divider"
              classList={{ dragging: panelStore.isDividerDragging() }}
              onPointerDown={handleDividerPointerDown}
            />

            {/* Bottom panel */}
            <div
              class="split-bottom"
              classList={{ "region-active": panelStore.activeRegion() === "bottom" ||
                (panelStore.activeRegion() === "clip-editor" && panelStore.bottomMode() === "clips") }}
              style={{ height: bottomHeight(), "min-height": "100px" }}
            >
              {/* Tab strip header */}
              <div class="bottom-panel-tabs">
                <For each={store.authored() ? BOTTOM_MODES.filter(id => id === "history" ||
                  ((id === "clips" || id === "mixer") && !panelStore.getFloating(id)) || id === panelStore.bottomMode()) : BOTTOM_MODES}>
                  {(mode) => {
                    // Don't show "detail" in the tab strip — it's opened by interaction only
                    if (mode === "detail") return null;
                    const key = BOTTOM_KEYS[mode];
                    return (
                      <button
                        class="bottom-tab"
                        classList={{ active: panelStore.bottomMode() === mode }}
                        onClick={() => panelStore.openBottom(mode)}
                        {...useTooltip(() => `${panelLabel(mode)}${key ? ` (${key})` : ""}`)}
                      >
                        {panelLabel(mode)}
                        {key && <span class="bottom-tab-key">{key}</span>}
                      </button>
                    );
                  }}
                </For>
                {/* Show "Detail" tab only when in detail mode */}
                <Show when={panelStore.bottomMode() === "detail"}>
                  <button class="bottom-tab active">
                    {panelLabel("detail")}
                  </button>
                </Show>
                <div style={{ flex: "1" }} />
                <button
                  class="bottom-tab bottom-tab-close"
                  onClick={() => panelStore.closeBottom()}
                  {...useTooltip(() => i18n.t("panel.close"))}
                >
                  &#x2715;
                </button>
              </div>

              {/* Panel content */}
              <div style={{ flex: "1", overflow: "hidden" }}>
                <BottomPanelContent mode={panelStore.bottomMode()!} />
              </div>
            </div>
          </Show>

          {/* Status bar */}
          <div class="status-bar">
            <div class="status-leading">
              <span class="status-chip strong status-state">{transportLabel()}</span>
              <Show when={terminalAttached() || terminalEditing()}>
                <div class="status-external-agent" role="status">
                  <span>{i18n.t("status.externalAgent", { client: "ocp" })} ·</span>
                  <span class="status-external-state">
                    {/* Reserve the widest translated label so a write or a retry keeps its place. */}
                    <For each={externalAgentStates}>{key => <span class="status-external-size" aria-hidden="true" data-label={i18n.t(key)} />}</For>
                    <Show when={terminalRefreshNeeded()} fallback={
                      <span>{i18n.t(terminalSynchronizing() ? "status.externalSyncing"
                        : terminalEditing() ? "status.externalEditing" : "status.externalConnected")}</span>
                    }>
                      <button type="button" onClick={retryTerminalRefresh}>{i18n.t("status.terminalRetry")}</button>
                    </Show>
                  </span>
                </div>
              </Show>
            </div>
            <div class="status-left">
              <Show when={store.error()}>
                <span class="status-error selectable">{store.error()}</span>
              </Show>
              <Show when={!store.error()}>
                <Show when={store.assumedVersion()}>
                  {version => (
                    <span class="status-chip selectable" role="status">
                      {i18n.t("project.assumedVersion", { version: version() })}
                    </span>
                  )}
                </Show>
                <span class="status-chip">{statusProject().tracks.length} {i18n.t("status.tracks")}</span>
                <span class="status-chip">{statusProject().buses.length} {i18n.t("status.buses")}</span>
                <span class="status-chip">{statusKey()}</span>
                <span class="status-chip selected">{i18n.t("status.selection", { selection: statusSelection() })}</span>
                <span class="status-chip space-target" data-space-target={spaceTarget()}>
                  {spaceTarget()}
                </span>
                <Show when={bounceStore.pending()}>
                  <span class="status-chip loading">{i18n.t("bounce.pendingBounce")}</span>
                </Show>
                <Show when={bounceStore.report()}>
                  {(line) => (
                    <span class="status-chip bounce-report" data-bounce-report={line()}>
                      {line()}
                    </span>
                  )}
                </Show>
                <Show when={automationWriteReport()}>
                  {(line) => (
                    <span class="status-chip automation-write-report" data-automation-write-report={line()}>
                      {line()}
                    </span>
                  )}
                </Show>
                <Show when={!store.filePath()}>
                  <span class="status-chip">{i18n.t("status.unsaved")}</span>
                </Show>
                <Show when={store.historyNotice()} keyed>
                  {(current) => {
                    return (
                      <span class="status-chip history-notice" data-history-notice={current.kind} role="status">
                        {current.kind === "agent_editing"
                          ? i18n.t("history.agentEditing")
                          : i18n.t(current.kind === "undid" ? "history.undid" : "history.redid", {
                            brief: briefText(current.brief, { properties: store.project.properties }),
                          })}
                      </span>
                    );
                  }}
                </Show>
                <Show when={historyStorage.overNotice()}>
                  <button
                    class="status-chip history-size-notice"
                    onClick={() => panelStore.openBottom("history")}
                  >
                    {i18n.t("history.sizeNotice", { size: bytesText(historyStorage.info()?.bytes ?? 0) })}
                  </button>
                </Show>
              </Show>
            </div>
            <div
              class="status-project"
              title={store.authored() ? undefined : i18n.t("status.renameProjectHint")}
              onDblClick={() => { if (!store.authored()) setRenameProject(store.project.name ?? ""); }}
            >
              {store.project.name ?? i18n.t("status.untitled")}
              <Show when={store.dirty()}>
                <span class="dirty-indicator">*</span>
              </Show>
            </div>
            <div class="status-right">
              <button
                class="status-chip undo-history-toggle"
                aria-label={i18n.t("history.title")}
                aria-expanded={panelStore.bottomMode() === "history"}
                onClick={() => panelStore.toggleBottom("history")}
              >{i18n.t("history.title")}</button>
              <span class="status-transport-time">
                {statusTime()}
              </span>
              {/* While instruments load, the loading chip already says why
                  playback waits; a second chip would only take its room. */}
              <Show when={store.loading() && !buildProgress()}>
                <span class="status-chip loading" role="status">
                  {i18n.t(store.playbackLoading() ? "status.startingPlayback" : "status.rendering")}
                </span>
              </Show>
              <BuildProgressChip build={buildProgress()} />
            </div>
          </div>
        </div>

        {/* ── Right sidebar ── */}
        <Show when={panelStore.sidebarOpen()}>
          {/* Resize handle (left edge of sidebar) */}
          <div
            class="sidebar-resize-handle"
            onPointerDown={handleSidebarPointerDown}
          />
          <div
            class="right-sidebar"
            style={{ width: `${panelStore.sidebarWidth()}px` }}
          >
            {/* One row above the panel: the tabs, the open panel's name, then
                the collapse control. The tabs were a full-height column, so the
                panel below now owns that width. */}
            <div class="sidebar-topbar">
              <div class="sidebar-tabs">
                <For each={SIDEBAR_PANEL_IDS}>
                  {(id) => (
                    <button
                      class="sidebar-tab"
                      classList={{ active: panelStore.sidebarTab() === id }}
                      aria-label={panelLabel(id)}
                      onClick={() => panelStore.selectSidebarTab(id)}
                      {...useTooltip(() => panelLabel(id))}
                    >
                      {sidebarIcon(id)}
                    </button>
                  )}
                </For>
              </div>
              <span class="sidebar-tab-name">{panelLabel(panelStore.sidebarTab())}</span>
              <button
                class="sidebar-collapse"
                aria-label={i18n.t("panel.collapseSidebar")}
                onClick={() => panelStore.closeSidebar()}
                {...useTooltip(() => i18n.t("panel.collapseSidebar"))}
              >&#x276F;</button>
            </div>
            {/* Sidebar content */}
            <div class="sidebar-content">
              <SidebarPanelContent id={panelStore.sidebarTab()} />
            </div>
          </div>
        </Show>

        {/* Sidebar toggle (vertical strip when closed) */}
        <Show when={!panelStore.sidebarOpen()}>
          <div
            class="sidebar-toggle-strip"
            onClick={() => panelStore.openSidebar()}
            {...useTooltip(() => i18n.t("panel.openSidebar"))}
          >
            <span class="sidebar-toggle-icon">&#x276F;</span>
          </div>
        </Show>

        {/* ── Floating panels ── */}
        <For each={panelStore.floatingPanels}>
          {(fp) => (
            <FloatingPanel panel={{
              id: fp.id, mode: "floating", label: panelLabel(fp.id),
              x: fp.x, y: fp.y, width: fp.width, height: fp.height,
              minimized: fp.minimized, zIndex: fp.zIndex,
            }}>
              <AnyPanelContent id={fp.id} />
            </FloatingPanel>
          )}
        </For>
      </div>


      {/* The chooser, reopened from the File menu or the AI panel's scope line */}
      <Show when={startupChecked() && splashDone() && !languageChosen()}>
        <LanguagePrompt onDone={() => setLanguageChosen(true)} />
      </Show>

      <Show when={startupChecked() && splashDone() && languageChosen() && onboardingStore.pending()}>
        <Onboarding onDone={() => onboardingStore.complete()} />
      </Show>

      <Show when={!onboardingStore.pending()}><SetupInstallNotice /></Show>

      <Show when={!splashDone()}>
        <Splash />
      </Show>

      <Show when={workspaceStore.chooserOpen()}>
        <WorkspaceChooserDialog onClose={() => workspaceStore.closeChooser()} />
      </Show>

      {/* MIDI import / export dialogs */}
      <Show when={midiDialogStore.importRequest()}>
        {(request) => (
          <MidiImportDialog
            path={request().path}
            preferredTrack={request().preferredTrack}
            onClose={() => midiDialogStore.closeImport()}
            onImported={handleMidiImported}
          />
        )}
      </Show>
      <Show when={midiDialogStore.exportRequest()}>
        {(request) => (
          <MidiExportDialog
            trackIndex={request().trackIndex}
            onClose={() => midiDialogStore.closeExport()}
          />
        )}
      </Show>

      {/* Recovery: the startup prompt and the File menu's dialog */}
      <Show when={recoveryStore.promptOpen()}>
        <RecoveryDialog prompt onClose={() => recoveryStore.close()} />
      </Show>
      <Show when={recoveryStore.open()}>
        <RecoveryDialog prompt={false} onClose={() => recoveryStore.close()} />
      </Show>
      {/* The one audio export dialog: options, progress, finished summary */}
      <Show when={exportAudioStore.dialogRequest()}>
        {(request) => (
          <ExportAudioDialog
            scope={request().scope}
            onClose={() => exportAudioStore.close()}
          />
        )}
      </Show>

      {/* Project playthrough MP4 preview dialog */}
      <Show when={playthroughStore.open()}>
        <PlaythroughDialog onClose={() => playthroughStore.close()} />
      </Show>

      {/* Preferences bundle: export, or a confirmed import with its report */}
      <Show when={preferencesStore.request()}>
        {(request) => (
          <PreferencesDialog request={request()} onClose={() => preferencesStore.close()} />
        )}
      </Show>

      {/* Quit confirmation modal */}
      <Show when={renameProject()}>
        {(name) => (
          <TextPromptDialog
            title={i18n.t("status.renameProject")}
            initial={name()}
            onCancel={() => setRenameProject(null)}
            onConfirm={(next) => {
              setRenameProject(null);
              void store.setProjectName(next);
            }}
          />
        )}
      </Show>

      <Show when={quitPrompt()}>
        <QuitDialog
          body={quitRecording() ? i18n.t("dialog.recordingQuitBody") : undefined}
          busy={quitBusy()}
          canSave={quitCanSave()}
          onSave={() => void confirmQuit(true)}
          onDiscard={() => void confirmQuit(false)}
          onCancel={handleQuitCancel}
        />
      </Show>
      <TooltipLayer />
      <GainEnvelopeWindow />
      <ContextMenuLayer />
      <CommandPalette />
      <ShortcutEditor />
    </div>
    </ErrorBoundary>
  );
}

// ── Bottom panel router ──
export function BottomPanelContent(props: { mode: BottomMode }) {
  // The clip editor is costly to mount. History opened over it covers it
  // instead of unmounting it, so returning keeps its state and does no work.
  const keepClips = createMemo<boolean>(kept => !!store.authored()
    && (props.mode === "clips" || (kept && props.mode === "history")), false);
  return (
    <Show when={keepClips()} fallback={<BottomPanelSwitch mode={props.mode} />}>
      <div class="bottom-kept">
        <div class="bottom-kept-editor" classList={{ covered: props.mode !== "clips" }} inert={props.mode !== "clips"}>
          <ClipEditor visible={props.mode === "clips"} />
        </div>
        <Show when={props.mode === "history"}>
          <div class="bottom-kept-cover"><HistoryPanel /></div>
        </Show>
      </div>
    </Show>
  );
}

function BottomPanelSwitch(props: { mode: BottomMode }) {
  return (
    <Switch>
      <Match when={store.authored() && props.mode === "mixer"}><AuthoredMixerInserts /></Match>
      <Match when={store.authored() && props.mode === "presets"}><PresetEditor /></Match>
      <Match when={store.authored() && props.mode === "drumpads"}><DrumKitPanel /></Match>
      <Match when={store.authored() && props.mode !== "history"}>
        <div class="clip-empty">
          {i18n.t("arrangement.scoreOnly")}
          <button class="toolbar-btn text-btn" onClick={showClipSource}>{i18n.t("arrangement.editSource")}</button>
        </div>
      </Match>
      <Match when={props.mode === "clips"}><PatternPanel /></Match>
      <Match when={props.mode === "pianoroll"}><PianoRoll /></Match>
      <Match when={props.mode === "presets"}><PresetEditor /></Match>
      <Match when={props.mode === "mixer"}><Mixer /></Match>
      <Match when={props.mode === "drumpads"}><DrumKitPanel /></Match>
      <Match when={props.mode === "samples"}><SampleMarketPanel /></Match>
      <Match when={props.mode === "history"}><HistoryPanel /></Match>
      <Match when={props.mode === "detail"}><DetailView /></Match>
    </Switch>
  );
}

// ── Detail view: split left (pattern attrs + preset) / right (piano roll) ──
function DetailView() { return <ClipDetailView />; }

// ── Sidebar panel router ──
function SidebarPanelContent(props: { id: SidebarPanelId }) {
  return (
    <Switch>
      <Match when={props.id === "dsl"}><DslEditor /></Match>
      <Match when={props.id === "plugins"}><PluginBrowser /></Match>
      <Match when={props.id === "store"}><StoreBrowser /></Match>
      <Match when={props.id === "ai"}><AiPanel onClose={() => panelStore.closePanel(props.id)} /></Match>
    </Switch>
  );
}

// ── Any panel (for floating) ──
function AnyPanelContent(props: { id: PanelId }) {
  return (
    <Switch>
      <Match when={BOTTOM_MODES.includes(props.id as BottomMode)}>
        <BottomPanelContent mode={props.id as BottomMode} />
      </Match>
      <Match when={props.id === "dsl"}><DslEditor /></Match>
      <Match when={props.id === "plugins"}><PluginBrowser /></Match>
      <Match when={props.id === "store"}><StoreBrowser /></Match>
      <Match when={props.id === "ai"}><AiPanel onClose={() => panelStore.closePanel(props.id)} /></Match>
    </Switch>
  );
}

// ── Sidebar icons (compact glyphs for the narrow tab strip) ──
function sidebarIcon(id: SidebarPanelId): JSX.Element {
  switch (id) {
    case "dsl": return <CodeIcon />;
    case "plugins": return <PlugIcon />;
    case "store": return <StoreIcon />;
    case "ai": return <SparkIcon />;
  }
}

function formatTime(seconds: number): string {
  const m = Math.floor(seconds / 60);
  const s = Math.floor(seconds % 60);
  const ms = Math.floor((seconds % 1) * 10);
  return `${m}:${s.toString().padStart(2, "0")}.${ms}`;
}
