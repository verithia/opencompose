import { createSignal, createMemo, createEffect, on, onCleanup, Show, For } from "solid-js";
import { store } from "../stores/project";
import { highlightOcp } from "../editor/highlight";
import { useTooltip } from "./Tooltip";
import { i18n } from "../stores/i18n";

/**
 * The unsaved draft survives a panel switch: the editor unmounts whenever the
 * sidebar shows another tab, and losing typed DSL without a word is not a
 * cancel the user asked for.
 */
type Draft = { base: string; revision: number; generation: number; source: string };
let rememberedDraft: Draft | null = null;

/**
 * DSL code editor with syntax highlighting.
 *
 * Uses an overlay approach: a transparent textarea on top of a pre element
 * with highlighted HTML. The textarea handles input, the pre shows colors.
 */
export function DslEditor() {
  let textareaRef: HTMLTextAreaElement | undefined;
  let preRef: HTMLPreElement | undefined;
  const generation = () => store.documentIdentity().generation;
  const fresh = (): Draft => ({
    generation: generation(), source: store.dslSource(), base: store.dslSource(), revision: store.documentRevision(),
  });
  const [draft, setDraft] = createSignal(rememberedDraft?.generation === generation() ? rememberedDraft : fresh());
  const localSource = () => draft().source;
  const setLocalSource = (source: string) => setDraft(current => ({ ...current, source }));
  const [parseError, setParseError] = createSignal<string | null>(null);
  const [applying, setApplying] = createSignal(false);
  const dirty = () => localSource() !== store.dslSource();
  const stale = () => !!store.authored() && dirty() &&
    (draft().revision !== store.documentRevision() || draft().base !== store.dslSource());
  const reload = () => {
    rememberedDraft = null;
    setParseError(null);
    setDraft(fresh());
  };

  // A placement can move while a user is typing. Keep the original revision
  // even if another edit restores byte-identical text before Apply.
  createEffect(on([store.dslSource, generation, store.documentRevision], () => {
    if (draft().generation !== generation() || !dirty() || draft().base === localSource()
        || (!store.authored() && draft().base !== store.dslSource())) reload();
  }));
  onCleanup(() => { rememberedDraft = dirty() ? draft() : null; });

  const placements = () => (store.authored()?.project.tracks ?? []).flatMap(track =>
    track.placements.map(placement => ({ id: placement.id, track: track.id,
      label: track.name + " / " + (placement.name || "#" + placement.id) })));
  const [selected, setSelected] = createSignal<number>();
  const selectedItem = () => placements().find(entry => entry.id === selected());
  const [motion, setMotion] = createSignal<{ start: string; id: number; track: number; revision: number; generation: number }>();
  // A position typed for one use must never migrate to another placement,
  // even when the newly opened document happens to reuse the same IDs.
  createEffect(on([generation, store.documentRevision, store.authored], () => {
    setMotion(undefined);
    setSelected(placements()[0]?.id);
  }));
  const prepareMove = (start: string) => {
    const item = selectedItem();
    setMotion(item && { start, id: item.id, track: item.track, revision: draft().revision, generation: generation() });
  };
  const move = async () => {
    const item = motion();
    if (dirty() || !item?.start.trim() || applying() || item.generation !== generation()
        || item.revision !== store.documentRevision() || item.id !== selectedItem()?.id) return;
    setApplying(true);
    try {
      await store.movePlacement(item.id, item.track, item.start.trim(), item.revision);
      setMotion(undefined);
      setParseError(null);
    } catch (err) {
      setParseError(String(err));
    } finally {
      setApplying(false);
    }
  };

  const apply = async () => {
    if (!dirty() || applying() || stale()) return;
    setApplying(true);
    try {
      await store.updateDsl(localSource(), draft().revision);
      setParseError(null);
    } catch (err) {
      setParseError(String(err));
    } finally {
      setApplying(false);
    }
  };

  // Highlighted HTML
  const highlighted = createMemo(() => highlightOcp(localSource()) + "\n");

  // Sync scroll between textarea and pre
  const syncScroll = () => {
    if (textareaRef && preRef) {
      preRef.scrollTop = textareaRef.scrollTop;
      preRef.scrollLeft = textareaRef.scrollLeft;
    }
  };

  const handleInput = (e: InputEvent) => {
    const source = (e.target as HTMLTextAreaElement).value;
    setLocalSource(source);
  };

  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Tab") {
      e.preventDefault();
      const textarea = textareaRef!;
      const start = textarea.selectionStart;
      const end = textarea.selectionEnd;
      const value = textarea.value;
      const newValue = value.substring(0, start) + "  " + value.substring(end);
      setLocalSource(newValue);
      requestAnimationFrame(() => {
        textarea.selectionStart = textarea.selectionEnd = start + 2;
      });
    }
    // Cmd+Enter / Ctrl+Enter to parse and apply
    if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      void apply();
    }
  };

  return (
    <div class="dsl-editor-panel">
      <div class="dsl-editor-toolbar">
        <span style={{ "font-size": "var(--font-size-sm)", color: "var(--text-secondary)" }}>
          {i18n.t(store.authored() ? "dsl.clipSource" : "dsl.source")}
        </span>
        <Show when={dirty()}>
          <span class="dsl-editor-modified">{i18n.t("dsl.modified")}</span>
        </Show>
        <span style={{ flex: "1" }} />
        <button
          type="button"
          class="toolbar-btn text-btn dsl-apply"
          aria-label={i18n.t("dsl.apply")}
          classList={{ active: dirty() }}
          disabled={!dirty() || applying() || stale()}
          onClick={() => void apply()}
          title={dirty() ? undefined : i18n.t("dsl.noChanges")}
          {...useTooltip(() => dirty() ? i18n.t("dsl.applyHint") : i18n.t("dsl.noChanges"))}
        >
          {applying() ? i18n.t("dsl.applying") : i18n.t("dsl.apply")}
        </button>
      </div>

      <Show when={parseError()}>
        <div class="selectable dsl-editor-error" role="alert" tabIndex={0}>{parseError()}</div>
      </Show>
      <Show when={stale()}>
        <div class="dsl-clip-tools" role="status">
          {i18n.t("dsl.stale")}
          <button type="button" class="toolbar-btn text-btn" onClick={reload}>{i18n.t("dsl.reload")}</button>
        </div>
      </Show>
      <Show when={store.authored()?.playback_gap}>
        {gap => <div class="dsl-clip-tools" role="status">{i18n.t("dsl.unavailable")} {gap().message}</div>}
      </Show>
      <Show when={placements().length > 0}>
        <form class="dsl-clip-tools" onSubmit={event => { event.preventDefault(); void move(); }}>
          <select aria-label={i18n.t("dsl.placement")} disabled={dirty() || applying()}
            onChange={event => { setMotion(undefined); setSelected(Number(event.currentTarget.value)); }}>
            <For each={placements()}>{item => <option value={item.id} selected={selected() === item.id}>{item.label}</option>}</For>
          </select>
          <input aria-label={i18n.t("dsl.start")} placeholder="3:1" value={motion()?.start ?? ""} disabled={dirty() || applying()}
            onInput={event => prepareMove(event.currentTarget.value)} />
          <button type="submit" class="toolbar-btn text-btn" disabled={dirty() || applying() || !motion()?.start.trim()}>
            {i18n.t("dsl.move")}
          </button>
        </form>
      </Show>
      <div class="dsl-editor-container">
        {/* Highlighted layer (behind) */}
        <pre
          ref={preRef}
          class="dsl-highlight-layer"
          innerHTML={highlighted()}
        />

        {/* Input layer (on top, transparent text) */}
        <textarea
          ref={textareaRef}
          class="dsl-textarea dsl-input-layer"
          value={localSource()}
          onInput={handleInput}
          onKeyDown={handleKeyDown}
          onScroll={syncScroll}
          spellcheck={false}
          aria-label={i18n.t("dsl.source")}
          placeholder={'@project "…"\n  tempo: 120'}
        />
      </div>
    </div>
  );
}
