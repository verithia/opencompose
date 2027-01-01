import { ResourcesToggle } from "./ResourcesPanel";
import { closeProviderSearch, providerSearchRequest } from "../stores/clipResources";
/**
 * Main application toolbar — transport, file ops, tempo, panels.
 *
 * The left-hand controls live in a strip that shrinks and wraps; Preferences
 * and Browse sit outside it, so a large interface scale cannot push them off
 * screen. Labels hide before controls do.
 */
import { For, Show, createEffect, createSignal, on, onCleanup, onMount } from "solid-js";
import { Portal } from "solid-js/web";
import { PROJECT_TEMPO_MIN_BPM, PROJECT_TEMPO_MAX_BPM, SCORE_TEMPO_EDIT_MIN_BPM } from "../data/deviceCatalog.gen";
import { terminalEditing } from "../stores/externalProjectChanges";
import { useDocumentDraft } from "../stores/documentAdmission";
import { store } from "../stores/project";
import { panelStore } from "../stores/panels";
import { recoveryStore } from "../stores/recovery";
import { workspaceStore } from "../stores/workspace";
import { i18n } from "../stores/i18n";
import { formatDuration } from "../utils/exportEstimate";
import { cursorBeat } from "../utils/cursorPosition";
import { projectClock } from "../utils/projectClock";
import { openMidiExportDialog, openMidiImportDialog } from "../stores/midiUi";
import { openExportAudioDialog } from "../stores/exportAudio";
import { openPlaythroughDialog } from "../stores/playthrough";
import { clickStore } from "../stores/click";
import { recordStore } from "../stores/record";
import { automationWriteArmed, toggleAutomationWriteArm } from "../stores/automationWrite";
import { commandBindingLabel } from "../stores/keymap";
import { EXPORT_DIAGNOSTICS_EVENT } from "../stores/appEvents";
import {
  moveProjectDialog, newProjectDialog, openAlignedStemsDialog, openFileDialog, saveAsFileDialog, saveFileDialog,
} from "../stores/fileDialogs";
import { diagnosticsStore } from "../stores/diagnosticsUi";
import { useTooltip } from "./Tooltip";
import { WindowControls } from "./WindowControls";
import { PreferencesHost } from "./PreferencesModal";
import { preferencesUi } from "../stores/preferencesUi";
import { ResourceBrowser } from "./ResourceBrowser";
import { QuitDialog } from "./QuitDialog";

const METER_DENOMINATORS = [1, 2, 4, 8, 16, 32, 64];

export { EXPORT_DIAGNOSTICS_EVENT } from "../stores/appEvents";
export { newProjectDialog, openFileDialog, saveAsFileDialog, saveFileDialog } from "../stores/fileDialogs";

/** File and transport popovers live outside the horizontally scrolling strip. */
function createToolbarPopover() {
  const [open, setOpen] = createSignal(false);
  let button: HTMLButtonElement;
  const close = () => setOpen(false);
  const panel = (element: HTMLDivElement) => {
    onMount(() => {
      const strip = button.closest(".toolbar-scroll");
      const position = () => {
        const anchor = button.getBoundingClientRect();
        const rightLimit = window.innerWidth - element.offsetWidth - 8;
        element.style.left = `${Math.max(8, Math.min(anchor.left, rightLimit))}px`;
        element.style.top = `${anchor.bottom + 6}px`;
        element.style.setProperty("--toolbar-room", `${Math.max(0, window.innerHeight - anchor.bottom - 14)}px`);
      };
      const outside = (event: PointerEvent) => {
        const target = event.target as Node;
        if (!button.contains(target) && !element.contains(target)) close();
      };
      const escape = (event: KeyboardEvent) => {
        if (event.key !== "Escape") return;
        event.preventDefault();
        close();
        button.focus();
      };
      position();
      element.querySelector<HTMLButtonElement>('[role="menuitem"]:enabled')?.focus({ preventScroll: true });
      strip?.addEventListener("scroll", position);
      window.addEventListener("resize", position);
      window.addEventListener("pointerdown", outside, true);
      window.addEventListener("keydown", escape, true);
      onCleanup(() => {
        strip?.removeEventListener("scroll", position);
        window.removeEventListener("resize", position);
        window.removeEventListener("pointerdown", outside, true);
        window.removeEventListener("keydown", escape, true);
      });
    });
  };
  return {
    open, close, panel,
    trigger: (element: HTMLButtonElement) => { button = element; },
    toggle: () => setOpen((value) => !value),
  };
}

/** Uses inline SVG icons for crisp rendering at all DPIs. */
export function Toolbar() {
  const [elapsed, setElapsed] = createSignal(false);
  const positionHint = () => i18n.t(elapsed() ? "toolbar.showBars" : "toolbar.showTime");
  function positionBeats() {
    const scrub = store.scrubPosition();
    if (scrub !== null) return scrub;
    const placedAudition = store.auditionArrangementBeats();
    if (placedAudition !== null) return placedAudition;
    const audition = store.auditionPositionSeconds();
    if (audition !== null) return projectClock(store.project.properties).quarterAtSeconds(audition);
    const state = store.transport();
    return store.previewCursorBeats() ?? cursorBeat(state.playing, store.smoothPositionBeats(), state.position_beats);
  }

  const transportOptions = createToolbarPopover();
  const fileMenu = createToolbarPopover();
  const [browseOpen, setBrowseOpen] = createSignal(false);
  const [timeSigOpen, setTimeSigOpen] = createSignal(false);
  const [numeratorDraft, setNumeratorDraft] = createSignal(4);
  const [denominatorDraft, setDenominatorDraft] = createSignal(4);
  let timeSigMenuRef: HTMLDivElement | undefined;
  let preferencesButtonRef: HTMLButtonElement | undefined;
  let browseButtonRef: HTMLButtonElement | undefined;

  // Dismiss the meter popover when clicking elsewhere in the DAW.
  createEffect(() => {
    if (!timeSigOpen()) return;
    const dismiss = (event: MouseEvent) => {
      if (!store.documentDecisionActive() && timeSigMenuRef && !timeSigMenuRef.contains(event.target as Node)) setTimeSigOpen(false);
    };
    document.addEventListener("mousedown", dismiss);
    onCleanup(() => document.removeEventListener("mousedown", dismiss));
  });

  // The transport snapshot carries the click and the take; keep them in step.
  createEffect(() => {
    clickStore.adoptClick(store.transport().click as never);
    recordStore.adoptRecord(store.transport().record as never);
    store.adoptPunch(store.transport().punch);
  });

  const recordReason = () => {
    if (recordStore.pending()) return "";
    return recordStore.disabledReason() ?? (recordStore.armed() ? "" : i18n.t("toolbar.recordArmFirst"));
  };

  // The punch fields show the live range, and a default one before it is set.
  const punchIn = () => store.punch().start_beats ?? 0;
  const punchOut = () => store.punch().end_beats ?? 8;

  const clickCountInValue = () => clickStore.countIn();
  const clickCountInReason = () =>
    clickStore.countInAvailable() ? "" : i18n.t("toolbar.countInNeedsArm");

  type ClockTarget = ReturnType<typeof store.clockTarget>;
  let tempoInput!: HTMLInputElement;
  let meterButton!: HTMLButtonElement;
  let tempoTarget: ClockTarget | undefined;
  const [tempoDraft, setTempoDraft] = createSignal<string>();
  const [tempoFocused, setTempoFocused] = createSignal(false);
  let meterTarget: ClockTarget | undefined;
  const [pendingClock, setPendingClock] = createSignal<ClockTarget>();
  const clockBusy = () => pendingClock()?.generation === store.documentIdentity().generation;
  const readOnly = (kind: "tempo" | "meter") => {
    if (store.cleanAuthorityActive()) return i18n.t("project.waitForEdit");
    if (store.authored() && terminalEditing()) return i18n.t("status.terminalWriting");
    return clockBusy() ? i18n.t("toolbar.clockApplying") : store.clockReadOnly(kind);
  };
  const ownsTempo = () => tempoTarget?.generation === store.documentIdentity().generation &&
    tempoTarget.revision === store.documentRevision();
  useDocumentDraft(() => store.authored() && (timeSigOpen() ||
    (tempoFocused() && ownsTempo() && !readOnly("tempo"))) ? true : undefined, "terminal");
  const tempo = () => store.authored() ? projectClock(store.project.properties).tempoAt(0)
    : store.project.properties.tempo;
  const meter = () => store.authored() ? projectClock(store.project.properties).meterAtBar(1)
    : store.project.properties.time_signature;
  // Follow the same musical clock as the position display. Focusing an
  // editable value always returns to the document's initial tempo or meter.
  const displayedTempo = () => store.transport().playing && !tempoFocused()
    ? projectClock(store.project.properties).tempoAt(positionBeats()) : tempo();
  const displayedMeter = () => {
    if (!store.transport().playing || timeSigOpen()) return meter();
    const clock = projectClock(store.project.properties);
    return clock.meterAtBar(clock.barBeatAt(positionBeats()).bar);
  };
  useDocumentDraft(tempoDraft);
  useDocumentDraft(() => timeSigOpen() &&
    (numeratorDraft() !== meter().numerator || denominatorDraft() !== meter().denominator)
    ? `${numeratorDraft()}/${denominatorDraft()}` : undefined);

  // The new document can have the very same BPM as the previous one, so
  // the input's value binding alone cannot discard a half-typed edit.
  createEffect(on([store.documentIdentity, store.documentRevision, store.dslDraft], () => {
    setTimeSigOpen(false);
    tempoInput.value = String(tempo());
    setTempoDraft(undefined);
    meterTarget = undefined;
  }, { defer: true }));

  const submitClock = async (target: ClockTarget, save: () => Promise<void>) => {
    setPendingClock(target);
    try { await save(); }
    finally {
      if (pendingClock() === target) setPendingClock(undefined);
    }
  };
  const applyTempo = () => {
    if (store.documentDecisionActive() || store.documentLoadPending) return;
    setTempoDraft(undefined);
    const value = tempoInput.valueAsNumber;
    const target = tempoTarget ?? store.clockTarget();
    tempoTarget = undefined;
    // The field displays the committed value until publication succeeds.
    tempoInput.value = String(tempo());
    if (readOnly("tempo") || value === tempo()) return;
    if (!Number.isFinite(value) || value < Number(tempoInput.min) || value > Number(tempoInput.max)) {
      store.setError(i18n.t("toolbar.clockTempoRange", { min: tempoInput.min, max: tempoInput.max }));
      return;
    }
    void submitClock(target, () => store.setTempo(value, target));
  };

  const toggleTimeSignature = () => {
    if (store.documentDecisionActive() || readOnly("meter")) return;
    if (!timeSigOpen()) {
      meterTarget = store.clockTarget();
      setNumeratorDraft(meter().numerator);
      setDenominatorDraft(meter().denominator);
    }
    setTimeSigOpen((open) => !open);
    if (timeSigOpen()) timeSigMenuRef?.querySelector("input")?.focus();
  };

  const meterDraftValid = () => Number.isInteger(numeratorDraft()) && numeratorDraft() >= 1
    && numeratorDraft() <= 32 && METER_DENOMINATORS.includes(denominatorDraft());

  const applyTimeSignature = (event: Event) => {
    event.preventDefault();
    const target = meterTarget;
    if (store.documentDecisionActive() || !target || readOnly("meter") || !meterDraftValid()) return;
    setTimeSigOpen(false);
    meterButton.focus();
    void submitClock(target, () => store.setTimeSignature(numeratorDraft(), denominatorDraft(), target));
  };

  // Both render buttons open the one export dialog; it owns the options.
  const handleRender = () => openExportAudioDialog("mix");

  const handleExportStems = () => openExportAudioDialog("stems");

  const playing = () => store.playbackPlaying();

  // The app-level shortcut requests the same action so the panel status updates.
  onMount(() => {
    const exportNow = () => void diagnosticsStore.exportBundle();
    window.addEventListener(EXPORT_DIAGNOSTICS_EVENT, exportNow);
    onCleanup(() => window.removeEventListener(EXPORT_DIAGNOSTICS_EVENT, exportNow));
  });

  const closePreferences = () => preferencesUi.close();

  // A Resources provider row opens Browse on that provider's sample search.
  createEffect(on(providerSearchRequest, request => { if (request) setBrowseOpen(true); }));
  createEffect(on(browseOpen, open => { if (!open) closeProviderSearch(); }, { defer: true }));
  const closeBrowse = () => {
    const from = providerSearchRequest()?.from;
    setBrowseOpen(false);
    queueMicrotask(() => (from?.isConnected ? from : browseButtonRef)?.focus());
  };

  return (
    <>
    <div class="daw-toolbar" data-tauri-drag-region="deep">
      <div class="toolbar-scroll">
      {/* ── File operations ── */}
      <div class="toolbar-group file-group">
        <button class="toolbar-btn" aria-label={i18n.t("toolbar.newProject")} onClick={() => void newProjectDialog()} {...useTooltip(() => i18n.t("toolbar.newProject"))}>
          <svg width="15" height="15" viewBox="0 0 15 15" fill="none">
            <path d="M3 1.5A1.5 1.5 0 014.5 0h4.293a1.5 1.5 0 011.06.44l2.208 2.207a1.5 1.5 0 01.439 1.06V13.5A1.5 1.5 0 0111 15H4.5A1.5 1.5 0 013 13.5v-12z" stroke="currentColor" stroke-width="1.2" fill="none"/>
            <path d="M7.5 5v5M5 7.5h5" stroke="currentColor" stroke-width="1.2" stroke-linecap="round"/>
          </svg>
        </button>
        <button class="toolbar-btn" aria-label={i18n.t("toolbar.openFile")} onClick={() => void openFileDialog()} {...useTooltip(() => i18n.t("toolbar.openFile"))}>
          <svg width="15" height="15" viewBox="0 0 15 15" fill="none">
            <path d="M2.5 2h3.382a1 1 0 01.894.553L7.5 4h5a1 1 0 011 1v7.5a1 1 0 01-1 1h-10a1 1 0 01-1-1V3a1 1 0 011-1z" stroke="currentColor" stroke-width="1.2" fill="none"/>
          </svg>
        </button>
        <button class="toolbar-btn" aria-label={i18n.t("toolbar.save")} onClick={saveFileDialog} {...useTooltip(() => i18n.t("toolbar.save"))}>
          <svg width="15" height="15" viewBox="0 0 15 15" fill="none">
            <path d="M2 1.5A1.5 1.5 0 013.5 0h7.586a1.5 1.5 0 011.06.44l1.415 1.414a1.5 1.5 0 01.439 1.06V13.5A1.5 1.5 0 0112.5 15h-9A1.5 1.5 0 012 13.5v-12z" stroke="currentColor" stroke-width="1.2" fill="none"/>
            <path d="M5 0v3.5a.5.5 0 00.5.5h4a.5.5 0 00.5-.5V0" stroke="currentColor" stroke-width="1.2"/>
            <rect x="4" y="9" width="7" height="4" rx="0.5" stroke="currentColor" stroke-width="1.2" fill="none"/>
          </svg>
        </button>
        <div class="toolbar-menu">
          <button
            ref={fileMenu.trigger}
            class="toolbar-btn text-btn"
            classList={{ active: fileMenu.open() }}
            aria-label={i18n.t("toolbar.fileMenu")}
            aria-haspopup="menu"
            aria-expanded={fileMenu.open()}
            onClick={fileMenu.toggle}
            {...useTooltip(() => i18n.t("toolbar.fileMenu"))}
          >
            <svg width="12" height="12" viewBox="0 0 12 12" fill="none">
              <path d="M2.5 4.5L6 8l3.5-3.5" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>
            </svg>
          </button>
          <Show when={fileMenu.open()}>
            <Portal>
              <div ref={fileMenu.panel} class="preferences-popover toolbar-menu-popover portalled" role="menu">
                <button class="toolbar-menu-item" role="menuitem" onClick={() => { fileMenu.close(); workspaceStore.openChooser(); }}>
                  {i18n.t("workspace.switch")}
                </button>
                <div class="preferences-divider" />
                <button class="toolbar-menu-item" role="menuitem" onClick={() => { fileMenu.close(); void saveAsFileDialog(); }}>
                  {i18n.t("toolbar.saveAs")}
                  <kbd>{commandBindingLabel("file.saveAs")}</kbd>
                </button>
                <button
                  class="toolbar-menu-item"
                  role="menuitem"
                  disabled={!store.filePath()}
                  onClick={() => { fileMenu.close(); void moveProjectDialog(); }}
                >
                  {i18n.t("command.file.moveProject")}
                </button>
                <div class="preferences-divider" />
                <button
                  class="toolbar-menu-item"
                  role="menuitem"
                  disabled={!recoveryStore.available()}
                  title={recoveryStore.available() ? undefined : i18n.t("recovery.menuDisabled")}
                  onClick={() => { fileMenu.close(); void recoveryStore.openDialog(); }}
                >
                  {i18n.t("recovery.menu")}
                </button>
                <div class="preferences-divider" />
                <button class="toolbar-menu-item" role="menuitem" onClick={() => { fileMenu.close(); void openMidiImportDialog(); }}>
                  {i18n.t("toolbar.midiImport")}
                </button>
                <button class="toolbar-menu-item" role="menuitem" onClick={() => { fileMenu.close(); void openAlignedStemsDialog(); }}>
                  {i18n.t("command.file.importAlignedStems")}
                </button>
                <button class="toolbar-menu-item" role="menuitem" onClick={() => { fileMenu.close(); openMidiExportDialog(); }}>
                  {i18n.t("toolbar.midiExport")}
                </button>
                <button class="toolbar-menu-item export-audio-menu-item" role="menuitem" onClick={() => { fileMenu.close(); openExportAudioDialog("mix"); }}>
                  {i18n.t("toolbar.exportAudio")}
                  <kbd>{commandBindingLabel("file.exportAudio")}</kbd>
                </button>
                <button class="toolbar-menu-item record-playthrough-menu-item" role="menuitem" onClick={() => { fileMenu.close(); openPlaythroughDialog(); }}>
                  {i18n.t("toolbar.recordPlaythroughMenu")}
                </button>
              </div>
            </Portal>
          </Show>
        </div>
        <Show when={store.authored() && !workspaceStore.startSurface()}><ResourcesToggle /></Show>
      </div>

      <div class="toolbar-separator" />

      {/* ── Transport ── */}
      <div class="toolbar-group transport-group">
        <button
          class="toolbar-btn transport-btn stop"
          aria-label={i18n.t("toolbar.stop")}
          onClick={() => store.stop()}
          {...useTooltip(() => i18n.t("toolbar.stop"))}
        >
          <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor">
            <rect x="1" y="1" width="10" height="10" rx="1.5"/>
          </svg>
        </button>
        <button
          class="toolbar-btn transport-btn play"
          classList={{ active: playing() }}
          aria-label={i18n.t("toolbar.playPause")}
          aria-busy={store.playbackLoading()}
          onClick={() => store.togglePlayPause()}
          {...useTooltip(() => i18n.t(store.playbackLoading() ? "status.startingPlayback" : "toolbar.playPause"))}
        >
          {playing() ? (
            <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor">
              <rect x="2" y="1" width="3" height="10" rx="1"/>
              <rect x="7" y="1" width="3" height="10" rx="1"/>
            </svg>
          ) : (
            <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor">
              <path d="M2.5 1.116a1 1 0 011.5-.866l7 4.04a1 1 0 010 1.732l-7 4.04a1 1 0 01-1.5-.866V1.116z"/>
            </svg>
          )}
        </button>
        <button
          class="toolbar-btn transport-btn loop"
          classList={{ active: store.loop().enabled }}
          aria-label={i18n.t("transport.loop")}
          aria-pressed={store.loop().enabled}
          aria-busy={store.loopPending()}
          disabled={!store.loopRegion()}
          title={store.loopRegion() ? undefined : i18n.t("transport.loopNeedsRegion")}
          onClick={() => void store.toggleLoop()}
          {...useTooltip(() => store.loopRegion()
            ? i18n.t("transport.loopHint")
            : i18n.t("transport.loopNeedsRegion"))}
        >
          <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" aria-hidden="true">
            <path d="M12 4H5a3 3 0 0 0-3 3v1m2 4h7a3 3 0 0 0 3-3V8M10 2l2 2-2 2M6 10l-2 2 2 2"/>
          </svg>
        </button>

        <button
          class="toolbar-btn transport-btn record"
          classList={{ active: recordStore.recording() }}
          aria-pressed={recordStore.recording()}
          aria-label={i18n.t("toolbar.record")}
          disabled={!recordStore.canToggle()}
          onClick={recordStore.toggle}
          {...useTooltip(() => recordReason() || i18n.t("toolbar.record"))}
        >
          <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor">
            <circle cx="6" cy="6" r="4.5"/>
          </svg>
        </button>
        <Show when={recordStore.recording()}>
          <span class="record-status" role="status">
            {i18n.t("toolbar.recording", { time: recordStore.recordingLabel() })}
          </span>
          <button
            class="toolbar-btn text-btn record-stop"
            aria-label={i18n.t("toolbar.recordStop")}
            disabled={recordStore.pending()}
            onClick={() => void recordStore.stop()}
          >
            {i18n.t("toolbar.recordStop")}
          </button>
        </Show>
        {/* Which take a press starts: MIDI into a pattern, or the input. */}
        <Show when={recordStore.armLine()}>
          {(line) => (
            <span class="record-arm-chip" role="status" data-record-arm-chip>
              {line()}
            </span>
          )}
        </Show>

        <button
          class="toolbar-btn transport-btn click"
          classList={{ active: clickStore.enabled() }}
          aria-pressed={clickStore.enabled()}
          aria-label={i18n.t("toolbar.click")}
          disabled={clickStore.pending()}
          onClick={() => void clickStore.setEnabled(!clickStore.enabled())}
          {...useTooltip(() => i18n.t("toolbar.click"))}
        >
          <svg width="12" height="12" viewBox="0 0 12 12" fill="currentColor">
            <path d="M6 0l1.2 4.2L11 5.4 7.4 7.2 8 12 6 9.4 4 12l.6-4.8L1 5.4l3.8-1.2L6 0z"/>
          </svg>
        </button>
        <div class="transport-options">
          <button ref={transportOptions.trigger} class="toolbar-btn transport-btn transport-options-toggle"
            aria-label={i18n.t("toolbar.transportSettings")} aria-expanded={transportOptions.open()}
            aria-haspopup="dialog" onClick={transportOptions.toggle}
            {...useTooltip(() => i18n.t("toolbar.transportSettings"))}>
            <svg width="14" height="14" viewBox="0 0 14 14" fill="currentColor" aria-hidden="true"><circle cx="3" cy="7" r="1"/><circle cx="7" cy="7" r="1"/><circle cx="11" cy="7" r="1"/></svg>
          </button>
          <Show when={transportOptions.open()}>
            <Portal>
            <div
              ref={transportOptions.panel}
              class="transport-options-popover portalled"
              role="dialog"
              aria-label={i18n.t("toolbar.transportSettings")}
            >
              <strong>{i18n.t("toolbar.transportSettings")}</strong>
              <label class="transport-option-field">
                <span>{i18n.t("toolbar.countIn")}</span>
                <select
                  class="toolbar-select click-count-in"
                  aria-label={i18n.t("toolbar.countIn")}
                  value={clickCountInValue()}
                  disabled={!clickStore.countInAvailable() || clickStore.pending()}
                  title={clickCountInReason() ?? undefined}
                  onChange={(event) =>
                    void clickStore.setCountIn(event.currentTarget.value as never)
                  }
                  {...useTooltip(() => i18n.t("toolbar.countIn"))}
                >
                  <option value="off">{i18n.t("toolbar.countInOff")}</option>
                  <option value="one_bar">{i18n.t("toolbar.countInOneBar")}</option>
                  <option value="two_bars">{i18n.t("toolbar.countInTwoBars")}</option>
                </select>
              </label>
              <label class="transport-option-field">
                <span>{i18n.t("toolbar.clickLevel")}</span>
                <input
                  type="number"
                  class="click-level-input"
                  aria-label={i18n.t("toolbar.clickLevel")}
                  title={i18n.t("toolbar.clickLevel")}
                  min="-60"
                  max="6"
                  step="1"
                  value={clickStore.levelDb()}
                  disabled={clickStore.pending()}
                  onChange={(event) => void clickStore.setLevelDb(Number(event.currentTarget.value))}
                />
              </label>
              <Show when={clickCountInReason()}>
                <span class="click-count-in-reason">{clickCountInReason()}</span>
              </Show>
              <label class="transport-option-field">
                <span>{i18n.t("toolbar.quantise")}</span>
                <select
                  class="toolbar-select record-quantise"
                  aria-label={i18n.t("toolbar.quantise")}
                  value={recordStore.quantise()}
                  disabled={recordStore.pending()}
                  onChange={(event) => void recordStore.setQuantise(event.currentTarget.value as never)}
                  {...useTooltip(() => i18n.t("toolbar.quantise"))}
                >
                  <option value="off">{i18n.t("toolbar.quantiseOff")}</option>
                  <option value="thirty_second">1/32</option>
                  <option value="sixteenth">1/16</option>
                  <option value="eighth">1/8</option>
                  <option value="quarter">1/4</option>
                </select>
              </label>
              <div class="transport-option-field">
                <span>{i18n.t("toolbar.overdub")}</span>
                <button
                  class="toolbar-btn text-btn record-overdub"
                  classList={{ active: recordStore.overdub() }}
                  aria-pressed={recordStore.overdub()}
                  aria-label={i18n.t("toolbar.overdub")}
                  disabled={recordStore.pending()}
                  onClick={() => void recordStore.setOverdub(!recordStore.overdub())}
                  {...useTooltip(() => i18n.t("toolbar.overdubHint"))}
                >
                  {i18n.t("toolbar.overdub")}
                </button>
              </div>
              <div class="transport-option-field">
                <span>{i18n.t("toolbar.punch")}</span>
                <span class="record-punch" data-record-punch>
                  <button
                    class="toolbar-btn text-btn record-punch-toggle"
                    classList={{ active: store.punch().enabled }}
                    aria-pressed={store.punch().enabled}
                    aria-label={i18n.t("toolbar.punchToggle")}
                    disabled={store.punchPending()}
                    onClick={() =>
                      void store.setPunchRegion(punchIn(), punchOut(), !store.punch().enabled)}
                    {...useTooltip(() => i18n.t("toolbar.punchHint"))}
                  >
                    {i18n.t("toolbar.punch")}
                  </button>
                  <input
                    type="number"
                    class="punch-input record-punch-in"
                    aria-label={i18n.t("toolbar.punchIn")}
                    title={i18n.t("toolbar.punchIn")}
                    min="0"
                    max="4096"
                    step="1"
                    value={punchIn()}
                    disabled={store.punchPending()}
                    onChange={(event) =>
                      void store.setPunchRegion(Number(event.currentTarget.value), punchOut(), store.punch().enabled)}
                  />
                  <input
                    type="number"
                    class="punch-input record-punch-out"
                    aria-label={i18n.t("toolbar.punchOut")}
                    title={i18n.t("toolbar.punchOut")}
                    min="0"
                    max="4096"
                    step="1"
                    value={punchOut()}
                    disabled={store.punchPending()}
                    onChange={(event) =>
                      void store.setPunchRegion(punchIn(), Number(event.currentTarget.value), store.punch().enabled)}
                  />
                </span>
              </div>
              <Show when={store.punchError()}>
                <span class="record-punch-error" role="status">
                  {i18n.t("punch.failed", { message: store.punchError() ?? "" })}
                </span>
              </Show>
              <Show when={recordReason()}><p class="record-reason">{recordReason()}</p></Show>
              <div class="transport-option-field">
                <span>{i18n.t("automation.write.arm")}</span>
                <button
                  class="toolbar-btn text-btn automation-write"
                  classList={{ active: automationWriteArmed() }}
                  aria-pressed={automationWriteArmed()}
                  aria-label={i18n.t("automation.write.arm")}
                  onClick={() => toggleAutomationWriteArm()}
                  {...useTooltip(() => i18n.t("automation.write.armHint"))}
                >
                  {i18n.t("automation.write.arm")}
                </button>
              </div>
            </div>
            </Portal>
          </Show>
        </div>
      </div>

      <Show when={store.loopError()}>
        <div class="transport-status" role="status" aria-live="polite">
          {i18n.t("loop.failed", { message: store.loopError() ?? "" })}
        </div>
      </Show>

      <Show when={recordStore.error() || recordStore.report()}>
        <span class="record-report selectable">
          {recordStore.error() ?? recordStore.report()}
        </span>
      </Show>

      <div class="toolbar-separator" />

      {/* ── LCD readout: position, tempo, meter ── */}
      <div class="toolbar-lcd">
      <button type="button" class="position-display" aria-label={positionHint()}
        {...useTooltip(positionHint)} onClick={() => setElapsed(value => !value)}>
        {elapsed() ? formatDuration(Math.floor(projectClock(store.project.properties).secondsAt(positionBeats()))).padStart(5, "0")
          : formatBeats(positionBeats())}
      </button>

      {/* ── Tempo + time sig ── */}
      <div class="toolbar-group tempo-group">
        <input
          type="number"
          class="tempo-input"
          aria-label={i18n.t("toolbar.tempo")}
          ref={tempoInput}
          value={displayedTempo()}
          min={store.authored() ? PROJECT_TEMPO_MIN_BPM : SCORE_TEMPO_EDIT_MIN_BPM}
          max={PROJECT_TEMPO_MAX_BPM}
          step="1"
          readOnly={!!readOnly("tempo") || store.documentLoadPending}
          aria-description={readOnly("tempo") ?? undefined}
          title={readOnly("tempo") ?? undefined}
          onFocus={() => {
            setTempoFocused(true);
            if (!readOnly("tempo")) tempoTarget = store.clockTarget();
          }}
          onInput={() => {
            if (readOnly("tempo")) {
              tempoInput.value = String(tempo());
              return;
            }
            // Focus can survive publication. Only fresh input may retarget
            // the field. A delayed change or blur still belongs to the old edit.
            if (!ownsTempo()) tempoTarget = store.clockTarget();
            setTempoDraft(tempoInput.value !== String(tempo()) || tempoInput.validity.badInput ? tempoInput.value : undefined);
          }}
          onBlur={() => {
            setTempoFocused(false);
            if (tempoTarget?.clips) applyTempo();
          }}
          onChange={applyTempo}
          onKeyDown={(e) => {
            if (e.key !== "Escape" && e.key !== "Enter") return;
            e.preventDefault();
            e.stopPropagation();
            if (e.key === "Enter") applyTempo();
            else {
              tempoTarget = undefined;
              setTempoDraft(undefined);
              tempoInput.value = String(tempo());
            }
            tempoInput.blur();
          }}
          {...useTooltip(() => readOnly("tempo") ?? i18n.t("toolbar.tempo"))}
        />
        <span class="tempo-unit">BPM</span>
        <div class="time-sig-menu" ref={timeSigMenuRef}>
          <button
            class="time-sig-display"
            ref={meterButton}
            aria-disabled={!!readOnly("meter")}
            aria-description={readOnly("meter") ?? undefined}
            title={readOnly("meter") ?? undefined}
            classList={{ active: timeSigOpen() }}
            onClick={toggleTimeSignature}
            {...useTooltip(() => readOnly("meter") ?? i18n.t("toolbar.timeSignature"))}
            aria-haspopup="dialog"
            aria-expanded={timeSigOpen()}
          >
            {displayedMeter().numerator}/{displayedMeter().denominator}
          </button>
          <Show when={timeSigOpen()}>
            <form
              class="time-sig-popover"
              role="dialog"
              aria-label={i18n.t("toolbar.timeSignature")}
              onSubmit={applyTimeSignature}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  e.stopPropagation();
                  e.preventDefault();
                  setTimeSigOpen(false);
                  meterButton.focus();
                }
              }}
            >
              <div class="time-sig-fields">
                <label class="time-sig-field">
                  <span>{i18n.t("toolbar.numerator")}</span>
                  <input
                    type="number"
                    min="1"
                    max="32"
                    step="1"
                    value={numeratorDraft()}
                    readOnly={store.documentLoadPending || store.cleanAuthorityActive()}
                    onInput={(e) => setNumeratorDraft(e.currentTarget.valueAsNumber)}
                  />
                </label>
                <span class="time-sig-slash">/</span>
                <label class="time-sig-field">
                  <span>{i18n.t("toolbar.denominator")}</span>
                  <select
                    value={denominatorDraft()}
                    disabled={store.documentLoadPending || store.cleanAuthorityActive()}
                    onChange={(e) => setDenominatorDraft(parseInt(e.currentTarget.value, 10))}
                  >
                    <For each={METER_DENOMINATORS}>
                      {(value) => <option value={value}>{value}</option>}
                    </For>
                  </select>
                </label>
                <button class="toolbar-btn text-btn time-sig-apply" type="submit" disabled={!meterDraftValid()}>
                  {i18n.t("toolbar.apply")}
                </button>
              </div>
              <p class="time-sig-hint" classList={{ error: !meterDraftValid() }} role={meterDraftValid() ? undefined : "alert"}>
                {meterDraftValid() ? i18n.t(store.authored() ? "toolbar.clipMeterHint" : "toolbar.timeSignatureHint")
                  : i18n.t("toolbar.timeSignatureInvalid")}
              </p>
            </form>
          </Show>
        </div>
      </div>
      </div>

      <div class="toolbar-separator" />

      {/* ── Render ── */}
      <div class="toolbar-group render-group">
      <button
        class="toolbar-btn render-btn"
        aria-label={i18n.t("toolbar.renderWav")}
        onClick={handleRender}
        {...useTooltip(() => i18n.t("toolbar.renderWav"))}
      >
        <svg width="15" height="15" viewBox="0 0 14 14" fill="none">
          <path d="M1 7h2.2M5 3.2v7.6M8 1.4v11.2M11 4.6v4.8M13 7h-.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>
        </svg>
      </button>
      <button
        class="toolbar-btn"
        aria-label={i18n.t("toolbar.renderStems")}
        onClick={handleExportStems}
        {...useTooltip(() => i18n.t("toolbar.renderStems"))}
      >
        <svg width="15" height="15" viewBox="0 0 14 14" fill="none">
          <path d="M2 3.5h10M2 7h10M2 10.5h6" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>
        </svg>
      </button>
      <button
        class="toolbar-btn playthrough-btn"
        aria-label={i18n.t("toolbar.recordPlaythrough")}
        onClick={() => openPlaythroughDialog()}
        {...useTooltip(() => i18n.t("toolbar.recordPlaythrough"))}
      >
        <svg width="15" height="15" viewBox="0 0 15 15" fill="none">
          <rect x="1.5" y="2.8" width="9.2" height="9.4" rx="1.5" stroke="currentColor" stroke-width="1.25"/>
          <path d="M10.7 5.8l2.8-1.6v6.6l-2.8-1.6" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/>
          <path d="M5.2 5.6l3 1.9-3 1.9V5.6z" fill="currentColor"/>
        </svg>
      </button>
      <button
        class="toolbar-btn midi-toolbar-import"
        aria-label={i18n.t("toolbar.midiImport")}
        onClick={() => void openMidiImportDialog()}
        {...useTooltip(() => i18n.t("toolbar.midiImport"))}
      >
        <svg width="15" height="15" viewBox="0 0 15 15" fill="none">
          <circle cx="3.5" cy="11.8" r="1.9" fill="currentColor"/>
          <path d="M5.4 11.8V4l3.2-1v7" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>
          <path d="M12 2.2v8.4M9.8 8.4l2.2 2.2 2.2-2.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>
        </svg>
      </button>
      <button
        class="toolbar-btn midi-toolbar-export"
        aria-label={i18n.t("toolbar.midiExport")}
        onClick={() => openMidiExportDialog()}
        {...useTooltip(() => i18n.t("toolbar.midiExport"))}
      >
        <svg width="15" height="15" viewBox="0 0 15 15" fill="none">
          <circle cx="3.5" cy="11.8" r="1.9" fill="currentColor"/>
          <path d="M5.4 11.8V4l3.2-1v7" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>
          <path d="M12 11.8V3.4M9.8 5.6L12 3.4l2.2 2.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>
        </svg>
      </button>
      </div>

      <div class="toolbar-separator" />

      {/* ── Sidebar toggles ── */}
      <div class="toolbar-group workspace-group">
      <button
        class="toolbar-btn text-btn dsl-btn"
        classList={{ active: panelStore.sidebarOpen() && panelStore.sidebarTab() === "dsl" }}
        aria-label={i18n.t("toolbar.dslEditor")}
        onClick={() => panelStore.toggleSidebar("dsl")}
        {...useTooltip(() => i18n.t("toolbar.dslEditor"))}
      >
        <svg width="14" height="14" viewBox="0 0 14 14" fill="none">
          <rect x="1.5" y="2" width="11" height="10" rx="1.5" stroke="currentColor" stroke-width="1.2"/>
          <path d="M5 2v10" stroke="currentColor" stroke-width="1.2"/>
          <path d="M7 5.4h3.4M7 8h2.4" stroke="currentColor" stroke-width="1.2" stroke-linecap="round"/>
        </svg>
      </button>

      <button
        class="toolbar-btn text-btn ai-btn"
        classList={{ active: panelStore.aiOpen() }}
        aria-label={i18n.t("toolbar.aiAssistant")}
        onClick={() => panelStore.toggleAi()}
        {...useTooltip(() => i18n.t("toolbar.aiAssistant"))}
      >AI</button>
      </div>

      {/* ── Spacer ── */}
      <div style="flex: 1" />
      </div>

    <div class="toolbar-actions">
      <button
        class="toolbar-btn text-btn preferences-btn"
        ref={preferencesButtonRef}
        aria-label={i18n.t("toolbar.preferences")}
        classList={{ active: preferencesUi.open() }}
        aria-haspopup="dialog"
        aria-expanded={preferencesUi.open()}
        onClick={() => {
          if (preferencesUi.open()) {
            void preferencesUi.requestClose(closePreferences);
          } else {
            preferencesUi.openOn("display", "connection", preferencesButtonRef);
          }
        }}
        {...useTooltip(() => i18n.t("toolbar.preferences"))}
      >
        <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
          <path d="M1.6 4.2h10.8M1.6 9.8h10.8" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>
          <circle cx="5.2" cy="4.2" r="1.6" fill="var(--bg-primary)" stroke="currentColor" stroke-width="1.2"/>
          <circle cx="8.8" cy="9.8" r="1.6" fill="var(--bg-primary)" stroke="currentColor" stroke-width="1.2"/>
        </svg>
        <span class="toolbar-btn-label">{i18n.t("toolbar.preferences")}</span>
      </button>
      <button
        class="toolbar-btn text-btn browse-btn"
        ref={browseButtonRef}
        aria-label={i18n.t("toolbar.browse")}
        classList={{ active: browseOpen() }}
        aria-haspopup="dialog"
        aria-expanded={browseOpen()}
        onClick={() => setBrowseOpen((open) => !open)}
        {...useTooltip(() => i18n.t("toolbar.browse"))}
      >
        <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
          <rect x="1.6" y="1.6" width="4.3" height="4.3" rx="1" stroke="currentColor" stroke-width="1.2"/>
          <rect x="8.1" y="1.6" width="4.3" height="4.3" rx="1" stroke="currentColor" stroke-width="1.2"/>
          <rect x="1.6" y="8.1" width="4.3" height="4.3" rx="1" stroke="currentColor" stroke-width="1.2"/>
          <rect x="8.1" y="8.1" width="4.3" height="4.3" rx="1" stroke="currentColor" stroke-width="1.2"/>
        </svg>
        <span class="toolbar-btn-label">{i18n.t("toolbar.browse")}</span>
      </button>
    </div>

    <PreferencesHost onClose={closePreferences} />
    <ResourceBrowser open={browseOpen()} provider={providerSearchRequest()?.provider} onClose={closeBrowse} />

    <WindowControls />
    </div>

    {/* The Open/New guard: one modal for both, with the quit prompt's answers. */}
    <Show when={store.unsavedPrompt()}>
      <QuitDialog
        body={i18n.t("dialog.unsavedOpenBody", { project: store.project.name || i18n.t("status.untitled") })}
        busy={store.unsavedBusy()}
        canSave={store.dirty() && store.canSaveAlongsideDrafts()}
        onSave={() => void store.saveForUnsavedPrompt()}
        onDiscard={() => store.answerUnsavedPrompt("discard")}
        onCancel={() => store.answerUnsavedPrompt("cancel")}
      />
    </Show>
    </>
  );
}

// ============================================================================
// Helpers
// ============================================================================

function formatBeats(beats: number): string {
  const { bar, beat, subdivision } = projectClock(store.project.properties).barBeatAt(beats);
  return `${bar}:${beat}:${subdivision}`;
}
