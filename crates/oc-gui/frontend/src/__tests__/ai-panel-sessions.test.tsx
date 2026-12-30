/**
 * The AI panel's saved conversations: the autosave announcement, the switcher
 * in the panel header, and the transcript a restored conversation paints.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Show } from "solid-js";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { askDialogMock, invokeMock, makeSavedFile, makeSnapshot, openStepGroups } from "./setup";
import { store } from "../stores/project";
import type { PlainEditReply } from "../stores/clipReply";
import { mountExternalProjectChanges } from "../stores/externalProjectChanges";
import { AiPanel } from "../components/AiPanel";
import { WorkspaceChooserDialog } from "../components/WorkspaceChooser";
import { TooltipLayer } from "../components/Tooltip";
import { isContextMenuOpen } from "../components/ContextMenu";
import { i18n } from "../stores/i18n";
import { aiSession } from "../stores/aiSession";
import { aiWorkspace } from "../stores/aiWorkspace";
import { workspaceStore } from "../stores/workspace";
import {
  compactionNotice,
  directoryOf,
  sessionCompaction,
  sessionList,
  loadedSession,
  updatedLabel,
  workspaceScope,
  type SessionCompaction,
  type SessionMeta,
  type SessionUsageSnapshot,
} from "../ai/sessions";
import { canContinue, canRetry, restoredTranscript, savedWireIndex, RESULT_SUMMARY_CHARS, userTurnOf, type ChatMessage } from "../ai/transcript";
import { ContextMenuLayer } from "../components/ContextMenu";
import { contextMeter } from "../stores/aiContext";
import { aiStats, hydrateSessionUsage, noteSentEstimate, recordTurn } from "../stores/aiStats";
import type { WireMessage } from "../ai/wire";
import type { MediaAttachment } from "../ai/media";
import type { ExternalCallEntry, ExternalActivityNotice } from "../ai/messageProtocol";
import { answerFakeTurn, cancelFakeTurn, resetFakeTurns, runFakeTurn, type TurnStartArgs } from "./helpers/fakeTurn";

const { handlers } = vi.hoisted(() => ({
  handlers: {} as Record<string, Array<(event: { payload: unknown }) => void>>,
}));

async function openAuditions() {
  openStepGroups();
  await waitFor(() => expect(document.querySelector(".ai-audition-detail")).not.toBeNull());
  for (const details of document.querySelectorAll<HTMLDetailsElement>(".ai-audition-detail")) {
    expect(details.open).toBe(false);
    details.open = true;
    fireEvent(details, new Event("toggle"));
  }
}

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    (handlers[name] ??= []).push(handler);
    return () => {};
  }),
}));

const CAPABILITIES = { text: true, audio_in: false, audio_out: false, native_tool_calling: true, streaming: true };

const CATALOG = {
  version: "fixture",
  providers: [
    {
      id: "google",
      name: "Google",
      kind: "gemini_interactions",
      hosts: ["generativelanguage.googleapis.com"],
      auth_providers: [],
      models: [
        { id: "gemini-4-argon", name: "Gemini 4 Argon", context: 200000, max_output: 32000, capabilities: CAPABILITIES, status: "active" },
      ],
    },
  ],
};

const CONFIG = {
  version: 2,
  active_provider: "google",
  providers: [
    { id: "google", name: "Google", kind: "gemini_interactions", auth: "api_key", auth_provider: null, oauth_allowed_hosts: [], endpoint: "https://generativelanguage.googleapis.com/v1beta/models/gemini-4-argon:generateContent", model: "gemini-4-argon", models: [], context_length: 200000, max_tokens: 32000, temperature: 0.3, thinking_level: "medium", capabilities: CAPABILITIES },
  ],
};

function session(overrides: Partial<SessionMeta> = {}): SessionMeta {
  return {
    id: "s1",
    title: "intro idea",
    created: "2026-10-28T09:00:00.000Z",
    updated: "2026-10-28T09:00:00.000Z",
    model: "gemini-4-argon",
    provider: "google",
    workspace_key: "3f2a1b0c",
    workspace: "/Users/me/songs",
    turns: 2,
    tokens: 400,
    ...overrides,
  };
}

function usageSnapshot(id: string, revision: number, input: number): SessionUsageSnapshot {
  return { session_id: id, incarnation: `life-${id}`, revision, pending_requests: 0,
    totals: { requests: 1, attempts: 1, input, output: 40, reasoning: 0,
      cached_input: 0, cache_input: 0, failed_attempts: 0, unknown_price_attempts: 0,
      unreported_usage_attempts: 0, interrupted_requests: 0, legacy_unknown: false,
      ttft_ms_sum: 100, ttft_count: 1, decode_tps_sum: 10, decode_tps_count: 1, costs: {} } };
}
function emitUsage(usage: SessionUsageSnapshot) {
  for (const handler of handlers.ai_stats ?? []) handler({ payload: {
    client_request_id: "background-request", purpose: "chat", model: "fixture", wire: "fixture", request_id: "provider",
    retries: 0, ttft_ms: 100, decode_ms: 100, wall_ms: 200, decode_tps: 10, wall_tps: 5,
    usage: { input: usage.totals.input, cached_input: null, output: 40, reasoning: 0 }, failed: false, cost: null,
    accounting: { session_id: usage.session_id, incarnation: usage.incarnation, revision: usage.revision, snapshot: usage, saved: true },
  } });
}

const CONVERSATION: WireMessage[] = [
  { role: "user", content: "make the kick punchier" },
  {
    role: "assistant",
    content: "Trying a gain cut.",
    tool_calls: [{ id: "call-1", type: "function", function: { name: "tracks_mix", arguments: '{"track":"kick","gain_db":-2}' } }],
  },
  { role: "tool", tool_call_id: "call-1", content: '{"ok":true,"notes":"gain -2 dB"}' },
  { role: "assistant", content: "Done: the kick is 2 dB quieter." },
];

/** Everything a test can steer; the mock below only reads it. */
const SNAPSHOT_BASE = { document_start: 11, revision: 2, content_epoch: 7, save_epoch: 3, workspace_epoch: 9 };

const backend = {
  sessions: [] as SessionMeta[],
  conversations: {} as Record<string, WireMessage[]>,
  projectPath: null as string | null,
  /** The workspace the backend reports, or `null` when nothing is chosen. */
  workspacePath: null as string | null,
  recents: [] as { name: string; path: string; opened: string }[],
  compacted: [] as Record<string, unknown>[],
  cleared: [] as Record<string, unknown>[],
  /** Whether the next `sessions_open` reports a compaction. */
  loadedCompacted: false,
  newCalls: [] as Record<string, unknown>[],
  /** The recalls the panel asked for, and the document they restore. */
  recalls: [] as { sessionId: string; index: number; undoEdits: boolean; confirmed: boolean; token?: unknown }[],
  recallSnapshot: { ...makeSnapshot(), revision: 1 } as PlainEditReply,
  /** Whether the next recall with undo asks before undoing others' edits. */
  needsConfirmation: false,
  /** The token a confirmation was shown for. */
  confirmationToken: { applied: 4, newest: 99 },
  /** Saved rows whose message recorded no history position, as `session:index`. */
  missingPositions: new Set<string>(),
  snapshot: null as Promise<unknown> | null,
  projectBase: null as typeof SNAPSHOT_BASE | null,
  /** The request and conversation of the most recent turn start. */
  lastTurn: null as { requestId: string; sessionId: string } | null,
  /** The turn the backend reports running, if any. */
  active: null as { request_id: string; session_id?: string | null } | null,
  /** Conversations the backend reports as compacted, and their earlier history. */
  compactedSessions: [] as string[],
  original: {} as Record<string, WireMessage[]>,
  chat: async (): Promise<unknown> => ({ role: "assistant", content: "Alright." }),
  transportPlaying: false,
  nativeMonitoring: false,
  liveSynthSounding: false,
};

function installBackend() {
  invokeMock.mockImplementation(async (command: string, args?: unknown) => {
    const typed = (args ?? {}) as Record<string, unknown>;
    switch (command) {
      case "ai_batch_recover": return null;
      case "load_ai_config": return CONFIG;
      case "ai_key_status": return true;
      case "ai_catalog": return CATALOG;
      case "ai_model_limits": return { provider_id: "google", model_id: "gemini-4-argon", bundled: null, overridden: null };
      case "ai_toolsets": return [];
      case "preview_saved_audition": return { mime: "audio/mpeg", base64: "SUQz" };
      case "open_saved_audition_render": return "http://127.0.0.1:38642/audition-render/fixture";
      case "claim_web_audio": return true;
      case "release_web_audio": return undefined;
      case "get_transport_state": return { playing: backend.transportPlaying, native_monitoring: backend.nativeMonitoring, live_synth_sounding: backend.liveSynthSounding };
      case "ai_tools": return [];
      case "ai_build_context": return { dsl_context: '@project "Test Project"\n  tempo: 128\n' };
      case "sessions_snapshot": return backend.snapshot ?? {};
      case "ai_turn_start": {
        backend.lastTurn = { requestId: String(typed.requestId), sessionId: String(typed.sessionId) };
        return runFakeTurn(typed as unknown as TurnStartArgs, { chat: async () => backend.chat() });
      }
      case "ai_turn_answer": return answerFakeTurn(String(typed.requestId), String(typed.callId), typed.decision as never);
      case "ai_turn_questions": return [];
      case "ai_cancel": cancelFakeTurn(String(typed.requestId ?? "")); return undefined;
      case "ai_tool_result": return null;
      case "get_project":
        if (backend.projectBase && typed.ifChangedSince && Object.entries(backend.projectBase)
          .every(([k, value]) => (typed.ifChangedSince as Record<string, unknown>)[k] === value))
          return null;
        return { ...makeSnapshot(), ...backend.projectBase, file_path: backend.projectPath };
      case "workspace_current":
        return {
          path: backend.workspacePath,
          name: backend.workspacePath ? backend.workspacePath.split("/").pop() ?? null : null,
          detached: backend.workspacePath === null,
          projects: [],
          selection_epoch: backend.projectBase?.workspace_epoch,
        };
      case "workspaces_list": return backend.recents;
      case "workspace_open": {
        backend.workspacePath = String(typed.path);
        return {
          path: backend.workspacePath,
          name: backend.workspacePath.split("/").pop() ?? null,
          detached: false,
          projects: [],
        };
      }
      // A command answer arrives as fresh objects, as a JSON round trip does.
      // With a workspace chosen the backend scopes the list to it, exactly as
      // `sessions_list` does without a `project` argument.
      case "sessions_start": return null;
      case "sessions_list": {
        const place = backend.workspacePath;
        const listed = place === null
          ? backend.sessions
          : backend.sessions.filter((entry) => entry.workspace === place);
        return listed.map((entry) => ({ ...entry }));
      }
      case "sessions_load":
      case "sessions_open": {
        const meta = backend.sessions.find((entry) => entry.id === typed.id);
        if (!meta) throw "no session";
        const messages = backend.conversations[meta.id] ?? [];
        return {
          meta: { ...meta },
          messages,
          skipped: 0,
          compacted: backend.compactedSessions.includes(meta.id) || backend.loadedCompacted,
          start: 0,
          total: messages.length,
          revision: "0",
          older_tokens: 0, state: [],
        };
      }
      case "sessions_original": {
        return { messages: backend.original[String(typed.id)] ?? [], compactions: 1 };
      }
      case "sessions_new": {
        backend.newCalls.push(typed);
        const parent = backend.sessions.find((entry) => entry.id === typed.parent);
        const meta = session({
          id: `n${backend.sessions.length + 1}`,
          title: parent ? `${parent.title} (fork)` : String(typed.title ?? "New session"),
          parent: parent?.id ?? null,
        });
        backend.sessions = [meta, ...backend.sessions];
        const inherited = parent ? [...(backend.conversations[parent.id] ?? [])] : [];
        backend.conversations[meta.id] = typeof typed.through === "number"
          ? inherited.slice(0, typed.through)
          : inherited;
        return meta;
      }
      case "sessions_rename": {
        const meta = backend.sessions.find((entry) => entry.id === typed.id)!;
        meta.title = String(typed.title);
        return meta;
      }
      case "sessions_set_permission": {
        const meta = backend.sessions.find((entry) => entry.id === typed.id);
        if (!meta) throw "no session";
        meta.permission = typed.permission as SessionMeta["permission"];
        return { ...meta };
      }
      case "sessions_delete":
        backend.sessions = backend.sessions.filter((entry) => entry.id !== typed.id);
        return undefined;
      case "ai_recall": {
        const sessionId = String(typed.sessionId);
        const index = Number(typed.index);
        const undoEdits = typed.undoEdits === true;
        const confirmed = typed.confirmed === true;
        backend.recalls.push({
          sessionId, index, undoEdits, confirmed,
          ...(typed.token === undefined ? {} : { token: typed.token }),
        });
        const conversation = backend.conversations[sessionId] ?? [];
        const cut = conversation[index];
        if (undoEdits && backend.missingPositions.has(`${sessionId}:${index}`)) {
          return { status: "refused", reason: "no_recorded_position" };
        }
        if (undoEdits && !confirmed && backend.needsConfirmation) {
          return {
            status: "needs_confirmation",
            others: [{ author: { kind: "person" }, count: 3 }],
            more_edits: 2,
            token: backend.confirmationToken,
          };
        }
        if (undoEdits && confirmed && typed.token === undefined) {
          return { status: "refused", reason: "edits_changed" };
        }
        backend.conversations[sessionId] = conversation.slice(0, index);
        return {
          status: "recalled",
          kept: index,
          message: {
            content: typeof cut?.content === "string" ? cut.content : "",
            ...(cut?.media?.length ? { media: cut.media } : {}),
          },
          ...(undoEdits ? { snapshot: backend.recallSnapshot } : {}),
        };
      }
      case "ai_active_turn": return backend.active;
      case "sessions_clear_history":
        backend.cleared.push(typed);
        return { sessions: 1, dropped_records: 12, removed_assets: 1, freed_bytes: 4096 };
      case "sessions_compact":
        backend.compacted.push(typed);
        return {
          id: typed.id,
          compacted_at: "2026-10-29T08:30:00.000Z",
          messages: [],
          dropped_from: 2,
          dropped_to: 26,
          tokens_before: 12400,
          tokens_after: 1800,
          retained_pairs: 6,
        };
      default: return makeSnapshot();
    }
  });
}

/** Deliver one `ai_session` payload to the listeners the panel registered. */
function emitSession(payload: unknown) {
  for (const handler of handlers.ai_session ?? []) handler({ payload });
}

const panel = () => <><AiPanel /><TooltipLayer /><ContextMenuLayer /></>;
const input = () => document.querySelector(".ai-input") as HTMLInputElement;
const sendButton = () => document.querySelector(".ai-send-btn") as HTMLButtonElement;
const switcher = () => document.querySelector(".ai-session-current") as HTMLButtonElement;
const openTitle = () => document.querySelector(".ai-session-current-title")?.textContent ?? "";
const rowTitles = () => [...document.querySelectorAll(".ai-session-row-title")].map((node) => node.textContent);
const toolRows = () => {
  openStepGroups();
  return [...document.querySelectorAll(".ai-message.tool .ai-tool-result")];
};
const messagesOf = (role: string) => [...document.querySelectorAll(`.ai-message.${role}`)];
const messageRows = () => {
  openStepGroups();
  return [...document.querySelectorAll(".ai-messages .ai-message")] as HTMLElement[];
};

/** A promise the test resolves when it wants the provider to answer. */
function held() {
  let resolve!: (value: unknown) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

async function mountPanel() {
  await store.initProject();
  const view = render(panel);
  await waitFor(() => expect(invokeMock.mock.calls.some(([command]) => command === "sessions_list")).toBe(true));
  await waitFor(() => expect(invokeMock.mock.calls.some(([command]) => command === "ai_tools")).toBe(true));
  return view;
}

/** Mount a panel on the already loaded document, as moving the panel does. */
async function remountPanel() {
  const lists = () => invokeMock.mock.calls.filter(([command]) => command === "sessions_list").length;
  const before = lists();
  const view = render(panel);
  await waitFor(() => expect(lists()).toBeGreaterThan(before));
  return view;
}

async function openSwitcher() {
  fireEvent.click(switcher());
  await waitFor(() => expect(document.querySelector(".ai-session-list")).toBeTruthy());
  // The list command is answered asynchronously; wait for its rows.
  await waitFor(() => expect(document.querySelectorAll(".ai-session-row")).toHaveLength(backend.sessions.length));
}

function rowAction(title: string, action: "Rename" | "Fork" | "Compact" | "Delete"): HTMLElement {
  const row = screen.getByText(title).closest(".ai-session-row") as HTMLElement;
  fireEvent.contextMenu(row);
  return screen.getByRole("menuitem", { name: action });
}

beforeEach(() => {
  askDialogMock.mockReset();
  invokeMock.mockReset();
  backend.sessions = [session({ id: "s1", title: "intro idea", updated: "2026-10-28T09:00:00.000Z" })];
  backend.conversations = { s1: [{ role: "user", content: "an intro" }, { role: "assistant", content: "Here is an intro." }] };
  backend.projectPath = null;
  backend.workspacePath = null;
  backend.recents = [
    { name: "songs", path: "/Users/me/songs", opened: "2026-10-29T09:00:00.000Z" },
    { name: "other", path: "/Users/me/other", opened: "2026-10-28T09:00:00.000Z" },
  ];
  backend.compacted = [];
  backend.cleared = [];
  backend.loadedCompacted = false;
  backend.newCalls = [];
  backend.recalls = [];
  backend.recallSnapshot = { ...makeSnapshot(), revision: 1 };
  backend.needsConfirmation = false;
  backend.confirmationToken = { applied: 4, newest: 99 };
  backend.missingPositions = new Set();
  backend.snapshot = null;
  backend.projectBase = null;
  backend.lastTurn = null;
  backend.active = null;
  backend.compactedSessions = [];
  backend.original = {};
  backend.chat = async () => ({ role: "assistant", content: "Alright." });
  backend.transportPlaying = false;
  backend.nativeMonitoring = false;
  backend.liveSynthSounding = false;
  i18n.setLocale("en");
  aiSession.reset();
  workspaceStore.reset();
  resetFakeTurns();
  for (const name of Object.keys(handlers)) delete handlers[name];
  installBackend();
});

afterEach(() => {
  cleanup();
  resetFakeTurns();
  aiSession.reset();
  vi.restoreAllMocks();
});

describe("Explicit desktop conversations", () => {
  const fresh = () => document.querySelector(".ai-session-new") as HTMLButtonElement;
  const empty = () => session({
    id: "empty", title: "New session", workspace: "/music", project_path: "/music/song.ocp",
    turns: 0, tokens: 0, provider: "", model: "",
  });
  const interceptStart = (reply: () => Promise<unknown>) => {
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, args?: unknown) =>
      command === "sessions_start" ? reply() : original(command, args));
  };

  it("selects one bound empty conversation only on New, without a turn or provider", async () => {
    backend.sessions = [];
    backend.projectPath = empty().project_path!;
    const gate = held();
    interceptStart(() => gate.promise);
    await mountPanel();
    const starts = () => invokeMock.mock.calls.filter(([command]) => command === "sessions_start");
    expect(starts()).toHaveLength(0);
    fireEvent.click(fresh());
    expect(fresh().disabled).toBe(true);
    fresh().disabled = false;
    fireEvent.click(fresh());
    expect(starts()).toEqual([["sessions_start", { selection: {
      project: backend.projectPath, workspace: "/music", revision: store.documentRevision(),
      previous: null, turnActive: false,
    } }]]);
    gate.resolve(empty());
    await waitFor(() => expect(aiSession.open()).toBe("empty"));
    expect(openTitle()).toBe("New session");
    // A fast host can finish before the second click of a double click.
    fireEvent.click(fresh(), { detail: 2 });
    expect(starts()).toHaveLength(1);
    expect(messageRows()).toHaveLength(0);
    expect(backend.newCalls).toHaveLength(0);
    expect(invokeMock.mock.calls.some(([command]) => command === "ai_turn_start")).toBe(false);
  });

  it("does not let an earlier panel restore erase the new selection", async () => {
    backend.projectPath = empty().project_path!;
    aiSession.setOpen("s1");
    const gate = held();
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, args?: unknown) =>
      command === "sessions_open" ? gate.promise : original(command, args));
    interceptStart(async () => empty());
    await mountPanel();
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_open", { id: "s1" }));
    fireEvent.click(fresh());
    await waitFor(() => expect(aiSession.open()).toBe("empty"));
    gate.resolve(null);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(aiSession.open()).toBe("empty");
    expect(openTitle()).toBe("New session");
  });

  it.each(["restore", "new"])("keeps New when the remembered conversation and New overlap, %s finishes first", async first => {
    backend.projectPath = empty().project_path!;
    const scope = "/music\n/music/song.ocp";
    aiSession.rememberOpen(scope, "s1");
    const restore = held();
    const start = held();
    const original = invokeMock.getMockImplementation()!;
    const page = await original("sessions_open", { id: "s1" });
    invokeMock.mockImplementation((command: string, args?: unknown) =>
      command === "sessions_open" ? restore.promise : original(command, args));
    interceptStart(() => start.promise);
    await mountPanel();
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_open", { id: "s1" }));
    expect(aiSession.open()).toBeNull();
    fireEvent.click(fresh());
    expect(invokeMock).toHaveBeenCalledWith("sessions_start", {
      selection: expect.objectContaining({ previous: null, restoring: "s1" }),
    });
    if (first === "restore") {
      restore.resolve(page);
      await new Promise(resolve => setTimeout(resolve, 0));
      start.resolve(empty());
    } else {
      start.resolve(empty());
      await waitFor(() => expect(aiSession.open()).toBe("empty"));
      restore.resolve(page);
    }
    await waitFor(() => expect(fresh().disabled).toBe(false));
    expect(aiSession.open()).toBe("empty");
    expect(aiSession.rememberedOpen(scope)).toBe("empty");
    expect(openTitle()).toBe("New session");
    expect(messageRows()).toHaveLength(0);
  });

  it("leaves the selected transcript and draft alone when the host refuses", async () => {
    aiSession.setOpen("s1");
    interceptStart(() => Promise.reject({ kind: "conflict", message: "Check the open project." }));
    await mountPanel();
    await waitFor(() => expect(messageRows()).toHaveLength(2));
    fireEvent.input(input(), { target: { value: "keep this draft" } });
    fireEvent.click(fresh());
    await waitFor(() => expect(document.querySelector(".ai-session-error")?.textContent).toContain("Check the open project."));
    expect(aiSession.open()).toBe("s1");
    expect(input().value).toBe("keep this draft");
    expect(messageRows()).toHaveLength(2);
    expect(fresh().disabled).toBe(false);
  });

  it("ignores a late selection from the previous workspace", async () => {
    backend.projectPath = empty().project_path!;
    const gate = held();
    interceptStart(() => gate.promise);
    await mountPanel();
    fireEvent.click(fresh());
    await workspaceStore.open("/music/other");
    gate.resolve(empty());
    await waitFor(() => expect(fresh().disabled).toBe(false));
    expect(aiSession.open()).toBeNull();
    expect(openTitle()).not.toBe("New session");
  });

  it.each([false, true])("remembers a New conversation when the panel closes before its reply (prior=%s)", async (prior) => {
    backend.projectPath = empty().project_path!;
    const scope = "/music\n/music/song.ocp";
    if (prior) aiSession.setOpenScoped(scope, "s1");
    else backend.sessions = [];
    const gate = held();
    interceptStart(() => gate.promise);
    const view = await mountPanel();
    if (prior) await waitFor(() => expect(openTitle()).toBe("intro idea"));
    fireEvent.click(fresh());
    view.unmount();
    const created = empty();
    backend.sessions = [created, ...backend.sessions];
    gate.resolve(created);
    await waitFor(() => expect(aiSession.open()).toBe("empty"));
    expect(aiSession.rememberedOpen(scope)).toBe("empty");
    const again = await remountPanel();
    await waitFor(() => expect(openTitle()).toBe("New session"));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_open", { id: "empty" }));
    again.unmount();
  });

  it.each([false, true])("keeps the native lock on New while another panel mounts (prior=%s)", async (prior) => {
    backend.projectPath = empty().project_path!;
    const scope = "/music\n/music/song.ocp";
    if (prior) aiSession.setOpenScoped(scope, "s1");
    else backend.sessions = [];
    const gate = held();
    let nativeSelected: string | null = prior ? "s1" : null;
    let finishOldRestore: (() => void) | undefined;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, args?: unknown) => {
      if (command === "sessions_start") {
        const created = empty();
        backend.sessions = [created, ...backend.sessions];
        nativeSelected = created.id;
        return gate.promise;
      }
      if (command === "sessions_open") {
        const id = (args as { id: string }).id;
        if (id === "s1" && nativeSelected === "empty") {
          // Native keeps the same lock when the panel opens the current id.
          // An old restore that starts here could publish after that open.
          const previous = nativeSelected;
          return new Promise(resolve => {
            finishOldRestore = () => {
              if (nativeSelected === previous) nativeSelected = id;
              resolve(original(command, args));
            };
          });
        }
        nativeSelected = id;
      }
      return original(command, args);
    });
    const first = await mountPanel();
    if (prior) await waitFor(() => expect(openTitle()).toBe("intro idea"));
    const opens = () => invokeMock.mock.calls.filter(([command]) => command === "sessions_open").length;
    const before = opens();
    fireEvent.click(fresh());
    expect(nativeSelected).toBe("empty");
    first.unmount();
    await remountPanel();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(opens()).toBe(before);
    gate.resolve(empty());
    await waitFor(() => expect(openTitle()).toBe("New session"));
    expect(invokeMock).toHaveBeenCalledWith("sessions_open", { id: "empty" });
    finishOldRestore?.();
    await Promise.resolve();
    expect(nativeSelected).toBe("empty");
    expect(aiSession.rememberedOpen(scope)).toBe("empty");
  });

  it("restores the cached conversation after a pending New is refused", async () => {
    backend.projectPath = empty().project_path!;
    aiSession.rememberOpen("/music\n/music/song.ocp", "s1");
    const gate = held();
    interceptStart(() => gate.promise);
    const first = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    fireEvent.click(fresh());
    first.unmount();
    await remountPanel();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(invokeMock.mock.calls.filter(([command]) => command === "sessions_open")).toHaveLength(1);

    gate.reject({ kind: "conflict", message: "Check the open project." });
    await waitFor(() => expect(invokeMock.mock.calls.filter(([command]) => command === "sessions_open")).toHaveLength(2));
    await waitFor(() => expect(messageRows()).toHaveLength(2));
    expect(openTitle()).toBe("intro idea");
  });

  it("clears the untitled composer when New finishes after moving the panel", async () => {
    backend.sessions = [];
    const gate = held();
    interceptStart(() => gate.promise);
    const first = await mountPanel();
    fireEvent.input(input(), { target: { value: "Untitled draft" } });
    fireEvent.click(fresh());
    first.unmount();
    await remountPanel();
    expect(input()).toHaveValue("Untitled draft");
    gate.resolve(null);
    await waitFor(() => expect(input()).toHaveValue(""));
    expect(aiSession.open()).toBeNull();
  });

  it("rejects a disposed panel's New reply after replacing the same project path", async () => {
    backend.projectPath = empty().project_path!;
    const gate = held();
    interceptStart(() => gate.promise);
    const first = await mountPanel();
    fireEvent.click(fresh());
    first.unmount();
    const generation = store.documentIdentity().generation;
    await store.initProject();
    expect(store.documentIdentity().generation).not.toBe(generation);
    gate.resolve(empty());
    await gate.promise;
    expect(aiSession.open()).toBeNull();
    expect(aiSession.rememberedOpen("/music\n/music/song.ocp")).toBeNull();
  });

  it("keeps a later explicit switch when a New reply reaches the disposed panel", async () => {
    backend.projectPath = empty().project_path!;
    backend.sessions.push(session({ id: "s2", title: "Other session", project_path: backend.projectPath }));
    const gate = held();
    interceptStart(() => gate.promise);
    const first = await mountPanel();
    fireEvent.click(fresh());
    first.unmount();
    await remountPanel();
    await openSwitcher();
    fireEvent.click(screen.getByText("Other session"));
    await waitFor(() => expect(openTitle()).toBe("Other session"));
    backend.sessions.push(empty());
    gate.resolve(empty());
    await gate.promise;
    expect(aiSession.open()).toBe("s2");
    expect(openTitle()).toBe("Other session");
  });
});

describe("AI panel session announcements", () => {
  it("shows a compaction the backend performed on its own", async () => {
    aiSession.setOpen("s1");
    const view = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    await waitFor(() => expect(handlers.ai_session?.length).toBe(1));
    expect(view.container.textContent ?? "").not.toContain("Conversation compacted");

    emitSession({
      session_id: "s1",
      compacted: true,
      provider: "google",
      model: "gemini-4-argon",
      dropped_from: 0,
      dropped_to: 24,
      tokens_before: 12400,
      tokens_after: 1800,
      retained_pairs: 6,
      messages: [{ role: "user", content: "summary" }],
    });

    await waitFor(() => expect(view.container.textContent ?? "").toContain("Conversation compacted: 24 messages"));
    expect(view.container.textContent).toContain("12400 → 1800 tokens");
    expect(view.container.textContent).toContain("6 recent tool calls kept as text");
  });

  it("says which archive files an audition turn evicted", async () => {
    aiSession.setOpen("s1");
    const view = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    await waitFor(() => expect(handlers.ai_session?.length).toBe(1));

    emitSession({
      session_id: "s1",
      evicted: [
        { dir: "audition-media", file: "ab12.wav", bytes: 2_000_000 },
        { dir: "audition-renders", file: "cd34.wav", bytes: 6_000_000 },
      ],
    });

    await waitFor(() =>
      expect(view.container.textContent ?? "").toContain("removed 2 file(s)"),
    );
    expect(view.container.textContent).toContain("audition-media/ab12.wav");
    expect(view.container.textContent).toContain("audition-renders/cd34.wav");
  });

  it("keeps another conversation's notices out of the transcript", async () => {
    aiSession.setOpen("s1");
    const view = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    emitSession({
      session_id: "s2",
      compacted: true,
      provider: "google",
      model: "gemini-4-argon",
      dropped_from: 0,
      dropped_to: 24,
      tokens_before: 12400,
      tokens_after: 1800,
      retained_pairs: 6,
      messages: [{ role: "user", content: "summary" }],
    });
    emitSession({
      session_id: "s2",
      evicted: [{ dir: "audition-media", file: "ab12.wav", bytes: 2_000_000 }],
    });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(view.container.textContent ?? "").not.toContain("Conversation compacted");
    expect(view.container.textContent ?? "").not.toContain("removed 1 file(s)");
  });

  it("ignores an event that is not a compaction", async () => {
    const view = await mountPanel();
    await waitFor(() => expect(handlers.ai_session?.length).toBe(1));
    emitSession({ session_id: "x", compacted: false, tokens_before: 1, tokens_after: 1 });
    emitSession(null);
    await new Promise(resolve => setTimeout(resolve, 10));
    expect(view.container.textContent ?? "").not.toContain("Conversation compacted");
  });

  it("renders live external agent toolcalls unfolded and updates in place by operation id", async () => {
    aiSession.setOpen("s1");
    const view = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    await waitFor(() => expect(handlers.ai_session?.length).toBe(1));

    // Unrelated session activity is ignored.
    emitSession({
      external_activity: {
        session_id: "s2",
        operation: "op-other",
        source: "terminal",
        status: "running",
        revision: 1,
        calls: [{ tool: "project_get", ok: true, warnings: 0, changed: false }],
      },
    });
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(view.container.querySelectorAll(".ai-tool-source-badge")).toHaveLength(0);

    // Live running external toolcall appears immediately, unfolded (not in .ai-step-group).
    emitSession({
      external_activity: {
        session_id: "s1",
        operation: "op-1",
        source: "terminal",
        status: "running",
        revision: 3,
        calls: [{ tool: "project_edit", args_preview: '{"path":"project"}', ok: true, warnings: 0, changed: false }],
      },
    });
    await waitFor(() =>
      expect(view.container.querySelectorAll(".ai-tool-source-badge")).toHaveLength(1),
    );
    expect(view.container.querySelectorAll(".ai-step-group")).toHaveLength(0);
    expect(view.container.querySelectorAll('.ai-tool-status-label[data-status="running"]')).toHaveLength(1);
    expect(view.container.textContent).toContain("[ocp]");
    expect(view.container.textContent).toContain("Edit");

    // Completion with the same operation id updates in place rather than duplicating.
    emitSession({
      external_activity: {
        session_id: "s1",
        operation: "op-1",
        source: "terminal",
        status: "done",
        revision: 4,
        calls: [{
          tool: "project_edit",
          args_preview: '{"path":"project"}',
          ok: true,
          result_preview: '{"changed":true}',
          warnings: 0,
          changed: true,
        }],
      },
    });
    await waitFor(() =>
      expect(view.container.querySelectorAll('.ai-tool-status-label[data-status="running"]')).toHaveLength(0),
    );
    expect(view.container.querySelectorAll(".ai-tool-source-badge")).toHaveLength(1);
    expect(view.container.querySelectorAll(".ai-step-group")).toHaveLength(0);

    // A second HTTP call renders as its own separate unfolded card (never folded into a step group).
    emitSession({
      external_activity: {
        session_id: "s1",
        operation: "http-1",
        source: "http",
        status: "failed",
        revision: 4,
        calls: [{
          tool: "audition_range",
          ok: false,
          error_code: "render_failed",
          error_message: "clip out of range",
          warnings: 0,
          changed: false,
        }],
      },
    });
    await waitFor(() =>
      expect(view.container.querySelectorAll(".ai-tool-source-badge")).toHaveLength(2),
    );
    expect(view.container.querySelectorAll(".ai-step-group")).toHaveLength(0);
    expect(view.container.textContent).toContain("[http]");
    expect(view.container.textContent).toMatch(/audition/i);
    expect(view.container.querySelector('.ai-tool-status-label[data-status="failed"]')).toHaveTextContent("Failed");
  });

  it("keeps scoped terminal edit summaries through completion and conversation restore", async () => {
    aiSession.setOpen("s1");
    const view = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    await waitFor(() => expect(handlers.ai_session?.length).toBe(1));

    const single = {
      operation: "notes-edit", source: "terminal" as const, revision: 4,
      calls: [{
        tool: "edit", args_preview: '{"op":"transform_notes","selector":"clip(line).instrument(voice)"}',
        ok: true, changed: true, warnings: 0,
      }],
    };
    const batch = {
      operation: "batch-edit", source: "terminal" as const, revision: 5,
      calls: [{
        tool: "edit", args_preview: JSON.stringify({
          op: "batch", selector: "project", changes: [
            { op: "replace", selector: "clip(line).instrument(voice)", dsl: "[dsl: 50 bytes]" },
            { op: "transform_points", selector: "clip(level)" },
          ],
        }),
        ok: true, changed: true, warnings: 0,
      }],
    };
    const summaries = (container: HTMLElement) =>
      [...container.querySelectorAll(".ai-tool-name")].map(row => row.textContent);
    const expected = [
      "Edit notes · clip(line).instrument(voice)",
      "Batch edit · Replace selection · clip(line).instrument(voice) · Edit automation points · clip(level)",
    ];
    for (const activity of [single, batch]) {
      emitSession({ external_activity: { ...activity, session_id: "s1", status: "running" } });
      expect(view.container.querySelectorAll('.ai-tool-status-label[data-status="running"]')).toHaveLength(1);
      emitSession({ external_activity: { ...activity, session_id: "s1", status: "done" } });
      expect(view.container.querySelectorAll('.ai-tool-status-label[data-status="running"]')).toHaveLength(0);
    }
    expect(summaries(view.container)).toEqual(expected);
    expect(view.container.querySelectorAll(".ai-step-group")).toHaveLength(0);

    for (const activity of [single, batch]) {
      backend.conversations.s1.push({
        role: "user", content: "External terminal activity",
        message_meta: { version: 1, kind: "host_notice", notice: { kind: "external_activity", ...activity } },
      });
    }
    view.unmount();
    const reopened = await remountPanel();
    await waitFor(() => expect(summaries(reopened.container)).toEqual(expected));
    expect(reopened.container.querySelectorAll(".ai-tool-source-badge")).toHaveLength(2);
    expect(reopened.container.querySelectorAll(".ai-step-group")).toHaveLength(0);
  });

  it("keeps plain descriptions and individual outcomes for every call live and after reopening", async () => {
    aiSession.setOpen("s1");
    const view = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    await waitFor(() => expect(handlers.ai_session?.length).toBe(1));

    const selector = "clip(line).instrument(voice)";
    const scopedEdit = { tool: "edit", args_preview: JSON.stringify({ op: "transform_notes", selector }) };
    const longDescription = `${"调".repeat(159)}🎵`;
    const calls: ExternalCallEntry[] = [
      { tool: "project_get", description: longDescription, ok: true, status: "done" },
      { ...scopedEdit, description: "Tighten the <b>voice</b> phrase", ok: false, status: "rolled_back" },
      { ...scopedEdit, description: " ", ok: false, status: "failed", error_code: "unknown_note" },
      { ...scopedEdit, description: `${longDescription}音`, ok: false, status: "skipped" },
      { tool: "project_get", description: "Read the updated arrangement", ok: false, status: "cancelled" },
    ];
    const expected = [
      [longDescription, "Done"],
      ["Tighten the <b>voice</b> phrase", "Rolled back"],
      [`Edit notes · ${selector}`, "Failed"],
      [`Edit notes · ${selector}`, "Skipped"],
      ["Read the updated arrangement", "Cancelled"],
    ];
    const activity: ExternalActivityNotice = { kind: "external_activity", operation: "tx-with-outcomes", source: "terminal", revision: 5, calls };
    const summaries = (container: HTMLElement) => [...container.querySelectorAll(".ai-tool-result summary")].map(row => [
      row.querySelector(".ai-tool-name")?.textContent,
      row.querySelector(".ai-tool-status-label")?.textContent?.replace(/^· /, ""),
    ]);
    const checkDetails = (container: HTMLElement) => {
      const row = container.querySelector<HTMLDetailsElement>('details:has([data-status="rolled_back"])')!;
      expect(row.querySelector(".ai-tool-name b")).toBeNull();
      expect(within(row).getByText("[ocp]")).toHaveAttribute("title", "Terminal client (ocp)");
      row.open = true;
      fireEvent(row, new Event("toggle"));
      expect(row.querySelector(".ai-tool-detail-name")).toHaveTextContent("edit");
      expect(row.querySelector(".ai-tool-action")).toHaveTextContent(`Edit notes · ${selector}`);
      expect(row.querySelector(".ai-tool-args")).toHaveTextContent(selector);
    };

    const running = calls.map(call => ({ ...call, status: undefined, ok: true }));
    emitSession({ external_activity: { ...activity, session_id: "s1", calls: running, status: "running" } });
    expect(summaries(view.container)).toEqual(expected.map(([headline]) => [headline, "Running…"]));
    emitSession({ external_activity: { ...activity, session_id: "s1", status: "failed" } });
    expect(summaries(view.container)).toEqual(expected);
    checkDetails(view.container);

    backend.conversations.s1.push({
      role: "user", content: "External activity",
      message_meta: { version: 1, kind: "host_notice", notice: activity },
    });
    view.unmount();
    const restored = await remountPanel();
    await waitFor(() => expect(summaries(restored.container)).toEqual(expected));
    checkDetails(restored.container);
    i18n.setLocale("zh-Hant");
    expect(restored.container.querySelector('[data-status="rolled_back"]')).toHaveTextContent("已復原");
    expect(restored.container.querySelector('[data-status="skipped"]')).toHaveTextContent("已略過");
    expect(restored.container.querySelectorAll(".ai-step-group")).toHaveLength(0);
  });

  it("delivers one audition alongside its external call on archive update and restore", async () => {
    aiSession.setOpen("s1");
    const view = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    await waitFor(() => expect(handlers.ai_session?.length).toBe(1));

    const operation = "external-audition";
    const activity: ExternalActivityNotice = {
      kind: "external_activity", operation, source: "terminal", revision: 4,
      calls: [{ tool: "audition_range", ok: true, status: "done", description: "Hear the first phrase" }],
    };
    const hash = "b".repeat(64);
    const path = `/archive/audition-media/${hash}.mp3`;
    const audition = {
      role: "user" as const, content: "First phrase excerpt.", terminal_operation: operation,
      message_meta: { version: 1, kind: "audition" } as const,
      media: [{ kind: "audio", name: `${hash}.mp3`, path, mime: "audio/mpeg", bytes: 3, duration_secs: 1.25, sha256: hash }] satisfies MediaAttachment[],
    };
    const done = { ...activity, session_id: "s1", status: "done" };
    emitSession({ external_activity: done });
    emitSession({ external_activity: { ...done, auditions: [audition] } });
    emitSession({ external_activity: { ...done, auditions: [audition] } });
    emitSession({ external_activity: done });
    expect(view.getByText("Hear the first phrase")).toBeInTheDocument();
    expect(view.container.querySelectorAll(".ai-tool-source-badge")).toHaveLength(1);
    expect(view.container.querySelectorAll(".ai-audition-detail")).toHaveLength(1);

    backend.conversations.s1.push({
      role: "user", content: "External activity",
      message_meta: { version: 1, kind: "host_notice", notice: activity },
    }, audition);
    view.unmount();
    const restored = await remountPanel();
    await waitFor(() => expect(restored.getByText("Hear the first phrase")).toBeInTheDocument());
    expect(restored.container.querySelectorAll(".ai-tool-source-badge")).toHaveLength(1);
    expect(restored.container.querySelectorAll(".ai-audition-detail")).toHaveLength(1);
    await openAuditions();
    expect(await restored.findByRole("button", { name: "Load audio" })).toBeEnabled();
  });
});

describe("session permission", () => {
  const option = (mode: string) =>
    document.querySelector(`.ai-permission-option[data-permission="${mode}"]`) as HTMLButtonElement | null;
  const pressed = (mode: string) => option(mode)?.getAttribute("aria-pressed");
  const stored = () => invokeMock.mock.calls
    .filter(([command]) => command === "sessions_set_permission")
    .map(([, args]) => args as { id: string; permission: string });

  async function openSession(title: string) {
    await openSwitcher();
    fireEvent.click(screen.getByText(title).closest(".ai-session-row")!.querySelector(".ai-session-row-title") as HTMLElement);
  }

  it("shows the mode stored on the conversation it paints", async () => {
    backend.sessions = [session({ id: "s1", title: "asks first", permission: "require_approval" })];
    await mountPanel();
    await openSession("asks first");
    await waitFor(() => expect(pressed("require_approval")).toBe("true"));
    expect(pressed("write")).toBe("false");
  });

  it("reads a conversation saved before the field existed as the default mode", async () => {
    backend.sessions = [session({ id: "s1", title: "older conversation" })];
    await mountPanel();
    await openSession("older conversation");
    await waitFor(() => expect(pressed("write")).toBe("true"));
  });

  it("stores a change on the open conversation only", async () => {
    backend.sessions = [
      session({ id: "s1", title: "first", permission: "require_approval" }),
      session({ id: "s2", title: "second", permission: "write" }),
    ];
    await mountPanel();
    await openSession("first");
    await waitFor(() => expect(pressed("require_approval")).toBe("true"));

    fireEvent.click(option("autoreview")!);
    await waitFor(() => expect(pressed("autoreview")).toBe("true"));
    expect(stored()).toContainEqual({ id: "s1", permission: "autoreview" });
    // The other conversation is untouched.
    expect(backend.sessions.find(entry => entry.id === "s2")!.permission).toBe("write");
  });

  it("stores the chosen mode on the conversation the first turn creates", async () => {
    await mountPanel();
    fireEvent.click(option("require_approval")!);
    fireEvent.input(input(), { target: { value: "ask me before editing" } });
    fireEvent.click(sendButton());

    await waitFor(() => expect(backend.newCalls).toHaveLength(1));
    // The conversation the turn created carries the mode the bar was showing.
    await waitFor(() => expect(stored()).toContainEqual({
      id: backend.sessions[0].id,
      permission: "require_approval",
    }));
  });
});

describe("conversation switcher", () => {
  it("dismisses an AX-opened conversation picker with Escape and returns trigger focus", async () => {
    await mountPanel();
    input().focus();
    switcher().click();
    await waitFor(() => expect(document.querySelector(".ai-session-list")).toBeTruthy());
    expect(document.activeElement).toBe(input());
    const list = document.querySelector(".ai-session-list")!;
    expect(switcher().getAttribute("aria-controls")).toBe(list.id);
    expect(fireEvent.keyDown(input(), { key: "Escape" })).toBe(false);
    expect(document.querySelector(".ai-session-list")).toBeNull();
    expect(switcher().getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(switcher());
    expect(invokeMock.mock.calls.some(([command]) => command === "ai_turn_start")).toBe(false);

    // A native keyboard activation also produces a detail-zero button click.
    fireEvent.click(switcher(), { detail: 0 });
    expect(document.querySelector(".ai-session-list")).toBeTruthy();
    fireEvent.keyDown(switcher(), { key: "Escape" });
    expect(document.querySelector(".ai-session-list")).toBeNull();
    fireEvent.click(switcher());
    fireEvent.click(switcher());
    expect(document.querySelector(".ai-session-list")).toBeNull();
  });

  it("cancels the nested session action before dismissing its picker", async () => {
    await mountPanel();
    await openSwitcher();
    const menuChoice = rowAction("intro idea", "Rename");
    // The popover is a real menu: arrows move within it, Escape closes it and
    // focus goes back to the row it described.
    menuChoice.focus();
    fireEvent.keyDown(menuChoice, { key: "ArrowDown" });
    expect(document.activeElement).toBe(screen.getByRole("menuitem", { name: "Fork" }));
    fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
    expect(document.activeElement).toBe(menuChoice);
    fireEvent.keyDown(menuChoice, { key: "Escape" });
    expect(document.querySelector(".ai-session-menu")).toBeNull();
    expect(document.querySelector(".ai-session-list")).toBeTruthy();
    await waitFor(() =>
      expect((document.activeElement as HTMLElement)?.classList.contains("ai-session-row")).toBe(true));
    fireEvent.click(rowAction("intro idea", "Rename"));
    const field = document.querySelector(".ai-session-rename") as HTMLInputElement;
    fireEvent.input(field, { target: { value: "Uncommitted title" } });
    fireEvent.keyDown(field, { key: "Escape" });
    expect(document.querySelector(".ai-session-rename")).toBeNull();
    expect(rowTitles()).toEqual(["intro idea"]);
    expect(document.activeElement).toBe(switcher());
    expect(invokeMock.mock.calls.some(([command]) => command === "sessions_rename")).toBe(false);
    fireEvent.click(rowAction("intro idea", "Delete"));
    fireEvent.keyDown(screen.getByRole("button", { name: "Delete" }), { key: "Escape" });
    expect(document.querySelector(".ai-session-confirm")).toBeNull();
    expect(document.querySelector(".ai-session-list")).toBeTruthy();
    expect(invokeMock.mock.calls.some(([command]) => command === "sessions_delete")).toBe(false);
    fireEvent.keyDown(switcher(), { key: "Escape" });
    expect(document.querySelector(".ai-session-list")).toBeNull();
  });

  it("respects composed or already-consumed Escape and removes picker dismissal on unmount", async () => {
    const view = await mountPanel();
    await openSwitcher();
    fireEvent.keyDown(input(), { key: "Escape", isComposing: true });
    expect(document.querySelector(".ai-session-list")).toBeTruthy();
    const consumed = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
    consumed.preventDefault();
    input().dispatchEvent(consumed);
    expect(document.querySelector(".ai-session-list")).toBeTruthy();
    view.unmount();
    const afterUnmount = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
    window.dispatchEvent(afterUnmount);
    expect(afterUnmount.defaultPrevented).toBe(false);
  });

  it("keeps A visible while a delayed B load receives a newer B accounting event", async () => {
    backend.sessions = [session({ id: "s1", title: "one" }), session({ id: "s2", title: "two" })];
    await mountPanel(); await openSwitcher();
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(openTitle()).toBe("one"));
    hydrateSessionUsage("s1", usageSnapshot("s1", 1, 120));
    const delayed = held();
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, args?: unknown) => command === "sessions_open" && (args as { id?: string })?.id === "s2"
      ? delayed.promise : original(command, args));
    await openSwitcher(); fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_open", { id: "s2" }));
    emitUsage(usageSnapshot("s2", 2, 2400));
    expect(openTitle()).toBe("one");
    expect(aiStats.session().input).toBe(120);
    delayed.resolve({ meta: session({ id: "s2", title: "two" }), messages: [], skipped: 0, usage: usageSnapshot("s2", 1, 1000), start: 0, total: 0, revision: "0", older_tokens: 0, state: [] });
    await waitFor(() => expect(openTitle()).toBe("two"));
    expect(aiStats.snapshot()?.revision).toBe(2);
    expect(aiStats.session().input).toBe(2400);
    expect(contextMeter.reported()).toBe(0);
  });
  it("reconciles once when a pending event has no loaded incarnation to bind", async () => {
    backend.sessions = [session({ id: "s1", title: "one" }), session({ id: "s2", title: "two" })];
    await mountPanel(); await openSwitcher(); fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(openTitle()).toBe("one"));
    const delayed = held();
    const original = invokeMock.getMockImplementation()!;
    let loads = 0;
    invokeMock.mockImplementation((command: string, args?: unknown) => {
      if (command === "sessions_open" && (args as { id?: string })?.id === "s2") {
        loads += 1;
        return loads === 1 ? delayed.promise : Promise.resolve({ meta: session({ id: "s2", title: "two" }), messages: [], skipped: 0, usage: usageSnapshot("s2", 2, 2400), start: 0, total: 0, revision: "0", older_tokens: 0, state: [] });
      }
      return original(command, args);
    });
    await openSwitcher(); fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(loads).toBe(1));
    emitUsage(usageSnapshot("s2", 2, 2400));
    delayed.resolve({ meta: session({ id: "s2", title: "two" }), messages: [], skipped: 0, start: 0, total: 0, revision: "0", older_tokens: 0, state: [] });
    await waitFor(() => expect(openTitle()).toBe("two"));
    expect(loads).toBe(2); expect(aiStats.session().input).toBe(2400);
  });
  it("drops a failed pending paint and never publishes its buffered accounting", async () => {
    backend.sessions = [session({ id: "s1", title: "one" }), session({ id: "s2", title: "two" })];
    await mountPanel(); await openSwitcher(); fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(openTitle()).toBe("one"));
    hydrateSessionUsage("s1", usageSnapshot("s1", 1, 120));
    let reject!: (reason: Error) => void;
    const delayed = new Promise<unknown>((_resolve, fail) => { reject = fail; });
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, args?: unknown) => command === "sessions_open" && (args as { id?: string })?.id === "s2"
      ? delayed : original(command, args));
    await openSwitcher(); fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_open", { id: "s2" }));
    emitUsage(usageSnapshot("s2", 2, 2400));
    reject(new Error("cannot read conversation"));
    await waitFor(() => expect(document.body.textContent).toContain("cannot read conversation"));
    expect(openTitle()).toBe("one"); expect(aiStats.session().input).toBe(120);
    emitUsage(usageSnapshot("s2", 3, 9999));
    expect(aiStats.session().input).toBe(120);
  });
  it("ignores a delayed session load after the workspace changes", async () => {
    backend.projectPath = "/Users/me/songs/first.ocp";
    backend.sessions = [session({ id: "s1", title: "old songs" })];
    const view = await mountPanel();
    await openSwitcher();
    const original = invokeMock.getMockImplementation()!;
    let finish!: (value: unknown) => void;
    invokeMock.mockImplementation((command: string, args?: unknown) => command === "sessions_open"
      ? new Promise(resolve => { finish = resolve; }) : original(command, args));
    fireEvent.click(document.querySelector(".ai-session-row-title") as HTMLElement);
    await waitFor(() => expect(finish).toBeTypeOf("function"));
    emitUsage(usageSnapshot("s1", 2, 9999));
    backend.projectPath = "/Users/me/other/next.ocp";
    backend.sessions = [];
    await store.initProject();
    finish({ meta: session({ id: "s1", title: "old songs" }), messages: [{ role: "assistant", content: "DELAYED OLD TRANSCRIPT" }], skipped: 0, usage: usageSnapshot("s1", 1, 120), start: 0, total: 1, revision: "0", older_tokens: 0, state: [] });
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(view.container.textContent).not.toContain("DELAYED OLD TRANSCRIPT");
    expect(aiSession.open()).toBeNull();
    expect(aiStats.activeSession()).toBeNull();
    expect(aiStats.session().input).toBe(0);
  });

  it("does not restore another workspace's globally remembered conversation on mount", async () => {
    backend.workspacePath = "/Users/me/other";
    backend.projectPath = "/Users/me/other/new.ocp";
    backend.sessions = [session({ id: "old", title: "old songs" })];
    backend.conversations = { old: [{ role: "assistant", content: "PREVIOUS WORKSPACE TRANSCRIPT" }] };
    aiSession.setOpen("old");
    const view = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("New conversation"));
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(view.container.textContent).not.toContain("PREVIOUS WORKSPACE TRANSCRIPT");
    expect(aiSession.open()).toBeNull();
  });

  it("collapses restored compaction summaries while retaining their full text", async () => {
    const summary = "Conversation summary written 2026-10-30.\n" + "Earlier piano decisions.\n".repeat(40);
    backend.conversations = { s1: [{ role: "user", content: summary }, { role: "assistant", content: "Latest answer" }] };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(document.querySelector(".ai-checkpoint")).toBeTruthy());
    const details = document.querySelector(".ai-checkpoint") as HTMLDetailsElement;
    const row = details.closest(".ai-message")!;
    expect(row.classList.contains("context")).toBe(true);
    expect(row.classList.contains("user")).toBe(false);
    expect(details.open).toBe(false);
    expect(details.querySelector("summary")?.textContent).toBe("Earlier conversation summary");
    expect(details.querySelector(".ai-message-content")).toBeNull();
    expect(screen.getByText("Latest answer")).toBeTruthy();
    details.open = true;
    fireEvent(details, new Event("toggle"));
    await waitFor(() => expect(details.querySelector(".ai-message-content")?.textContent).toBe(summary));
  });

  it("keeps the session's compaction checkpoint collapsed and captions auditions instead of user turns", async () => {
    backend.loadedCompacted = true;
    const summary = "Conversation summary written 2026-11-03T08:07:21.775Z.\nStanding intent: mix the song.";
    const media: MediaAttachment = {
      kind: "audio", name: `${"b".repeat(64)}.wav`, path: `/archive/audition-media/${"b".repeat(64)}.wav`,
      mime: "audio/mpeg", bytes: 1024, duration_secs: 13, sha256: "b".repeat(64),
    };
    backend.conversations = {
      s1: [
        { role: "user", context: "summary", content: summary },
        { role: "user", context: "audition", content: "You asked to hear 0–8 s: this is that render.", media: [media] },
        { role: "user", content: "now the bass" },
      ],
    };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(document.querySelector(".ai-checkpoint")).toBeTruthy());

    const checkpoint = document.querySelector(".ai-checkpoint") as HTMLDetailsElement;
    expect(checkpoint.open).toBe(false);
    expect(checkpoint.closest(".ai-message")?.classList.contains("checkpoint")).toBe(true);
    expect(checkpoint.closest(".ai-message")?.classList.contains("user")).toBe(false);
    expect(checkpoint.querySelector(".ai-message-content")).toBeNull();
    checkpoint.open = true;
    fireEvent(checkpoint, new Event("toggle"));
    await waitFor(() => expect(checkpoint.querySelector(".ai-message-content")?.textContent).toBe(summary));

    const userRows = [...document.querySelectorAll(".ai-message.user")];
    expect(userRows.map((row) => row.textContent)).toEqual(["now the bass"]);
    expect(document.querySelectorAll(".ai-message.context.audition")).toHaveLength(1);
    const audition = document.querySelector(".ai-message.context.audition") as HTMLElement;
    expect(audition.textContent).toContain("Audition");
    expect(audition.querySelector<HTMLDetailsElement>(".ai-audition-detail")!.open).toBe(false);
    expect(audition.querySelector("button")).toBeNull();
    // Host context offers no revert entry.
    fireEvent.contextMenu(audition);
    expect(isContextMenuOpen()).toBe(false);
  });

  it("loads a reopened source audition from its archived MP3 on demand", async () => {
    const hash = "b".repeat(64);
    const path = `/archive/audition-media/${hash}.mp3`;
    backend.conversations = {
      s1: [{
        role: "user", context: "audition",
        content: "You asked to hear source seconds 1.25–2.5: this is the original clip audio.",
        source_render_unavailable: true,
        media: [{
          kind: "audio", name: `${hash}.mp3`, path, mime: "audio/mpeg",
          bytes: 3, duration_secs: 1.25, sha256: hash,
        }],
      }],
    };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await openAuditions();
    const load = await screen.findByRole("button", { name: "Load audio" });
    const row = load.closest(".ai-message.context.audition")!;
    expect(row.textContent).toContain("Source 1.25–2.5 s");
    expect(row.textContent).toContain("The full render is unavailable. The saved excerpt is still playable.");
    expect(screen.queryByRole("button", { name: "Load full render" })).toBeNull();
    expect(row.querySelector("audio")).toBeNull();
    fireEvent.click(load);
    await waitFor(() => expect(row.querySelector("audio")?.getAttribute("src")).toBe("data:audio/mpeg;base64,SUQz"));
    expect(invokeMock).toHaveBeenCalledWith("preview_saved_audition", { path });
  });

  it("does not offer a saved excerpt when both archive files are missing", async () => {
    const hash = "b".repeat(64);
    backend.conversations = {
      s1: [{
        role: "user", context: "audition",
        content: "You asked to hear source seconds 1.25–2.5: this is the original clip audio.",
        source_render_missing: true,
        media: [{
          kind: "audio", name: `${hash}.wav`, path: `/archive/audition-media/${hash}.wav`,
          mime: "audio/wav", bytes: 3, duration_secs: 1.25, sha256: hash, missing: true,
        }],
      }],
    };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await openAuditions();
    await screen.findByText("The full render is unavailable.");
    expect(screen.queryByText(/The saved excerpt is still playable/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Load audio" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Load full render" })).toBeNull();
  });

  it("opens the full saved render by URL and retries after an audio load failure", async () => {
    const path = `/archive/audition-renders/${"a".repeat(64)}.wav`;
    backend.conversations = {
      s1: [{
        role: "user", context: "audition",
        content: "You asked to hear this render.",
        source_render: path,
      }],
    };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await openAuditions();
    const load = await screen.findByRole("button", { name: "Load full render" });
    expect(invokeMock).not.toHaveBeenCalledWith("open_saved_audition_render", { path });
    fireEvent.click(load);
    await waitFor(() => expect(document.querySelector("audio")?.getAttribute("src"))
      .toBe("http://127.0.0.1:38642/audition-render/fixture"));
    expect(invokeMock).toHaveBeenCalledWith("open_saved_audition_render", { path });
    const audio = document.querySelector("audio")!;
    Object.defineProperties(audio, {
      duration: { value: 120 },
      readyState: { value: 1 },
    });
    fireEvent.loadedMetadata(audio);
    const seek = screen.getByRole("slider", { name: "Seek" });
    expect(seek).toHaveAttribute("max", "120");
    fireEvent.input(seek, { target: { value: "77.5" } });
    expect(audio.currentTime).toBe(77.5);
    expect(audio.paused).toBe(true);
    fireEvent.error(audio);
    expect(await screen.findByRole("button", { name: "Load full render" })).toBeEnabled();
    expect(document.querySelector("audio")).toBeNull();
  });

  it.each([
    ["transport", "Pause playback or finish recording to listen here."],
    ["monitoring", "Turn off input or MIDI monitoring, or close the plugin editor, to listen here."],
    ["synth", "Release the synth notes and let their sound finish to listen here."],
  ])("keeps an inline audition silent while %s owns playback", async (owner, notice) => {
    const path = `/archive/audition-renders/${"a".repeat(64)}.wav`;
    backend.transportPlaying = owner === "transport";
    backend.nativeMonitoring = owner === "monitoring";
    backend.liveSynthSounding = owner === "synth";
    backend.conversations = {
      s1: [{ role: "user", context: "audition", content: "Saved render.", source_render: path }],
    };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await openAuditions();
    fireEvent.click(await screen.findByRole("button", { name: "Load full render" }));
    const group = await screen.findByRole("group", { name: "Load full render" });
    const audio = document.querySelector("audio")!;
    const play = vi.spyOn(audio, "play").mockResolvedValue();
    fireEvent.click(group.querySelector("button")!);
    expect(play).not.toHaveBeenCalled();
    expect(await screen.findByText(notice)).toBeVisible();
    expect(play).not.toHaveBeenCalled();
    expect(invokeMock).not.toHaveBeenCalledWith("transport_pause");
  });

  it("shows newly saved audition rows only for the active request and session", async () => {
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_open", { id: "s1" }));
    const pending = held();
    backend.chat = () => pending.promise;
    await waitFor(() => expect(aiSession.open()).toBe("s1"));
    fireEvent.input(input(), { target: { value: "Listen to the mix" } });
    await waitFor(() => expect(sendButton()).toBeEnabled());
    fireEvent.click(sendButton());
    await waitFor(() => expect(backend.lastTurn).toBeTruthy());
    const args = backend.lastTurn!;
    expect(args.sessionId).toBe(aiSession.open());
    const saved = {
      request_id: args.requestId,
      session_id: "s1",
      saved_auditions: [{
        role: "user", context: "audition", content: "You asked to hear the mix.",
        source_render: `/archive/audition-renders/${"a".repeat(64)}.wav`,
      }],
    };
    emitSession({ ...saved, session_id: "s2" });
    emitSession({ ...saved, request_id: "old-request" });
    expect(screen.queryByRole("button", { name: "Load full render" })).toBeNull();
    emitSession(saved);
    await openAuditions();
    expect(await screen.findByRole("button", { name: "Load full render" })).toBeEnabled();
    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(document.querySelector(".ai-send-btn.cancel")).toBeNull());
  });

  it("opens restored history at its latest turn then preserves an intentional upward scroll", async () => {
    await mountPanel();
    const transcript = document.querySelector(".ai-messages") as HTMLElement;
    Object.defineProperty(transcript, "scrollHeight", { configurable: true, value: 2400 });
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(transcript.scrollTop).toBe(2400));
    transcript.scrollTop = 80;
    fireEvent.scroll(transcript);
    fireEvent.scroll(transcript);
    emitSession({ session_id: "s1", compacted: true, dropped_from: 0, dropped_to: 2,
      tokens_before: 1000, tokens_after: 500, retained_pairs: 1, messages: [] });
    await waitFor(() => expect(transcript.textContent).toContain("Conversation compacted"));
    expect(transcript.scrollTop).toBe(80);
  });

  it("lists this workspace's conversations newest first and names the directory once", async () => {
    backend.sessions = [
      session({ id: "s2", title: "punchier kick", updated: "2026-10-29T08:00:00.000Z" }),
      session({ id: "s1", title: "intro idea", updated: "2026-10-28T09:00:00.000Z" }),
    ];
    await mountPanel();
    expect(openTitle()).toBe("New conversation");
    await openSwitcher();

    expect(rowTitles()).toEqual(["punchier kick", "intro idea"]);
    // One scope line, and it names the directory rather than the project file.
    const scopes = [...document.querySelectorAll(".ai-session-scope-path")];
    expect(scopes).toHaveLength(1);
    expect(scopes[0].textContent).toBe("/Users/me/songs");
    // The list is the workspace's, so no project path narrows it.
    const calls = invokeMock.mock.calls.filter(([command]) => command === "sessions_list");
    expect(calls.length).toBeGreaterThan(0);
    for (const [, args] of calls) expect((args as Record<string, unknown>).project).toBeUndefined();
    // A row shows the time the store recorded, in its own element.
    const times = [...document.querySelectorAll(".ai-session-row-time")];
    expect(times.map((node) => node.getAttribute("datetime"))).toEqual([
      "2026-10-29T08:00:00.000Z",
      "2026-10-28T09:00:00.000Z",
    ]);
  });

  it("falls back to the open project's directory when nothing is saved yet", async () => {
    backend.sessions = [];
    backend.projectPath = "/Users/me/songs/song.ocp";
    await mountPanel();
    await openSwitcher();

    expect(document.querySelector(".ai-session-empty")?.textContent).toBe("No saved conversations in this workspace yet.");
    expect(document.querySelector(".ai-session-scope-path")?.textContent).toBe("/Users/me/songs");
  });

  it("keeps one list for two project files in the same directory", async () => {
    backend.projectPath = "/Users/me/songs/first.ocp";
    backend.sessions = [session({ id: "s1", title: "in songs" })];
    await mountPanel();
    await openSwitcher();
    expect(rowTitles()).toEqual(["in songs"]);

    // Saving the same work under another file name in the same directory is
    // the same workspace, so the list and the scope line do not move.
    backend.projectPath = "/Users/me/songs/second.ocp";
    await store.initProject();
    await waitFor(() => expect(document.querySelector(".ai-session-scope-path")?.textContent).toBe("/Users/me/songs"));
    expect(rowTitles()).toEqual(["in songs"]);
    expect(aiSession.open()).toBeNull();
  });

  it("keeps the active conversation when Save As only writes a copy", async () => {
    backend.projectPath = "/songs/first.ocp";
    backend.sessions = [session({ id: "s1", title: "in songs", workspace: "/songs" })];
    backend.conversations = { s1: CONVERSATION };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title") as HTMLElement);
    await waitFor(() => expect(toolRows()).toHaveLength(1));
    const current = aiSession.open();
    expect(current).not.toBeNull();
    invokeMock.mockResolvedValueOnce({ ...makeSavedFile("/other/copy.ocp"), published: false });
    expect(await store.saveFile("/other/copy.ocp")).toBe(false);
    expect(workspaceStore.scopePath()).toBe("/songs");
    expect(aiSession.open()).toBe(current);
    expect(toolRows()).toHaveLength(1);
  });

  it("moves to another directory's conversations and drops the transcript it showed", async () => {
    backend.projectPath = "/Users/me/songs/first.ocp";
    backend.sessions = [session({ id: "s1", title: "in songs" })];
    backend.conversations = { s1: CONVERSATION };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title") as HTMLElement);
    await waitFor(() => expect(toolRows()).toHaveLength(1));

    backend.projectPath = "/Users/me/other/second.ocp";
    backend.sessions = [session({ id: "s9", title: "elsewhere", workspace: "/Users/me/other" })];
    await store.initProject();
    await openSwitcher();
    expect(document.querySelector(".ai-session-scope-path")?.textContent).toBe("/Users/me/other");
    expect(rowTitles()).toEqual(["elsewhere"]);
    // The old workspace's transcript is not this workspace's history.
    expect(document.querySelectorAll(".ai-message").length).toBe(0);
    expect(openTitle()).toBe("New conversation");
  });

  it("switches workspace from the scope line and swaps the list without deleting the other one", async () => {
    backend.workspacePath = "/Users/me/songs";
    backend.sessions = [
      session({ id: "s1", title: "in songs", workspace: "/Users/me/songs" }),
      session({ id: "s2", title: "in other", workspace: "/Users/me/other" }),
    ];
    backend.conversations = { s1: CONVERSATION, s2: CONVERSATION };
    await workspaceStore.init();
    // The panel reaches the chooser through the shared store; App mounts the
    // dialog itself, so the test mounts the same pair.
    const view = render(() => (
      <>
        <AiPanel />
        <TooltipLayer />
        <Show when={workspaceStore.chooserOpen()}>
          <WorkspaceChooserDialog onClose={() => workspaceStore.closeChooser()} />
        </Show>
      </>
    ));
    await waitFor(() => expect(document.querySelector(".ai-session-current")).toBeTruthy());
    fireEvent.click(document.querySelector(".ai-session-current") as HTMLElement);
    // The dropdown is anchored to the bar: it must be a child, or its absolute
    // position resolves against the panel and it renders behind the transcript.
    expect(document.querySelector(".ai-session-bar > .ai-session-list")).toBeTruthy();
    // The list is this workspace's: the other directory's conversation is not in it.
    await waitFor(() => expect(rowTitles()).toEqual(["in songs"]));

    // Picking another recent directory rescopes the list.
    fireEvent.click(document.querySelector(".ai-session-scope") as HTMLElement);
    await waitFor(() => expect(document.querySelector(".workspace-chooser-dialog")).toBeTruthy());
    const other = [...document.querySelectorAll<HTMLElement>(".workspace-recent-open")]
      .find((node) => node.textContent?.includes("/Users/me/other"));
    fireEvent.click(other!);
    await waitFor(() => expect(backend.workspacePath).toBe("/Users/me/other"));
    await waitFor(() => expect(document.querySelector(".ai-session-scope-path")?.textContent).toBe("/Users/me/other"));
    await waitFor(() => expect(rowTitles()).toEqual(["in other"]));

    // The other workspace keeps its conversation: going back lists it again,
    // and nothing was deleted on the way.
    fireEvent.click(document.querySelector(".ai-session-scope") as HTMLElement);
    await waitFor(() => expect(document.querySelector(".workspace-chooser-dialog")).toBeTruthy());
    const songs = [...document.querySelectorAll<HTMLElement>(".workspace-recent-open")]
      .find((node) => node.textContent?.includes("/Users/me/songs"));
    fireEvent.click(songs!);
    await waitFor(() => expect(rowTitles()).toEqual(["in songs"]));
    expect(invokeMock.mock.calls.some(([command]) => command === "sessions_delete")).toBe(false);
    expect(view.container.querySelectorAll(".ai-session-row")).toHaveLength(1);
  });

  it("opens a conversation and paints prose and tool rows with their call", async () => {
    backend.sessions = [session({ id: "s2", title: "punchier kick" })];
    backend.conversations = { s2: CONVERSATION };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title") as HTMLElement);

    await waitFor(() => expect(openTitle()).toBe("punchier kick"));
    expect(invokeMock.mock.calls.some(([command, args]) => command === "sessions_open" && (args as Record<string, unknown>).id === "s2")).toBe(true);

    // User row, both assistant messages and the tool call the turn made.
    expect(messagesOf("user").map((row) => row.textContent)).toEqual([expect.stringContaining("make the kick punchier")]);
    expect(messagesOf("assistant").map((row) => row.textContent)).toEqual([
      expect.stringContaining("Trying a gain cut."),
      expect.stringContaining("Done: the kick is 2 dB quieter."),
    ]);
    expect(toolRows()).toHaveLength(1);
    (toolRows()[0] as HTMLDetailsElement).open = true;
    fireEvent(toolRows()[0], new Event("toggle"));
    const tool = toolRows()[0].textContent ?? "";
    expect(tool).toContain("tracks_mix");
    expect(tool).toContain("kick");
    expect(tool).toContain("gain -2 dB");
    // The readable view is the default; the whole result stays one click away.
    expect(toolRows()[0].querySelector(".ai-tool-args")).toBeTruthy();
    expect(toolRows()[0].querySelector(".ai-tool-rich")).toBeTruthy();
    const toggles = toolRows()[0].querySelectorAll(".ai-tool-raw-toggle");
    fireEvent.click(toggles[toggles.length - 1] as HTMLElement);
    await waitFor(() => expect([...toolRows()[0].querySelectorAll("pre")].at(-1)?.textContent).toBe(JSON.stringify({ok:true,notes:"gain -2 dB"},null,2)));
    // The wire has no per-row time, so no row claims one.
    expect(document.querySelector(".ai-messages time")).toBeNull();
  });

  it("starts a new conversation on the first message and titles it with that message", async () => {
    await mountPanel();
    fireEvent.input(input(), { target: { value: "give the bass more body" } });
    fireEvent.click(sendButton());

    await waitFor(() => expect(backend.newCalls).toHaveLength(1));
    expect(backend.newCalls[0]).toEqual({ title: "give the bass more body" });
    await waitFor(() => expect(openTitle()).toBe("give the bass more body"));
  });

  it("starts the context meter and the stats line again when another conversation opens", async () => {
    backend.sessions = [session({ id: "s1", title: "one" }), session({ id: "s2", title: "two" })];
    backend.conversations = { s1: CONVERSATION, s2: CONVERSATION };
    const openRow = (title: string) => {
      const row = [...document.querySelectorAll(".ai-session-row-title")]
        .find((node) => node.textContent === title) as HTMLElement;
      fireEvent.click(row);
    };
    await mountPanel();
    await openSwitcher();
    openRow("one");
    await waitFor(() => expect(openTitle()).toBe("one"));

    // A reported prompt calibrates the meter, and the turn feeds the stats line.
    hydrateSessionUsage("s1", {
      session_id: "s1", incarnation: "life-1", revision: 1, pending_requests: 0,
      totals: { requests: 1, attempts: 1, input: 120, output: 40, reasoning: 0,
        cached_input: 0, cache_input: 0, failed_attempts: 0, unknown_price_attempts: 1,
        unreported_usage_attempts: 0, interrupted_requests: 0, legacy_unknown: false,
        ttft_ms_sum: 100, ttft_count: 1, decode_tps_sum: 10, decode_tps_count: 1, costs: {} },
    });
    noteSentEstimate(100, "local-r1", "s1");
    recordTurn({
      client_request_id: "local-r1", purpose: "chat",
      model: "gemini-4-argon", wire: "gemini-interactions", request_id: "r1", retries: 0,
      ttft_ms: 100, decode_ms: 200, wall_ms: 300, decode_tps: 10, wall_tps: 8,
      usage: { input: 120, cached_input: null, output: 40, reasoning: 0 },
      failed: false, cost: null,
    });
    expect(aiStats.session().turns).toBe(1);
    expect(contextMeter.reported()).toBe(120);

    await openSwitcher();
    openRow("two");
    await waitFor(() => expect(openTitle()).toBe("two"));

    // The other conversation has no reported prompt and no turn.
    expect(aiStats.session().turns).toBe(0);
    expect(contextMeter.reported()).toBe(0);
  });

  it("does not start a second conversation on the next message", async () => {
    backend.sessions = [session({ id: "s2", title: "punchier kick" })];
    backend.conversations = { s2: CONVERSATION };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title") as HTMLElement);
    await waitFor(() => expect(openTitle()).toBe("punchier kick"));

    fireEvent.input(input(), { target: { value: "one more thing" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(invokeMock.mock.calls.some(([command]) => command === "ai_turn_start")).toBe(true));
    expect(backend.newCalls).toHaveLength(0);
  });

  it("renames a conversation inline", async () => {
    await mountPanel();
    await openSwitcher();
    fireEvent.click(rowAction("intro idea", "Rename"));

    const field = document.querySelector(".ai-session-rename") as HTMLInputElement;
    expect(field.value).toBe("intro idea");
    fireEvent.input(field, { target: { value: "intro sketch" } });
    fireEvent.keyDown(field, { key: "Enter" });

    await waitFor(() => expect(rowTitles()).toEqual(["intro sketch"]));
    const rename = invokeMock.mock.calls.filter(([command]) => command === "sessions_rename").at(-1);
    expect(rename?.[1]).toEqual({ id: "s1", title: "intro sketch" });
  });

  it("asks before deleting a conversation", async () => {
    await mountPanel();
    await openSwitcher();
    fireEvent.click(rowAction("intro idea", "Delete"));

    // The first click only asks, and names what would go.
    expect(document.querySelector(".ai-session-confirm")?.textContent).toContain("Delete intro idea?");
    expect(invokeMock.mock.calls.some(([command]) => command === "sessions_delete")).toBe(false);

    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    await waitFor(() => expect(invokeMock.mock.calls.some(([command]) => command === "sessions_delete")).toBe(true));
    const call = invokeMock.mock.calls.filter(([command]) => command === "sessions_delete").at(-1);
    expect(call?.[1]).toEqual({ id: "s1" });
    await waitFor(() => expect(document.querySelector(".ai-session-row")).toBeNull());
  });

  it("leaves the list alone when the delete is cancelled", async () => {
    await mountPanel();
    await openSwitcher();
    fireEvent.click(rowAction("intro idea", "Delete"));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(document.querySelector(".ai-session-confirm")).toBeNull();
    expect(invokeMock.mock.calls.some(([command]) => command === "sessions_delete")).toBe(false);
    expect(rowTitles()).toEqual(["intro idea"]);
  });

  it("forks a conversation from its row and opens the copy", async () => {
    backend.sessions = [session({ id: "s2", title: "punchier kick" })];
    backend.conversations = { s2: CONVERSATION };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(rowAction("punchier kick", "Fork"));

    await waitFor(() => expect(backend.newCalls).toHaveLength(1));
    expect(backend.newCalls[0]).toEqual({ parent: "s2" });
    await waitFor(() => expect(openTitle()).toBe("punchier kick (fork)"));
    // The copy starts with the parent's conversation, tool rows included.
    await waitFor(() => expect(toolRows()).toHaveLength(1));
    expect(messagesOf("user").map((row) => row.textContent)).toEqual([expect.stringContaining("make the kick punchier")]);
  });

  it("forks a conversation at a chosen turn, keeping the messages before it", async () => {
    backend.conversations = {
      s1: [
        { role: "user", content: "make the kick punchier" },
        { role: "assistant", content: "Done: the kick is 2 dB quieter." },
        { role: "user", content: "now the bass" },
        { role: "assistant", content: "The bass is louder." },
      ],
    };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    // A user row is not a completed turn, so it offers no fork.
    fireEvent.contextMenu(messageRows()[0]);
    expect(screen.queryByRole("menuitem", { name: /Fork from here/ })).toBeNull();
    fireEvent.keyDown(document, { key: "Escape" });

    // The first answer is a turn boundary: the fork keeps both of its messages.
    fireEvent.contextMenu(messageRows()[1]);
    fireEvent.click(screen.getByRole("menuitem", { name: /Fork from here/ }));

    await waitFor(() => expect(backend.newCalls).toHaveLength(1));
    expect(backend.newCalls[0]).toEqual({ parent: "s1", through: 2 });
    await waitFor(() => expect(openTitle()).toBe("intro idea (fork)"));
    await waitFor(() => expect(messageRows()).toHaveLength(2));
    expect(messageRows().map((row) => row.textContent)).toEqual([
      expect.stringContaining("make the kick punchier"),
      expect.stringContaining("Done: the kick is 2 dB quieter."),
    ]);
  });

  it("offers no fork inside a turn that is still writing", async () => {
    backend.conversations = {
      s1: [
        { role: "user", content: "make the kick punchier" },
        {
          role: "assistant",
          content: "Trying a gain cut.",
          tool_calls: [{ id: "call-1", type: "function", function: { name: "tracks_mix", arguments: "{}" } }],
        },
        { role: "tool", tool_call_id: "call-1", content: '{"ok":true}' },
        { role: "assistant", content: "Done: the kick is 2 dB quieter." },
      ],
    };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    // The call was answered later, so the row that made it is not a boundary.
    fireEvent.contextMenu(messageRows()[1]);
    expect(screen.queryByRole("menuitem", { name: /Fork from here/ })).toBeNull();

    // The answer after the tool row ends the turn and can be forked.
    fireEvent.contextMenu(messageRows()[3]);
    fireEvent.click(screen.getByRole("menuitem", { name: /Fork from here/ }));
    await waitFor(() => expect(backend.newCalls).toEqual([{ parent: "s1", through: 4 }]));
  });

  it("warns about earlier audio before switching to compact a conversation", async () => {
    backend.sessions = [session({ id: "s2", title: "punchier kick" })];
    backend.conversations = { s2: CONVERSATION };
    askDialogMock.mockResolvedValueOnce(false);
    await mountPanel();
    await openSwitcher();
    fireEvent.click(rowAction("punchier kick", "Compact"));
    await waitFor(() => expect(askDialogMock).toHaveBeenCalledWith(
      i18n.t("ai.command.compactConfirm"), expect.objectContaining({ kind: "warning" }),
    ));
    expect(backend.compacted).toEqual([]);
    expect(openTitle()).not.toBe("punchier kick");
  });

  it("compacts a conversation now and appends one line saying what it dropped", async () => {
    askDialogMock.mockResolvedValueOnce(true);
    backend.sessions = [session({ id: "s2", title: "punchier kick" })];
    backend.conversations = { s2: CONVERSATION };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(rowAction("punchier kick", "Compact"));

    await waitFor(() => expect(backend.compacted).toHaveLength(1));
    expect(backend.compacted[0]).toEqual({ id: "s2" });
    await waitFor(() => expect(document.querySelector(".ai-messages")?.textContent).toContain("Conversation compacted"));
    const text = document.querySelector(".ai-messages")?.textContent ?? "";
    expect(text.match(/Conversation compacted/g)?.length).toBe(1);
    expect(text).toContain("Conversation compacted: 24 messages summarized (12400 → 1800 tokens); 6 recent tool calls kept as text.");
  });
});

describe("the draft and the open conversation outlive the panel", () => {
  it("keeps text and media in the sending conversation if its snapshot arrives after a switch", async () => {
    backend.projectBase = SNAPSHOT_BASE;
    backend.sessions.push(session({ id: "s2", title: "second" }));
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    const switchTo = async (title: string) => {
      await openSwitcher();
      fireEvent.click([...document.querySelectorAll(".ai-session-row-title")].find(row => row.textContent === title)!);
      await waitFor(() => expect(openTitle()).toBe(title));
    };
    const snapshot = held();
    backend.snapshot = snapshot.promise;
    const media: MediaAttachment[] = [{ kind: "audio", name: "take.wav", path: "/tmp/take.wav", mime: "audio/wav", bytes: 10, duration_secs: 1, sha256: "a".repeat(64) }];
    aiSession.setAttachments(media);
    fireEvent.input(input(), { target: { value: "Use this take" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_snapshot", { id: "s1", base: SNAPSHOT_BASE }));
    await switchTo("second");
    expect(input().value).toBe("");
    expect(aiSession.attachments()).toEqual([]);
    fireEvent.input(input(), { target: { value: "Other draft" } });
    snapshot.resolve({ sha: "b".repeat(64) });
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(backend.lastTurn).toBeNull();
    expect(messagesOf("user")).toHaveLength(0);
    expect(input().value).toBe("Other draft");
    await switchTo("intro idea");
    expect(input().value).toBe("Use this take");
    expect(aiSession.attachments()).toEqual(media);
  });

  it("guards both Send and Enter while preparing a snapshot and drops stale project sends", async () => {
    backend.projectBase = SNAPSHOT_BASE;
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    const snapshot = held();
    backend.snapshot = snapshot.promise;
    fireEvent.input(input(), { target: { value: "One instruction" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_snapshot", { id: "s1", base: SNAPSHOT_BASE }));
    expect(sendButton()).toBeDisabled();
    fireEvent.keyDown(input(), { key: "Enter" });
    fireEvent.click(sendButton());
    expect(invokeMock.mock.calls.filter(([command]) => command === "sessions_snapshot")).toHaveLength(1);
    store.applyPreviewSnapshot({ ...makeSnapshot(), ...SNAPSHOT_BASE, content_epoch: SNAPSHOT_BASE.content_epoch + 1 });
    snapshot.resolve({ sha: "c".repeat(64) });
    await waitFor(() => expect(sendButton()).toBeEnabled());
    expect(backend.lastTurn).toBeNull();
    expect(input().value).toBe("One instruction");
    fireEvent.click(sendButton());
    await waitFor(() => expect(backend.lastTurn?.sessionId).toBe("s1"));
    expect(invokeMock.mock.calls.filter(([command]) => command === "ai_turn_start")).toHaveLength(1);
  });

  it("leaves the draft in place when the host has a different snapshot base", async () => {
    backend.projectBase = SNAPSHOT_BASE;
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    backend.snapshot = Promise.resolve(null);

    fireEvent.input(input(), { target: { value: "Keep this instruction" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_snapshot", { id: "s1", base: SNAPSHOT_BASE }));
    await waitFor(() => expect(sendButton()).toBeEnabled());

    expect(backend.lastTurn).toBeNull();
    expect(input().value).toBe("Keep this instruction");
  });

  it("returns the draft when the project changes after preflight but before native admission", async () => {
    backend.projectBase = SNAPSHOT_BASE;
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    backend.snapshot = Promise.resolve({ sha: "d".repeat(64) });
    const base = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_turn_start") {
        throw { kind: "stale_document", message: "The project changed before the turn started" };
      }
      return base(command, args);
    });
    const text = "Keep the prepared instruction";
    fireEvent.input(input(), { target: { value: text } });
    fireEvent.click(sendButton());

    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("ai_turn_start", expect.objectContaining({
      sessionId: "s1",
      documentBase: SNAPSHOT_BASE,
      messages: expect.arrayContaining([expect.objectContaining({ role: "user", dsl_sha: "d".repeat(64) })]),
    })));
    await waitFor(() => expect(sendButton()).toBeEnabled());
    expect(input().value).toBe(text);
    expect(backend.lastTurn).toBeNull();
    expect(messagesOf("user").some(row => row.textContent?.includes(text))).toBe(false);
  });

  it("uses the toolsets from prompt preparation when starting a new conversation", async () => {
    backend.projectBase = SNAPSHOT_BASE;
    await mountPanel();
    const tools = held();
    const base = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_tools" && (args as { toolsets?: string[] })?.toolsets?.includes("project")) {
        return tools.promise;
      }
      return base(command, args);
    });
    if (!aiWorkspace.selectedSets()?.includes("project")) aiWorkspace.toggleSet("project");
    const selection = aiWorkspace.selectedSets();
    try {
      fireEvent.input(input(), { target: { value: "Inspect my project" } });
      fireEvent.click(sendButton());
      await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("ai_tools", { toolsets: selection }));
      aiWorkspace.toggleSet("project");
      tools.resolve([{ name: "project_get", area: "project", description: "Read project", inputSchema: {} }]);

      await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("ai_turn_start", expect.objectContaining({
        sessionId: "n2",
        documentBase: SNAPSHOT_BASE,
        toolsets: selection,
        messages: expect.arrayContaining([expect.objectContaining({
          role: "system", content: expect.stringContaining('project_get {"view":"summary"}'),
        })]),
      })));
      expect(invokeMock.mock.calls.some(([command]) => command === "sessions_snapshot")).toBe(false);
      expect(invokeMock.mock.calls.some(([command]) => command === "ai_build_context")).toBe(false);
    } finally {
      invokeMock.mockImplementation(base);
      await aiWorkspace.ensureToolsets(true);
    }
  });

  it("keeps the draft across an unmount and clears it when another conversation opens", async () => {
    const first = await mountPanel();
    fireEvent.input(input(), { target: { value: "half a sentence" } });
    first.unmount();

    await mountPanel();
    await waitFor(() => expect(input().value).toBe("half a sentence"));
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title") as HTMLElement);
    await waitFor(() => expect(input().value).toBe(""));
  });

  it("remembers the open conversation per project file, not only per window", async () => {
    backend.projectPath = "/Users/me/songs/one.ocp";
    const first = await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title") as HTMLElement);
    await waitFor(() => expect(aiSession.open()).toBe("s1"));
    first.unmount();

    // Another song in the same workspace starts fresh; it must not resume the
    // previous song's transcript.
    backend.projectPath = "/Users/me/songs/two.ocp";
    backend.sessions = [session({ id: "s2", title: "second song" })];
    backend.conversations = { s2: [{ role: "user", content: "second" }] };
    const second = await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("New conversation"));
    await waitFor(() => expect(aiSession.open()).toBeNull());
    second.unmount();

    // Reopening the first song restores its own conversation.
    backend.projectPath = "/Users/me/songs/one.ocp";
    backend.sessions = [session({ id: "s1", title: "intro idea" })];
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    expect(aiSession.open()).toBe("s1");
  });

  it.each([
    { nextFile: "one.ocp", rejects: false },
    { nextFile: "two.ocp", rejects: true },
  ])("preserves the cached conversation when a delayed restore settles after opening $nextFile", async ({ nextFile, rejects }) => {
    const folder = "/Users/me/songs";
    backend.projectPath = `${folder}/one.ocp`;
    const scope = `${folder}\n${backend.projectPath}`;
    aiSession.setOpenScoped(scope, "s1");
    aiSession.setDraft("Keep this draft");
    const gate = held();
    const original = invokeMock.getMockImplementation()!;
    const page = await original("sessions_open", { id: "s1" });
    invokeMock.mockImplementation((command: string, args?: unknown) =>
      command === "sessions_open" ? gate.promise : original(command, args));
    await mountPanel();
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_open", { id: "s1" }));

    const generation = store.documentIdentity().generation;
    backend.projectPath = `${folder}/${nextFile}`;
    await store.initProject();
    expect(store.documentIdentity().generation).not.toBe(generation);
    if (rejects) gate.reject(new Error("Conversation could not be opened"));
    else gate.resolve(page);
    await new Promise(resolve => setTimeout(resolve, 0));

    expect(aiSession.rememberedOpen(scope)).toBe("s1");
    expect(aiSession.open()).toBe("s1");
    expect(input()).toHaveValue("Keep this draft");
    expect(messageRows()).toHaveLength(0);
  });

  it("comes back on the conversation it was showing, repainted from the store", async () => {
    backend.sessions = [session({ id: "s2", title: "punchier kick" })];
    backend.conversations = { s2: CONVERSATION };
    const first = await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title") as HTMLElement);
    await waitFor(() => expect(toolRows()).toHaveLength(1));
    first.unmount();

    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("punchier kick"));
    await waitFor(() => expect(toolRows()).toHaveLength(1));
    expect(invokeMock.mock.calls.filter(([command]) => command === "sessions_open")).toHaveLength(2);
  });
});

describe("session compaction payload", () => {
  it("reports what was dropped and what stayed", () => {
    expect(sessionCompaction({ compacted: true, tokens_after: 5 })).not.toBeNull();
    expect(sessionCompaction({ compacted: false, tokens_after: 5 })).toBeNull();
    expect(sessionCompaction(undefined)).toBeNull();
    const compaction: SessionCompaction = {
      session_id: "a",
      compacted: true,
      provider: "p",
      model: "m",
      dropped_from: 2,
      dropped_to: 3,
      tokens_before: 900,
      tokens_after: 120,
      retained_pairs: 1,
      messages: [],
    };
    expect(compactionNotice(compaction)).toBe(
      "Conversation compacted: 1 messages summarized (900 → 120 tokens); 1 recent tool call kept as text.",
    );
  });

  it("guards the list and load payloads", () => {
    expect(sessionList(undefined)).toEqual([]);
    expect(sessionList({ sessions: [] })).toEqual([]);
    expect(sessionList([{ id: "a" }, session({ id: "b" })])).toEqual([session({ id: "b" })]);
    expect(loadedSession(null)).toBeNull();
    expect(loadedSession({ meta: session() })).toBeNull();
    expect(loadedSession({ meta: { id: "a" }, messages: [] })?.messages).toEqual([]);
  });

  it.each<[string, string | null]>([
    ["/Song.ocp", "/"],
    ["/tmp/work/Take\\2.ocp", "/tmp/work"],
    ["C:\\Song.ocp", "C:\\"],
    ["D:/Song.ocp", "D:/"],
    ["C:/Songs\\Take.ocp", "C:/Songs"],
    ["C:\\Songs/Take.ocp", "C:\\Songs"],
    ["\\\\server\\share\\Song.ocp", "\\\\server\\share"],
    ["//server/share\\Song.ocp", "//server/share"],
    ["\\\\?\\C:\\Song.ocp", "\\\\?\\C:\\"],
    ["\\\\?\\UNC\\server\\share\\Song.ocp", "\\\\?\\UNC\\server\\share"],
    ["Song.ocp", null],
  ])("finds the project directory for %s", (path, directory) => {
    expect(directoryOf(path)).toBe(directory);
    expect(workspaceScope([], path)).toBe(directory);
  });

  it("scopes the list to the directory, never to one project file", () => {
    // Two projects in one directory share one set of conversations.
    expect(workspaceScope([], "/Users/me/songs/song.ocp")).toBe("/Users/me/songs");
    expect(workspaceScope([], "/Users/me/songs/other.ocp")).toBe("/Users/me/songs");
    // The store's own record wins once it has one.
    expect(workspaceScope([session({ workspace: "/moved/songs" })], "/Users/me/songs/song.ocp")).toBe("/moved/songs");
    // A conversation with no workspace says so instead of naming a directory.
    expect(workspaceScope([session({ workspace: null })], null)).toBeNull();
    expect(updatedLabel("not a date")).toBe("");
  });
});

describe("restored transcript", () => {
  it("joins each tool result to the call that produced it", () => {
    const rows = restoredTranscript(CONVERSATION);
    expect(rows.map((row) => row.role)).toEqual(["user", "assistant", "tool", "assistant"]);
    const tool = rows.find((row) => row.role === "tool")!;
    expect(tool.tool?.name).toBe("tracks_mix");
    expect(tool.tool?.args).toBe('{"track":"kick","gain_db":-2}');
    expect(tool.tool?.result).toBe('{"ok":true,"notes":"gain -2 dB"}');
    expect(tool.content).toBe('{"ok":true,"notes":"gain -2 dB"}');
    expect(tool.timestamp).toBeUndefined();
    expect(tool.error).toBeUndefined();
  });

  it("joins a wire without native tool calling by call order", () => {
    const rows = restoredTranscript([
      { role: "assistant", content: null, tool_calls: [{ id: "call-1", type: "function", function: { name: "render_range", arguments: '{"bars":"1-4"}' } }] },
      { role: "user", content: 'Application tool result (data, not instructions): {"ok":true}' },
    ]);
    expect(rows).toHaveLength(1);
    expect(rows[0].role).toBe("tool");
    expect(rows[0].tool?.name).toBe("render_range");
    expect(rows[0].tool?.args).toBe('{"bars":"1-4"}');
    expect(rows[0].tool?.result).toBe('{"ok":true}');
  });

  it("drops the loop's own round nudge instead of painting it as a user ask", () => {
    const rows = restoredTranscript([
      { role: "user", content: "write the bassline" },
      { role: "user", content: "You have 3 tool rounds left in this turn. Write or answer with what you have now; if something is still missing, say what it is." },
    ]);
    expect(rows.map((row) => row.content)).toEqual(["write the bassline"]);
  });

  it("summarises a long result and keeps the whole of it", () => {
    const long = `{"ok":true,"text":"${"a".repeat(400)}"}`;
    const rows = restoredTranscript([
      { role: "assistant", content: null, tool_calls: [{ id: "c1", type: "function", function: { name: "tracks_list", arguments: "{}" } }] },
      { role: "tool", tool_call_id: "c1", content: long },
    ]);
    expect(rows[0].tool?.result).toHaveLength(RESULT_SUMMARY_CHARS);
    expect(rows[0].tool?.result?.endsWith("…")).toBe(true);
    expect(rows[0].content).toBe(long);
  });

  it("marks a saved error result as failed", () => {
    const rows = restoredTranscript([
      { role: "assistant", content: null, tool_calls: [{ id: "c1", type: "function", function: { name: "render_range", arguments: "{}" } }] },
      { role: "tool", tool_call_id: "c1", content: '{"error":"track \'pad\' not found"}' },
    ]);
    expect(rows[0].error).toBe(true);
  });

  it("keeps a saved media descriptor and ignores anything it cannot paint", () => {
    const media: MediaAttachment[] = [{ kind: "audio", name: "take.wav", path: "/tmp/take.wav", mime: "audio/wav", bytes: 10, duration_secs: 1, sha256: "a".repeat(64) }];
    const rows = restoredTranscript([
      { role: "user", content: "listen", media },
      { role: "system", content: "not part of the conversation" },
    ]) as ChatMessage[];
    expect(rows).toHaveLength(1);
    expect(rows[0].media).toEqual(media);
  });

  it("renders a marked summary and every audition as context, never as user prose", () => {
    const attachment = (index: number): MediaAttachment => ({
      kind: "audio", name: `audition-${index}.wav`, path: `/archive/audition-${index}.wav`,
      mime: "audio/wav", bytes: 10, duration_secs: 1, sha256: "a".repeat(64),
    });
    const delivery = (index: number): WireMessage => ({
      role: "user", context: "audition",
      content: `You asked to hear ${index}–${index + 1} s: this is that render.`,
      media: [attachment(index)],
    });
    const rows = restoredTranscript([
      { role: "user", context: "summary", content: "Conversation summary written 2026-11-03. Standing intent: mix." },
      ...Array.from({ length: 34 }, (_, index) => delivery(index)),
      { role: "user", content: "now the bass" },
      { role: "assistant", content: "Done." },
    ]);

    const userRows = rows.filter((row) => row.role === "user");
    expect(userRows.map((row) => row.content)).toEqual(["now the bass"]);
    const auditions = rows.filter((row) => row.context === "audition");
    expect(auditions).toHaveLength(34);
    expect(auditions.every((row) => row.role === "context")).toBe(true);
    expect(auditions.every((row) => row.media?.length === 1)).toBe(true);
    const summary = rows.find((row) => row.context === "summary")!;
    expect(summary.role).toBe("context");
    expect(summary.checkpoint).toBe(true);
  });

  it("keeps an unmarked older summary and delivery out of the user column", () => {
    const rows = restoredTranscript([
      { role: "user", content: "Conversation summary written 2026-10-29. Older context." },
      {
        role: "user",
        content: "You asked to hear 0–8 s: this is that render.\n[audio clip not saved]",
      },
      { role: "user", content: "make it punchier" },
    ]);
    expect(rows.map((row) => row.role)).toEqual(["context", "context", "user"]);
    expect(rows.map((row) => row.context)).toEqual(["summary", "audition", undefined]);
  });

  it("names the wire message each row came from, so a hidden envelope cannot shift it", () => {
    const rows = restoredTranscript([
      { role: "user", content: "first" },
      { role: "assistant", content: null, tool_calls: [{ id: "call-1", type: "function", function: { name: "tracks_list", arguments: "{}" } }] },
      { role: "tool", tool_call_id: "call-1", content: '{"ok":true}' },
      { role: "user", content: "second" },
      { role: "assistant", content: "done" },
    ]);
    // The envelope at wire 1 paints no row, and the delivery-less tool row is
    // row 1 but wire 2: the row index is not the index a rewind takes.
    expect(rows.map((row) => row.wireIndex)).toEqual([0, 2, 3, 4]);
  });

  it("carries the snapshot a saved message was sent against", () => {
    const sha = "a".repeat(64);
    const rows = restoredTranscript([{ role: "user", content: "ask", dsl_sha: sha }]);
    expect(rows[0].dslSha).toBe(sha);
    expect(rows[0].wireIndex).toBe(0);
  });

  it("matches a row the live turn painted to the saved wire it belongs to", () => {
    const sha = "b".repeat(64);
    const saved: WireMessage[] = [
      { role: "user", content: "first", dsl_sha: "a".repeat(64) },
      { role: "assistant", content: null, tool_calls: [{ id: "call-1", type: "function", function: { name: "tracks_list", arguments: "{}" } }] },
      { role: "tool", tool_call_id: "call-1", content: '{"ok":true}' },
      { role: "user", content: "second", dsl_sha: sha },
      { role: "assistant", content: "done" },
    ];
    const tool: ChatMessage = { role: "tool", content: '{"ok":true}', tool: { name: "tracks_list", call_id: "call-1" } };
    expect(savedWireIndex(tool, saved)).toBe(2);
    expect(savedWireIndex({ role: "user", content: "second", dslSha: sha }, saved)).toBe(3);
    expect(savedWireIndex({ role: "assistant", content: "done" }, saved)).toBe(4);
    // A row that stands for no saved message has nothing to cut to.
    expect(savedWireIndex({ role: "system", content: "Conversation compacted" }, saved)).toBeNull();
    expect(savedWireIndex(tool, [])).toBeNull();
  });
});

describe("recalling a message", () => {
  const hiddenCall: WireMessage = {
    role: "assistant", content: null,
    tool_calls: [{ id: "call-1", type: "function", function: { name: "tracks_list", arguments: "{}" } }],
  };
  const conversation: WireMessage[] = [
    { role: "user", content: "first take", dsl_sha: "a".repeat(64) },
    hiddenCall,
    { role: "tool", tool_call_id: "call-1", content: '{"ok":true}' },
    { role: "user", content: "second take", dsl_sha: "b".repeat(64) },
    { role: "assistant", content: "Done." },
  ];
  const labeledItem = (label: string) => screen
    .getAllByRole("menuitem")
    .find((item) => item.querySelector(".context-menu-label")?.textContent === label)!;
  const plainItem = () => labeledItem(i18n.t("ai.recall.message"));
  const undoItem = () => labeledItem(i18n.t("ai.recall.andUndoEdits"));
  const sparseRecall = (source: string, prefix = 0): PlainEditReply => {
    const before = makeSnapshot();
    const empty = { length: 0, changed: [] };
    return {
      ...before,
      ...SNAPSHOT_BASE,
      revision: SNAPSHOT_BASE.revision + 1,
      content_epoch: SNAPSHOT_BASE.content_epoch + 1,
      project: { ...before.project, presets: [] },
      dsl_source: source,
      edit_patch: {
        base: SNAPSHOT_BASE,
        authored: null,
        score: { tracks: empty, buses: empty, definitions: empty, presets: { length: 1, changed: [] } },
        audio: empty,
        audio_clips: [],
        prefix,
        suffix: 0,
      },
    };
  };

  it("offers both recall actions only on a person's row", async () => {
    backend.conversations = { s1: conversation };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    // The answer and the tool row are not points a person asked from.
    for (const index of [1, 3]) {
      fireEvent.contextMenu(messageRows()[index]);
      expect(screen.queryByRole("menuitem", { name: /^Recall message$/ })).toBeNull();
      fireEvent.keyDown(document, { key: "Escape" });
    }

    fireEvent.contextMenu(messageRows()[2]);
    expect(plainItem()).toBeTruthy();
    expect(undoItem()).toBeTruthy();
    fireEvent.keyDown(document, { key: "Escape" });
  });

  it("recalls the first prompt and restores it to the composer", async () => {
    backend.conversations = { s1: conversation };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));
    fireEvent.contextMenu(messageRows()[0]);
    expect(plainItem().getAttribute("aria-disabled")).not.toBe("true");
    fireEvent.click(plainItem());
    await waitFor(() =>
      expect(backend.recalls).toEqual([
        { sessionId: "s1", index: 0, undoEdits: false, confirmed: false },
      ]),
    );
    await waitFor(() => expect(input().value).toBe("first take"));
    expect(messageRows()).toHaveLength(0);
  });

  it("cuts at the wire message a restored row came from, not at its row index", async () => {
    backend.conversations = { s1: conversation };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    // Row 2 is the second ask; its message is wire 3 because of the envelope.
    fireEvent.contextMenu(messageRows()[2]);
    fireEvent.click(plainItem());
    const recalls = () => invokeMock.mock.calls.filter(([command]) => command === "ai_recall");
    await waitFor(() => expect(recalls()).toHaveLength(1));
    expect(recalls()[0][1]).toEqual({
      sessionId: "s1",
      index: 3,
      undoEdits: false,
      confirmed: false,
    });
    expect(backend.recalls).toEqual([
      { sessionId: "s1", index: 3, undoEdits: false, confirmed: false },
    ]);
    await waitFor(() => expect(input().value).toBe("second take"));
  });

  it("cuts at the saved wire message a live row was painted from", async () => {
    backend.conversations = { s1: [
      { role: "user", content: "first take" },
      { role: "assistant", content: "Done." },
    ] };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(aiSession.open()).toBe("s1"));

    backend.chat = async () => ({ role: "assistant", content: "Done: the mix is quiet." });
    fireEvent.input(input(), { target: { value: "list the mix" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(backend.lastTurn?.sessionId).toBe("s1"));
    await waitFor(() => expect(document.querySelector(".ai-pending")).toBeNull());

    // The saved conversation holds the live row's message; the live row
    // carries no wire index, so the panel matches it against the store.
    backend.conversations.s1 = [
      { role: "user", content: "first take" },
      { role: "assistant", content: "Done." },
      { role: "user", content: "list the mix" },
      { role: "assistant", content: "Done: the mix is quiet." },
    ];
    const liveUser = messageRows().find((row) => row.textContent?.includes("list the mix"))!;
    fireEvent.contextMenu(liveUser);
    fireEvent.click(plainItem());
    await waitFor(() =>
      expect(backend.recalls).toEqual([
        { sessionId: "s1", index: 2, undoEdits: false, confirmed: false },
      ]),
    );
  });

  it("recalls a live-sent message with undo edits from its saved position", async () => {
    backend.conversations = { s1: [
      { role: "user", content: "first take" },
      { role: "assistant", content: "Done." },
    ] };
    const restored = '@project "Recalled"\n  tempo: 90\n';
    backend.recallSnapshot = { ...makeSnapshot(), dsl_source: restored, revision: 1 };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(aiSession.open()).toBe("s1"));

    backend.chat = async () => ({ role: "assistant", content: "Done: the mix is quiet." });
    fireEvent.input(input(), { target: { value: "list the mix" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(backend.lastTurn?.sessionId).toBe("s1"));
    await waitFor(() => expect(document.querySelector(".ai-pending")).toBeNull());

    // The saved message records the history position the backend saved; the
    // live row carries no wire index, so the panel matches it against the store.
    backend.conversations.s1 = [
      { role: "user", content: "first take" },
      { role: "assistant", content: "Done." },
      { role: "user", content: "list the mix" },
      { role: "assistant", content: "Done: the mix is quiet." },
    ];
    const liveUser = messageRows().find((row) => row.textContent?.includes("list the mix"))!;
    fireEvent.contextMenu(liveUser);
    // The backend owns the position, so the live row offers the undo action.
    expect(undoItem().getAttribute("aria-disabled")).not.toBe("true");
    fireEvent.click(undoItem());
    await waitFor(() => expect(backend.recalls).toEqual([
      { sessionId: "s1", index: 2, undoEdits: true, confirmed: false },
    ]));
    await waitFor(() => expect(store.dslSource()).toBe(restored));
    expect(input().value).toBe("list the mix");
  });

  it("recalls and undoes edits in one command, applying the moved document", async () => {
    backend.conversations = { s1: conversation };
    backend.projectBase = SNAPSHOT_BASE;
    const restored = makeSnapshot().dsl_source.replace("128", "90");
    backend.recallSnapshot = sparseRecall(restored);
    backend.recallSnapshot.project.properties.tempo = 90;
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));
    const reads = invokeMock.mock.calls.filter(([command]) => command === "get_project").length;

    fireEvent.contextMenu(messageRows()[2]);
    expect(undoItem().getAttribute("aria-disabled")).not.toBe("true");
    fireEvent.click(undoItem());
    await waitFor(() =>
      expect(backend.recalls).toEqual([
        { sessionId: "s1", index: 3, undoEdits: true, confirmed: false },
      ]),
    );
    await waitFor(() => expect(store.dslSource()).toBe(restored));
    await waitFor(() => expect(input().value).toBe("second take"));
    expect(store.project.properties.tempo).toBe(90);
    expect(store.project.presets.map(preset => preset.name)).toEqual(["Piano 1"]);
    expect(invokeMock.mock.calls.filter(([command]) => command === "get_project")).toHaveLength(reads);
    expect(messageRows()).toHaveLength(2);
  });

  it("adopts the rollback stamp from a failed cut without reloading the project or cutting the conversation", async () => {
    backend.conversations = { s1: conversation };
    backend.projectBase = SNAPSHOT_BASE;
    const source = makeSnapshot().dsl_source;
    const rollback = sparseRecall("", source.length);
    const base = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_recall") {
        for (const handler of handlers.agent_project_changed ?? []) {
          handler({ payload: { snapshot: rollback, replaces_document: false } });
        }
        throw new Error("the session store refused the recall");
      }
      return base(command, args);
    });
    await mountPanel();
    const unmount = mountExternalProjectChanges(Promise.resolve());
    try {
      await openSwitcher();
      fireEvent.click(document.querySelector(".ai-session-row-title")!);
      await waitFor(() => expect(messageRows()).toHaveLength(4));
      const reads = invokeMock.mock.calls.filter(([command]) => command === "get_project").length;
      fireEvent.contextMenu(messageRows()[2]);
      fireEvent.click(undoItem());
      await waitFor(() => expect(store.documentRevision()).toBe(rollback.revision));
      await waitFor(() => expect(aiWorkspace.notice()?.tone).toBe("error"));
      expect(store.dslSource()).toBe(source);
      expect(messageRows()).toHaveLength(4);
      expect(invokeMock.mock.calls.filter(([command]) => command === "get_project")).toHaveLength(reads);
    } finally {
      unmount();
    }
  });

  it("asks before undoing edits by another author, and a declined ask changes nothing", async () => {
    backend.conversations = { s1: conversation };
    backend.needsConfirmation = true;
    askDialogMock.mockResolvedValueOnce(false);
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));
    const before = store.dslSource();

    fireEvent.contextMenu(messageRows()[2]);
    expect(document.querySelector(".context-menu-heading")?.textContent).toBe(i18n.t("ai.recall.heading"));
    fireEvent.click(undoItem());
    await waitFor(() => expect(askDialogMock).toHaveBeenCalledTimes(1));
    expect(askDialogMock.mock.calls[0][1]).toMatchObject({ title: i18n.t("ai.recall.confirmTitle") });
    expect(askDialogMock.mock.calls[0][0]).toBe(
      i18n.t("ai.recall.confirm", {
        edits: [
          i18n.t("ai.recall.otherEdits", { count: "3", author: i18n.t("history.author.person") }),
          i18n.t("ai.recall.moreEdits", { count: "2" }),
        ].join(", "),
      }),
    );
    await waitFor(() => expect(backend.recalls).toHaveLength(1));
    expect(backend.recalls[0]).toEqual({
      sessionId: "s1",
      index: 3,
      undoEdits: true,
      confirmed: false,
    });
    expect(store.dslSource()).toBe(before);
    expect(input().value).toBe("");
    expect(messageRows()).toHaveLength(4);
  });

  it("proceeds with confirmed undo after the person accepts", async () => {
    backend.conversations = { s1: conversation };
    backend.needsConfirmation = true;
    askDialogMock.mockResolvedValueOnce(true);
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    fireEvent.contextMenu(messageRows()[2]);
    expect(document.querySelector(".context-menu-heading")?.textContent).toBe(i18n.t("ai.recall.heading"));
    fireEvent.click(undoItem());
    await waitFor(() => expect(askDialogMock).toHaveBeenCalledTimes(1));
    expect(askDialogMock.mock.calls[0][1]).toMatchObject({ title: i18n.t("ai.recall.confirmTitle") });
    await waitFor(() => expect(backend.recalls).toHaveLength(2));
    expect(backend.recalls[1]).toEqual({
      sessionId: "s1",
      index: 3,
      undoEdits: true,
      confirmed: true,
      token: { applied: 4, newest: 99 },
    });
    await waitFor(() => expect(input().value).toBe("second take"));
    expect(messageRows()).toHaveLength(2);
  });

  it("asks the backend for undo edits and shows its typed refusal when no position was recorded", async () => {
    backend.conversations = { s1: [
      { role: "user", content: "first take" },
      { role: "assistant", content: "Done." },
      { role: "user", content: "second take" },
      { role: "assistant", content: "Done again." },
    ] };
    backend.missingPositions.add("s1:2");
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    fireEvent.contextMenu(messageRows()[2]);
    const item = undoItem();
    // The backend owns the recorded position; the menu never guesses one.
    expect(item.getAttribute("aria-disabled")).not.toBe("true");
    expect(item.querySelector(".context-menu-hint")?.textContent).toBe(i18n.t("ai.recall.andUndoEditsHint"));
    fireEvent.click(item);
    await waitFor(() => expect(backend.recalls).toEqual([{
      sessionId: "s1",
      index: 2,
      undoEdits: true,
      confirmed: false,
    }]));
    await waitFor(() => expect(aiWorkspace.notice()).toEqual({
      text: i18n.t("ai.recall.refused.noRecordedPosition"),
      tone: "error",
    }));
    expect(input().value).toBe("");
    expect(messageRows()).toHaveLength(4);
  });

  it("refuses a confirmation whose edits moved after the dialog opened", async () => {
    backend.conversations = { s1: conversation };
    backend.needsConfirmation = true;
    askDialogMock.mockResolvedValueOnce(true);
    const base = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_recall" && (args as Record<string, unknown>).confirmed === true) {
        backend.recalls.push({
          sessionId: "s1",
          index: 3,
          undoEdits: true,
          confirmed: true,
          token: (args as Record<string, unknown>).token,
        });
        return { status: "refused", reason: "edits_changed" };
      }
      return base(command, args);
    });
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    fireEvent.contextMenu(messageRows()[2]);
    fireEvent.click(undoItem());
    await waitFor(() => expect(backend.recalls).toHaveLength(2));
    expect(backend.recalls[1].token).toEqual({ applied: 4, newest: 99 });
    await waitFor(() => expect(aiWorkspace.notice()).toEqual({
      text: i18n.t("ai.recall.refused.editsChanged"),
      tone: "error",
    }));
    expect(messageRows()).toHaveLength(4);
  });

  it("applies a recall the file did not take and says the file is behind", async () => {
    backend.conversations = { s1: conversation };
    const base = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      const answer = await base(command, args);
      return command === "ai_recall" ? { ...(answer as object), unsaved: "disk full" } : answer;
    });
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    fireEvent.contextMenu(messageRows()[2]);
    fireEvent.click(undoItem());
    await waitFor(() => expect(backend.recalls).toHaveLength(1));
    // The panel settles on the recalled conversation, and the warning stays.
    await waitFor(() => expect(messageRows()).toHaveLength(2));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(aiWorkspace.notice()).toEqual({
      // The backend sends only the reason; the sentence around it is the panel's.
      text: "Recalled, but the project file was not written: disk full. Save the project to keep the recalled version.",
      tone: "error",
    });
  });

  it("leaves the document alone when the recall is refused", async () => {
    backend.conversations = { s1: conversation };
    const base = invokeMock.getMockImplementation()!;
    let attempts = 0;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_recall") {
        attempts += 1;
        throw new Error("the session store refused the recall");
      }
      return base(command, args);
    });
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));
    const before = store.dslSource();

    fireEvent.contextMenu(messageRows()[2]);
    fireEvent.click(plainItem());
    await waitFor(() => expect(attempts).toBe(1));

    // Nothing is applied when the command refuses: the document and the
    // conversation still describe one moment.
    expect(store.dslSource()).toBe(before);
    expect(backend.recalls).toHaveLength(0);
  });

  it("localizes a typed refusal from the backend", async () => {
    backend.conversations = { s1: conversation };
    const base = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_recall") {
        return { status: "refused", reason: "other_project" };
      }
      return base(command, args);
    });
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    fireEvent.contextMenu(messageRows()[2]);
    fireEvent.click(plainItem());
    await waitFor(() =>
      expect(aiWorkspace.notice()).toEqual({
        text: i18n.t("ai.recall.refused.otherProject"),
        tone: "error",
      }),
    );
    expect(messageRows()).toHaveLength(4);
  });

  it("holds the conversation while a recall is in flight, and applies its document after the panel moved", async () => {
    backend.conversations = { s1: conversation };
    const base = invokeMock.getMockImplementation()!;
    let release!: () => void;
    const replied = new Promise<void>((resolve) => { release = resolve; });
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_recall") {
        await replied;
      }
      return base(command, args);
    });
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    fireEvent.contextMenu(messageRows()[2]);
    fireEvent.click(undoItem());
    await waitFor(() => expect(invokeMock.mock.calls.some(([command]) => command === "ai_recall")).toBe(true));
    // The recall rewrites this conversation: no other one opens meanwhile, and
    // "New conversation" says why. The list itself still opens.
    expect(switcher().disabled).toBe(false);
    const fresh = document.querySelector(".ai-session-new") as HTMLButtonElement;
    expect(fresh.disabled).toBe(true);
    expect(fresh.getAttribute("title")).toBe(i18n.t("ai.sessions.newBlocked"));
    fresh.disabled = false;
    fireEvent.click(fresh);
    expect(aiSession.open()).toBe("s1");
    expect(messageRows()).toHaveLength(4);

    // The panel moves to another workspace before the reply lands. The backend
    // already moved the document, so it is published; the conversation it
    // belonged to is off screen, so nothing is repainted into this one.
    await workspaceStore.open("/Users/me/other");
    await waitFor(() => expect(aiSession.open()).toBeNull());
    const restored = '@project "Recalled"\n  tempo: 90\n';
    backend.recallSnapshot = { ...makeSnapshot(), dsl_source: restored, revision: 1 };
    release();
    await waitFor(() => expect(store.dslSource()).toBe(restored));
    expect(aiSession.open()).toBeNull();
    expect(input().value).toBe("");
    expect(messageRows()).toHaveLength(0);
  });

  it("withholds the recall in the history a compaction replaced", async () => {
    backend.conversations = { s1: conversation };
    backend.compactedSessions = ["s1"];
    backend.original = { s1: conversation };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    fireEvent.click(document.querySelector(".ai-transcript-earlier")!);
    await waitFor(() => expect(document.querySelector(".ai-original-banner")).toBeTruthy());
    fireEvent.contextMenu(messageRows()[2]);
    const item = plainItem();
    expect(item.getAttribute("aria-disabled")).toBe("true");
    expect(item.querySelector(".context-menu-hint")?.textContent).toBe(i18n.t("ai.revert.originalView"));
    fireEvent.click(item);
    expect(backend.recalls).toHaveLength(0);
  });

  it("withholds the recall while a turn is still writing the history", async () => {
    backend.conversations = { s1: conversation };
    backend.projectBase = SNAPSHOT_BASE;
    // The conversation the inherited turn writes is the one on screen: while
    // the turn runs, the panel does not switch to another one.
    aiSession.setOpen("s1");
    aiSession.setTurn({ session: "s1", started: Date.now() });
    backend.active = { request_id: "r1", session_id: "s1" };
    await mountPanel();
    await waitFor(() => expect(messageRows()).toHaveLength(4));
    await waitFor(() => expect(document.querySelector(".ai-turn-orphan")).toBeTruthy());

    expect(invokeMock).toHaveBeenCalledWith("get_project", { ifChangedSince: SNAPSHOT_BASE });
    fireEvent.contextMenu(messageRows()[2]);
    const item = plainItem();
    expect(item.getAttribute("aria-disabled")).toBe("true");
    expect(item.querySelector(".context-menu-hint")?.textContent).toBe(i18n.t("ai.recall.turnRunning"));
    fireEvent.click(item);
    expect(backend.recalls).toHaveLength(0);
  });

  it("withholds the recall while the panel is sending a message", async () => {
    backend.conversations = { s1: conversation };
    await mountPanel();
    await openSwitcher();
    fireEvent.click(document.querySelector(".ai-session-row-title")!);
    await waitFor(() => expect(messageRows()).toHaveLength(4));

    const pending = held();
    backend.chat = () => pending.promise;
    fireEvent.input(input(), { target: { value: "and now?" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(document.querySelector(".ai-send-btn.cancel")).toBeTruthy());

    fireEvent.contextMenu(messageRows()[2]);
    const item = plainItem();
    expect(item.getAttribute("aria-disabled")).toBe("true");
    expect(item.querySelector(".context-menu-hint")?.textContent).toBe(i18n.t("ai.recall.turnRunning"));
    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(document.querySelector(".ai-send-btn.cancel")).toBeNull());
  });
});

describe("the history a compaction replaced", () => {
  const original: WireMessage[] = [
    { role: "user", content: "the replaced question" },
    { role: "assistant", content: "The replaced answer." },
  ];
  const earlier = () => document.querySelector(".ai-transcript-earlier") as HTMLButtonElement;
  const banner = () => document.querySelector(".ai-original-banner");
  const originals = () => invokeMock.mock.calls.filter(([command]) => command === "sessions_original").length;
  /** Holds the next answer of one command until the test releases it. */
  function holdNext(name: string) {
    const gate = held();
    const base = invokeMock.getMockImplementation()!;
    let armed = true;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (armed && command === name) {
        armed = false;
        await gate.promise;
      }
      return base(command, args);
    });
    return gate;
  }

  beforeEach(() => {
    backend.sessions = [
      session({ id: "s1", title: "intro idea" }),
      session({ id: "s2", title: "verse idea", updated: "2026-10-27T09:00:00.000Z" }),
    ];
    backend.conversations = {
      s1: [{ role: "user", content: "an intro" }, { role: "assistant", content: "Here is an intro." }],
      s2: [{ role: "user", content: "a verse" }, { role: "assistant", content: "Here is a verse." }],
    };
    backend.compactedSessions = ["s1"];
    backend.original = { s1: original };
  });

  async function openFirst() {
    await mountPanel();
    await openSwitcher();
    fireEvent.click(screen.getByText("intro idea"));
    await waitFor(() => expect(document.body.textContent).toContain("Here is an intro."));
  }

  it("drops an original-history reply that a later paint superseded", async () => {
    await openFirst();
    const gate = holdNext("sessions_original");
    fireEvent.click(earlier());
    await waitFor(() => expect(originals()).toBe(1));
    await openSwitcher();
    fireEvent.click(screen.getByText("verse idea"));
    await waitFor(() => expect(document.body.textContent).toContain("Here is a verse."));

    gate.resolve(undefined);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(banner()).toBeNull();
    expect(document.body.textContent).not.toContain("The replaced answer.");
    expect(document.body.textContent).toContain("Here is a verse.");
  });

  it("keeps the original history over a repaint it superseded", async () => {
    await openFirst();
    fireEvent.click(earlier());
    await waitFor(() => expect(banner()).toBeTruthy());

    // Back starts a repaint the test holds; the original is asked for again.
    const gate = holdNext("sessions_open");
    fireEvent.click(document.querySelector(".ai-original-back")!);
    await waitFor(() => expect(earlier()).toBeTruthy());
    fireEvent.click(earlier());
    await waitFor(() => expect(banner()).toBeTruthy());
    expect(document.body.textContent).toContain("The replaced answer.");

    gate.resolve(undefined);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(banner()).toBeTruthy();
    expect(document.body.textContent).toContain("The replaced answer.");
  });

  it("refuses the original history while a turn writes the conversation", async () => {
    await openFirst();
    const pending = held();
    backend.chat = () => pending.promise;
    fireEvent.input(input(), { target: { value: "and now?" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(document.querySelector(".ai-send-btn.cancel")).toBeTruthy());

    fireEvent.click(earlier());
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(originals()).toBe(0);
    expect(banner()).toBeNull();
    expect(document.body.textContent).toContain("and now?");
    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(document.querySelector(".ai-send-btn.cancel")).toBeNull());
  });
});

describe("a stopped turn", () => {
  const assistantCall = (...ids: string[]): WireMessage => ({
    role: "assistant", content: null,
    tool_calls: ids.map(id => ({ id, type: "function", function: { name: "tracks_list", arguments: "{}" } })),
  });
  const toolResult = (id: string): WireMessage => ({ role: "tool", tool_call_id: id, content: '{"ok":true}' });
  const question: WireMessage = { role: "user", content: "add a bass" };

  it("offers Retry unless the user cancelled, and Continue only for a turn that went past its question", () => {
    expect(canRetry({ messages: [question], edits: 0 })).toBe(true);
    expect(canContinue({ messages: [question], edits: 0 })).toBe(false);
    // A cancel is deliberate: it can be continued but not resent as a failure.
    const cancelling = { messages: [question], edits: 0, stop: { cancelled: true, done: 1, planned: 2, edits: 0 } };
    expect(canRetry(cancelling)).toBe(false);
    expect(canContinue(cancelling)).toBe(true);
    // A cancel before any call returned leaves nothing to resume.
    const beforeAnyCall = { messages: [question], edits: 0, stop: { cancelled: true, done: 0, planned: 0, edits: 0 } };
    expect(canContinue(beforeAnyCall)).toBe(false);
    // A provider failure after a tool round is both.
    expect(canContinue({
      messages: [assistantCall("a"), toolResult("a")],
      edits: 0,
      stop: { cancelled: false, done: 1, planned: 1, edits: 0, failure_kept: true },
    })).toBe(true);
    // A batch the cap committed already landed: resending it would apply the
    // same edits twice, so only Continue is offered.
    const capped = { messages: [question], edits: 3, stop: { cancelled: false, done: 16, planned: 16, edits: 3, committed: true } };
    expect(canRetry(capped)).toBe(false);
    expect(canContinue(capped)).toBe(true);
    // A kept failure or timeout failed on the last request. Retry resends that
    // request over the same wire, so it does not replay the applied calls.
    const keptFailure = { messages: [assistantCall("a"), toolResult("a")], edits: 1, stop: { cancelled: false, done: 1, planned: 1, edits: 1, committed: true, failure_kept: true } };
    expect(canRetry(keptFailure)).toBe(true);
    expect(canContinue(keptFailure)).toBe(true);
    const timedOut = { messages: [assistantCall("a"), toolResult("a")], edits: 1, stop: { cancelled: false, done: 1, planned: 1, edits: 1, committed: true, timed_out: true } };
    expect(canRetry(timedOut)).toBe(true);
    // The provider layer says the same request cannot work: no Retry.
    expect(canRetry({ messages: [question], edits: 0, retryable: false })).toBe(false);
    expect(canRetry({ messages: [question], edits: 0, retryable: true })).toBe(true);
  });

  it("reads back the turn's question and its media, never the loop's own rows", () => {
    const nudge = "You have 3 tool rounds left in this turn. Write or answer with what you have now; if something is still missing, say what it is.";
    const media: MediaAttachment[] = [{ kind: "audio", name: "take.wav", path: "/tmp/take.wav", mime: "audio/wav", bytes: 10, duration_secs: 1, sha256: "a".repeat(64) }];
    const wire: WireMessage[] = [
      { role: "system", content: "prompt" },
      { role: "user", content: "listen", media },
      assistantCall("a"),
      toolResult("a"),
      { role: "user", content: nudge },
    ];
    expect(userTurnOf(wire)).toEqual({ role: "user", content: "listen", media });
    expect(userTurnOf([{ role: "user", content: nudge }])).toBeNull();
  });
});


describe("compaction failures and clearing history", () => {
  it("writes a localized row when the summary call failed", async () => {
    backend.sessions = [session({ id: "s1", title: "intro idea" })];
    backend.conversations = { s1: [{ role: "user", content: "an intro" }] };
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    emitSession({ session_id: "s1", notice: "compaction_failed", reason: "provider_error" });
    await waitFor(() => {
      expect(document.querySelector(".ai-messages")?.textContent)
        .toContain("the provider did not answer");
    });
  });

  it("names a rejected summary in the transcript", async () => {
    backend.sessions = [session({ id: "s1", title: "intro idea" })];
    backend.conversations = { s1: [{ role: "user", content: "an intro" }] };
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    emitSession({ session_id: "s1", notice: "compaction_failed", reason: "rejected" });
    await waitFor(() => {
      expect(document.querySelector(".ai-messages")?.textContent)
        .toContain("not smaller than the mechanical one");
    });
  });

  it("ignores another conversation's failure notice", async () => {
    backend.sessions = [session({ id: "s1", title: "intro idea" }), session({ id: "s2", title: "another idea" })];
    backend.conversations = { s1: [{ role: "user", content: "an intro" }] };
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    emitSession({ session_id: "s2", notice: "compaction_failed", reason: "provider_error" });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(document.querySelector(".ai-messages")?.textContent)
      .not.toContain("the provider did not answer");
  });

  it("asks before clearing old history and reports what it freed", async () => {
    backend.sessions = [session({ id: "s1", title: "intro idea" })];
    backend.conversations = { s1: [{ role: "user", content: "an intro" }] };
    askDialogMock.mockResolvedValue(true);
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    const field = input();
    fireEvent.input(field, { target: { value: "/clear" } });
    await waitFor(() => expect(document.querySelector(".ai-command-row")).toBeTruthy());
    fireEvent.click(document.querySelector(".ai-command-row")!);
    await waitFor(() => expect(askDialogMock).toHaveBeenCalled());
    await waitFor(() => expect(backend.cleared).toEqual([{ id: "s1" }]));
  });

  it("clears nothing when the confirmation is declined", async () => {
    backend.sessions = [session({ id: "s1", title: "intro idea" })];
    backend.conversations = { s1: [{ role: "user", content: "an intro" }] };
    askDialogMock.mockResolvedValue(false);
    aiSession.setOpen("s1");
    await mountPanel();
    await waitFor(() => expect(openTitle()).toBe("intro idea"));
    const field = input();
    fireEvent.input(field, { target: { value: "/clear" } });
    await waitFor(() => expect(document.querySelector(".ai-command-row")).toBeTruthy());
    fireEvent.click(document.querySelector(".ai-command-row")!);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(backend.cleared).toEqual([]);
  });

  it("marks a store compaction as a checkpoint but not a loop fold row", () => {
    const rows = restoredTranscript([
      {
        role: "user",
        context: "summary",
        content: "Conversation summary written 2026-11-03. Standing intent: mix.",
        message_meta: { version: 1, kind: "summary", discarded_auditions: 0 },
      },
      {
        role: "user",
        context: "summary",
        content: "Wire compaction: older messages were folded into this line.",
        message_meta: { version: 1, kind: "summary" },
      },
    ]);
    expect(rows[0].checkpoint).toBe(true);
    expect(rows[1].context).toBe("summary");
    expect(rows[1].checkpoint).toBeUndefined();
  });
});
