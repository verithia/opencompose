import { createSignal, createEffect, createComputed, on, onCleanup, onMount, Show, For } from "solid-js";
import { store } from "../stores/project";
import { createPlacementOptions } from "../editor/placementOptions";
import { installedSourceEdits } from "../utils/sourcePublication";
import { createOcpHighlighter } from "../editor/highlight";
import { dialogOpen } from "./modalEscape";
import { useTooltip } from "./Tooltip";
import { i18n } from "../stores/i18n";
import { useDocumentDraft } from "../stores/documentAdmission";

/**
 * DSL code editor with syntax highlighting.
 *
 * Uses an overlay approach: a transparent textarea on top of a pre element
 * with highlighted HTML. The textarea handles input, the pre shows colors.
 */
export function DslEditor() {
  let textareaRef: HTMLTextAreaElement | undefined;
  let preRef: HTMLPreElement | undefined;
  let highlight: ReturnType<typeof createOcpHighlighter> | undefined;
  const generation = () => store.documentIdentity().generation;
  const localSource = () => store.dslDraft()?.source ?? store.dslSource();
  const [parseError, setParseError] = createSignal<string | null>(null);
  const [applying, setApplying] = createSignal(false);
  const dirty = () => store.dslDraft() !== null;
  const stale = store.staleDraft;
  createEffect(on([store.dslDraft, generation, store.documentRevision], () => setParseError(null)));

  let positionRef: HTMLInputElement | undefined;
  const placements = createPlacementOptions();
  const tracks = () => store.authored()?.project.tracks;
  createComputed(on(tracks, placements.update));
  const selected = store.selectedPlacementId;
  const selectedItem = () => placements.get(selected());
  const [motion, setMotion] = createSignal<{ start: string; id: number; track: number; revision: number; generation: number }>();
  const positionDraft = useDocumentDraft(() => motion()?.start || undefined, "clip");
  const positionBlocked = () => store.clipEditBlocked(positionDraft);
  // A position typed for one use must never migrate to another placement,
  // even when the newly opened document happens to reuse the same IDs.
  createEffect(on([generation, store.documentRevision, tracks, selected], () => setMotion(undefined)));
  const prepareMove = (start: string) => {
    const item = selectedItem();
    setMotion(item && { start, id: item.id, track: item.track, revision: store.documentRevision(), generation: generation() });
  };
  const cancelMove = () => {
    setMotion(undefined);
    (positionRef?.disabled ? textareaRef : positionRef)?.focus({ preventScroll: true });
  };
  const move = async (form: HTMLFormElement) => {
    const item = motion();
    if (dirty() || store.documentLoadPending || positionBlocked() || !item?.start.trim() || applying() || item.generation !== generation()
        || item.revision !== store.documentRevision() || item.id !== selectedItem()?.id) return;
    // Keep focus on this form while its controls are disabled. A user who
    // tabs or clicks away during the request owns the next focus target.
    if (form.contains(document.activeElement)) form.focus({ preventScroll: true });
    setApplying(true);
    try {
      if (!await store.movePlacement(item.id, item.track, item.start.trim(), item.revision, positionDraft)) return;
      setMotion(undefined);
      setParseError(null);
    } catch (err) {
      if (motion() !== item || dirty()) return;
      setParseError(String(err));
    } finally {
      setApplying(false);
    }
    if (document.activeElement === form && !dialogOpen() && !document.querySelector('[aria-modal="true"], dialog[open]')
        && !dirty() && generation() === item.generation && selectedItem()?.id === item.id) {
      positionRef?.focus({ preventScroll: true });
    }
  };

  const apply = async () => {
    if (!dirty() || applying() || stale()) return;
    setApplying(true);
    try {
      await store.applyDraft();
      setParseError(null);
    } catch (err) {
      setParseError(String(err));
    } finally {
      setApplying(false);
    }
  };

  // Keep the native textarea as the single editable document. For large
  // sources only tokenize the visible lines and one screen on either side.
  const windowed = () => localSource().length > 32_768;
  let indexed = "";
  let offsets = [0];
  let first = 0, last = 0;
  let lineHeight = 20;
  const syncScroll = () => {
    if (!textareaRef || !preRef || !highlight) return;
    const source = localSource();
    const { scrollTop, scrollLeft, clientHeight } = textareaRef;
    if (!windowed()) {
      indexed = "";
      offsets = [0];
      preRef.style.transform = "";
      highlight(source, !dirty());
      preRef.scrollTop = scrollTop;
      preRef.scrollLeft = scrollLeft;
      return;
    }

    const top = Math.floor(scrollTop / lineHeight);
    const rows = Math.max(1, Math.ceil(clientHeight / lineHeight) + 1);
    if (source !== indexed || top < first || top + rows > last) {
      if (source !== indexed) {
        const changes = !dirty() && installedSourceEdits(indexed, source);
        const start = changes && changes.length ? changes[0][0] : 0;
        // The published edit retains this prefix, including every line
        // boundary at or before its first change.
        if (!start) offsets = [0];
        else while (offsets[offsets.length - 1] > start) offsets.pop();
        indexed = source;
      }
      first = Math.max(0, top - rows);
      last = top + rows * 2;
      while (offsets.length <= last) {
        const lf = source.indexOf("\n", offsets[offsets.length - 1]);
        if (lf < 0) break;
        offsets.push(lf + 1);
      }
      const slice = source.slice(offsets[first] ?? source.length, offsets[last]);
      highlight(slice);
    }
    preRef.style.transform = `translate(${-scrollLeft}px, ${first * lineHeight - scrollTop}px)`;
  };
  createEffect(syncScroll);
  onMount(() => {
    if (!textareaRef || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      lineHeight = parseFloat(getComputedStyle(textareaRef!).lineHeight) || 20;
      syncScroll();
    });
    observer.observe(textareaRef);
    onCleanup(() => observer.disconnect());
  });

  const handleInput = (e: InputEvent) => {
    if (store.cleanAuthorityActive()) return;
    const source = (e.target as HTMLTextAreaElement).value;
    store.editDraft(source);
  };

  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.isComposing || store.cleanAuthorityActive()) return;
    if (e.key === "Tab" && !e.shiftKey && !e.altKey && !e.metaKey && !e.ctrlKey) {
      e.preventDefault();
      const textarea = textareaRef!;
      const start = textarea.selectionStart;
      const end = textarea.selectionEnd;
      const value = textarea.value;
      const newValue = value.substring(0, start) + "  " + value.substring(end);
      store.editDraft(newValue);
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
          <button type="button" class="toolbar-btn text-btn" onClick={() => store.editDraft(store.dslSource())}>{i18n.t("dsl.reload")}</button>
        </div>
      </Show>
      <Show when={store.authored()?.playback_gap}>
        {gap => <div class="dsl-clip-tools" role="status">{i18n.t("dsl.unavailable")} {gap().message}</div>}
      </Show>
      <Show when={placements.count() > 0}>
        <form class="dsl-clip-tools" tabIndex={-1} onSubmit={event => { event.preventDefault(); void move(event.currentTarget); }}
          onKeyDown={event => {
            if (event.key !== "Escape" || event.isComposing || applying() || !positionDraft()) return;
            event.preventDefault();
            event.stopPropagation();
            cancelMove();
          }}>
          <select aria-label={i18n.t("dsl.placement")} disabled={dirty() || applying() || !store.canSelectPlacement()}
            onChange={event => {
              if (!store.selectPlacement(Number(event.currentTarget.value))) {
                event.currentTarget.value = selected()?.toString() ?? "";
              }
            }}>
            <option value="" disabled hidden selected={selected() === null}>{i18n.t("dsl.placement")}</option>
            <For each={placements.rows()}>{row =>
              <For each={row.options()}>{item =>
                <option value={item.id} selected={selected() === item.id}>{item.label}</option>
              }</For>
            }</For>
          </select>
          <input ref={positionRef} aria-label={i18n.t("dsl.start")} placeholder="3:1" value={motion()?.start ?? ""}
            disabled={dirty() || applying() || positionBlocked() || selected() === null}
            readOnly={store.documentLoadPending}
            onInput={event => prepareMove(event.currentTarget.value)} />
          <button type="submit" class="toolbar-btn text-btn"
            disabled={dirty() || applying() || store.documentLoadPending || positionBlocked() || !motion()?.start.trim()}>
            {i18n.t("dsl.move")}
          </button>
          <Show when={positionDraft()}>
            <button type="button" class="toolbar-btn text-btn" disabled={applying()} onClick={cancelMove}>
              {i18n.t("dialog.cancel")}
            </button>
          </Show>
        </form>
      </Show>
      <div class="dsl-editor-container" classList={{ "dsl-windowed": windowed() }}>
        {/* Highlighted layer (behind) */}
        <pre
          ref={element => { preRef = element; highlight = createOcpHighlighter(element); }}
          class="dsl-highlight-layer"
        />

        {/* Input layer (on top, transparent text) */}
        <textarea
          ref={textareaRef}
          class="dsl-textarea dsl-input-layer"
          value={localSource()}
          readOnly={store.cleanAuthorityActive()}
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
