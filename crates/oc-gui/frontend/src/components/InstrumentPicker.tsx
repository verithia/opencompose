import { createEffect, createMemo, createSignal, createUniqueId, For, onCleanup, onMount, Show } from "solid-js";
import { Portal } from "solid-js/web";
import { pluginFormatLabel } from "../devices/labels";
import { addInstrument, instrumentSources, type InstrumentSource, type InstrumentSources } from "../stores/clipInstruments";
import type { ClipScope } from "../stores/projectApi";
import { i18n } from "../stores/i18n";
import { store } from "../stores/project";
import { terminalEditing } from "../stores/externalProjectChanges";
import { useDocumentDraft } from "../stores/documentAdmission";
import { presetProgramLabel } from "../stores/presetNames";
import type { Preset, Score } from "../utils/clipMusic";
import { useDialogFocus } from "./dialogFocus";
import { dialogOpen, useTopmostEscape } from "./modalEscape";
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

function locate(placement: number) {
  for (const row of store.authoredRows()) {
    const item = row.placements.find(p => p.id === placement);
    if (item?.kind === "notes") return item;
  }
}

// One owner per editor or timeline. The opener, target and stamp all belong
// to the same request, even if another panel selects a placement meanwhile.
export function createInstrumentPicker(added: (placement: number) => void) {
  const [target, setTarget] = createSignal<{ id: number; scope: ClipScope }>();
  const blocked = () => terminalEditing() || store.documentLoadPending || !!store.dslDraft() || store.loading() || store.clipEditBlocked();
  function open(id: number, scope?: ClipScope) {
    if (blocked() || dialogOpen() || store.selectedPlacementId() !== id) return false;
    const item = locate(id);
    if (!item) return false;
    setTarget({ id, scope: scope ?? (item.shared ? "linked" : "occurrence") });
    return true;
  }
  function View() {
    return <Show when={target()} keyed>{entry =>
      <Picker placement={entry.id} scope={entry.scope} close={() => setTarget(undefined)} added={added} />
    }</Show>;
  }
  return { open, View, blocked, target };
}

type Choice = { key: string; name: string; detail: string; source: InstrumentSource };

function Picker(props: { placement: number; scope: ClipScope; close: () => void; added: (id: number) => void }) {
  const id = createUniqueId();
  const documentId = store.documentIdentity().generation;
  const revision = store.documentRevision();
  const source = store.authored();
  const path = store.filePath();
  const placement = locate(props.placement)!;
  const count = (placement.data as Score).instruments.length;
  const uses = store.authoredRows().reduce((n, row) => n + row.placements.filter(p => p.clipId === placement.clipId).length, 0);
  const namespace = path ? "project:" + path : "session:" + documentId;
  const project = source?.project as { name?: string; presets?: (Preset & { id: number })[] };
  const [catalog, setCatalog] = createSignal<InstrumentSources>({ plugins: [], programs: [], inventory_stamp: null, plugin_inventory: "ready" });
  const [query, setQuery] = createSignal("");
  const [selected, select] = createSignal<string>();
  const initiallyLinked = placement.shared && props.scope === "linked";
  const [linked, setLinked] = createSignal(initiallyLinked);
  useDocumentDraft(createMemo(() => query() || selected() || linked() !== initiallyLinked
    ? [query(), selected(), linked()] : undefined));
  const [pending, setPending] = createSignal(false);
  const [error, setError] = createSignal("");
  let root!: HTMLDivElement;
  let input!: HTMLInputElement;
  let mounted = true;
  const active = useTopmostEscape(props.close, () => !pending());
  useDialogFocus(() => root, active);
  onCleanup(() => { mounted = false; });
  const same = () => store.documentIdentity().generation === documentId && store.selectedPlacementId() === props.placement
    && store.filePath() === path && !store.documentLoadPending && !store.dslDraft();
  const current = () => same() && store.documentRevision() === revision && store.authored() === source;
  createEffect(() => {
    if (!store.documentLoadPending && (!same() || (!pending() && !current()))) props.close();
  });
  async function refreshCatalog() {
    const list = await instrumentSources();
    if (mounted && current() && list) setCatalog(list);
  }
  onMount(() => {
    void refreshCatalog().catch(e => { if (mounted && current()) setError(String(e)); });
  });

  const rank = new Map(recents().map((key, index) => [key, index]));
  const choices = createMemo(() => {
    const create: Choice[] = [
      { key: "synth", name: "OpenSynth", detail: t("preset.builtin"), source: { kind: "synth" } },
      { key: "kit", name: t("preset.drumkit"), detail: t("clipEditor.synthKit"), source: { kind: "kit" } },
    ];
    const inventory_stamp = catalog().inventory_stamp;
    for (const { name, vendor, format, id } of inventory_stamp == null ? [] : catalog().plugins) {
      create.push({ key: format + ":" + id, name,
        detail: [pluginFormatLabel(format), vendor, t("clipEditor.initial"), id].filter(Boolean).join(" · "),
        source: { kind: "plugin", format, plugin_id: id, inventory_stamp: inventory_stamp! } });
    }
    for (const { name, program } of catalog().programs) {
      create.push({ key: "sf:" + program, name: name || presetProgramLabel(program),
        detail: "SoundFont · #" + program, source: { kind: "soundfont", program } });
    }
    const origin = project.name || path?.split(/[\\/]/).pop() || t("status.untitled");
    const reuse: Choice[] = (project.presets ?? []).map(p => {
      const device = p.source.Device;
      const fx = p.effects?.flatMap(output => output.chain).length ?? 0;
      const type = p.source.Kit ? t("preset.drumkit") : device?.plugin || device?.file || device?.kind;
      return { key: namespace + ":" + p.name, name: p.name, detail: [origin, type, fx && "FX " + fx].filter(Boolean).join(" · "),
        source: { kind: "reuse", preset_id: p.id } };
    });
    return [{ label: t("clipEditor.create"), items: create }, { label: t("clipEditor.reuse"), items: reuse }]
      .map(group => ({ ...group, items: group.items.sort((a, b) =>
        (rank.get(a.key) ?? Infinity) - (rank.get(b.key) ?? Infinity)
        || a.name.localeCompare(b.name) || a.key.localeCompare(b.key)) }));
  });
  const sections = createMemo(() => {
    const terms = query().toLocaleLowerCase().split(/\s+/).filter(Boolean);
    return choices().map(group => ({ ...group, items: group.items.filter(c => {
      const text = (c.name + " " + c.detail).toLocaleLowerCase();
      return terms.every(term => text.includes(term));
    }) })).filter(group => group.items.length);
  });
  const matches = createMemo(() => sections().flatMap(group => group.items));
  const indices = createMemo(() => new Map(matches().map((item, i) => [item.key, i])));
  const index = () => indices().get(selected() ?? "") ?? 0;

  async function choose(choice: Choice) {
    if (terminalEditing() || store.documentDecisionActive() || !mounted || !current() || pending() || !active()) return;
    setPending(true);
    setError("");
    try {
      const ok = await store.scopedEdit(revision, base =>
        addInstrument(base, props.placement, placement.clipId, linked() ? "linked" : "occurrence", choice.source));
      if (!mounted || !same()) return;
      const updated = locate(props.placement);
      const parts = (updated?.data as Score | undefined)?.instruments;
      if (!ok || !updated || parts?.length !== count + 1) {
        setError(t("dsl.stale"));
        return;
      }
      const part = parts[count];
      remember(choice.key);
      store.setSelectedClipPart({ clip: updated.clipId, placement: props.placement, part: part.id, name: part.name });
      props.close();
      props.added(props.placement);
    } catch (cause) {
      if (mounted && current()) {
        const refusal = cause as { code?: string; message?: string };
        if (refusal?.code === "clip.instrument_source_stale") {
          setError(t("clipEditor.inventoryChanged"));
          try {
            await refreshCatalog();
          } catch (error) {
            if (mounted && current()) setError(String(error));
          }
        } else {
          setError(refusal?.code === "clip.instrument" ? t("clipEditor.missingSource") : refusal?.message ?? String(cause));
        }
        if (!mounted || !current()) return;
        input.focus({ preventScroll: true });
      }
    } finally { if (mounted) setPending(false); }
  }

  function keydown(event: KeyboardEvent) {
    if (event.isComposing || event.defaultPrevented || pending() || !matches().length) return;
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
      if (active() && !pending() && e.target === e.currentTarget) { e.preventDefault(); props.close(); }
    }}>
      <div class="ce-dialog" ref={root} role="dialog" aria-modal="true" aria-label={t("clipEditor.addInstrument")} tabIndex={-1}
        aria-busy={pending()}>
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
        <div class="ce-results" id={id} role="listbox" aria-label={t("clipEditor.instrumentPreset")}>
          <For each={sections()} fallback={<p>{t("sample.noResults")}</p>}>{group =>
            <section role="group" aria-label={group.label}>
              <h4>{group.label}</h4>
              <div>
                <For each={group.items}>{choice => {
                  const position = () => indices().get(choice.key);
                  return <button type="button" role="option" tabIndex={-1} disabled={pending()} id={id + "-" + position()}
                    aria-selected={position() === index()} title={choice.name + "\n" + choice.detail}
                    onPointerMove={() => select(choice.key)} onClick={() => void choose(choice)}>
                    <strong>{choice.name}</strong><small>{choice.detail}</small>
                  </button>;
                }}</For>
              </div>
            </section>
          }</For>
        </div>
        <Show when={error()}><p role="alert">{error()}</p></Show>
        <footer>
          <span>{placement.label}</span>
          <Show when={uses > 1} fallback={<span>{placement.shared ? t("clipEditor.shared") : t("clipEditor.single")}</span>}>
            <label><input type="checkbox" checked={linked()} disabled={pending()} onChange={e => setLinked(e.currentTarget.checked)} />
              {t("clipEditor.linkedAdd", { n: uses })}</label>
            <Show when={!linked()}><span>{t("clipEditor.single")}</span></Show>
          </Show>
          <span>{t("palette.hint")}</span>
        </footer>
      </div>
    </div>
  </Portal>;
}
