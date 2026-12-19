/**
 * The History tab: the open project's edit history, newest first, loaded a
 * page (64 entries) at a time. Clicking an entry moves the history cursor
 * there; the header shows the space the history occupies and clears older
 * entries on request.
 */
import { For, Show, createEffect, createMemo, createSignal, on, onCleanup, onMount } from "solid-js";
import { store } from "../stores/project";
import { i18n, type I18nKey } from "../stores/i18n";
import * as api from "../stores/api";
import type { HistoryFailure, HistoryRefusal, UndoHistoryEntry, UndoScope } from "../stores/api";
import { authorName, entryText as historyEntryText } from "../stores/historyText";
import { bytesText } from "../utils/bytesText";
import { measureHistory } from "../utils/historyTiming";
import { historyStorage } from "../stores/historyStorage";
import { confirm } from "../stores/fileDialogs";
import "./HistoryPanel.css";

/** What "Clear older history" keeps unless the person types another count. */
export const DEFAULT_KEEP = 1000;

function scopeLabel(scope: UndoScope): string {
  return i18n.t(`history.scope.${scope}` as Parameters<typeof i18n.t>[0]);
}

/** Why clearing older entries was refused. */
const REFUSAL_KEYS: Record<HistoryRefusal, I18nKey> = {
  agent_editing: "history.agentEditing",
  nothing_to_undo: "history.nothingToUndo",
  nothing_to_redo: "history.nothingToRedo",
};

/** Why clearing older entries could not rewrite the history. */
const FAILURE_KEYS: Record<HistoryFailure, I18nKey> = {
  not_synced: "history.failure.notSynced",
  in_batch: "history.failure.inBatch",
  not_journaled: "history.failure.notJournaled",
  io: "history.failure.io",
};

/** The localized failure; an I/O failure appends the operating system's text when there is one. */
function failureText(reason: HistoryFailure, detail?: string): string {
  if (reason === "io" && detail) return i18n.t("history.failure.ioDetail", { detail });
  return i18n.t(FAILURE_KEYS[reason]);
}

const timestampOptions: Intl.DateTimeFormatOptions = {
  month: "short", day: "numeric", hour: "2-digit", minute: "2-digit",
};

/** An entry's time in the app's language, not the system's. */
export function formatTimestamp(timestamp: number, formatter?: Intl.DateTimeFormat): string {
  const date = new Date(timestamp);
  if (timestamp <= 0 || !Number.isFinite(date.getTime())) return "";
  return (formatter ?? new Intl.DateTimeFormat(i18n.locale(), timestampOptions)).format(date);
}

function entryText(entry: UndoHistoryEntry): string {
  return historyEntryText(entry, { properties: store.project.properties });
}

export function HistoryPanel() {
  const started = performance.now();
  const switched = performance.getEntriesByName?.("history:switch", "mark").at(-1) as PerformanceMark | undefined;
  performance.clearMarks?.("history:switch");
  const format = createMemo(() => new Intl.DateTimeFormat(i18n.locale(), timestampOptions));
  const [keep, setKeep] = createSignal(DEFAULT_KEEP);
  const [clearing, setClearing] = createSignal(false);
  const [report, setReport] = createSignal<string | null>(null);

  let closed = false;
  onCleanup(() => { closed = true; });
  onMount(() => {
    measureHistory("mount", started);
    if (switched) measureHistory("switch-to-mount", switched.startTime, switched.detail);
    onCleanup(store.watchHistory());
    if (typeof requestAnimationFrame === "function") {
      let frame = requestAnimationFrame(() => {
        frame = requestAnimationFrame(() => {
          measureHistory("first-frame", switched?.startTime ?? started, switched?.detail);
        });
      });
      onCleanup(() => cancelAnimationFrame(frame));
    }
  });
  // Revisions can merge into the latest level while growing the journal.
  createEffect(on(() => [store.documentIdentity().generation, store.documentRevision()], () => void historyStorage.refresh()));

  const view = () => store.historyView();
  const hasOlder = () => (view().entries.at(-1)?.index ?? 1) > 1;
  const droppable = () => Math.max(0, Math.min(view().applied, view().total - keep()));

  createEffect(on(() => store.documentIdentity().generation, () => setReport(null), { defer: true }));

  async function clearOlder() {
    const count = droppable();
    if (count <= 0 || clearing()) return;
    const page = view();
    const revision = store.documentRevision();
    const generation = store.documentIdentity().generation;
    const retained = keep();
    const current = () => !store.documentLoadPending && generation === store.documentIdentity().generation
      && revision === store.documentRevision();
    setClearing(true);
    try {
      const confirmed = await confirm(
        i18n.t("history.clearConfirm", { count: String(count) }),
        { title: i18n.t("history.clearOlder") },
      );
      if (!confirmed || closed || !current() || view() !== page || keep() !== retained) return;
      const outcome = await api.historyClearOlder(retained, revision, page.total, page.applied);
      if (!current()) return;
      if (outcome.status === "refused") {
        setReport(i18n.t(REFUSAL_KEYS[outcome.reason]));
        return;
      }
      if (outcome.status === "failed") {
        store.setError(failureText(outcome.reason, outcome.detail));
        return;
      }
      setReport(i18n.t("history.cleared", {
        count: String(outcome.dropped),
        size: bytesText(outcome.freed),
      }));
      historyStorage.adopt(outcome.info);
      await store.refreshAfterPrune();
    } catch (error) {
      if (!closed && current()) store.setError(String(error));
    } finally {
      setClearing(false);
    }
  }

  return (
    <section class="history-panel" aria-label={i18n.t("history.title")}>
      <header class="history-header">
        <span class="history-summary">
          {i18n.t("history.summary", { count: String(view().total) })}
          <Show
            when={historyStorage.info()?.journaled}
            fallback={<span class="history-size">{i18n.t("history.notJournaled")}</span>}
          >
            <span class="history-size" data-history-bytes={historyStorage.info()?.bytes}>
              {i18n.t("history.size", { size: bytesText(historyStorage.info()?.bytes ?? 0) })}
            </span>
          </Show>
        </span>
        <Show when={historyStorage.overNotice()}>
          <span class="history-notice" role="status">
            {i18n.t("history.sizeNotice", { size: bytesText(historyStorage.info()?.bytes ?? 0) })}
          </span>
        </Show>
        <span class="history-clear">
          <label>
            {i18n.t("history.keepNewest")}
            <input
              type="number"
              min="0"
              step="1"
              value={keep()}
              aria-label={i18n.t("history.keepNewest")}
              onInput={(event) => {
                const next = Math.floor(Number(event.currentTarget.value));
                if (Number.isFinite(next) && next >= 0) setKeep(next);
              }}
            />
          </label>
          <button
            class="history-clear-button"
            disabled={clearing() || droppable() === 0}
            onClick={() => void clearOlder()}
          >{i18n.t("history.clearOlder")}</button>
        </span>
        <Show when={report()}>
          {(line) => <span class="history-report">{line()}</span>}
        </Show>
      </header>
      <Show
        when={view().entries.length > 0}
        fallback={<p class="undo-history-empty">{i18n.t("history.empty")}</p>}
      >
        <ol class="undo-history-list">
          <For each={view().entries}>
            {(entry) => (
              <li>
                <button
                  class="undo-history-entry"
                  classList={{
                    applied: entry.applied,
                    redo: !entry.applied,
                    current: entry.index === view().applied,
                  }}
                  data-level={entry.index}
                  aria-label={i18n.t("history.jump", { level: String(entry.index) })}
                  onClick={() => void store.restoreUndoLevel(entry.index, entry)}
                >
                  <span class="undo-history-index">{entry.index}</span>
                  <span class="undo-history-name">
                    {entryText(entry)}
                    <span class="history-author"> ({authorName(entry.author)})</span>
                  </span>
                  <span class="undo-history-scopes">
                    <For each={entry.scopes}>
                      {(scope) => (
                        <span class="undo-history-scope" data-scope={scope}>
                          {scopeLabel(scope)}
                        </span>
                      )}
                    </For>
                  </span>
                  <span class="undo-history-time">{formatTimestamp(entry.timestamp, format())}</span>
                  <Show when={!entry.applied}>
                    <span class="undo-history-state">{i18n.t("history.redoAvailable")}</span>
                  </Show>
                </button>
              </li>
            )}
          </For>
          <Show
            when={hasOlder()}
            fallback={
              <li>
                <button
                  class="undo-history-entry history-start"
                  classList={{ current: view().applied === 0 }}
                  data-level={0}
                  onClick={() => void store.restoreUndoLevel(0)}
                >
                  <span class="undo-history-index">0</span>
                  <span class="undo-history-name">{i18n.t("history.start")}</span>
                </button>
              </li>
            }
          >
            <li>
              <button class="history-load-older" onClick={() => void store.loadOlderHistory()}>
                {i18n.t("history.loadOlder")}
              </button>
            </li>
          </Show>
        </ol>
      </Show>
    </section>
  );
}
