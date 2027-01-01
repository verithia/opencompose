import { scoreEdit, scoreEditEnvelope, scoreEditTuple } from "./scoreEditApi";
/**
 * Plugin discovery, installation, panels, preset state and host events.
 *
 * `api.ts` re-exports this module; shared gesture and project types are
 * imported as types from their owners.
 */
import { invoke } from "@tauri-apps/api/core";
import type { BarBeat, ParameterTargetStamp, TimeRange } from "../types/project";
import type { EditReply } from "./clipReply";
import type { OwnedParameterGestureEnd, UndoGestureToken } from "./api";
import { startNativeAudio } from "./webAudioFocus";

export interface PluginInfo {
  id: string;
  name: string;
  num_params?: number;
  vendor: string;
  format: string;
  path: string;
  category: string;
  version: string | null;
  architectures: string[];
  state_abi: string | null;
}

export const scanPlugins = (rescan = false) =>
  invoke<PluginInfo[]>("scan_plugins", { rescan });

export interface SamplerAssetInfo {
  asset_id: string;
  entrypoint: string;
  source_url: string;
  license: string;
  attribution: string;
  file_count: number;
  manifest_path: string;
}

export const listSamplerAssets = () => invoke<SamplerAssetInfo[]>("list_sampler_assets");

export type PluginInstallSource = "direct" | "github_release" | "vendor_page";
export type PluginArchive = "zip" | "dmg" | "pkg" | "tar-gz" | "tar-xz" | "7z" | "installer";
export type PluginFormat = "vst3" | "vst2" | "clap" | "au" | "lv2" | "standalone";

export interface SeparatorRuntimeDescriptor {
  provider: string;
  layout_version: number;
  launcher: string;
  required_files: { path: string; sha256: string }[];
}

export interface PluginInstall {
  runtime?: SeparatorRuntimeDescriptor;
  kind: PluginInstallSource;
  platform: string;
  format: PluginFormat;
  archive?: PluginArchive;
  url: string;
  sha256?: string;
  bytes?: number;
}

export interface PluginCatalogEntry {
  id: string;
  name: string;
  vendor: string;
  version?: string;
  description?: string;
  homepage?: string;
  license?: string;
  tags: string[];
  installs: PluginInstall[];
  aliases?: string[];
  known_issues?: string[];
  needs_admin?: boolean;
  /** Computed by the backend resolver for this host. */
  installable?: boolean;
  /** Whether a scanned bundle already satisfies the entry, per the backend. */
  installed?: boolean;
  install_mode?: "extract" | "installer";
  refusal?: PluginCatalogRefusal | null;
}

/** What a fresh walk of the plugin folders found for one catalog entry. */
export interface PluginInstalledCheck {
  id: string;
  name: string;
  installed: boolean;
  /** The bundle that satisfied the entry, when one did. */
  matched?: string | null;
  /** Bundles the walk saw, so an empty scan is visible. */
  scanned: number;
}

/** Why the backend cannot install an entry on this host. */
export interface PluginCatalogRefusal {
  code: string;
  message: string;
  url?: string | null;
}

export interface InstalledPluginInfo {
  name: string;
  format: string;
  path: string;
}

export type PluginCatalogSource = "none" | "cache" | "remote";

export interface PluginCatalog {
  platform: string;
  entries: PluginCatalogEntry[];
  installed: InstalledPluginInfo[];
  source?: PluginCatalogSource;
  generated_at?: string | null;
  fetched_at?: number | null;
  stale_days?: number | null;
  last_error?: string | null;
}

export interface PluginIndexStatus {
  trust?: "unconfigured" | "configured";
  source: PluginCatalogSource;
  generated_at?: string | null;
  fetched_at?: number | null;
  stale_days?: number | null;
  stale_warning: boolean;
  last_error?: string | null;
  catalog_version?: string | null;
  min_app_version?: string | null;
  next_refresh_in_seconds: number;
}

export interface PluginIndexRefreshOutcome {
  performed: boolean;
  changed: boolean;
  status: PluginIndexStatus;
}

export interface PluginInstallOutcome {
  status: "installed" | "needs_confirmation" | "opened_installer";
  path: string;
  message: string;
}

export interface PackLicense {
  name: string;
  url: string;
  text: string;
}

export interface SoundfontItem {
  id: string;
  name: string;
  version: string;
  description: string;
  bytes: number;
  license: PackLicense;
  installed: boolean;
  installed_version?: string | null;
  installed_bytes?: number | null;
  path?: string | null;
  /** `index` when the signed catalog offers it, `local` when only the disk has it. */
  source: "index" | "local";
}

export interface SoundfontListing {
  dir: string;
  items: SoundfontItem[];
}

export interface InstalledSoundfont {
  id: string;
  name: string;
  version: string;
  bytes: number;
  sha256: string;
  license: PackLicense;
  path: string;
  installed_at: number;
}

export interface SoundfontProgress {
  id: string;
  received: number;
  total: number;
}

export const SOUNDFONT_PROGRESS_EVENT = "soundfont_progress";

export const soundfontsList = () => invoke<SoundfontListing>("soundfonts_list");
export const soundfontInstall = (id: string) =>
  invoke<InstalledSoundfont>("soundfont_install", { id });
export const soundfontsRemove = (id: string) =>
  invoke<InstalledSoundfont>("soundfonts_remove", { id });

/** What a sound pack holds once unpacked. */
export type SoundPackContent = "soundfont" | "sfz" | "samples";
/** How the publisher ships a sound pack; `file` is a single unpacked file. */
export type SoundPackArchive = "file" | "zip" | "tar_gz" | "tar_xz" | "7z";

/** One sound pack from the signed catalog, or one installed pack the catalog no longer lists. */
export interface SoundPackItem {
  id: string;
  name: string;
  publisher: string;
  homepage: string;
  version: string;
  description: string;
  content: SoundPackContent;
  archive: SoundPackArchive;
  /** Download size, pinned by the catalog together with the SHA-256. */
  bytes: number;
  unpacked_bytes: number;
  license: PackLicense;
  installed: boolean;
  installed_version: string | null;
  path: string | null;
  /** `index` when the signed catalog offers it, `local` when only the disk has it. */
  source: "index" | "local";
}

export interface SoundPackListing {
  /** OpenCompose's own sounds folder, where packs are unpacked. */
  dir: string;
  items: SoundPackItem[];
}

export interface InstalledSoundPack {
  id: string;
  name: string;
  version: string;
  path: string;
  bytes: number;
  unpacked_bytes: number;
  files: number;
}

export type SoundPackPhase = "download" | "verify" | "extract";

/** Payload of `sound_pack_install_progress`; `total` 0 means not known yet. */
export interface SoundPackProgress {
  id: string;
  phase: SoundPackPhase;
  done: number;
  total: number;
}

export const SOUND_PACK_PROGRESS_EVENT = "sound_pack_install_progress";

export const soundPacksList = () => invoke<SoundPackListing>("sound_packs_list");
/** Download, verify and unpack one catalog pack; rejects with the reason it stopped. */
export const soundPackInstall = (id: string) =>
  invoke<InstalledSoundPack>("sound_pack_install", { id });
/** Ask a running pack install to stop at its next checkpoint. */
export const soundPackCancel = (id: string) => invoke<void>("sound_pack_cancel", { id });
export const soundPackRemove = (id: string) => invoke<void>("sound_pack_remove", { id });

/** Why a folder is searched; `managed` is the folder OpenCompose installs sound packs into. */
export type FolderOrigin =
  | "standard"
  | "convention"
  | "environment"
  | "host_settings"
  | "user"
  | "managed";

/** One folder the app searches, and how many items it holds. */
export interface SearchedFolder {
  path: string;
  origin: FolderOrigin;
  exists: boolean;
  count: number;
  /** Removes a user sound folder through `sound_folder_remove`. */
  library_id?: string | null;
  /** Directories under this folder that did not answer in time. */
  unreadable?: number;
  /** Directories under this folder the operating system refused to list. */
  refused?: number;
  /** Where the first refusal lies, when the system asks the user for it. */
  refused_area?: GuardedArea | null;
}

/** A location whose first read asks the user (macOS only). */
export type GuardedArea = "documents" | "desktop" | "downloads" | "volume";

/** Why a scan is waiting on its current directory. */
export type ScanWait = { reason: "permission"; area: GuardedArea } | { reason: "slow" };

/** Open the system settings pane that grants folder access. */
export const openFolderPrivacySettings = () => invoke<void>("open_folder_privacy_settings");

/** One plugin or instrument file the scan found. */
export interface FoundItem {
  name: string;
  /** A plugin's vendor, or the folder that holds an instrument file. */
  detail: string;
  format: string;
  path: string;
  /** False for a plugin bundle the scan could not read. */
  readable: boolean;
}

export interface LocalContentKind {
  total: number;
  formats: { format: string; count: number }[];
  folders: SearchedFolder[];
  /** At most a bounded number of items; `truncated` says more exist. */
  items: FoundItem[];
  truncated: boolean;
}

/** Plugins, instrument files and samples found on this machine. */
export interface LocalContentSummary {
  plugins: LocalContentKind;
  /** SoundFont, SFZ and sampler-asset files. */
  instruments: LocalContentKind;
  /** Audio files in sample folders: counted, not listed. */
  samples: LocalContentKind;
  /** A background scan is reading plugin details now. */
  scanning: boolean;
}

/** Payload of `local_content_scan_progress`; `total` 0 means not known yet. */
export interface LocalScanProgress {
  phase: "plugins" | "sounds";
  done: number;
  total: number;
  current: string | null;
  /** Set while listing `current` has not answered for a while. */
  waiting?: ScanWait | null;
}

export const LOCAL_SCAN_PROGRESS_EVENT = "local_content_scan_progress";

/** Bring the plugin inventory up to date, then count every searched folder. */
export const localContentScan = (rescan = false) =>
  invoke<LocalContentSummary>("local_content_scan", { rescan });
export const localContentSummary = () => invoke<LocalContentSummary>("local_content_summary");
/**
 * The searched folders as the settings name them, with the last finished
 * walk's counts. It opens no folder, so it answers while a walk is stalled.
 */
export const localContentListing = () => invoke<LocalContentSummary>("local_content_listing");

/** Why the backend refused a folder change; matches `FolderErrorCode` in Rust. */
export type FolderErrorCode =
  | "not_a_directory"
  | "access_denied"
  | "already_searched"
  | "not_listed"
  | "too_many"
  | "invalid"
  | "no_sounds"
  | "failed";

const FOLDER_ERROR_CODES: readonly FolderErrorCode[] = [
  "not_a_directory",
  "access_denied",
  "already_searched",
  "not_listed",
  "too_many",
  "invalid",
  "no_sounds",
  "failed",
];

/**
 * A refused folder change. `code` is `null` for a failure the backend did not
 * classify, such as a lost IPC call; `message` is then the only detail.
 */
export class FolderChangeError extends Error {
  readonly code: FolderErrorCode | null;

  constructor(code: FolderErrorCode | null, message: string) {
    super(message);
    this.name = "FolderChangeError";
    this.code = code;
  }
}

/** Read a folder command's rejection into its typed form. */
export function toFolderChangeError(cause: unknown): FolderChangeError {
  if (cause instanceof FolderChangeError) return cause;
  if (cause && typeof cause === "object") {
    const { code, message } = cause as { code?: unknown; message?: unknown };
    const text = typeof message === "string" ? message : "";
    if (typeof code === "string" && (FOLDER_ERROR_CODES as readonly string[]).includes(code)) {
      return new FolderChangeError(code as FolderErrorCode, text);
    }
    if (cause instanceof Error) return new FolderChangeError(null, cause.message);
  }
  return new FolderChangeError(null, String(cause));
}

/** Folder commands reject with a `FolderChangeError`. */
const folderChange = (command: string, args: Record<string, string>) =>
  invoke<LocalContentSummary>(command, args).catch((cause: unknown) => {
    throw toFolderChangeError(cause);
  });

export const pluginFolderAdd = (path: string) => folderChange("plugin_folder_add", { path });
export const pluginFolderRemove = (path: string) => folderChange("plugin_folder_remove", { path });
export const soundFolderAdd = (path: string) => folderChange("sound_folder_add", { path });
export const soundFolderRemove = (id: string) => folderChange("sound_folder_remove", { id });

export const pluginCatalog = () => invoke<PluginCatalog>("plugin_catalog");
export const pluginStoreOpen = (url: string) => invoke<void>("plugin_store_open", { url });
export const pluginStoreInstall = (id: string, overwrite = false) =>
  invoke<PluginInstallOutcome>("plugin_store_install", { id, overwrite });
/** Open the vendor page a page-only entry links; returns the address opened. */
export const pluginManualPage = (id: string) => invoke<string>("plugin_manual_page", { id });
/** Re-scan the plugin folders for one entry; downloads nothing. */
export const pluginInstalledCheck = (id: string) =>
  invoke<PluginInstalledCheck>("plugin_installed_check", { id });
export const pluginIndexStatus = () => invoke<PluginIndexStatus>("plugin_index_status");
export const pluginIndexRefresh = (force = false) =>
  invoke<PluginIndexRefreshOutcome>("plugin_index_refresh", { force });

export interface CompatibilityIssue {
  kind: string;
  subject: string;
  message: string;
}

export interface ProjectCompatibilityReport {
  compatible: boolean;
  installed_plugin_count: number;
  resolved_plugins: {
    required_id: string;
    installed_id: string;
    name: string;
    format: string;
    path: string;
    version: string | null;
    architectures: string[];
    state_abi: string | null;
  }[];
  issues: CompatibilityIssue[];
  sampler_coverage?: SamplerCoverageReport;
}

export interface SamplerCoverageDiagnostic {
  code: "sampler.unmapped_note" | "sampler.partial_sequence";
  severity: "warning" | "info";
  reason: { kind: "missing_key" | "missing_velocity" }
    | { kind: "partial_sequence"; cycle_length: number; covered_positions: number };
  preset: string;
  clip: string;
  clip_id: number;
  instrument: string;
  instrument_id: number;
  placement: number;
  placement_name?: string | null;
  note: number;
  velocity: number;
  count: number;
  first: { event: number; member: number; pass: number; time_samples: number };
  span?: { start: number; end: number } | null;
  entirely_unmapped: boolean;
  available_ranges: { min: number; max: number }[];
}

export interface SamplerCoverageReport {
  diagnostics: SamplerCoverageDiagnostic[];
  sample_rate: number;
  unmapped_notes: number;
  partial_sequence_notes: number;
  omitted_occurrences: number;
  page?: {
    offset: number;
    total: number;
    occurrences: SamplerCoverageDiagnostic[];
  } | null;
}

export const projectCompatibilityReport = (samplerOffset?: number) =>
  samplerOffset === undefined
    ? invoke<ProjectCompatibilityReport>("project_compatibility_report")
    : invoke<ProjectCompatibilityReport>("project_compatibility_report", { samplerOffset });

export interface PluginParamInfo {
  id: number;
  name: string;
  module: string;
  min: number;
  max: number;
  default: number;
  current: number;
  display: string;
  flags: number;
}

/** One parameter of the generated panel, in the plugin's own units. */
export interface PluginPanelParam {
  index: number;
  name: string;
  /** Unit label the plugin reports; empty when it reports none. */
  unit: string;
  min: number;
  max: number;
  current: number;
  /** The plugin's own formatted value at read time; empty when it has none. */
  display: string;
  /** `current` on the automation lane's 0..1 domain. */
  normalized: number;
  /** The plugin's own default; null when the format reports none. */
  default: number | null;
  /** Step count for a switch/integer/enum control. */
  steps: number | null;
  automatable: boolean;
  /** A bypass switch that is currently on. */
  by_passing: boolean;
  group: string | null;
}

/** Why a preset has no generated panel; never an empty parameter list. */
export type PluginPanelIssue =
  | { kind: "format_has_no_parameters"; format: string }
  | { kind: "editor_format"; format: string }
  | { kind: "plugin_reports_no_parameters" }
  | { kind: "query_failed"; message: string };

export type PluginPanelSurface =
  | { kind: "parameters"; parameters: PluginPanelParam[] }
  | { kind: "unavailable"; issue: PluginPanelIssue };

export interface PluginParameterPanel {
  preset: string;
  format: string;
  surface: PluginPanelSurface;
}

export const pluginParameterPanel = (presetName: string) =>
  invoke<PluginParameterPanel>("plugin_parameter_panel", { presetName });

export const loadPluginForPreset = (presetName: string) =>
  invoke<PluginParamInfo[]>("load_plugin_for_preset", { presetName });

export const getPluginParams = (presetName: string) =>
  invoke<PluginParamInfo[]>("get_plugin_params", { presetName });

export interface FfpParamMismatch {
  name: string;
  expected_plain: number;
  readback_plain: number | null;
}

export interface FfpImportReport {
  signature: string;
  version: number;
  format: string;
  preset_name: string | null;
  parsed: number;
  mapped: number;
  applied: number;
  unmapped: string[];
  rejected: string[];
  mismatched: FfpParamMismatch[];
}

export const importFfpPreset = (presetName: string, path: string) =>
  scoreEditTuple<FfpImportReport>("import_ffp_preset", { presetName, path });

export const beginPluginParamGesture = (
  presetName: string,
  trackIndex: number,
  paramName: string,
) => invoke<void>("begin_plugin_param_gesture", { presetName, trackIndex, paramName });

export const updatePluginParamGesture = (
  presetName: string,
  paramName: string,
  value: number,
  position: { bar: number; beat: number; subdivision: number },
) => scoreEdit("update_plugin_param_gesture", {
  presetName,
  paramName,
  value,
  position,
});

export const endPluginParamGesture = (presetName: string, paramName: string) =>
  scoreEdit("end_plugin_param_gesture", { presetName, paramName });

export const beginGuardedPluginParamGesture = (presetName: string, trackIndex: number, paramName: string, expectedStamp: ParameterTargetStamp) =>
  invoke<UndoGestureToken>("begin_guarded_plugin_param_gesture", { presetName, trackIndex, paramName, expectedStamp });
export const beginOwnedPluginParamGesture = (presetName: string, trackIndex: number, paramName: string) =>
  invoke<UndoGestureToken>("begin_owned_plugin_param_gesture", { presetName, trackIndex, paramName });

export const updateOwnedPluginParamGesture = (token: UndoGestureToken, presetName: string, paramName: string, value: number, position: BarBeat) =>
  scoreEdit("update_owned_plugin_param_gesture", { presetName, paramName, value, position, token });

export const endOwnedPluginParamGesture = (token: UndoGestureToken, presetName: string, paramName: string) =>
  scoreEditEnvelope<OwnedParameterGestureEnd, "snapshot">("snapshot", "end_owned_plugin_param_gesture", { presetName, paramName, token });

export const savePluginStateFile = (presetName: string, path: string) =>
  scoreEdit("save_plugin_state_file", { presetName, path });

export const savePluginStateEmbedded = (presetName: string) =>
  scoreEdit("save_plugin_state_embedded", { presetName });

export const openPluginGui = (presetName: string, base?: import("./projectApi").ClipBase) =>
  startNativeAudio(() => invoke<[number, number, number | null]>("open_plugin_gui", { presetName, ...(base && { base }) }));

export const closePluginGui = (presetName: string, base?: import("./projectApi").ClipBase, editorSession?: number | null) =>
  invoke<void>("close_plugin_gui", { presetName, ...(base && { base }), editorSession });

/// Null when the native editor can be hosted; a reason otherwise.
export const pluginEditorStatus = (presetName: string) =>
  invoke<string | null>("plugin_editor_status", { presetName });

export const pluginHasGui = (presetName: string) =>
  invoke<boolean>("plugin_has_gui", { presetName });

export const pollPluginGuiClosed = (presetName: string, editorSession?: number | null) =>
  invoke<boolean>("poll_plugin_gui_closed", { presetName, editorSession });

/// Host-level notifications a loaded plugin reported since the last poll.
///
/// `params_changed` says a value or the parameter inventory moved, which is the
/// only reason to re-read the parameter list.
export interface PluginHostEvents {
  events: string[];
  dirty: boolean;
  open_editor: string | null;
  params_changed: boolean;
  native_touch?: NativePluginTouch | null;
}

export interface NativePluginTouch {
  generation: number;
  parameter_id: number;
  editor_session?: number;
}

export const createNativePluginAutomationClip = (request: {
  preset: string;
  track: number;
  touch: NativePluginTouch;
  range: TimeRange;
  revision: number;
}) => scoreEdit("create_native_plugin_automation_clip", { request });

export const createListedPluginAutomationClip = (request: {
  preset: string;
  track: number;
  parameter_index: number;
  expected_label: string;
  range: TimeRange;
  revision: number;
}) => scoreEdit("create_listed_plugin_automation_clip", { request });

export interface InsertAutomationControls {
  session: number;
  controls: { id: number; title: string }[];
  editor_open: boolean;
  has_editor: boolean;
}

export const openInsertAutomationControls = (owner: string, index: number, revision: number, editor: boolean) =>
  invoke<InsertAutomationControls>("open_insert_automation_controls", { owner, index, revision, editor });

export const pollInsertAutomationEditor = (session: number) =>
  invoke<{ editor_open: boolean; touch: NativePluginTouch | null }>("poll_insert_automation_editor", { session });

export const closeInsertAutomationEditor = (session: number) =>
  invoke<void>("close_insert_automation_editor", { session });

export const createInsertAutomationClip = (request: {
  session: number; parameter: number; touch?: NativePluginTouch; range: TimeRange;
}) => invoke<EditReply>("create_insert_automation_clip", { request });

export const pollPluginHostEvents = (presetName: string, editorSession?: number | null) =>
  invoke<PluginHostEvents>("poll_plugin_host_events", { presetName, editorSession });

/** Select a plugin bundle or sample file in the platform's file manager. */
export const revealPath = (path: string) => invoke<void>("reveal_path", { path });

/** Ask a running pack or plugin install to stop at its next checkpoint. */
export const cancelInstall = (id: string) => invoke<void>("install_cancel", { id });

/** Create the live instance a probe skipped, before the first edit. */
export const ensurePluginInstance = (presetName: string) =>
  invoke<void>("ensure_plugin_instance", { presetName });
