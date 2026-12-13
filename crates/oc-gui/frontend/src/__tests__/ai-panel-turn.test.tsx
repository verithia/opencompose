/**
 * A turn in flight must never look like nothing happened: the transcript's last
 * row names the phase, the provider and model and the elapsed seconds, the
 * composer's one button stops that turn while the composer is empty, and the
 * composer clears on every send instead of leaving the draft behind.
 */
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@solidjs/testing-library";
import { invokeMock, makeSnapshot, makeTrack, openStepGroups, aiConfigWire } from "./setup";
import { store } from "../stores/project";
import { AiPanel } from "../components/AiPanel";
import { aiLimits } from "../stores/aiLimits";
import { aiSession } from "../stores/aiSession";
import { resetStats } from "../stores/aiStats";
import { i18n } from "../stores/i18n";
import { workspaceStore } from "../stores/workspace";
import { aiWorkspace } from "../stores/aiWorkspace";
import { aiConfig, getActiveProvider, hasUnsavedConfig } from "../ai/config";
import { elapsedLabel, stopStalled, STOP_STALLED_SECONDS } from "../ai/transcript";
import type { SessionMeta } from "../ai/sessions";
import type { WireMessage } from "../ai/wire";
import type { TurnOutcome } from "../ai/api";
import { answerFakeTurn, cancelFakeTurn, emitTurnEvent, emitTurnProject, fakeTurnRunning, replyFakeTurn, resetFakeTurns, runFakeTurn, type TurnStartArgs } from "./helpers/fakeTurn";

const CAPABILITIES = { text: true, audio_in: false, audio_out: false, native_tool_calling: true, streaming: true };

const CATALOG = {
  version: "fixture",
  providers: [
    {
      id: "deepseek",
      name: "DeepSeek",
      kind: "openai_chat_completions",
      hosts: ["api.deepseek.com"],
      auth_providers: [],
      models: [
        { id: "deepseek-flash", name: "DeepSeek Flash", context: 900000, max_output: 8192, capabilities: CAPABILITIES, status: "active" },
      ],
    },
  ],
};

const SETS = [
  { id: "project-edit", title: "Project edit", description: "Tracks, presets and buses", tools: ["tracks_list"], default_on: true },
];

const TOOLS = [
  { name: "tracks_list", description: "List tracks and their mix", area: "project", mutation: false, inputSchema: {} },
  { name: "tracks_add", description: "Add a track", area: "tracks", mutation: true, inputSchema: {} },
  {
    name: "edit_subtree",
    description: "Propose one complete subtree replacement",
    area: "project",
    inputSchema: { type: "object", properties: { path: { type: "string" }, new_dsl: { type: "string" } }, required: ["path", "new_dsl"] },
  },
];

function session(overrides: Partial<SessionMeta> = {}): SessionMeta {
  return {
    id: "s1",
    title: "first",
    created: "2026-10-28T09:00:00.000Z",
    updated: "2026-10-28T09:00:00.000Z",
    model: "deepseek-flash",
    provider: "deepseek",
    workspace_key: "3f2a1b0c",
    workspace: "/Users/me/songs",
    turns: 1,
    tokens: 20,
    ...overrides,
  };
}

type ChatCall = { messages: { role: string; content?: unknown }[]; requestId?: string; [key: string]: unknown };

/** Everything a test can steer; the mock below only reads it. */
const backend = {
  chat: async (): Promise<unknown> => ({ role: "assistant", content: "Hello." }),
  chatCalls: [] as ChatCall[],
  tool: async (_call: { tool: string; args: Record<string, unknown> }): Promise<unknown> => ({ tracks: [] }),
  cancel: null as null | ((requestId: string) => void),
  /** The request ids each `ai_cancel` named, in order. */
  cancelIds: [] as string[],
  snapshot: makeSnapshot() as unknown,
  sessions: [] as SessionMeta[],
  /** Saved messages whose event the fake sends after the turn's reply. */
  late: undefined as ((message: WireMessage) => boolean) | undefined,
  /** Calls the fake turns into questions. */
  askUser: (_call: { tool: string; args: Record<string, unknown> }) => false,
  /** Every `ai_turn_reply`, in order. */
  replies: [] as { requestId: string; callId: string; reply: Record<string, unknown> }[],
  /** The typed facts the turn's committed batch reports once. */
  changes: undefined as TurnOutcome["changes"],
};

function installBackend() {
  invokeMock.mockImplementation(async (cmd: string, args?: unknown) => {
    const typed = (args ?? {}) as Record<string, unknown>;
    switch (cmd) {
      case "load_ai_config": return aiConfigWire();
      case "save_ai_config": return { path: "/tmp/ai-providers.yaml", warnings: [] };
      case "ai_key_status": return true;
      case "ai_catalog": return CATALOG;
      case "ai_model_limits": return { provider_id: "x", model_id: "y", bundled: null, overridden: null };
      case "ai_toolsets": return SETS;
      case "ai_tools": return TOOLS;
      case "ai_build_context": return { dsl_context: '@project "Test Project"\n  tempo: 128\n' };
      case "ai_turn_start": return runFakeTurn(typed as unknown as TurnStartArgs, {
        chat: (round) => {
          backend.chatCalls.push({ ...round, messages: JSON.parse(JSON.stringify(round.messages)) } as unknown as ChatCall);
          return backend.chat();
        },
        tool: (call) => backend.tool(call),
        ask: (call) => call.tool === "edit_subtree" || call.tool === "tracks_remove",
        askUser: (call) => backend.askUser(call),
        late: (message) => backend.late?.(message) ?? false,
        changes: backend.changes,
      });
      case "ai_turn_answer": return answerFakeTurn(String(typed.requestId), String(typed.callId), typed.decision as never);
      case "ai_turn_reply": {
        backend.replies.push({ requestId: String(typed.requestId), callId: String(typed.callId), reply: typed.reply as Record<string, unknown> });
        return replyFakeTurn(String(typed.requestId), String(typed.callId), typed.reply as never);
      }
      case "ai_turn_questions": return [];
      case "ai_batch_recover": return null;
      case "ai_cancel": {
        backend.cancelIds.push(String(typed.requestId));
        if (backend.cancel) backend.cancel(String(typed.requestId));
        cancelFakeTurn(String(typed.requestId));
        return undefined;
      }
      case "ai_validate_edit": return { valid: true };
      case "extract_subtree": return { dsl_text: "@project \"Test Project\"\n" };
      case "diff_dsl": return { old_text: "before", new_text: "after", hunks: [{ lines: [{ kind: "Added", text: "+ @project" }] }] };
      case "sessions_start": return null;
      case "sessions_list": return backend.sessions.map((entry) => ({ ...entry }));
      case "sessions_new": {
        const meta = session({ id: `s${backend.sessions.length + 1}`, title: String(typed.title ?? "new") });
        backend.sessions = [meta, ...backend.sessions];
        return meta;
      }
      case "sessions_load":
      case "sessions_open": return { meta: session(), messages: [], skipped: 0, start: 0, total: 0, revision: "0", older_tokens: 0, state: [] };
      case "workspace_open": return { path: String(typed.path ?? ""), name: "other", detached: false, projects: [] };
      case "workspaces_list": return [];
      default: return backend.snapshot;
    }
  });
}

const input = () => document.querySelector(".ai-input") as HTMLTextAreaElement;
const sendButton = () => document.querySelector(".ai-send-btn") as HTMLButtonElement;
/** The transcript's pending row, or null when no turn is in flight. */
const pendingRow = () => document.querySelector(".ai-messages > .ai-pending") as HTMLElement | null;
/** The composer's button in its cancel state, or null while it sends. */
const cancelButton = () => document.querySelector(".ai-send-btn.cancel") as HTMLButtonElement | null;
const phase = () => document.querySelector(".ai-thinking-label")?.textContent ?? "";
const queuedTexts = () => [...document.querySelectorAll(".ai-queue-text")].map((row) => row.textContent);
const retryButton = () => document.querySelector(".ai-turn-retry") as HTMLButtonElement | null;
const systemRows = () => [...document.querySelectorAll(".ai-message.system")];
const answers = () => [...document.querySelectorAll(".ai-message.assistant")];

async function mount() {
  await store.initProject();
  const view = render(() => <AiPanel />);
  await waitFor(() => expect(document.querySelector(".ai-save-notice")).toBeFalsy());
  await waitFor(() => expect(document.querySelector(".ai-toolset-chip")).toBeTruthy());
  await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("sessions_list", {}));
  return view;
}

async function typeAndSend(text: string) {
  fireEvent.input(input(), { target: { value: text } });
  fireEvent.click(sendButton());
}

/** Start a turn and keep it open, so the pending row has something to report. */
async function startTurn(text = "first") {
  await typeAndSend(text);
  await waitFor(() => expect(backend.chatCalls).toHaveLength(1));
  await waitFor(() => expect(pendingRow()).toBeTruthy());
}

/** A promise the test resolves when it wants the provider to answer. */
function held() {
  let resolve!: (value: unknown) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

beforeEach(() => {
  invokeMock.mockReset();
  backend.chat = async () => ({ role: "assistant", content: "Hello." });
  backend.chatCalls = [];
  backend.tool = async () => ({ tracks: [] });
  backend.cancel = null;
  backend.cancelIds = [];
  backend.replies = [];
  backend.askUser = () => false;
  backend.snapshot = makeSnapshot();
  backend.sessions = [];
  backend.late = undefined;
  backend.changes = undefined;
  i18n.setLocale("en");
  aiLimits.setActiveContext(null);
  resetStats();
  aiSession.reset();
  workspaceStore.reset();
  installBackend();
});

afterEach(() => {
  cleanup();
  resetFakeTurns();
  aiSession.reset();
  workspaceStore.reset();
  aiLimits.setActiveContext(null);
  resetStats();
});

describe("the turn in flight", () => {
  it("keeps the waiting row mounted while the next message is typed", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    await startTurn("work on the song");
    const status = pendingRow()!.querySelector(".ai-thinking")!;
    const label = status.querySelector(".ai-thinking-label")!;
    const original = label.textContent;
    for (const draft of ["a", "ab", "abc", "a next instruction", ""]) {
      fireEvent.input(input(), { target: { value: draft } });
      await Promise.resolve();
      expect(pendingRow()!.querySelector(".ai-thinking")).toBe(status);
      expect(status.querySelector(".ai-thinking-label")).toBe(label);
      expect(label.textContent).toBe(original);
      expect(status.isConnected).toBe(true);
    }
    expect(backend.chatCalls).toHaveLength(1);
    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(pendingRow()).toBeNull());
  });

  it("is the transcript's last row, with the phase, the model, the clock and the way out", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    await typeAndSend("add a bass line");

    const row = pendingRow();
    expect(row).toBeTruthy();
    // The strip above the composer is gone; the row is the transcript's own.
    expect(document.querySelector(".ai-turn-status")).toBeNull();
    expect(document.querySelector(".ai-messages")!.lastElementChild).toBe(row);
    // One content cell spanning the row: the dots already say who is working,
    // so the waiting row carries no role cell of its own.
    expect(row!.querySelector(".ai-message-role")).toBeNull();
    expect(row!.querySelectorAll(".ai-message-content")).toHaveLength(1);
    expect(row!.querySelector(".ai-message-content .ai-thinking")).toBeTruthy();
    expect(phase()).toContain("Waiting for deepseek-v4-flash/deepseek-flash");
    expect(row!.querySelector(".ai-thinking-elapsed")?.textContent).toBe("0s");
    // The composer's own button is the way out while nothing is typed.
    expect(cancelButton()!.getAttribute("aria-label")).toBe("Cancel request");

    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(pendingRow()).toBeNull());
    expect(answers().at(-1)?.textContent).toContain("Done.");
  });

  it("names the tool that is running", async () => {
    let turn = 0;
    const pending = held();
    backend.chat = async () => {
      turn += 1;
      if (turn === 1) {
        return {
          role: "assistant", content: null,
          tool_calls: [{ id: "call-1", type: "function", function: { name: "tracks_list", arguments: "{}" } }],
        };
      }
      return pending.promise;
    };
    const tool = held();
    backend.tool = () => tool.promise;
    await mount();
    await typeAndSend("describe the mix");

    await waitFor(() => expect(phase()).toBe("Track list in progress"));
    tool.resolve({ tracks: [] });
    // The result landed, so the row goes back to waiting for the answer.
    await waitFor(() => expect(phase()).toContain("Waiting for deepseek-v4-flash/deepseek-flash"));

    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(pendingRow()).toBeNull());
  });

  it("matches active text calls to their receipts and keeps the folded phase current", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    const view = await mount();
    await startTurn("move a clip");
    const call = backend.chatCalls[0] as unknown as TurnStartArgs;
    const send = (event: Parameters<typeof emitTurnEvent>[2]) => emitTurnEvent(call.requestId, call.sessionId, event);
    const text_call = { id: "move", tool: "clip_operation" };
    send({ type: "message", message: {
      role: "assistant", message_meta: { version: 1, kind: "assistant", text_call },
      thinking: [{ text: "Move one clip." }],
      content: JSON.stringify({ tool: text_call.tool, args: { action: "move", placement_id: 8, expected_revision: 2 } }),
    } });
    const group = view.container.querySelector<HTMLDetailsElement>(".ai-step-group")!;
    group.open = false;
    fireEvent(group, new Event("toggle"));
    send({ type: "running", call_id: text_call.id, tool: text_call.tool });
    const status = () => pendingRow()?.querySelector(".ai-thinking-label")?.textContent;
    expect(status()).toBe("Clip edit in progress");
    expect(group.textContent).toContain("Clip edit in progress");
    expect(group.open).toBe(false);
    send({ type: "message", message: { role: "tool", tool_call_id: "older", content: "{}" } });
    expect(status()).toBe("Clip edit in progress");
    send({ type: "message", message: {
      role: "user", message_meta: { version: 1, kind: "application_result", text_call },
      content: '{"ok":true,"revision":3,"placement_id":8}',
    } });
    expect(status()).toContain("Waiting for");
    expect(group.textContent).not.toContain("in progress");
    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(pendingRow()).toBeNull());
    expect(group.textContent).toContain("Clip edit");
  });

  it("says it is stopping once Stop is pressed, and clears when the turn settles", async () => {
    const pending = held();
    const stop = held();
    backend.chat = () => pending.promise;
    backend.cancel = () => { void stop.promise.then(() => pending.reject({ kind: "cancelled", message: "Request cancelled" })); };
    await mount();
    await startTurn("long request");

    fireEvent.click(cancelButton()!);
    await waitFor(() => expect(phase()).toBe("Stopping…"));
    // The stop is still visible: the turn has not settled, so the row stays.
    expect(pendingRow()).toBeTruthy();

    stop.resolve(undefined);
    await waitFor(() => expect(pendingRow()).toBeNull());
    await waitFor(() => expect(input().disabled).toBe(false));
    expect(document.body.textContent).toContain("Cancelled before any edit; the project is unchanged.");
    expect(answers()).toHaveLength(0);
  });

  it.each(["", "My unsent next instruction"])("cancel preserves the composer as %j instead of restoring the sent prompt", async (draft) => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    await startTurn("the prompt already sent");
    fireEvent.input(input(), { target: { value: draft } });
    // A nonempty draft changes the send button, so invoke the same cancel
    // action through the backend and settle the existing turn.
    if (draft) {
      const id = String(backend.chatCalls[0].requestId);
      cancelFakeTurn(id);
    } else fireEvent.click(cancelButton()!);
    await waitFor(() => expect(pendingRow()).toBeNull());
    expect(input().value).toBe(draft);
    expect(document.body.textContent).toContain("Cancelled before any edit; the project is unchanged.");
  });

  it("keeps the sent composer clear when the credential read fails", async () => {
    backend.chat = async () => {
      throw { kind: "auth", message: "The API key could not be read from the keychain", retryable: true };
    };
    await mount();
    await typeAndSend("add a bass line");

    // A failure leaves the sent composer clear; Retry carries the saved request.
    await waitFor(() => expect(pendingRow()).toBeNull());
    await waitFor(() => expect(systemRows()).toHaveLength(1));
    expect(systemRows()[0].textContent).toContain("The API key could not be read");
    expect(retryButton()).toBeTruthy();
    expect(input().value).toBe("");
    expect(pendingRow()).toBeNull();
    expect(answers()).toHaveLength(0);
  });

  it("paints an empty provider reply as a failure with Retry, not as an answer", async () => {
    backend.chat = async () => ({ role: "assistant", content: "   " });
    await mount();
    await typeAndSend("describe the mix");

    await waitFor(() => expect(pendingRow()).toBeNull());
    await waitFor(() => expect(systemRows()).toHaveLength(1));
    expect(systemRows()[0].textContent).toContain("Provider returned no text.");
    expect(retryButton()).toBeTruthy();
    expect(answers()).toHaveLength(0);
    expect(input().value).toBe("");
  });

  it("words a folded wire from its numbers in the interface language", async () => {
    backend.chat = async () => {
      const round = backend.chatCalls.at(-1)! as unknown as { requestId: string; sessionId: string };
      emitTurnEvent(round.requestId, round.sessionId, {
        type: "wire_folded", before_rows: 900, before_bytes: 9_000_000,
        after_rows: 120, after_bytes: 800_000, folded: 390, kept: 40,
      });
      return { role: "assistant", content: "Done." };
    };
    await mount();
    await typeAndSend("describe the mix");
    await waitFor(() => expect(answers()).toHaveLength(1));
    expect(systemRows().map((row) => row.textContent).join(" ")).toContain(
      i18n.t("ai.turn.wireFolded", { folded: 390, before: 900, after: 120 }),
    );
  });

  it("paints an answer whose event arrives after the turn's reply, once and in order", async () => {
    backend.late = (message) => message.role === "assistant";
    backend.chat = async () => ({ role: "assistant", content: "Saved, then announced." });
    await mount();
    await typeAndSend("describe the mix");

    await waitFor(() => expect(pendingRow()).toBeNull());
    await waitFor(() => expect(answers()).toHaveLength(1));
    expect(answers()[0].textContent).toContain("Saved, then announced.");
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(answers()).toHaveLength(1);
    expect([...document.querySelectorAll(".ai-messages .ai-message")].map((row) => row.className))
      .toEqual(["ai-message user", "ai-message assistant"]);
  });

  it("paints a late answer ahead of the queued message its turn sent next", async () => {
    const first = held();
    let round = 0;
    backend.late = (message) => message.content === "First answer, announced late.";
    backend.chat = () => {
      round += 1;
      return round === 1 ? first.promise : new Promise(() => {});
    };
    await mount();
    await startTurn("first");
    fireEvent.input(input(), { target: { value: "next" } });
    fireEvent.click(sendButton());
    await waitFor(() => expect(queuedTexts()).toEqual(["next"]));

    // The first turn settles and its flush starts the queued one before the
    // first turn's answer is announced.
    first.resolve({ role: "assistant", content: "First answer, announced late." });
    await waitFor(() => expect(backend.chatCalls).toHaveLength(2));
    await waitFor(() => expect(answers()).toHaveLength(1));
    expect(answers()[0].textContent).toContain("First answer, announced late.");
    const rows = [...document.querySelectorAll(".ai-messages .ai-message:not(.ai-pending)")]
      .map((row) => `${row.className}:${row.querySelector(".ai-message-content")?.textContent ?? ""}`);
    expect(rows).toEqual([
      "ai-message user:first",
      "ai-message assistant:First answer, announced late.",
      "ai-message user:next",
    ]);
  });

  it("places late saved rows ahead of the failure row the reply already added", async () => {
    let round = 0;
    backend.late = () => true;
    backend.chat = async () => {
      round += 1;
      if (round === 1) {
        return {
          role: "assistant", content: null,
          tool_calls: [{ id: "call-1", type: "function", function: { name: "tracks_list", arguments: "{}" } }],
        };
      }
      throw { kind: "provider", message: "connection reset", retryable: true };
    };
    await mount();
    await typeAndSend("describe the mix");

    await waitFor(() => expect(systemRows()).toHaveLength(1));
    expect(systemRows()[0].textContent).toContain("Error: connection reset");
    await waitFor(() => {
      openStepGroups();
      expect(document.querySelectorAll(".ai-message.tool")).toHaveLength(1);
    });
    openStepGroups();
    const tool = document.querySelector(".ai-message.tool")!;
    const failure = systemRows()[0];
    // The saved call and its result precede the failure the reply reported.
    expect(failure.compareDocumentPosition(tool) & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();
    expect(document.querySelectorAll(".ai-message.tool")).toHaveLength(1);
    expect(systemRows()).toHaveLength(1);
    expect(retryButton()).toBeTruthy();
  });

  it("keeps a live turn and its draft when the terminal host refuses New", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, args?: unknown) =>
      command === "sessions_start" ? Promise.reject(new Error("Wait for the turn.")) : original(command, args));
    await mount();
    await startTurn();
    const previous = aiSession.open();
    fireEvent.input(input(), { target: { value: "next thought" } });
    fireEvent.click(document.querySelector(".ai-session-new")!);
    await waitFor(() => expect(document.querySelector(".ai-session-error")?.textContent).toContain("Wait for the turn."));
    expect(invokeMock).toHaveBeenCalledWith("sessions_start", {
      selection: expect.objectContaining({ previous, turnActive: true }),
    });
    expect(pendingRow()).toBeTruthy();
    expect(aiSession.open()).toBe(previous);
    expect(input().value).toBe("next thought");
    expect(backend.cancelIds).toHaveLength(0);
    pending.resolve({ role: "assistant", content: "Still here." });
    await waitFor(() => expect(document.body.textContent).toContain("Still here."));
  });

  it("abandons the turn when a new conversation starts, so no stale row lands", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    await startTurn("first");

    fireEvent.click(document.querySelector(".ai-session-new") as HTMLElement);
    await waitFor(() => expect(pendingRow()).toBeNull());
    expect(document.querySelectorAll(".ai-message")).toHaveLength(0);
    expect(input().disabled).toBe(false);

    // The provider answers a turn nobody is watching: nothing is painted.
    pending.resolve({ role: "assistant", content: "Late answer." });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(document.body.textContent).not.toContain("Late answer.");
    expect(answers()).toHaveLength(0);
    expect(backend.chatCalls).toHaveLength(1);
  });

  it("stops the turn when the workspace changes and drops its late rows", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    await startTurn("first");

    await workspaceStore.open("/Users/me/other");
    await waitFor(() => expect(pendingRow()).toBeNull());
    expect(document.querySelectorAll(".ai-message")).toHaveLength(0);
    expect(input().disabled).toBe(false);

    pending.resolve({ role: "assistant", content: "Late answer." });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(document.body.textContent).not.toContain("Late answer.");
  });

  it("never resumes a superseded turn's tool dispatch", async () => {
    // The abandoned turn asks for a read the test holds, then for a mutating
    // call. The fence has to hold between the two.
    const read = held();
    const dispatched: string[] = [];
    backend.tool = async (call) => {
      dispatched.push(call.tool);
      return call.tool === "tracks_list" ? read.promise : { ok: true };
    };
    let turns = 0;
    backend.chat = async () => {
      turns += 1;
      if (turns > 1) return { role: "assistant", content: "Second answer." };
      return {
        role: "assistant", content: null,
        tool_calls: [
          { id: "call-1", type: "function", function: { name: "tracks_list", arguments: "{}" } },
          { id: "call-2", type: "function", function: { name: "tracks_add", arguments: JSON.stringify({ name: "lead" }) } },
        ],
      };
    };
    await mount();
    await typeAndSend("first");
    await waitFor(() => expect(dispatched).toEqual(["tracks_list"]));

    // Another workspace starts a new turn. Its own progress must not revive the
    // token the panel abandoned, even though the abandoned request is uncancelled.
    await workspaceStore.open("/Users/me/other");
    await waitFor(() => expect(pendingRow()).toBeNull());
    await typeAndSend("second");
    await waitFor(() => expect(answers().at(-1)?.textContent).toContain("Second answer."));

    read.resolve({ tracks: [] });
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(dispatched).toEqual(["tracks_list"]);
    expect(document.body.textContent).not.toContain("lead");
  });

  it("does not apply a replacement the window left waiting for approval", async () => {
    backend.chat = async () => ({
      role: "assistant", content: null,
      tool_calls: [{
        id: "call-1", type: "function",
        function: { name: "edit_subtree", arguments: JSON.stringify({ path: "project", new_dsl: "@project \"Test Project\"" }) },
      }],
    });
    const first = await mount();
    // The stored mode is require_approval, so the turn pauses on the card.
    fireEvent.click(document.querySelector('[data-permission="require_approval"]') as HTMLElement);
    await typeAndSend("tighten the intro");
    await waitFor(() => expect(document.querySelector(".ai-approval-card")).toBeTruthy());
    const applied = () => invokeMock.mock.calls.some(([command]) => command === "ai_apply_edit");
    expect(applied()).toBe(false);
    // The view goes away while the backend question waits. Detaching the
    // listeners neither cancels the turn nor supplies an approval.
    first.unmount();
    await waitFor(() => expect(applied()).toBe(false));
    expect(backend.cancelIds).toEqual([]);

    await mount();
    // This fixture reports no inherited question; it cannot invent an answer.
    await waitFor(() => expect(document.querySelector(".ai-approval-card")).toBeFalsy());
    expect(applied()).toBe(false);
  });

  it("leaves a backend turn running when the panel closes and ignores its late view callbacks", async () => {
    const pending = held();
    let rounds = 0;
    let toolEntered = false;
    backend.chat = async () => ++rounds === 1
      ? { role: "assistant", content: null, tool_calls: [{ id: "read", type: "function", function: { name: "tracks_list", arguments: "{}" } }] }
      : { role: "assistant", content: "Finished while the panel was closed." };
    backend.tool = () => { toolEntered = true; return pending.promise; };
    const first = await mount();
    await typeAndSend("inspect the song");
    await waitFor(() => expect(rounds).toBe(1));
    await waitFor(() => expect(toolEntered).toBe(true));
    const requestId = backend.chatCalls[0].requestId!;
    const marker = aiSession.turn();
    first.unmount();
    expect(backend.cancelIds).toEqual([]);
    expect(fakeTurnRunning(requestId)).toBe(true);
    expect(aiSession.turn()).toEqual(marker);
    pending.resolve({ tracks: [] });
    await waitFor(() => expect(rounds).toBe(2));
    await waitFor(() => expect(fakeTurnRunning(requestId)).toBe(false));
    expect(aiSession.turn()).toEqual(marker);
    expect(document.body.textContent).not.toContain("Finished while the panel was closed.");
  });

  it("shows a question card with options and sends the chosen answer", async () => {
    let round = 0;
    backend.chat = async () => {
      round += 1;
      return round === 1
        ? { role: "assistant", content: null, tool_calls: [{
            id: "q1", type: "function",
            function: { name: "ask_user", arguments: JSON.stringify({ question: "Which mood?", options: ["Warm", "Bright"] }) },
          }] }
        : { role: "assistant", content: "Bright wins." };
    };
    backend.askUser = (call) => call.tool === "ask_user";
    await mount();
    await typeAndSend("pick a mood");

    await waitFor(() => expect(document.querySelector(".ai-question-card")).toBeTruthy());
    expect(document.querySelector(".ai-question-card")!.textContent).toContain("Which mood?");
    const options = [...document.querySelectorAll(".ai-question-option")] as HTMLButtonElement[];
    expect(options.map((option) => option.textContent)).toEqual(["Warm", "Bright"]);
    fireEvent.click(options[1]);
    await waitFor(() => expect(backend.replies).toHaveLength(1));
    expect(backend.replies[0].reply).toEqual({ option: 1 });
    await waitFor(() => expect(document.querySelector(".ai-question-card")).toBeNull());
    await waitFor(() => expect(answers().at(-1)?.textContent).toContain("Bright wins."));
  });

  it("sends a typed answer when the question allows free text", async () => {
    let round = 0;
    backend.chat = async () => {
      round += 1;
      return round === 1
        ? { role: "assistant", content: null, tool_calls: [{
            id: "q2", type: "function",
            function: { name: "ask_user", arguments: JSON.stringify({ question: "What mood?", options: ["Warm"], free_text: true }) },
          }] }
        : { role: "assistant", content: "Noted." };
    };
    backend.askUser = (call) => call.tool === "ask_user";
    await mount();
    await typeAndSend("describe the mood");

    const field = await waitFor(() => {
      const element = document.querySelector(".ai-question-input") as HTMLInputElement | null;
      expect(element).toBeTruthy();
      return element!;
    });
    expect(field.getAttribute("maxlength")).toBe("4000");
    fireEvent.input(field, { target: { value: "Late-night jazz" } });
    fireEvent.click(document.querySelector(".ai-question-submit") as HTMLButtonElement);
    await waitFor(() => expect(backend.replies).toHaveLength(1));
    expect(backend.replies[0].reply).toEqual({ text: "Late-night jazz" });
    await waitFor(() => expect(answers().at(-1)?.textContent).toContain("Noted."));
  });

  it("keeps the question card and its text when the host refuses the answer", async () => {
    let round = 0;
    backend.chat = async () => {
      round += 1;
      return round === 1
        ? { role: "assistant", content: null, tool_calls: [{
            id: "q3", type: "function",
            function: { name: "ask_user", arguments: JSON.stringify({ question: "What mood?", free_text: true }) },
          }] }
        : { role: "assistant", content: "Noted." };
    };
    backend.askUser = (call) => call.tool === "ask_user";
    const base = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "ai_turn_reply") throw "text_too_long";
      return base(command, args);
    });
    await mount();
    await typeAndSend("describe the mood");

    const field = await waitFor(() => {
      const element = document.querySelector(".ai-question-input") as HTMLInputElement | null;
      expect(element).toBeTruthy();
      return element!;
    });
    fireEvent.input(field, { target: { value: "Too long to accept" } });
    fireEvent.click(document.querySelector(".ai-question-submit") as HTMLButtonElement);
    await waitFor(() => expect(document.querySelector(".ai-question-error")?.textContent)
      .toBe(i18n.t("ai.question.refused.textTooLong")));
    expect(document.querySelector(".ai-question-card")).toBeTruthy();
    expect((document.querySelector(".ai-question-input") as HTMLInputElement).value).toBe("Too long to accept");
  });

  it("keeps a pasted multi-line draft and does not send on Shift+Enter", async () => {
    await mount();
    fireEvent.input(input(), { target: { value: "line one\nline two" } });
    expect(input().tagName).toBe("TEXTAREA");
    expect(input().value).toBe("line one\nline two");
    fireEvent.keyDown(input(), { key: "Enter", shiftKey: true });
    expect(backend.chatCalls).toHaveLength(0);
    expect(input().value).toBe("line one\nline two");

    fireEvent.keyDown(input(), { key: "Enter" });
    await waitFor(() => expect(backend.chatCalls).toHaveLength(1));
    expect(backend.chatCalls[0].messages.at(-1)?.content).toBe("line one\nline two");
    expect(input().value).toBe("");
  });
});

describe("where the user's message sits", () => {
  it("is the right-aligned block with no role label, while the answer keeps its own", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    await typeAndSend("add a bass line");
    await waitFor(() => expect(document.querySelector(".ai-message.user")).toBeTruthy());

    // The modifier class the transcript's stylesheet aligns and caps.
    const user = document.querySelector(".ai-message.user") as HTMLElement;
    expect(user.classList.contains("user")).toBe(true);
    expect(user.querySelectorAll(".ai-message-content")).toHaveLength(1);
    expect(user.querySelector(".ai-message-content")?.textContent).toBe("add a bass line");
    expect(user.querySelector(".ai-message-role")).toBeNull();

    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(pendingRow()).toBeNull());
    // Ordinary messages are untouched: the answer still names its role.
    expect(answers().at(-1)?.querySelector(".ai-message-role")?.textContent).toBe("Assistant");
  });
});

describe("the composer's one button", () => {
  it("is Cancel request on an empty composer during a turn, and stops that turn", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    await typeAndSend("long request");
    await waitFor(() => expect(backend.chatCalls).toHaveLength(1));
    await waitFor(() => expect(pendingRow()).toBeTruthy());

    const button = cancelButton()!;
    expect(button.getAttribute("aria-label")).toBe("Cancel request");
    expect(button.textContent).toBe("\u25a0");
    expect(button.disabled).toBe(false);

    fireEvent.click(button);
    // The same cancellation the strip's button used: `ai_cancel`, naming the
    // request this turn started.
    await waitFor(() => expect(backend.cancelIds).toHaveLength(1));
    expect(backend.cancelIds[0]).toBe(backend.chatCalls[0].requestId);
    expect(invokeMock.mock.calls.some(([command]) => command === "ai_cancel")).toBe(true);
    await waitFor(() => expect(phase()).toBe("Stopping\u2026"));

    pending.reject({ kind: "cancelled", message: "Request cancelled" });
    await waitFor(() => expect(pendingRow()).toBeNull());
  });

  it("is Send when text is typed during a turn, and queues that text", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    await typeAndSend("first");
    await waitFor(() => expect(pendingRow()).toBeTruthy());

    fireEvent.input(input(), { target: { value: "while it runs" } });
    expect(cancelButton()).toBeNull();
    expect(sendButton().getAttribute("aria-label")).toBe("Send");
    expect(sendButton().disabled).toBe(false);

    fireEvent.click(sendButton());
    await waitFor(() => expect(queuedTexts()).toEqual(["while it runs"]));
    // A typed message never stops the turn it queues behind.
    expect(backend.cancelIds).toEqual([]);

    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(pendingRow()).toBeNull());
  });

  it("is a disabled Send on an empty composer with no turn running", async () => {
    await mount();
    expect(sendButton().getAttribute("aria-label")).toBe("Send");
    expect(sendButton().disabled).toBe(true);

    await typeAndSend("hello");
    await waitFor(() => expect(backend.chatCalls).toHaveLength(1));
  });

  it("takes both labels from the locale table", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    const englishSend = i18n.t("ai.input.send");
    expect(sendButton().getAttribute("aria-label")).toBe(englishSend);

    await typeAndSend("first");
    await waitFor(() => expect(pendingRow()).toBeTruthy());
    const englishCancel = i18n.t("ai.turn.stop");
    expect(sendButton().getAttribute("aria-label")).toBe(englishCancel);

    i18n.setLocale("zh-Hans");
    await waitFor(() => expect(sendButton().getAttribute("aria-label")).toBe(i18n.t("ai.turn.stop")));
    expect(i18n.t("ai.turn.stop")).not.toBe(englishCancel);
    expect(i18n.t("ai.input.send")).not.toBe(englishSend);

    i18n.setLocale("en");
    expect(sendButton().getAttribute("aria-label")).toBe(englishCancel);
    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(sendButton().disabled).toBe(true));
  });

  it("scrolls the transcript to the pending row when the turn starts", async () => {
    const pending = held();
    backend.chat = () => pending.promise;
    await mount();
    const list = document.querySelector(".ai-messages") as HTMLElement;
    // A transcript taller than its viewport, as a real conversation is.
    Object.defineProperty(list, "scrollHeight", { configurable: true, get: () => 1234 });
    Object.defineProperty(list, "clientHeight", { configurable: true, value: 400 });

    await typeAndSend("first");
    await waitFor(() => expect(pendingRow()).toBeTruthy());
    // The follow behaviour scrolls to the bottom, and the row is the bottom.
    await waitFor(() => expect(list.scrollTop).toBe(1234));
    expect(list.lastElementChild).toBe(pendingRow());

    pending.resolve({ role: "assistant", content: "Done." });
    await waitFor(() => expect(pendingRow()).toBeNull());
  });
});

describe("the pending row's clock", () => {
  it("counts seconds and minutes without inventing a negative time", () => {
    expect(elapsedLabel(0)).toBe("0s");
    expect(elapsedLabel(9.9)).toBe("9s");
    expect(elapsedLabel(60)).toBe("1:00");
    expect(elapsedLabel(75)).toBe("1:15");
    expect(elapsedLabel(-4)).toBe("0s");
  });

  it("only calls a stop stalled once the provider has had time to answer", () => {
    expect(stopStalled(STOP_STALLED_SECONDS - 0.1)).toBe(false);
    expect(stopStalled(STOP_STALLED_SECONDS)).toBe(true);
    expect(STOP_STALLED_SECONDS).toBe(10);
  });
});


describe("native edit snapshots", () => {
  it("hydrates tempo/name/dirty after native edits and commit", async () => {
    await mount();
    let round = 0;
    backend.chat = async () => ++round === 1
      ? {role:"assistant",content:null,tool_calls:[{id:"edit",type:"function",function:{name:"tracks_add",arguments:'{"name":"piano"}'}}]}
      : {role:"assistant",content:"Done."};
    backend.tool = async ({tool}) => {
      if (tool === "tracks_add") {
        const snap = makeSnapshot();
        snap.project.name = "Evening Sketch";
        snap.project.properties.tempo = 76;
        snap.dirty = true;
        backend.snapshot = snap;
        emitTurnProject(snap);
      }
      return {revision:2};
    };
    await typeAndSend("compose piano");
    await waitFor(() => expect(store.project.name).toBe("Evening Sketch"));
    await waitFor(() => expect(pendingRow()).toBeNull());
    expect(store.project.properties.tempo).toBe(76);
    expect(store.dirty()).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith("get_undo_state");
  });

  it("keeps the edited project when a turn fails", async () => {
    await mount();
    let round = 0;
    backend.chat = async () => {
      if (++round === 1) return {role:"assistant",content:null,tool_calls:[{id:"edit",type:"function",function:{name:"tracks_add",arguments:'{"name":"piano"}'}}]};
      throw new Error("provider offline");
    };
    backend.tool = async ({tool}) => {
      if (tool === "tracks_add") {
        const snap = makeSnapshot(); snap.project.name = "Transient edit"; backend.snapshot = snap;
        emitTurnProject(snap);
      }
      return {revision:2};
    };
    await typeAndSend("compose piano");
    await waitFor(() => expect(store.project.name).toBe("Transient edit"));
    await waitFor(() => expect(pendingRow()).toBeNull());
    expect(store.project.name).toBe("Transient edit");
  });
});


describe("provider reasoning channel", () => {
  it("shows live thinking and tool preparation inside the same step", async () => {
    let finish!: (reply: unknown) => void;
    backend.chat = async () => {
      const call = backend.chatCalls.at(-1)!;
      (call.onThinking as {onmessage: (text: string) => void}).onmessage("Inspect the available drum samples.");
      (call.onPreparing as {onmessage: (text: string) => void}).onmessage("sample_search");
      return new Promise(resolve => { finish = resolve; });
    };
    const view = await mount();
    await typeAndSend("find dry drums");
    await waitFor(() => expect(view.container.querySelector(".ai-step-group .ai-thinking-details")).not.toBeNull());
    expect(view.container.querySelector(".ai-step-group")?.textContent).toContain("Preparing sample search");
    expect(view.container.querySelectorAll(".ai-pending")).toHaveLength(1);
    const details = view.container.querySelector(".ai-step-group .ai-thinking-details") as HTMLDetailsElement;
    fireEvent.click(details.querySelector("summary")!);
    expect(details.open).toBe(true);
    const call = backend.chatCalls.at(-1)!;
    (call.onThinking as {onmessage: (text: string) => void}).onmessage(" Check the license.");
    await waitFor(() => expect(details.textContent).toContain("Check the license."));
    expect(view.container.querySelector(".ai-step-group .ai-thinking-details")).toBe(details);
    expect(details.open).toBe(true);
    finish({role: "assistant", content: "Ready."});
    await waitFor(() => expect(pendingRow()).toBeNull());
    openStepGroups(view.container);
    expect(view.container.querySelector(".ai-step-group")?.textContent).toContain("Inspect the available drum samples.");
  });

  it("honors a redacted saved block even when an earlier preview streamed", async () => {
    backend.chat = async () => {
      const call = backend.chatCalls.at(-1)! as unknown as TurnStartArgs;
      call.onThinking!.onmessage("Transient preview");
      return { role: "assistant", content: "Ready.", thinking: [{ redacted: "private", text: "withheld" }] };
    };
    const view = await mount();
    await typeAndSend("review");
    await waitFor(() => expect(answers().at(-1)?.textContent).toContain("Ready."));
    openStepGroups(view.container);
    expect(view.container.querySelector(".ai-messages")!.textContent).not.toMatch(/Transient preview|withheld|private/);
    expect(view.container.querySelector(".ai-step-group")).toBeNull();
  });

  it("keeps supplied reasoning separate from answer and exposes full details", async () => {
    backend.chat = async () => {
      const channel = backend.chatCalls.at(-1)!.onThinking as {onmessage: (text: string) => void};
      channel.onmessage("Read the piano score first. ");
      channel.onmessage("Then inspect its phrasing.");
      return {role:"assistant",content:"The piano is ready."};
    };
    const view = await mount();
    await typeAndSend("review piano");
    await waitFor(() => expect(view.container.querySelector(".ai-step-group")).not.toBeNull());
    openStepGroups(view.container);
    await waitFor(() => expect(view.container.querySelector(".ai-messages .ai-thinking-details")).not.toBeNull());
    await waitFor(() => expect(pendingRow()).toBeNull());
    openStepGroups(view.container);
    const details = view.container.querySelector(".ai-messages .ai-thinking-details") as HTMLDetailsElement;
    expect(details.open).toBe(false);
    expect(details.querySelector(".ai-thinking-content")?.textContent).toContain("Read the piano score first. Then inspect its phrasing.");
    fireEvent.click(details.querySelector("summary")!);
    expect(details.open).toBe(true);
    expect(view.container.querySelectorAll(".ai-message-content")[1].textContent).toBe("");
    expect(answers().at(-1)?.textContent).toContain("The piano is ready.");
  });
});

describe("the edit target", () => {
  it("falls back to the whole project when another document opens in the same folder", async () => {
    backend.snapshot = { ...makeSnapshot(), file_path: "/Users/me/songs/one.ocp" };
    await mount();
    aiWorkspace.setTargetPath("track:lead");
    expect(aiWorkspace.targetPath()).toBe("track:lead");

    // Same directory, another song: the track the target names is not in it.
    backend.snapshot = { ...makeSnapshot(), file_path: "/Users/me/songs/two.ocp" };
    await store.initProject();
    await waitFor(() => expect(aiWorkspace.targetPath()).toBe("project"));
  });

  it("drops a saved track target the open project does not have", async () => {
    backend.snapshot = {
      ...makeSnapshot({ tracks: [makeTrack("lead", 0)] }),
      file_path: "/Users/me/songs/one.ocp",
    };
    aiWorkspace.setTargetPath("track:lead");
    await mount();
    // The track exists here, so the restored target still addresses it.
    expect(aiWorkspace.targetPath()).toBe("track:lead");

    aiWorkspace.setTargetPath("track:ghost");
    cleanup();
    await mount();
    // A remounted panel checks the target against the document it now shows.
    await waitFor(() => expect(aiWorkspace.targetPath()).toBe("project"));
  });
});

describe("an unsaved provider draft", () => {
  it("is written before the turn leaves, so the request names the model on screen", async () => {
    await mount();
    aiConfig.updateProvider(getActiveProvider().id, { model: "deepseek-v4-pro" });
    expect(hasUnsavedConfig()).toBe(true);

    await typeAndSend("use the model I picked");
    await waitFor(() => expect(backend.chatCalls).toHaveLength(1));

    const commands = invokeMock.mock.calls.map(([command]) => String(command));
    const saved = commands.lastIndexOf("save_ai_config");
    expect(saved).toBeGreaterThanOrEqual(0);
    // The write precedes the request it applies to.
    expect(saved).toBeLessThan(commands.indexOf("ai_turn_start"));
    expect(hasUnsavedConfig()).toBe(false);
    expect(input().value).toBe("");
  });

  it("keeps the message when the draft cannot be written", async () => {
    await mount();
    aiConfig.updateProvider(getActiveProvider().id, { model: "deepseek-v4-pro" });
    const base = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "save_ai_config") throw new Error("disk full");
      return base(command, args);
    });

    await typeAndSend("do not lose this");
    await new Promise((resolve) => setTimeout(resolve, 20));

    // Nothing went out under a model the backend never stored, and the message
    // is still in the composer for the retry.
    expect(backend.chatCalls).toHaveLength(0);
    expect(input().value).toBe("do not lose this");
    expect(document.querySelector(".ai-save-notice")?.textContent).toContain("Settings could not be saved");
  });
});

describe("a turn's committed batch", () => {
  it("shows its typed changes once when the turn ends", async () => {
    backend.changes = {
      changes: [{ kind: "tempo", from: 120, to: 132 }],
      more: 0,
    };
    await mount();
    await typeAndSend("speed this up");

    await waitFor(() => expect(systemRows().some(row => row.textContent?.includes("This turn changed:"))).toBe(true));
    const changed = systemRows().filter(row => row.textContent?.includes("This turn changed:"));
    expect(changed).toHaveLength(1);
    expect(changed[0].textContent).toContain("This turn changed: Change tempo from 120 to 132 BPM");
  });
});
