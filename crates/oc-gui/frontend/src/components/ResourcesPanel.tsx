import { type JSX, createEffect, createMemo, createResource, createSignal, createUniqueId, For, Match, on, onCleanup, Show, Switch } from "solid-js";
import { Portal } from "solid-js/web";
import { pluginFormatLabel } from "../devices/labels";
import { instrumentSources, localSampleSearch, sampleMarketProviders, type ClipCreateSource, type InstrumentSource } from "../stores/api";
import { editorShortcutTarget } from "../stores/commands";
import { isSecondaryClick } from "../stores/gesture";
import { commandAriaKeyShortcuts, commandBindingLabel } from "../stores/keymap";
import { sampleCredentialsChanged } from "../stores/sampleCredentials";
import {
  captureResourceDocument, closeNewClip, createResourceClip, defaultResourceTarget, dragResource, endResourceDrag, importResourceSample,
  initializeResources, newClipRequest, openNewClip, openProviderSearch, openResourceClip, placeResource, recentResourceSamples,
  resourceDrag, resourcesBlocked,
  type ClipResource,
} from "../stores/clipResources";
import { i18n } from "../stores/i18n";
import { builtinInstrumentLabel, presetSourceLabel } from "../stores/presetNames";
import { panelStore } from "../stores/panels";
import { preferencesUi } from "../stores/preferencesUi";
import { store } from "../stores/project";
import { authoredPresetsToDefs } from "../utils/authoredAdapters";
import { isDrumKitPreset } from "../utils/drumkit";
import { clipInk } from "../utils/clipRows";
import type { Level, Score } from "../utils/clipMusic";
import { formatClipSeconds } from "../utils/waveform";
import { createRowWindow } from "./createRowWindow";
import { ClipKindIcon, type ClipKind } from "./ClipKindIcon";
import { useContextMenuTrigger, type ContextMenuItem } from "./ContextMenu";
import { useDialogFocus } from "./dialogFocus";
import { useTopmostEscape } from "./modalEscape";
import { useTooltip, type TooltipContent, type TooltipRow } from "./Tooltip";
import "./ResourcesPanel.css";

const t = i18n.t;
const categories = ["clips", "presets", "samples", "providers"] as const;
type Category = typeof categories[number];
const categoryKey = { clips: "resources.clips", presets: "panel.presets", samples: "panel.samples", providers: "resources.providers" } as const;
const kindKey = { notes: "resources.instrument", sample: "resources.sample", automation: "resources.automation" } as const;
const resourceTooltip = { delay: 175 };

function matches(query: string, ...terms: string[]) {
  const text = terms.join(" ").toLocaleLowerCase(i18n.locale());
  return query.trim().toLocaleLowerCase(i18n.locale()).split(/\s+/).every(word => text.includes(word));
}

function useLocalSamples(query: () => string) {
  const text = () => query().trim();
  const [term, setTerm] = createSignal(text());
  const [managing, setManaging] = createSignal(false);
  createEffect(() => {
    const value = text();
    const timer = setTimeout(() => setTerm(value), 140);
    onCleanup(() => clearTimeout(timer));
  });
  const browseQuery = createMemo(() => {
    const value = term();
    return { value, recentPaths: value ? undefined : recentResourceSamples() };
  });
  const [samples, { refetch }] = createResource(browseQuery, async ({ value, recentPaths }) => {
    try {
      const result = await localSampleSearch({ query: value }, { browse: true, recentPaths });
      return { ...result, query: value };
    } catch (error) { return { query: value, items: [], error: String(error) }; }
  });
  createEffect(() => {
    if (managing() && !preferencesUi.open()) {
      setManaging(false);
      void refetch();
    }
  });
  const result = () => samples()?.query === text() ? samples() : undefined;
  return {
    items: createMemo(() => {
      const rank = new Map(recentResourceSamples().map((path, i) => [path, i]));
      return [...(result()?.items ?? [])].sort((a, b) =>
        (rank.get(a.path) ?? Infinity) - (rank.get(b.path) ?? Infinity) || a.name.localeCompare(b.name));
    }),
    status: () => {
      if (term() !== text() || samples.loading) return t("sample.local.searching");
      const current = result();
      if (current && "error" in current && current.error)
        return t("sample.local.failed", { message: current.error });
      if (current && "folders" in current && current.folders === 0) return t("sample.local.noFolders");
      return t(text() ? "sample.local.none" : "resources.emptySoundFolders");
    },
    truncated: () => {
      const current = result();
      return current && "truncated" in current && current.truncated;
    },
    manage(from: HTMLElement) {
      preferencesUi.openOn("folders", undefined, from);
      setManaging(true);
    },
  };
}

function ResourceDetails(props: { kind: ClipKind; label: string; detail: string }) {
  return <>
    <ClipKindIcon kind={props.kind} size={16} />
    <span class="resource-list-labels">
      <span>{props.label}</span><small>{props.detail}</small>
    </span>
  </>;
}

type ResourceKey = number | string;
type ResourceSelection = { selected: () => ResourceKey | undefined; select: (key: ResourceKey) => void };
type PreviewAction = ReturnType<typeof store.localSampleAction>;
type ResourcePreview = { action: () => PreviewAction; toggle: () => void; stop: () => void };

function previewActions(
  preview: ResourcePreview,
  label: "sample.preview" | "menu.clip.preview",
  current: () => boolean,
  hint?: string,
): ContextMenuItem[] {
  const action = preview.action();
  const items: ContextMenuItem[] = [{
    label: t(action === "pause" ? "tooltip.previewPause" : action === "resume" ? "tooltip.previewResume" : label),
    hint: action ? undefined : hint,
    onSelect: () => { if (current() && preview.action() === action) preview.toggle(); },
  }];
  if (action) items.push({
    label: t("resources.stopPreview"),
    // A queued pause or resume can settle while this same preview still owns playback.
    onSelect: () => { if (current() && preview.action() !== null) preview.stop(); },
  });
  return items;
}

function clipTooltip(item: Extract<ClipResource, { kind: "clip" }>, kind: Exclude<ClipKind, "provider">): TooltipContent {
  const definition = store.authoredClipDefinitions().get(item.clipId);
  const use = store.preferredClipUse(item.clipId);
  const content = definition ?? use?.item;
  const duration = item.duration ?? use?.item.sourceLength;
  const rows: TooltipRow[] = [];
  if (duration != null && Number.isFinite(duration)) {
    rows.push({ label: t("clip.info.duration"), value: t(duration === 1 ? "resources.quarterNote" : "resources.quarterNotes", {
      count: duration.toLocaleString(i18n.locale(), { maximumFractionDigits: 3 }),
    }) });
  }
  if (use) rows.push({ label: t("clip.info.track"), value: use.row.name });
  if (kind === "notes") {
    const parts = (content?.data as Score | undefined)?.instruments ?? [];
    for (const part of parts.slice(0, 3)) {
      rows.push({ label: part.name || t("clip.info.instrument"), value: part.preset || t("tooltip.noSound") });
    }
    if (parts.length > 3) rows.push({ value: t("change.more", { count: parts.length - 3 }) });
  }
  const file = definition?.file ?? use?.item.file;
  if (file) rows.push({ label: t("clip.info.file"), value: file });
  const target = content?.target;
  if (target) {
    const name = t("mixer.master");
    const value = target === "master.vol" ? t("resources.busLevel", { name })
      : target === "master.pan" ? t("mixer.panLabel", { name }) : target;
    rows.push({ label: t("resources.target"), value });
  }
  return { title: item.label, subtitle: t(kindKey[kind]), rows };
}

function ResourceRow(props: {
  item: ClipResource; kind: Exclude<ClipKind, "provider">; detail: string; selection: ResourceSelection;
  draggable?: boolean; action?: JSX.Element;
  previewSample?: ResourcePreview;
  tooltip?: () => TooltipContent;
}) {
  const key = () => props.item.kind === "clip" ? props.item.clipId : props.item.path;
  const openClip = () => {
    const item = props.item;
    if (item.kind === "clip") {
      props.selection.select(item.clipId);
      openResourceClip(item.clipId);
    }
  };
  const ink = createMemo(() => {
    const item = props.item;
    if (item.kind !== "clip") return;
    return clipInk(store.preferredClipUse(item.clipId), store.authoredClipDefinitions().get(item.clipId)?.color);
  });
  const { onKeyDown: menuKeyDown, ...menuTrigger } = useContextMenuTrigger(() => {
    if (resourcesBlocked()) return;
    const documentCurrent = captureResourceDocument();
    const item = props.item;
    const clipId = item.kind === "clip" ? item.clipId : undefined;
    const placementUse = clipId === undefined ? undefined : store.preferredClipUse(clipId);
    const placement = placementUse?.item.id;
    const previewClip = clipId === undefined ? undefined : store.clipPreviewTarget(clipId);
    const available = () => documentCurrent() && !resourcesBlocked();
    const canPlace = () => item.kind === "sample" || (props.draggable !== false && store.authoredClipDefinitions().has(item.clipId));
    return {
      ariaLabel: item.label, available,
      items: (opener: HTMLElement): ContextMenuItem[] => {
        const current = () => available() && opener.isConnected && !opener.closest("[hidden]");
        const previewFocus = () => opener.closest<HTMLElement>(".clip-resources")?.focus({ preventScroll: true });
        const items: ContextMenuItem[] = [];
        if (clipId !== undefined) {
          items.push({ label: t("clipEditor.open"), onSelect: () => { if (current()) openClip(); } });
          if (placement !== undefined) items.push({
            label: t("resources.showInTimeline"), onSelect: () => {
              if (current() && store.selectPlacement(placement)) {
                window.dispatchEvent(new CustomEvent("oc:reveal-placement", { detail: { id: placement } }));
              }
            },
          });
        }
        if (previewClip) {
          const { target, start, label } = previewClip;
          items.push(...previewActions({
            action: () => store.authoredPreviewAction(target),
            toggle: () => {
              previewFocus();
              void store.previewAuthored(target, start, label);
            },
            stop: () => void store.stopAudition(),
          }, "menu.clip.preview", current, t("resources.previewTargetHint", { target: label })));
        }
        if (props.previewSample) {
          const sample = props.previewSample;
          items.push(...previewActions({ ...sample, toggle: () => { previewFocus(); sample.toggle(); } }, "sample.preview", current));
        }
        if (canPlace()) items.push({ label: t("resources.placeAtPlayhead"), onSelect: () => {
          if (current() && canPlace()) void placeResource(item, defaultResourceTarget());
        } });
        if (item.kind === "sample") items.push({ label: t("browse.copyPath"), onSelect: async () => {
          if (!current()) return;
          try { await navigator.clipboard.writeText(item.path); }
          catch (error) { if (current()) store.setError(String(error)); }
        } });
        return items;
      },
    };
  });
  const tooltip = useTooltip(() => {
    const item = props.item;
    return item.kind === "clip" ? clipTooltip(item, props.kind) : props.tooltip?.();
  }, resourceTooltip);
  const row = <button type="button" class="resource-list-row" disabled={resourcesBlocked()}
    {...menuTrigger} aria-haspopup="menu"
    {...tooltip}
    style={{ "--resource-ink": ink() }}
    aria-label={props.item.label + ", " + props.detail} aria-pressed={props.selection.selected() === key()}
    aria-keyshortcuts={props.item.kind === "clip" ? "Enter Shift+F10" : "Shift+F10"}
    draggable={props.draggable !== false && !resourcesBlocked()}
    onDragStart={event => props.draggable === false ? event.preventDefault() : dragResource(event, props.item)}
    onDragEnd={endResourceDrag}
    onClick={event => { if (!isSecondaryClick(event)) props.selection.select(key()); }}
    onDblClick={event => { if (!isSecondaryClick(event)) openClip(); }}
    onKeyDown={event => {
      menuKeyDown(event);
      if (event.defaultPrevented || event.key !== "Enter" || props.item.kind !== "clip") return;
      event.preventDefault();
      if (!event.repeat) openClip();
    }}>
    <ResourceDetails kind={props.kind} label={props.item.label} detail={props.detail} />
  </button>;
  return "action" in props ? <div class="resource-with-action">{row}{props.action}</div> : row;
}

function ClipResources(props: { query: string; selection: ResourceSelection }) {
  let list!: HTMLDivElement;
  let probe!: HTMLDivElement;
  const [focusedId, setFocusedId] = createSignal<number>();
  const clips = createMemo(() => {
    const rank = new Map(store.recentClipUses().map((use, i) => [use.clipId, i]));
    const query = props.query.trim();
    const rows = [...store.authoredClipDefinitions().values()];
    return (query ? rows.filter(clip => matches(query, clip.name, t(kindKey[clip.kind]))) : rows)
      .sort((a, b) => (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity) || a.name.localeCompare(b.name));
  });
  const { indices, visible, scrollTo, setScrollTop } = createRowWindow(clips, positions => {
    const id = focusedId(), drag = resourceDrag(), all = store.authoredClipDefinitions();
    const active = id === undefined ? undefined : all.get(id);
    const held = drag?.kind === "clip" ? all.get(drag.clipId) : undefined;
    const index = active && positions.get(active);
    // Tab and Shift+Tab need the logical neighbors even after a wheel jump.
    return index === undefined ? [held] : [held, clips()[index - 1], active, clips()[index + 1]];
  }, () => list, () => probe, 36);
  createEffect(on([() => props.query, () => store.documentIdentity().generation], () => scrollTo(0), { defer: true }));
  return <div class="resource-clip-list" ref={list} onScroll={e => setScrollTop(e.currentTarget.scrollTop)}
    onFocusOut={event => {
      if (event.relatedTarget instanceof Node && list.contains(event.relatedTarget)) return;
      setFocusedId(undefined);
    }}>
    <div class="resource-clip-probe" ref={probe} aria-hidden="true" />
    <Show when={clips().length} fallback={<p role="status">{t("resources.noClips")}</p>}>
      <div class="resource-clip-rows" style={{ "--row-count": clips().length }}>
        <For each={visible()}>{clip =>
          <div class="resource-clip-row" style={{ "--row-index": indices().get(clip) }}
            onFocusIn={() => setFocusedId(clip.id)}>
            <ResourceRow item={{ kind: "clip", clipId: clip.id, label: clip.name, duration: clip.duration }}
              selection={props.selection} kind={clip.kind} detail={t(kindKey[clip.kind])} />
          </div>
        }</For>
      </div>
    </Show>
  </div>;
}

function PresetResources(props: { query: string; selection: ResourceSelection }) {
  const presets = createMemo(() => {
    const all = authoredPresetsToDefs(store.authored());
    return all
      .filter(p => matches(props.query, p.name, p.plugin ?? "", p.source ?? ""))
      .sort((a, b) => a.name.localeCompare(b.name));
  });
  function openPreset(name: string, isKit: boolean) {
    store.focusPresetInEditor(name);
    panelStore.openBottom(isKit ? "drumpads" : "presets");
  }
  return <Show when={presets().length} fallback={<p role="status">{t("clipEditor.noPresets")}</p>}>
    <For each={presets()}>{preset => {
      const isKit = () => isDrumKitPreset(preset);
      const key = `preset:${preset.name}`;
      const detail = () => [preset.plugin ?? preset.source ?? "", preset.effects.length ? `${preset.effects.length} FX` : ""].filter(Boolean).join(" · ");
      const tooltip = useTooltip(() => {
        const rows: TooltipRow[] = [];
        const source = presetSourceLabel(preset.source);
        const plugin = preset.plugin && (builtinInstrumentLabel(preset.plugin) ?? preset.plugin);
        if (plugin) rows.push({ label: t("tooltip.plugin"), value: plugin });
        if (source) rows.push({ label: t("tooltip.source"), value: source });
        if (preset.program != null) rows.push({ label: t("clip.info.program"), value: String(preset.program), mono: true });
        if (preset.file) rows.push({ label: t("clip.info.file"), value: preset.file });
        if (preset.effects.length) rows.push({ label: t("clip.info.effects"), value: String(preset.effects.length), mono: true });
        return { title: preset.name, subtitle: t("tooltip.preset"), rows };
      }, resourceTooltip);
      return <button type="button" class="resource-list-row"
        {...tooltip}
        aria-pressed={props.selection.selected() === key}
        onClick={() => props.selection.select(key)}
        onDblClick={() => openPreset(preset.name, isKit())}
        onKeyDown={e => { if (e.key === "Enter") { e.preventDefault(); openPreset(preset.name, isKit()); } }}>
        <ResourceDetails kind="notes" label={preset.name} detail={detail()} />
      </button>;
    }}</For>
  </Show>;
}

function SampleResources(props: { query: string; selection: ResourceSelection; visible: boolean }) {
  const samples = useLocalSamples(() => props.query);
  const previewOwner = createUniqueId();
  let playing: string | undefined;
  const stopPreview = () => {
    if (playing) void store.stopLocalSample(previewOwner, playing);
    playing = undefined;
  };
  createEffect(on(() => props.visible, visible => { if (!visible) stopPreview(); }));
  onCleanup(stopPreview);
  const catalogue = createMemo(() => {
    const entries = new Map<number, { id: number; name: string; duration?: number; shared: boolean; file?: string }>();
    for (const clip of store.authoredClipDefinitions().values()) {
      if (clip.kind === "sample") entries.set(clip.id, { ...clip, shared: true });
    }
    for (const row of store.authoredRows()) for (const clip of row.placements) {
      if (clip.kind === "sample" && !entries.get(clip.clipId)?.file) {
        entries.set(clip.clipId, { id: clip.clipId, name: clip.clipName, duration: clip.sourceLength,
          shared: clip.shared, file: clip.file });
      }
    }
    return [...entries.values()].sort((a, b) => a.name.localeCompare(b.name));
  });
  const projectSamples = createMemo(() => {
    const rank = new Map(store.recentClipUses().map((entry, i) => [entry.clipId, i]));
    return catalogue().filter(clip => matches(props.query, clip.name, clip.file ?? ""))
      .sort((a, b) => (rank.get(a.id) ?? Infinity) - (rank.get(b.id) ?? Infinity));
  });
  return <>
    <Show when={projectSamples().length}>
      <section aria-label={t("resources.projectSamples")}>
        <h3 class="resource-sample-heading">{t("resources.projectSamples")}</h3>
        <For each={projectSamples()}>{clip => <ResourceRow
          item={{ kind: "clip", clipId: clip.id, label: clip.name, duration: clip.duration }} kind="sample"
          detail={clip.file ?? t("resources.sample")} draggable={clip.shared}
          selection={props.selection} />}</For>
      </section>
    </Show>
    <section aria-label={t("folders.sounds")}>
      <div class="resource-sample-header">
        <h3 class="resource-sample-heading">{t("folders.sounds")}</h3>
        <button type="button" class="toolbar-btn text-btn" onClick={event => samples.manage(event.currentTarget)}>
          {t("resources.manageSoundFolders")}
        </button>
      </div>
      <Show when={samples.items().length} fallback={<p role="status">{samples.status()}</p>}>
        <For each={samples.items()}>{sample => {
          const item = { kind: "sample", path: sample.path, label: sample.name } as const;
          return <ResourceRow item={item} kind="sample" detail={[sample.format, sample.relative].join(" · ")}
            selection={props.selection}
            tooltip={() => {
              const rows: TooltipRow[] = [
                { label: t("clip.info.file"), value: sample.path },
                { label: t("resources.format"), value: sample.format },
              ];
              const duration = sample.duration_seconds;
              if (duration != null && Number.isFinite(duration)) {
                rows.push({ label: t("clip.info.duration"), value: formatClipSeconds(duration), mono: true });
              }
              return { title: sample.name, subtitle: t("resources.sample"), rows };
            }}
            previewSample={{
              action: () => store.localSampleAction(previewOwner, sample.path),
              toggle: () => {
                playing = sample.path;
                const current = captureResourceDocument();
                void store.previewLocalSample(previewOwner, sample.path, sample.name, error => {
                  if (current() && playing === sample.path)
                    store.setError(t("sample.previewFailed", { message: String(error) }));
                });
              },
              stop: stopPreview,
            }}
            action={<Show when={props.selection.selected() === sample.path}>
              <button type="button" class="toolbar-btn text-btn" disabled={resourcesBlocked()}
                aria-label={t("sample.add")} onClick={() => void placeResource(item, defaultResourceTarget())}>
                {t("sample.addShort")}
              </button>
            </Show>} />;
        }}</For>
        <Show when={samples.truncated()}>
          <p role="status">{t("sample.local.truncated", { count: String(samples.items().length) })}</p>
        </Show>
      </Show>
    </section>
  </>;
}

function ProviderResources(props: { query: string }) {
  // Credentials change availability, so a new key refreshes the cached list.
  const [providers] = createResource(sampleCredentialsChanged, async () => {
    try { return { items: await sampleMarketProviders() }; }
    catch (error) { return { items: [], error: String(error) }; }
  });
  const matching = () => (providers()?.items ?? []).filter(provider => matches(props.query, provider.label, provider.license));
  const status = () => providers.loading ? "…" : providers()?.error
    ? t("resources.loadFailed", { message: providers()!.error! }) : t("resources.noProviders");
  return <Show when={matching().length} fallback={<p role="status">{status()}</p>}>
    <For each={matching()}>{provider => {
      // A searchable market opens its search; a missing key opens the source
      // settings; a market the app cannot search stays listed but inert.
      const searchable = () => provider.available && provider.search;
      const configurable = () => !searchable() && provider.requires_key;
      const command = () => searchable() ? "search" : configurable() ? "settings" : undefined;
      const detail = () => searchable() ? provider.license : provider.requires_key
        ? t("sample.source.needsKey", { provider: provider.label })
        : t("sample.source.unavailable", { provider: provider.label });
      const tooltip = useTooltip(() => {
        const rows: TooltipRow[] = [];
        if (provider.license) rows.push({ label: t("resources.license"), value: provider.license });
        if (!searchable()) rows.push({ label: t("tooltip.state"), value: detail() });
        if (command()) rows.push({ value: t(searchable() ? "resources.searchProvider" : "resources.configureProvider") });
        return { title: provider.label, subtitle: t("resources.provider"), rows };
      }, resourceTooltip);
      const activate = (action: ReturnType<typeof command>, opener: HTMLElement) => {
        if (action === "search") openProviderSearch(provider.id, opener);
        else if (action === "settings") preferencesUi.openOn("sources", undefined, opener);
      };
      const menuTrigger = useContextMenuTrigger(() => {
        const action = command();
        if (!action || providers.loading || resourcesBlocked()) return;
        const credentials = sampleCredentialsChanged();
        const available = () => !resourcesBlocked() && !providers.loading && sampleCredentialsChanged() === credentials
          && matching().includes(provider) && command() === action;
        return {
          ariaLabel: provider.label, available,
          items: (opener: HTMLElement) => [{
            label: t(action === "search" ? "resources.searchProvider" : "resources.configureProvider"),
            onSelect: () => {
              if (available() && opener.isConnected && !opener.closest("[hidden]")) activate(action, opener);
            },
          }],
        };
      });
      return <button type="button" class="resource-list-row resource-provider" data-provider={provider.id}
        {...menuTrigger} aria-haspopup={searchable() || configurable() ? "menu" : undefined}
        {...tooltip}
        aria-keyshortcuts={searchable() || configurable() ? "Shift+F10" : undefined}
        data-state={searchable() ? "ready" : configurable() ? "needs-setup" : "unavailable"}
        disabled={!searchable() && !configurable()} draggable={false}
        aria-label={provider.label + ", " + detail()}
        onClick={event => { if (!isSecondaryClick(event)) activate(command(), event.currentTarget); }}>
        <ResourceDetails kind="provider" label={provider.label} detail={detail()} />
      </button>;
    }}</For>
  </Show>;
}

export function ResourcesToggle() {
  const command = "view.togglePianoRoll";
  const hasShortcut = () => editorShortcutTarget() === "resources";
  const shortcut = () => hasShortcut() ? commandBindingLabel(command) : undefined;
  const tooltip = useTooltip(() => {
    const key = shortcut();
    return key ? t("resources.titleShortcut", { key }) : t("resources.title");
  }, resourceTooltip);
  return <button type="button" class="toolbar-btn text-btn" aria-expanded={panelStore.resourcesOpen()}
    aria-controls="resources-panel" aria-keyshortcuts={hasShortcut() ? commandAriaKeyShortcuts(command) : undefined}
    aria-label={t("resources.title")}
    {...tooltip}
    classList={{ active: panelStore.resourcesOpen() }}
    onClick={panelStore.toggleResources}>
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.3"
      stroke-linejoin="round" stroke-linecap="round" aria-hidden="true">
      <rect x="1.5" y="2" width="13" height="12" rx="1.5" />
      <path d="M6 2v12M3.5 5h.5m-.5 3h.5m-.5 3h.5" />
    </svg>
    <span class="toolbar-btn-label">{t("resources.title")}</span>
  </button>;
}

export function ResourcesDock() {
  createEffect(on(() => store.documentIdentity().generation, initializeResources));
  return <>
    <Show when={panelStore.resourcesOpen() && store.authored()}><ResourcesPanel /></Show>
    <Show when={newClipRequest()} keyed>{request => <NewClipDialog request={request} />}</Show>
  </>;
}

function ResourcesPanel() {
  const [category, setCategory] = createSignal<Category>("clips");
  // A visited category stays mounted while hidden, so switching back never
  // repeats the folder or provider queries.
  const [visited, setVisited] = createSignal<ReadonlySet<Category>>(new Set(["clips"]));
  const [queries, setQueries] = createSignal({ clips: "", presets: "", samples: "", providers: "" });
  const query = () => queries()[category()];
  const [picked, setPicked] = createSignal<{ generation: number; key: ResourceKey }>();
  const selection: ResourceSelection = {
    selected: () => {
      const current = picked();
      return current?.generation === store.documentIdentity().generation ? current.key : undefined;
    },
    select: key => setPicked({ generation: store.documentIdentity().generation, key }),
  };
  function show(next: Category) {
    setCategory(next);
    if (!visited().has(next)) setVisited(new Set([...visited(), next]));
  }
  onCleanup(endResourceDrag);
  return <aside class="clip-resources" id="resources-panel" tabIndex={-1} aria-label={t("resources.title")}>
    <div class="resources-controls">
      <input type="search" value={query()} aria-label={t("resources.search")} placeholder={t("resources.search")}
        onInput={event => setQueries({ ...queries(), [category()]: event.currentTarget.value })} />
      <button type="button" class="resources-new" disabled={resourcesBlocked()} aria-label={t("resources.newClip")}
        {...useTooltip(() => t("resources.newClip"), resourceTooltip)} onClick={() => openNewClip()}>
        <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true" fill="none" stroke="currentColor"
          stroke-width="1.6" stroke-linecap="round"><path d="M8 3v10M3 8h10" /></svg>
      </button>
    </div>
    <div class="resources-categories" role="group" aria-label={t("resources.title")}>
      <For each={categories}>{item => <button type="button" aria-pressed={category() === item}
        onClick={() => show(item)}>{t(categoryKey[item])}</button>}</For>
    </div>
    <div class="resources-results">
      <For each={categories}>{item => <Show when={visited().has(item)}>
        <div class="resources-page" data-category={item} hidden={category() !== item}>
          <Switch>
            <Match when={item === "clips"}><ClipResources query={queries().clips} selection={selection} /></Match>
            <Match when={item === "presets"}><PresetResources query={queries().presets} selection={selection} /></Match>
            <Match when={item === "samples"}><SampleResources query={queries().samples} selection={selection}
              visible={category() === "samples"} /></Match>
            <Match when={item === "providers"}><ProviderResources query={queries().providers} /></Match>
          </Switch>
        </div>
      </Show>}</For>
    </div>
  </aside>;
}

function NewClipDialog(props: { request: NonNullable<ReturnType<typeof newClipRequest>> }) {
  const [kind, setKind] = createSignal<"instrument" | "sample" | "automation">("instrument");
  const [track, setTrack] = createSignal(props.request.target.trackId ?? null);
  const [instrument, setInstrument] = createSignal("synth");
  const [target, setTarget] = createSignal("");
  const [sample, setSample] = createSignal("");
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal("");
  const [catalogue] = createResource(async () => {
    try { return await instrumentSources(); }
    catch { return null; }
  });
  let root!: HTMLDivElement;
  const active = useTopmostEscape(closeNewClip, () => !pending());
  useDialogFocus(() => root, active);
  const generation = store.documentIdentity().generation;
  const sameDocument = () => generation === store.documentIdentity().generation && !store.documentLoadPending;
  createEffect(() => { if (!pending() && !props.request.current()) closeNewClip(); });

  const instruments = createMemo(() => {
    const choices: { name: string; key: string; source: InstrumentSource }[] = [
      { name: "OpenSynth", key: "synth", source: { kind: "synth" } },
      { name: t("preset.drumkit"), key: "kit", source: { kind: "kit" } },
    ];
    const doc = store.authored()?.project as { presets?: { id: number; name: string }[] } | undefined;
    for (const preset of doc?.presets ?? []) {
      choices.push({ name: preset.name, key: `preset:${preset.id}`, source: { kind: "reuse", preset_id: preset.id } });
    }
    const installed = catalogue();
    if (installed?.inventory_stamp != null) for (const plugin of installed.plugins) {
      choices.push({ name: `${plugin.name} · ${pluginFormatLabel(plugin.format)}`, key: `${plugin.format}:${plugin.id}`,
        source: { kind: "plugin", format: plugin.format, plugin_id: plugin.id, inventory_stamp: installed.inventory_stamp } });
    }
    for (const program of installed?.programs ?? []) {
      choices.push({ name: program.name, key: `sf:${program.program}`, source: { kind: "soundfont", program: program.program } });
    }
    return choices;
  });
  const busProject = () => store.authored()?.project as {
    buses: { name: string; mix?: { gain?: Level } }[];
    master?: { gain?: Level } | null;
  } | undefined;
  const buses = () => busProject()?.buses ?? [];

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (pending() || !props.request.current() || resourcesBlocked()) return;
    const placement = { trackId: track(), start: props.request.target.start };
    let source: ClipCreateSource | undefined;
    if (kind() === "instrument") {
      const choice = instruments().find(item => item.key === instrument());
      if (!choice) return;
      source = { kind: "instrument", source: choice.source };
    } else if (kind() === "automation") {
      const gain = target() ? buses().find(bus => bus.name === target())?.mix?.gain : busProject()?.master?.gain;
      source = { kind: "automation", value: { Level: gain ?? { Db: 0 } }, target: target()
        ? { BusMix: { bus: target(), control: "Vol" } } : { MasterMix: { control: "Vol" } } };
    } else if (!sample()) return;
    setPending(true);
    setError("");
    try {
      const placed = source ? await createResourceClip(source, placement)
        : await importResourceSample(sample(), placement, sameDocument);
      if (placed) closeNewClip();
    } catch (failure) {
      if (sameDocument()) setError(t("resources.placeFailed", { message: String(failure) }));
    } finally { setPending(false); }
  }

  return <Portal><div class="new-clip-overlay" onPointerDown={event => {
    if (event.target === event.currentTarget && !pending()) closeNewClip();
  }}>
    <div class="new-clip-dialog" ref={root} role="dialog" aria-modal="true" aria-label={t("resources.newClip")} tabindex={-1}>
      <h2>{t("resources.newClip")}</h2>
      <form onSubmit={submit}>
        <div class="resources-categories" role="group" aria-label={t("resources.newClip")}>
          <For each={["instrument", "sample", "automation"] as const}>{item => <button type="button"
            aria-pressed={kind() === item} disabled={pending()} onClick={() => setKind(item)}>{t(`resources.${item}`)}</button>}</For>
        </div>
        <label>{t("resources.track")}
          <select value={track() ?? ""} disabled={pending()} onChange={event => setTrack(event.currentTarget.value ? Number(event.currentTarget.value) : null)}>
            <For each={store.authoredRows()}>{row => <option value={row.id}>{row.name}</option>}</For>
            <option value="">{t("resources.newTrack")}</option>
          </select>
        </label>
        <Switch>
          <Match when={kind() === "instrument"}><label>{t("resources.instrument")}
            <select value={instrument()} disabled={pending()} onChange={event => setInstrument(event.currentTarget.value)}>
              <For each={instruments()}>{item => <option value={item.key}>{item.name}</option>}</For>
            </select>
          </label></Match>
          <Match when={kind() === "sample"}><NewSampleChoice choose={setSample} selected={sample()} disabled={pending()} /></Match>
          <Match when={kind() === "automation"}><label>{t("resources.target")}
            <select value={target()} disabled={pending()} onChange={event => setTarget(event.currentTarget.value)}>
              <option value="">{t("mixer.masterFader")}</option>
              <For each={buses()}>{bus => <option value={bus.name}>{t("resources.busLevel", { name: bus.name })}</option>}</For>
            </select>
          </label></Match>
        </Switch>
        <Show when={error()}><p role="alert">{error()}</p></Show>
        <footer>
          <button type="button" class="toolbar-btn text-btn" disabled={pending()} onClick={closeNewClip}>{t("dialog.cancel")}</button>
          <button type="submit" class="toolbar-btn text-btn active"
            disabled={pending() || resourcesBlocked() || (kind() === "sample" && !sample())}>
            {t(pending() ? "resources.creating" : "resources.place")}
          </button>
        </footer>
      </form>
    </div>
  </div></Portal>;
}

function NewSampleChoice(props: { choose: (path: string) => void; selected: string; disabled: boolean }) {
  const [query, setQuery] = createSignal("");
  const samples = useLocalSamples(query);
  return <>
    <input type="search" value={query()} aria-label={t("resources.search")} placeholder={t("resources.search")}
      disabled={props.disabled} onInput={event => { props.choose(""); setQuery(event.currentTarget.value); }} />
    <label>{t("resources.sample")}
      <select size={Math.max(2, Math.min(7, samples.items().length))} value={props.selected} disabled={props.disabled}
        onChange={event => props.choose(event.currentTarget.value)}>
        <For each={samples.items()}>{sample => <option value={sample.path}>{sample.name} · {sample.relative}</option>}</For>
      </select>
    </label>
    <Show when={!samples.items().length}><p role="status">{samples.status()}</p></Show>
    <button type="button" class="toolbar-btn text-btn" disabled={props.disabled}
      onClick={event => samples.manage(event.currentTarget)}>{t("resources.manageSoundFolders")}</button>
  </>;
}
