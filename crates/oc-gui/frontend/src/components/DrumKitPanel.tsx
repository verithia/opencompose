/**
 * Drum-kit pad grid. Pads audition through the backend kit instrument, sample
 * drops and inspector edits go through `setPresetParams` so undo stays intact.
 */
import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from "solid-js";
import { open } from "@tauri-apps/plugin-dialog";
import { uniqueName } from "../utils/naming";
import { store } from "../stores/project";
import { i18n } from "../stores/i18n";
import { midiStore } from "../stores/midiLive";
import { authoredPresets, authoredPresetToDef } from "../utils/authoredAdapters";
import {
  DRUMKIT_PLUGIN,
  availablePadNotes,
  isDrumKitPreset,
  kitFromPreset,
  midiNoteName,
  padParamUpdates,
  roundRobinCount,
  sampleFileName,
  sanitizePadName,
  withPadSample,
  type KitPad,
} from "../utils/drumkit";
import "./DrumKitPanel.css";

interface PadSlot {
  index: number;
  pad: KitPad | null;
  defaultNote: number;
}

export function DrumKitPanel() {
  const [selectedName, setSelectedName] = createSignal<string | null>(null);
  const [flashing, setFlashing] = createSignal<number[]>([]);
  const [dragSlot, setDragSlot] = createSignal<number | null>(null);
  const [creating, setCreating] = createSignal<string>();
  const [busy, setBusy] = createSignal(false);
  const generation = () => store.documentIdentity().generation;
  createEffect(on(generation, () => setCreating(undefined)));
  const [listView, setListView] = createSignal(false);
  const [query, setQuery] = createSignal("");
  const [loaded, setLoaded] = createSignal<{ sample: string; pad: string }>();
  let dropRequest = 0;
  let grid: HTMLDivElement | undefined;
  onCleanup(() => { dropRequest++; });
  const flashTimers = new Map<number, number>();
  let lastMidiMillis = 0;

  // A project may have hundreds of pads per kit. Only project the selected
  // kit's layers into editable fields. The picker just needs preset names.
  const allPresets = createMemo(() => store.authored() ? authoredPresets(store.authored()) : store.project.presets);
  const kits = createMemo(() => allPresets().filter(entry =>
    "plugin" in entry ? isDrumKitPreset(entry) : !!entry.source.Kit));
  const selectedKit = createMemo(() => {
    const list = kits();
    const selected = store.selectedPresetName();
    return list.find(entry => entry.name === selected)
      ?? list.find(entry => entry.name === store.selectedTrack()?.preset)
      ?? list[0] ?? null;
  });
  const preset = createMemo(() => {
    const entry = selectedKit();
    return !entry || "plugin" in entry ? entry : authoredPresetToDef(entry);
  });
  createEffect(on([() => preset()?.name, generation], () => {
    dropRequest++;
    setQuery("");
    setSelectedName(null);
    setLoaded(undefined);
    setDragSlot(null);
  }));

  const kit = createMemo(() => {
    const current = preset();
    return current ? kitFromPreset(current) : null;
  });

  const pads = createMemo(() => {
    const current = kit();
    if (!current) return [];
    return [...current.pads].sort((left, right) => left.note - right.note);
  });

  const freeNotes = createMemo(() => kit() ? availablePadNotes(kit()!) : []);
  const slots = createMemo<PadSlot[]>(() => {
    const ordered = pads();
    const count = Math.max(16, ordered.length);
    return Array.from({ length: count }, (_, index) => {
      const pad = ordered[index] ?? null;
      return {
        index,
        pad,
        defaultNote: pad?.note ?? freeNotes()[index - ordered.length],
      };
    });
  });

  const visibleSlots = createMemo(() => {
    const term = query().trim().toLowerCase();
    if (!term) return slots();
    return slots().filter(({pad}) => pad && (
      pad.name.toLowerCase().includes(term) || midiNoteName(pad.note).toLowerCase() === term ||
      pad.layers.some(layer => sampleFileName(layer.sample).toLowerCase().includes(term))
    ));
  });

  const selectedPad = createMemo(() => pads().find((pad) => pad.name === selectedName()) ?? null);

  // Moving through the map inspects a pad silently. Enter and Space retain
  // the button's normal audition action.
  function navigate(event: KeyboardEvent & { currentTarget: HTMLDivElement }) {
    const pad = (event.target as HTMLElement).closest<HTMLButtonElement>(".drum-pad");
    if (!pad || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const slots = visibleSlots();
    const index = slots.findIndex(slot => String(slot.index) === pad.dataset.padSlot);
    if (index < 0 || !["ArrowDown", "ArrowUp", "ArrowRight", "ArrowLeft", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    event.stopPropagation();
    const grid = event.currentTarget;
    const columns = getComputedStyle(grid).gridTemplateColumns.split(" ").length;
    const target = event.key === "Home" ? 0 : event.key === "End" ? slots.length - 1
      : index + (event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1
        : event.key === "ArrowDown" ? columns : -columns);
    const slot = slots[target];
    if (!slot) return;
    setSelectedName(slot.pad?.name ?? null);
    grid.querySelector<HTMLButtonElement>(`[data-pad-slot="${slot.index}"]`)?.focus();
  }

  function flash(note: number) {
    setFlashing((previous) => (previous.includes(note) ? previous : [...previous, note]));
    const timer = flashTimers.get(note);
    if (timer !== undefined) clearTimeout(timer);
    flashTimers.set(
      note,
      window.setTimeout(() => {
        setFlashing((previous) => previous.filter((entry) => entry !== note));
        flashTimers.delete(note);
      }, 140),
    );
  }

  createEffect(() => {
    const last = midiStore.activity().last;
    if (!last || last.kind !== "note_on" || last.note == null) return;
    if (last.millis === lastMidiMillis) return;
    lastMidiMillis = last.millis;
    flash(last.note);
  });

  onCleanup(() => {
    for (const timer of flashTimers.values()) clearTimeout(timer);
    flashTimers.clear();
  });

  async function audition(pad: KitPad) {
    flash(pad.note);
    setSelectedName(pad.name);
    const current = preset();
    if (!current) return;
    await store.previewDrumPad(current.name, pad.note, 110);
  }

  async function createKit() {
    const name = creating()?.trim();
    if (!name || busy() || store.documentLoadPending || allPresets().some(entry => entry.name === name)) return;
    const before = generation();
    setBusy(true);
    try {
      await store.addPreset(name, "builtin", { plugin: DRUMKIT_PLUGIN });
      if (before === generation() && kits().some(entry => entry.name === name)) {
        store.setSelectedPresetName(name);
        setCreating(undefined);
      }
    } finally { setBusy(false); }
  }

  async function chooseSample(index: number) {
    if (busy() || !kit() || store.documentLoadPending) return;
    const owner = preset()?.name;
    const before = generation();
    const revision = store.documentRevision();
    setBusy(true);
    try {
      const path = await open({ multiple: false, filters: [{ name: i18n.t("drumkit.add"), extensions: ["wav", "flac"] }] });
      if (typeof path === "string" && before === generation() && revision === store.documentRevision()
          && owner === preset()?.name && !store.documentLoadPending) await loadSample(index, path);
    } catch (error) { store.setError(String(error)); }
    finally { setBusy(false); }
  }

  async function loadSample(slotIndex: number, path: string) {
    const currentKit = kit();
    const currentPreset = preset();
    if (!currentKit || !currentPreset) return;
    const existing = pads()[slotIndex];
    const note = existing?.note ?? slots()[slotIndex]?.defaultNote ?? freeNotes()[0];
    if (note === undefined || store.documentLoadPending) return;
    const stem = sanitizePadName(sampleFileName(path).replace(/\.[^.]+$/, ""));
    const taken = new Set(pads().map(pad => pad.name));
    let name = existing?.name ?? stem;
    for (let suffix = 2; !existing && taken.has(name); suffix++) name = stem + "_" + suffix;
    const updates = withPadSample(currentKit, name, path, note);
    const request = ++dropRequest;
    setLoaded(undefined);
    const error = await store.setPresetParams(currentPreset.name, updates);
    if (!error && request === dropRequest) {
      setQuery("");
      setSelectedName(name);
      setLoaded({ sample: sampleFileName(path), pad: name });
      queueMicrotask(() => grid?.querySelector(".drum-pad.selected")?.scrollIntoView?.({ block: "nearest" }));
    }
  }

  function dropOnSlot(event: DragEvent, slotIndex: number) {
    event.preventDefault();
    setDragSlot(null);
    const file = event.dataTransfer?.files?.[0];
    const path = file ? ((file as File & { path?: string }).path ?? file.name) : null;
    if (path) void loadSample(slotIndex, path);
  }

  // Tauri intercepts native file drops; map the drop position back to a pad.
  onMount(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void (async () => {
      try {
        const { getCurrentWebview } = await import("@tauri-apps/api/webview");
        unlisten = await getCurrentWebview().onDragDropEvent((event) => {
          const payload = event.payload as {
            type?: string;
            paths?: string[];
            position?: { x: number; y: number };
          };
          if (disposed || payload.type !== "drop" || !payload.paths?.length) return;
          const scale = window.devicePixelRatio || 1;
          const x = (payload.position?.x ?? 0) / scale;
          const y = (payload.position?.y ?? 0) / scale;
          const target = document.elementFromPoint(x, y)?.closest("[data-pad-slot]");
          const index = target instanceof HTMLElement ? Number(target.dataset.padSlot) : NaN;
          if (Number.isFinite(index)) void loadSample(index, payload.paths[0]);
        });
        if (disposed) unlisten();
      } catch {
        // Browser dev mode: the DOM drop handler above handles it.
      }
    })();
    onCleanup(() => { disposed = true; unlisten?.(); });
  });

  function editPad(update: Partial<KitPad>) {
    const pad = selectedPad();
    const current = preset();
    if (!pad || !current) return;
    const before = new Map(padParamUpdates(pad));
    const changed = padParamUpdates({ ...pad, ...update }).filter(([key, value]) => before.get(key) !== value);
    if (changed.length) void store.setPresetParams(current.name, changed);
  }

  function numberField(
    label: string,
    value: number,
    step: number,
    update: (value: number) => Partial<KitPad>,
  ) {
    return (
      <label class="drum-field">
        <span>{label}</span>
        <input
          type="number"
          step={step}
          value={value}
          onChange={(event) => {
            const parsed = Number.parseFloat(event.currentTarget.value);
            if (Number.isFinite(parsed)) editPad(update(parsed));
          }}
        />
      </label>
    );
  }

  return (
    <div class="drumkit-panel">
      <div class="drumkit-main">
        <div class="drumkit-header">
          <Show when={kits().length > 1} fallback={<strong>{kit()?.name ?? i18n.t("drumkit.noKit")}</strong>}>
            <select aria-label={i18n.t("panel.drumpads")} value={preset()?.name}
              onChange={e => store.setSelectedPresetName(e.currentTarget.value)}>
              <For each={kits()}>{entry => <option value={entry.name}>{entry.name}</option>}</For>
            </select>
          </Show>
          <Show when={creating() !== undefined} fallback={
            <button type="button" class="drumkit-add" disabled={busy() || store.documentLoadPending}
              onClick={() => setCreating(uniqueName("Kit", allPresets().map(entry => entry.name)))}>
              + {i18n.t("drumkit.new")}
            </button>
          }>
            <form onSubmit={e => { e.preventDefault(); void createKit(); }}
              onKeyDown={e => { if (e.key === "Escape" && !busy()) { e.stopPropagation(); setCreating(undefined); } }}>
              <input ref={el => queueMicrotask(() => { if (el.isConnected) { el.focus(); el.select(); } })}
                aria-label={i18n.t("drumkit.new")} value={creating()} disabled={busy()} onInput={e => setCreating(e.currentTarget.value)} />
              <button type="submit" class="drumkit-add" disabled={busy() || !creating()?.trim()
                || allPresets().some(entry => entry.name === creating()?.trim())}>{i18n.t("drumkit.new")}</button>
              <button type="button" class="drumkit-add" disabled={busy()} onClick={() => setCreating(undefined)}>{i18n.t("dialog.cancel")}</button>
            </form>
          </Show>
          <Show when={kit()}>
            <button type="button" class="drumkit-add" disabled={busy() || !freeNotes().length}
              title={freeNotes().length ? undefined : i18n.t("drumkit.full")} onClick={() => void chooseSample(pads().length)}>
              + {i18n.t("drumkit.add")}
            </button>
          </Show>
          <span class="drumkit-muted">
            {kit()
              ? i18n.t("drumkit.padVoices", { pads: kit()!.pads.length, voices: kit()!.maxVoices })
              : i18n.t("drumkit.addKit")}
          </span>
          <Show when={kit()}>
            <input type="search" value={query()} aria-label={i18n.t("drumkit.search")}
              placeholder={i18n.t("drumkit.search")} onInput={e => setQuery(e.currentTarget.value)} />
            <div class="drumkit-views">
              <button type="button" aria-pressed={!listView()} onClick={() => setListView(false)}>{i18n.t("drumkit.map")}</button>
              <button type="button" aria-pressed={listView()} onClick={() => setListView(true)}>{i18n.t("drumkit.list")}</button>
            </div>
          </Show>
        </div>
        <div class="drumkit-grid" ref={grid} classList={{ "drumkit-list": listView() }} onKeyDown={navigate}>
          <Show when={query() && !visibleSlots().length}><span class="drumkit-muted">{i18n.t("sample.noResults")}</span></Show>
          <For each={visibleSlots()}>
            {(slot) => (
              <button
                type="button"
                class="drum-pad"
                classList={{
                  empty: !slot.pad,
                  selected: slot.pad !== null && selectedPad()?.name === slot.pad.name,
                  flashing: slot.pad !== null && flashing().includes(slot.pad.note),
                  "drag-target": dragSlot() === slot.index,
                }}
                data-pad-slot={slot.index}
                aria-pressed={!!slot.pad && selectedPad()?.name === slot.pad.name}
                title={slot.pad ? [slot.pad.name, midiNoteName(slot.pad.note),
                  ...slot.pad.layers.slice(0, 3).map(layer => sampleFileName(layer.sample))].join(" · ") : i18n.t("drumkit.dropSample")}
                onClick={() => slot.pad ? void audition(slot.pad) : void chooseSample(slot.index)}
                onDragOver={(event) => {
                  event.preventDefault();
                  setDragSlot(slot.index);
                }}
                onDragLeave={() => setDragSlot(null)}
                onDrop={(event) => dropOnSlot(event, slot.index)}
              >
                <span class="drum-pad-note">{midiNoteName(slot.pad?.note ?? slot.defaultNote)}</span>
                <span class="drum-pad-name">{slot.pad?.name ?? i18n.t("drumkit.padName", { number: slot.index + 1 })}</span>
                <span class="drum-pad-sample">
                  {slot.pad
                    ? slot.pad.layers[0]?.sample
                      ? sampleFileName(slot.pad.layers[0].sample)
                      : i18n.t("drumkit.noSample")
                    : i18n.t("drumkit.dropSample")}
                </span>
                <span class="drum-pad-meta">
                  {slot.pad ? `${slot.pad.layers.length}L · ${roundRobinCount(slot.pad)}RR` : ""}
                  {slot.pad && slot.pad.choke > 0 ? ` · ${i18n.t("drumkit.chokeMeta", { value: slot.pad.choke })}` : ""}
                </span>
              </button>
            )}
          </For>
        </div>
        <Show when={loaded()}>{result =>
          <div class="drumkit-status" role="status">{i18n.t("drumkit.loaded", result())}</div>}
        </Show>
      </div>

      <Show when={selectedPad()} fallback={<Show when={kit()}>
        <aside class="drumkit-inspector drumkit-guide">{i18n.t("drumkit.hint")}</aside>
      </Show>}>
        {(pad) => (
          <aside class="drumkit-inspector">
            <div class="drumkit-inspector-title">
              {pad().name}
              <span class="drumkit-muted"> · {midiNoteName(pad().note)}</span>
            </div>
            {numberField(i18n.t("drumkit.gain"), pad().gainDb, 0.5, (gainDb) => ({ gainDb }))}
            {numberField(i18n.t("routing.pan"), pad().pan, 0.05, (pan) => ({ pan }))}
            {numberField(i18n.t("drumkit.tune"), pad().tune, 1, (tune) => ({ tune }))}
            {numberField(i18n.t("drumkit.cents"), pad().cents, 1, (cents) => ({ cents }))}
            {numberField(i18n.t("drumkit.decay"), pad().decay, 0.01, (decay) => ({ decay }))}
            {numberField(i18n.t("drumkit.release"), pad().release, 0.005, (release) => ({ release }))}
            {numberField(i18n.t("drumkit.choke"), pad().choke, 1, (choke) => ({ choke }))}
            <label class="drum-field">
              <span>{i18n.t("synth.param.mode")}</span>
              <select
                value={pad().oneShot ? "one_shot" : "gate"}
                onChange={(event) => editPad({ oneShot: event.currentTarget.value === "one_shot" })}
              >
                <option value="one_shot">{i18n.t("drumkit.oneShot")}</option>
                <option value="gate">{i18n.t("drumkit.gate")}</option>
              </select>
            </label>
            <label class="drum-field drum-field-check">
              <input
                type="checkbox"
                checked={pad().reverse}
                onChange={(event) => editPad({ reverse: event.currentTarget.checked })}
              />
              <span>{i18n.t("drumkit.reverse")}</span>
            </label>

            <div class="drumkit-layers">
              <div class="drumkit-layers-title">{i18n.t("drumkit.layers")}</div>
              <Show when={pad().layers.length > 0} fallback={<div class="drumkit-muted">{i18n.t("drumkit.noSamples")}</div>}>
                <For each={pad().layers}>
                  {(layer, index) => (
                    <div class="drumkit-layer-row">
                      <span>
                        {index() + 1} · {layer.low}–{layer.high}
                      </span>
                      <span class="drumkit-muted">{sampleFileName(layer.sample) || i18n.t("drumkit.missing")}</span>
                    </div>
                  )}
                </For>
              </Show>
            </div>
          </aside>
        )}
      </Show>
    </div>
  );
}
