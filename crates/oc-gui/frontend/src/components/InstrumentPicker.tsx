import { createEffect, createMemo, createSignal, createUniqueId, For, onCleanup, onMount, Show } from "solid-js";
import { Portal } from "solid-js/web";
import { pluginFormatLabel } from "../devices/labels";
import {
  addInstrument, externalProjectPresets, inspectPresetReplacement, instrumentSources, managePreset, replacePreset,
  type ExternalProjectCatalog, type InstrumentSource, type InstrumentSources, type PadImpact, type PresetReplacementInspection,
  type ReplacementImpact, type ReplacementStatus,
} from "../stores/clipInstruments";
import { clipEditTarget, type ClipScope } from "../stores/projectApi";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { workspaceStore } from "../stores/workspace";
import { terminalEditing } from "../stores/externalProjectChanges";
import { useDocumentDraft } from "../stores/documentAdmission";
import { presetProgramLabel } from "../stores/presetNames";
import { pitchToMidi } from "../types/project";
import { outputs, portKey, type Part, type Preset, type Score } from "../utils/clipMusic";
import { useContextMenuTrigger, type ContextMenuItem } from "./ContextMenu";
import { useDialogFocus } from "./dialogFocus";
import { dialogOpen, useTopmostEscape } from "./modalEscape";
import { TextPromptDialog } from "./TextPromptDialog";
import "./InstrumentPicker.css";

const t = i18n.t;
const preference = "opencompose.instrument-picker.recent";
let temporary: string[] = [];
function recents(): string[] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(preference) ?? "[]");
    if (Array.isArray(saved)) return [...temporary, ...saved.filter(k => typeof k === "string").slice(0, 256)];
  } catch { /* An embedded window can have storage disabled. */ }
  return temporary;
}
function remember(key: string) {
  const next = [key, ...recents().filter(k => k !== key)].slice(0, 256);
  try {
    localStorage.setItem(preference, JSON.stringify(next.filter(k => !k.startsWith("session:"))));
    temporary = next.filter(k => k.startsWith("session:"));
  } catch { temporary = next; }
}

function locate(placement: number | null, clip?: number) {
  if (placement === null) {
    const item = clip === undefined ? undefined : store.authoredClipDefinitions().get(clip);
    return item?.kind === "notes" ? { clip: item.id, label: item.name, shared: true, score: item.data as Score } : undefined;
  }
  const item = store.authoredClipUses().byPlacement.get(placement)?.item;
  return item?.kind === "notes" ? { clip: item.clipId, label: item.label, shared: item.shared, score: item.data as Score } : undefined;
}

type Target = { placement: number | null; clip: number; scope: ClipScope; replace?: Part };
const selectedTarget = (placement: number | null, clip: number) =>
  store.selectedPlacementId() === placement && (placement !== null || store.activeOpenedClip() === clip);

// One owner per editor or timeline. The opener, target and stamp all belong
// to the same request, even if another panel selects a placement meanwhile.
export function createInstrumentPicker(added: (placement: number) => void, editedDefinition?: () => void) {
  const [target, setTarget] = createSignal<Target>();
  const blocked = () => terminalEditing() || store.documentLoadPending || store.documentDecisionActive() ||
    !!store.dslDraft() || store.loading() || store.clipEditBlocked();
  function open(id: number, scope?: ClipScope, replace?: Part) {
    if (blocked() || dialogOpen() || store.selectedPlacementId() !== id) return false;
    const item = locate(id);
    if (!item) return false;
    setTarget({ placement: id, clip: item.clip, replace, scope: scope ?? (item.shared ? "linked" : "occurrence") });
    return true;
  }
  function openDefinition(clip: number, replace?: Part) {
    if (blocked() || dialogOpen() || !selectedTarget(null, clip) || !locate(null, clip)) return false;
    setTarget({ placement: null, clip, replace, scope: "linked" });
    return true;
  }
  function View() {
    return <Show when={target()} keyed>{entry =>
      <Picker target={entry} close={() => setTarget(undefined)} added={() => {
        if (entry.placement === null) editedDefinition?.();
        else added(entry.placement);
      }} />
    }</Show>;
  }
  return { open, openDefinition, View, blocked, target };
}

type Choice = {
  key: string;
  name: string;
  detail: string;
  source: InstrumentSource;
  status?: ReplacementStatus;
  impact?: ReplacementImpact;
  unavailableReason?: string;
  presetId?: number;
  useCount?: number;
};

function mainOutputOnly(preset: Preset) {
  return !preset.effects?.some(fx => portKey(fx.selector) !== "out1");
}

function localFallbackImpact(
  from: Preset | undefined,
  to: Preset,
  part: Part,
  score: Score,
): ReplacementImpact {
  const base: ReplacementImpact = {
    status: "compatible",
    reason: null,
    affected_notes: 0,
    used_pads: [],
    mismatched_pads: [],
    target_pads: to.source.Kit?.pads?.map(p => p.name) ?? [],
    family_change: false,
    has_aux_outputs: false,
    has_aux_effects: false,
    has_automation: false,
    has_control_links: false,
    has_incoming_sidechains: false,
  };
  if (!from) return base;
  if (from.id != null && to.id != null && from.id === to.id) {
    return { ...base, status: "current", reason: t("clipEditor.statusCurrent") };
  }
  const ports = outputs(score, part);
  if (ports.some(o => portKey(o.selector) !== "out1") || !mainOutputOnly(from) || !mainOutputOnly(to)) {
    return { ...base, status: "incompatible", has_aux_outputs: true, reason: t("clipEditor.presetIncompatible") };
  }
  const fromKit = !!from.source.Kit, toKit = !!to.source.Kit;
  if (fromKit !== toKit) {
    return { ...base, status: "incompatible", family_change: true, reason: t("clipEditor.presetIncompatible") };
  }
  if (fromKit && toKit) {
    const a = from.source.Kit?.pads ?? [], b = to.source.Kit?.pads ?? [];
    const notes = new Map(b.map(pad => [pad.name, pitchToMidi(pad.note)]));
    const mismatched: PadImpact[] = a.flatMap((pad): PadImpact[] => {
      const fromNote = pitchToMidi(pad.note);
      if (!notes.has(pad.name)) return [{ pad: pad.name, note: fromNote ?? null, reason: { kind: "missing" }, note_count: 0 }];
      const toNote = notes.get(pad.name);
      if (toNote !== fromNote) return [{ pad: pad.name, note: fromNote ?? null, reason: { kind: "note_changed", to_note: toNote ?? null }, note_count: 0 }];
      return [];
    });
    if (mismatched.length > 0) {
      return {
        ...base,
        status: b.length ? "needs_mapping" : "incompatible",
        mismatched_pads: mismatched,
        reason: t("clipEditor.statusNeedsMapping"),
      };
    }
  }
  return base;
}

function statusTag(status?: ReplacementStatus): string {
  switch (status) {
    case "current": return t("clipEditor.statusCurrent");
    case "compatible": return t("clipEditor.statusCompatible");
    case "needs_mapping": return t("clipEditor.statusNeedsMapping");
    case "bound": return t("clipEditor.statusBound");
    case "incompatible": return t("clipEditor.statusUnavailable");
    default: return "";
  }
}

function statusOrder(status?: ReplacementStatus): number {
  switch (status) {
    case "compatible": return 0;
    case "needs_mapping": return 1;
    case "current": return 2;
    case "bound":
    case "incompatible": return 3;
    default: return 0;
  }
}

function Picker(props: { target: Target; close: () => void; added: () => void }) {
  const id = createUniqueId();
  const stamp = store.clockTarget();
  const { generation: documentId, revision } = stamp;
  const source = store.authored();
  const path = store.filePath();
  const { placement, clip, scope, replace: replacing } = props.target;
  const sourceClip = locate(placement, clip)!;
  const count = sourceClip.score.instruments.length;
  const uses = store.authoredClipUses().byClip.count(clip) ?? 0;
  const namespace = path ? "project:" + path : "session:" + documentId;
  const project = source?.project as { name?: string; presets?: (Preset & { id: number })[]; clips?: { content?: { Instrument?: { instruments?: Part[] } } }[] };
  const selectedPart = store.selectedClipPart();
  const previous = replacing && project.presets?.find(p => p.name === replacing.preset);
  const title = () => t(replacing ? "clipEditor.changePreset" : "clipEditor.addInstrument");
  const [catalog, setCatalog] = createSignal<InstrumentSources>({ plugins: [], programs: [], inventory_stamp: null, plugin_inventory: "ready" });
  const [inspection, setInspection] = createSignal<PresetReplacementInspection>();
  const [externalCatalogs, setExternalCatalogs] = createSignal<ExternalProjectCatalog[]>([]);
  const [loadingExternal, setLoadingExternal] = createSignal(false);
  const [mappingChoice, setMappingChoice] = createSignal<{ choice: Choice; impact: ReplacementImpact; padMap: Record<string, string> }>();
  const [renameTarget, setRenameTarget] = createSignal<{ id: number; name: string } | null>(null);
  const [query, setQuery] = createSignal("");
  const [selected, select] = createSignal<string>();
  const initiallyLinked = sourceClip.shared && scope === "linked";
  const [linked, setLinked] = createSignal(initiallyLinked);
  useDocumentDraft(createMemo(() => query() || selected() || mappingChoice() || linked() !== initiallyLinked
    ? [query(), selected(), mappingChoice(), linked()] : undefined));
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal("");
  let root!: HTMLDivElement;
  let input!: HTMLInputElement;
  let mounted = true;
  const active = useTopmostEscape(() => {
    if (renameTarget()) setRenameTarget(null);
    else if (mappingChoice()) {
      setMappingChoice(undefined);
      setError("");
      input?.focus({ preventScroll: true });
    } else props.close();
  }, () => !pending());
  useDialogFocus(() => root, active);
  onCleanup(() => { mounted = false; });
  const same = () => store.documentIdentity().generation === documentId && selectedTarget(placement, clip)
    && store.filePath() === path && !store.documentLoadPending && !store.dslDraft();
  const samePart = () => !replacing || store.selectedClipPart() === selectedPart;
  const current = () => {
    const live = store.clockTarget();
    return same() && samePart() && live.revision === revision && store.authored() === source &&
      live.document_start === stamp.document_start && live.save_epoch === stamp.save_epoch &&
      live.content_epoch === stamp.content_epoch;
  };
  createEffect(() => {
    if (!store.documentLoadPending && (!same() || (!pending() && (!current() || store.clipEditBlocked())))) props.close();
  });
  async function refreshCatalog() {
    const list = await instrumentSources();
    if (mounted && current() && list) setCatalog(list);
  }
  async function refreshInspection() {
    if (!replacing) return;
    const base = store.moveBase();
    if (!base) return;
    const target = clipEditTarget(clip, placement, linked() ? "linked" : "occurrence");
    const result = await inspectPresetReplacement(base, { ...target, instrument_id: replacing.id });
    if (mounted && current() && result) setInspection(result);
  }
  onMount(() => {
    void refreshCatalog().catch(e => { if (mounted && current()) setError(String(e)); });
    if (replacing) void refreshInspection().catch(() => { /* Local fallback remains active offline. */ });
  });

  const siblingProjects = createMemo(() => {
    const listed = workspaceStore.view()?.projects ?? [];
    return listed.filter(entry => entry.path !== path);
  });

  async function loadExternalProject(projectPath: string) {
    if (!projectPath || externalCatalogs().some(c => c.path === projectPath)) return;
    setLoadingExternal(true);
    setError("");
    try {
      const cat = await externalProjectPresets(projectPath);
      if (mounted && current() && cat) {
        setExternalCatalogs(prev => [...prev.filter(c => c.path !== cat.path), cat]);
      }
    } catch (cause) {
      if (mounted && current()) {
        const issue = cause as { message?: string };
        setError(issue?.message ?? String(cause));
      }
    } finally {
      if (mounted) setLoadingExternal(false);
    }
  }

  async function browseExternalProject() {
    if (pending() || loadingExternal()) return;
    try {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const picked = await open({
        multiple: false,
        defaultPath: workspaceStore.scopePath() ?? undefined,
        filters: [{ name: "OpenCompose", extensions: ["ocp"] }],
      });
      if (typeof picked === "string" && picked) await loadExternalProject(picked);
    } catch (cause) {
      if (mounted && current()) setError(String(cause));
    }
  }

  const presetUseCounts = createMemo(() => {
    const counts = new Map<string, number>();
    for (const c of project.clips ?? []) {
      for (const inst of c.content?.Instrument?.instruments ?? []) {
        counts.set(inst.preset, (counts.get(inst.preset) ?? 0) + 1);
      }
    }
    return counts;
  });

  const rank = new Map(recents().map((key, index) => [key, index]));
  const choices = createMemo(() => {
    const inspected = inspection();
    const deviceImpact = replacing ? (inspected?.create_device_impact ?? (previous
      ? localFallbackImpact(previous, { id: -1, name: "", source: { Device: { kind: "Builtin", plugin: "builtin.open_synth" } }, effects: [] }, replacing, sourceClip.score)
      : undefined)) : undefined;
    const kitImpact = replacing ? (inspected?.create_kit_impact ?? (previous
      ? localFallbackImpact(previous, { id: -2, name: "", source: { Kit: { pads: [
        { name: "kick", note: { note: "C", octave: 2, accidental: "Natural" } },
        { name: "rim", note: { note: "C", octave: 2, accidental: "Sharp" } },
        { name: "snare", note: { note: "D", octave: 2, accidental: "Natural" } },
        { name: "clap", note: { note: "D", octave: 2, accidental: "Sharp" } },
        { name: "tom", note: { note: "F", octave: 2, accidental: "Natural" } },
        { name: "chh", note: { note: "F", octave: 2, accidental: "Sharp" } },
        { name: "ohh", note: { note: "A", octave: 2, accidental: "Sharp" } },
      ] } }, effects: [] }, replacing, sourceClip.score)
      : undefined)) : undefined;

    const create: Choice[] = [
      {
        key: "synth", name: "OpenSynth",
        detail: [t("preset.builtin"), statusTag(deviceImpact?.status)].filter(Boolean).join(" · "),
        source: { kind: "synth" }, status: deviceImpact?.status, impact: deviceImpact,
        unavailableReason: deviceImpact?.status === "incompatible" || deviceImpact?.status === "bound" ? (deviceImpact.reason ?? undefined) : undefined,
      },
      {
        key: "kit", name: t("preset.drumkit"),
        detail: [t("clipEditor.synthKit"), statusTag(kitImpact?.status)].filter(Boolean).join(" · "),
        source: { kind: "kit" }, status: kitImpact?.status, impact: kitImpact,
        unavailableReason: kitImpact?.status === "incompatible" || kitImpact?.status === "bound" ? (kitImpact.reason ?? undefined) : undefined,
      },
    ];
    const inventory_stamp = catalog().inventory_stamp;
    for (const { name, vendor, format, id } of inventory_stamp == null ? [] : catalog().plugins) {
      create.push({
        key: format + ":" + id, name,
        detail: [pluginFormatLabel(format), vendor, t("clipEditor.initial"), id, statusTag(deviceImpact?.status)].filter(Boolean).join(" · "),
        source: { kind: "plugin", format, plugin_id: id, inventory_stamp: inventory_stamp! },
        status: deviceImpact?.status, impact: deviceImpact,
        unavailableReason: deviceImpact?.status === "incompatible" || deviceImpact?.status === "bound" ? (deviceImpact.reason ?? undefined) : undefined,
      });
    }
    for (const { name, program } of catalog().programs) {
      create.push({
        key: "sf:" + program, name: name || presetProgramLabel(program),
        detail: [t("clipEditor.soundfontProgram", { program }), statusTag(deviceImpact?.status)].filter(Boolean).join(" · "),
        source: { kind: "soundfont", program },
        status: deviceImpact?.status, impact: deviceImpact,
        unavailableReason: deviceImpact?.status === "incompatible" || deviceImpact?.status === "bound" ? (deviceImpact.reason ?? undefined) : undefined,
      });
    }

    const origin = project.name || path?.split(/[\\/]/).pop() || t("status.untitled");
    const presets = project.presets ?? [];
    const inspectedById = new Map(inspected?.presets.map(p => [p.id, p]) ?? []);
    const reuse: Choice[] = presets.map(p => {
      const server = inspectedById.get(p.id);
      const impact = replacing ? (server?.impact ?? localFallbackImpact(previous, p, replacing, sourceClip.score)) : undefined;
      const device = p.source.Device;
      const fx = server?.effect_count ?? (p.effects?.flatMap(output => output.chain).length ?? 0);
      const useCount = server?.use_count ?? (presetUseCounts().get(p.name) ?? 0);
      const type = p.source.Kit ? t("preset.drumkit") : device?.plugin || device?.file || device?.kind;
      const usesLabel = useCount > 0 ? t("clipEditor.presetUses", { n: useCount }) : t("clipEditor.presetUnused");
      const badge = statusTag(impact?.status);
      return {
        key: namespace + ":" + p.name,
        name: p.name,
        detail: [origin, type, replacing ? usesLabel : "", fx && t("clipEditor.effectCount", { n: fx }), badge].filter(Boolean).join(" · "),
        source: { kind: "reuse", preset_id: p.id },
        status: impact?.status,
        impact,
        unavailableReason: impact && (impact.status === "current" || impact.status === "incompatible" || impact.status === "bound")
          ? (impact.reason ?? undefined) : undefined,
        presetId: p.id,
        useCount,
      };
    });

    const external: Choice[] = [];
    for (const ext of externalCatalogs()) {
      for (const preset of ext.presets) {
        const missing = preset.missing_assets.length > 0;
        const extImpact = replacing ? (preset.kind === "kit" ? kitImpact : deviceImpact) : undefined;
        const reason = missing
          ? t("clipEditor.missingAssets", { files: preset.missing_assets.join(", ") })
          : extImpact?.status === "incompatible" || extImpact?.status === "bound" ? (extImpact.reason ?? undefined) : undefined;
        external.push({
          key: `ext:${ext.path}:${preset.name}`,
          name: preset.name,
          detail: [
            ext.project_name,
            preset.detail,
            preset.effect_count && t("clipEditor.effectCount", { n: preset.effect_count }),
            missing ? t("clipEditor.statusUnavailable") : statusTag(extImpact?.status),
          ].filter(Boolean).join(" · "),
          source: { kind: "external_project", path: ext.path, preset_name: preset.name },
          status: missing ? "incompatible" : extImpact?.status,
          impact: extImpact,
          unavailableReason: reason,
        });
      }
    }

    const sortGroup = (items: Choice[]) => items.sort((a, b) =>
      statusOrder(a.status) - statusOrder(b.status)
      || (rank.get(a.key) ?? Infinity) - (rank.get(b.key) ?? Infinity)
      || a.name.localeCompare(b.name)
      || a.key.localeCompare(b.key));

    const groups: { id: string; label: string; items: Choice[] }[] = replacing
      ? [
          { id: "project", label: t("clipEditor.thisProject"), items: sortGroup(reuse) },
          { id: "create", label: t("clipEditor.create"), items: sortGroup(create) },
        ]
      : [
          { id: "create", label: t("clipEditor.create"), items: sortGroup(create) },
          { id: "project", label: t("clipEditor.reuse"), items: sortGroup(reuse) },
        ];
    if (external.length > 0) {
      groups.push({ id: "external", label: t("clipEditor.anotherProject"), items: sortGroup(external) });
    }
    return groups;
  });

  const sections = createMemo(() => {
    const terms = query().toLocaleLowerCase().split(/\s+/).filter(Boolean);
    return choices().map(group => ({ ...group, items: group.items.filter(c => {
      const text = (c.name + " " + c.detail + " " + (c.unavailableReason ?? "")).toLocaleLowerCase();
      return terms.every(term => text.includes(term));
    }) })).filter(group => group.items.length);
  });
  const matches = createMemo(() => sections().flatMap(group => group.items));
  const indices = createMemo(() => new Map(matches().map((item, i) => [item.key, i])));
  const index = () => indices().get(selected() ?? "") ?? 0;

  async function commitReplacement(choice: Choice, padMap?: Record<string, string>) {
    if (!replacing || !previous) { setError(t("dsl.stale")); return; }
    setPending(true);
    setError("");
    try {
      const target = clipEditTarget(clip, placement, linked() ? "linked" : "occurrence");
      const change = choice.source.kind === "reuse" && !padMap
        ? { ...target, instrument_id: replacing.id, from_preset_id: previous.id, preset_id: choice.source.preset_id }
        : { ...target, instrument_id: replacing.id, from_preset_id: previous.id, source: choice.source, ...(padMap ? { pad_map: padMap } : {}) };
      const ok = await store.scopedEdit(revision, base => replacePreset(base, change));
      if (!mounted || !same()) return;
      const updated = locate(placement, clip);
      const parts = updated?.score.instruments;
      const part = parts?.find(p => p.name === replacing.name);
      if (!ok || !updated || parts?.length !== count || !part) {
        setError(t("dsl.stale"));
        return;
      }
      remember(choice.key);
      const pick = store.selectedClipPart();
      const stillSelected = samePart() || (pick?.placement === placement && pick.clip === updated.clip &&
        pick.part === part.id && pick.name === part.name);
      const restore = active() && stillSelected &&
        (root.contains(document.activeElement) || document.activeElement === document.body);
      if (stillSelected) {
        store.setSelectedClipPart({ clip: updated.clip, placement, part: part.id,
          name: part.name, output: pick?.output });
      }
      props.close();
      if (restore) props.added();
    } catch (cause) {
      handleError(cause);
    } finally { if (mounted) setPending(false); }
  }

  function handleError(cause: unknown) {
    if (!mounted || !current()) return;
    const refusal = cause as { code?: string; message?: string };
    if (refusal?.code === "clip.instrument_source_stale") {
      setError(t("clipEditor.inventoryChanged"));
      void refreshCatalog().catch(err => { if (mounted && current()) setError(String(err)); });
    } else {
      switch (refusal?.code) {
        case "clip.playback": setError(replacing ? t("clipEditor.presetPlayback") : refusal.message ?? String(cause)); break;
        case "clip.preset_bound": setError(t("clipEditor.presetBound")); break;
        case "clip.preset_incompatible": setError(refusal.message || t("clipEditor.presetIncompatible")); break;
        case "clip.preset_in_use": setError(t("clipEditor.presetInUse")); break;
        case "clip.stale":
        case "clip.target": setError(t("dsl.stale")); break;
        case "clip.instrument": setError(t("clipEditor.missingSource")); break;
        default: setError(refusal?.message ?? String(cause));
      }
    }
    if (mounted && current()) input?.focus({ preventScroll: true });
  }

  async function choose(choice: Choice) {
    if (terminalEditing() || store.documentDecisionActive() || !mounted || pending() || !active()) return;
    if (!current() || store.clipEditBlocked()) { props.close(); return; }
    if (choice.unavailableReason) {
      setError(choice.unavailableReason);
      return;
    }
    if (replacing) {
      if (choice.status === "needs_mapping" && choice.impact && choice.impact.mismatched_pads.length > 0) {
        const initial: Record<string, string> = {};
        const targets = choice.impact.target_pads;
        for (const mismatch of choice.impact.mismatched_pads) {
          initial[mismatch.pad] = targets.includes(mismatch.pad) ? mismatch.pad : (targets[0] ?? "");
        }
        setError("");
        setMappingChoice({ choice, impact: choice.impact, padMap: initial });
        return;
      }
      await commitReplacement(choice);
      return;
    }
    setPending(true);
    setError("");
    try {
      const target = clipEditTarget(clip, placement, linked() ? "linked" : "occurrence");
      const ok = await store.scopedEdit(revision, base => addInstrument(base, target, choice.source));
      if (!mounted || !same()) return;
      const updated = locate(placement, clip);
      const parts = updated?.score.instruments;
      if (!ok || !updated || parts?.length !== count + 1) {
        setError(t("dsl.stale"));
        return;
      }
      const part = parts[count];
      remember(choice.key);
      store.setSelectedClipPart({ clip: updated.clip, placement, part: part.id, name: part.name });
      props.close();
      props.added();
    } catch (cause) {
      handleError(cause);
    } finally { if (mounted) setPending(false); }
  }

  async function runManage(action: Parameters<typeof managePreset>[1]) {
    if (pending() || !current() || store.clipEditBlocked()) return;
    setPending(true);
    setError("");
    try {
      const ok = await store.scopedEdit(revision, base => managePreset(base, action));
      if (!ok && mounted) setError(t("dsl.stale"));
    } catch (cause) {
      handleError(cause);
    } finally { if (mounted) setPending(false); }
  }

  function presetContextMenu(choice: Choice) {
    return useContextMenuTrigger(() => {
      if (choice.presetId == null || pending()) return;
      const presetId = choice.presetId;
      const inUse = (choice.useCount ?? 0) > 0;
      return {
        ariaLabel: choice.name,
        available: () => !pending() && current(),
        items: (): ContextMenuItem[] => [
          { label: t("clipEditor.renamePreset"), onSelect: () => { setRenameTarget({ id: presetId, name: choice.name }); } },
          { label: t("clipEditor.duplicatePreset"), onSelect: () => void runManage({ kind: "duplicate", preset_id: presetId }) },
          { type: "separator" },
          {
            label: t("clipEditor.deletePreset"),
            danger: true,
            disabled: inUse,
            onSelect: () => void runManage({ kind: "delete", preset_id: presetId }),
          },
        ],
      };
    });
  }

  function keydown(event: KeyboardEvent) {
    if (event.isComposing || event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey ||
      event.shiftKey || (event.key === "Enter" && event.repeat) || pending() || !matches().length) return;
    const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
    if (step) select(matches()[(index() + step + matches().length) % matches().length].key);
    else if (event.key === "PageDown" || event.key === "PageUp") {
      select(sections()[event.key === "PageUp" ? 0 : sections().length - 1].items[0].key);
    } else if (event.key === "Enter") void choose(matches()[index()]);
    else return;
    event.preventDefault();
    event.stopPropagation();
    document.getElementById(id + "-" + index())?.scrollIntoView?.({ block: "nearest" });
  }

  return <Portal>
    <div class="ce-backdrop" onPointerDown={e => {
      if (active() && !pending() && !renameTarget() && e.target === e.currentTarget) { e.preventDefault(); props.close(); }
    }}>
      <div class="ce-dialog" ref={root} role="dialog" aria-modal="true" aria-label={title()} tabIndex={-1}
        aria-busy={pending()}>
        <Show when={!mappingChoice()} fallback={(() => {
          const currentMap = () => mappingChoice()!;
          return <div class="ce-pad-map">
            <header>
              <strong>{t("clipEditor.mapPads")} · {currentMap().choice.name}</strong>
              <button type="button" disabled={pending()} aria-label={t("preferences.close")} onClick={props.close}>×</button>
            </header>
            <p>{t("clipEditor.mapPadsSummary", { n: currentMap().impact.affected_notes, target: currentMap().choice.name })}</p>
            <div class="ce-pad-map-rows">
              <For each={currentMap().impact.mismatched_pads}>{mismatch =>
                <label>
                  <span>{mismatch.pad}{mismatch.note_count > 0 ? ` (${mismatch.note_count})` : ""}</span>
                  <select aria-label={mismatch.pad} disabled={pending()}
                    value={currentMap().padMap[mismatch.pad] ?? ""}
                    onChange={e => setMappingChoice(prev => prev && {
                      ...prev,
                      padMap: { ...prev.padMap, [mismatch.pad]: e.currentTarget.value },
                    })}>
                    <For each={currentMap().impact.target_pads}>{pad =>
                      <option value={pad}>{pad}</option>
                    }</For>
                  </select>
                </label>
              }</For>
            </div>
            <Show when={error()}><p role="alert">{error()}</p></Show>
            <footer>
              <button type="button" disabled={pending()} onClick={() => { setMappingChoice(undefined); setError(""); }}>
                {t("clipEditor.back")}
              </button>
              <button type="button" disabled={pending()} onClick={() => void commitReplacement(currentMap().choice, currentMap().padMap)}>
                {t("clipEditor.applyReplacement")}
              </button>
            </footer>
          </div>;
        })()}>
          <header>
            <input ref={input} type="search" role="combobox" aria-label={t("clipEditor.instrumentPreset")} placeholder={t("plugin.searchPlaceholder")}
              aria-expanded="true" aria-controls={id} aria-activedescendant={matches().length ? id + "-" + index() : undefined}
              value={query()} readOnly={pending() || store.documentLoadPending} onInput={e => { setQuery(e.currentTarget.value); select(undefined); }} onKeyDown={keydown} />
            <button type="button" disabled={pending()} aria-label={t("preferences.close")} onClick={props.close}>×</button>
          </header>
          <Show when={catalog().plugin_inventory === "unavailable" || catalog().plugin_inventory === "incomplete"}>
            <p role="status">{t(catalog().plugin_inventory === "incomplete"
              ? "clipEditor.inventoryIncomplete" : "clipEditor.inventoryUnavailable")}</p>
          </Show>
          <Show when={replacing}>{part =>
            <p>{title()} · {part().name} · {part().preset}<br />{t("clipEditor.presetKeeps")}</p>
          }</Show>
          <div class="ce-external-bar">
            <Show when={siblingProjects().length > 0}>
              <select aria-label={t("clipEditor.anotherProject")} disabled={pending() || loadingExternal()}
                value="" onChange={e => {
                  const chosen = e.currentTarget.value;
                  e.currentTarget.value = "";
                  if (chosen) void loadExternalProject(chosen);
                }}>
                <option value="">{t("clipEditor.anotherProject")}</option>
                <For each={siblingProjects()}>{entry =>
                  <option value={entry.path}>{entry.name}</option>
                }</For>
              </select>
            </Show>
            <button type="button" disabled={pending() || loadingExternal()} onClick={() => void browseExternalProject()}>
              {loadingExternal() ? t("synth.ui.loading") : t("clipEditor.browseProject")}
            </button>
          </div>
          <div class="ce-results" id={id} role="listbox" aria-label={t("clipEditor.instrumentPreset")}>
            <For each={sections()} fallback={<p>{t(replacing && !query().trim() ? "clipEditor.noAlternatives" : "sample.noResults")}</p>}>{group =>
              <section role="group" aria-label={group.label}>
                <h4>{group.label}</h4>
                <div>
                  <For each={group.items}>{choice => {
                    const position = () => indices().get(choice.key);
                    const menu = choice.presetId != null ? presetContextMenu(choice) : {};
                    return <button type="button" role="option" tabIndex={-1} disabled={pending()} id={id + "-" + position()}
                      aria-selected={position() === index()} aria-disabled={choice.unavailableReason ? "true" : undefined}
                      data-status={choice.status}
                      title={[choice.name, choice.detail, choice.unavailableReason].filter(Boolean).join("\n")}
                      {...menu}
                      onClick={() => { select(choice.key); void choose(choice); }}>
                      <strong>{choice.name}</strong><small>{choice.detail}</small>
                    </button>;
                  }}</For>
                </div>
              </section>
            }</For>
          </div>
          <Show when={error()}><p role="alert">{error()}</p></Show>
          <footer>
            <span>{sourceClip.label}</span>
            <Show when={placement !== null && uses > 1} fallback={<span>{t(sourceClip.shared ? "clipEditor.shared" : "clipEditor.single")}</span>}>
              <label><input type="checkbox" checked={linked()} disabled={pending()} onChange={e => setLinked(e.currentTarget.checked)} />
                {t(replacing ? "clipEditor.linked" : "clipEditor.linkedAdd", { n: uses })}</label>
              <Show when={!linked()}><span>{t("clipEditor.single")}</span></Show>
            </Show>
            <span>{t("palette.hint")}</span>
          </footer>
        </Show>
      </div>
    </div>
    <Show when={renameTarget()}>{target =>
      <TextPromptDialog
        title={t("clipEditor.renamePreset")}
        initial={target().name}
        onCancel={() => setRenameTarget(null)}
        onConfirm={next => {
          setRenameTarget(null);
          void runManage({ kind: "rename", preset_id: target().id, name: next });
        }}
      />
    }</Show>
  </Portal>;
}
