import { describe, expect, it } from "vitest";
import { createSignal } from "solid-js";
import { fireEvent, render } from "@solidjs/testing-library";
import { AiStepGroup, stepDuration } from "../components/AiStepGroup";
import { i18n } from "../stores/i18n";
import { restoredTranscript, savedWireIndex, stepTranscript, toolRowOf, type ChatMessage } from "../ai/transcript";

function row(role: ChatMessage["role"], timestamp?: number, content = ""): ChatMessage {
  return { role, content, ...(timestamp === undefined ? {} : { timestamp }) };
}

describe("transcript step groups", () => {
  it("shows an invalid local replacement as a failed step live and after reload", () => {
    const call = { id: "proposal", type: "function", function: { name: "edit_subtree", arguments: "{}" } } as const;
    const content = JSON.stringify({ valid: false, errors: ["invalid clip"] });
    const live = toolRowOf(call, content);
    const restored = restoredTranscript([
      { role: "assistant", content: "", tool_calls: [call] },
      { role: "tool", tool_call_id: call.id, content },
    ]);
    expect(live.error).toBe(true);
    expect(restored.at(-1)).toMatchObject({ role: "tool", error: true, tool: { name: "edit_subtree" } });
    expect(toolRowOf(call, '{"declined":true}').error).toBeUndefined();
    expect(toolRowOf(call, '{"valid":true,"playback_gap":{"code":"not_yet_playable"}}').error).toBeUndefined();
  });

  it("keeps listening deliveries in the tool step without counting them as calls", () => {
    const entries = stepTranscript([
      row("user", 1000, "Improve the mix"), row("tool", 1100),
      { ...row("context", 1200, "Audition"), context: "audition" },
      { ...row("context", 1300, "A/B reference"), context: "audition" },
      row("tool", 1400), row("assistant", 1600, "Improved."),
    ], false);
    expect(entries.map(entry => entry.kind)).toEqual(["message", "step", "message"]);
    const step = entries[1];
    if (step.kind !== "step") throw new Error("expected a step");
    expect(step.rows).toHaveLength(4);
    expect(step.toolCalls).toBe(2);
    expect(step.running).toBe(false);
  });
  it("pairs tagged text calls by id, keeps the full result link and rewinds to the answer", () => {
    const text_call = { id: "t", tool: "clip_operation" };
    const args = { action: "move", placement_id: 9, expected_revision: 4 };
    const envelope = JSON.stringify({ tool: text_call.tool, args });
    const answer = {
      role: "user", message_meta: { version: 1, kind: "application_result", text_call },
      content: '{"tool_failed":true,"result_truncated":true,"preview":"too long"}',
      result_sha: "a".repeat(64),
    } as const;
    for (const content of [envelope, "```json\n" + envelope + "\n```"]) {
      const assistant = { role: "assistant", content, message_meta: { version: 1, kind: "assistant", text_call } } as const;
      const rows = restoredTranscript([assistant, answer]);
      expect(rows).toHaveLength(1);
      expect(rows[0]).toMatchObject({
        role: "tool", error: true, resultSha: answer.result_sha, wireIndex: 1,
        tool: { call_id: "t", name: "clip_operation", args: JSON.stringify(args) },
      });
      expect(savedWireIndex(rows[0], [assistant, answer])).toBe(1);
      expect(savedWireIndex(rows[0], [assistant])).toBeNull();
    }
    expect(restoredTranscript([answer], 10)[0]).toMatchObject({
      wireIndex: 10, tool: { name: "clip_operation", call_id: "t" },
    });
    expect(restoredTranscript([{ role: "assistant", content: envelope }])[0].content).toBe(envelope);
    const prose = "Example " + envelope;
    expect(restoredTranscript([{
      role: "assistant", content: prose, message_meta: { version: 1, kind: "assistant", text_call },
    }, answer])[0].content).toBe(prose);
  });

  it("keeps a folded history compact, localizable and free of tool payloads", () => {
    const names = ["read_skill", "read_skill", "sample_search", "clip_operation", "project_validate", "audition_range"];
    const rows: ChatMessage[] = names.map(name => ({
      role: "tool", tool: { name, args: '{"query":"private"}' }, content: "private result",
      error: name === "project_validate",
    }));
    rows.push({ role: "context", content: "private audio", context: "audition" });
    const view = render(() => (
      <AiStepGroup rows={rows} start={null} end={null} running={false} toolCalls={names.length}
        now={() => 1000} render={message => <div>{message.content}</div>} />
    ));
    const group = view.container.querySelector("details")!;
    const summary = group.querySelector("summary")!;
    expect(group.open).toBe(false);
    expect(summary.querySelector(".ai-step-failed")?.textContent).toBe("Failed calls · 1/6");
    expect(summary.querySelector(".ai-step-activities")?.textContent)
      .toBe("Skill lookup · Sample search · Clip edit · Project check · Audition");
    expect(group.textContent).not.toMatch(/private|Completed|0s/);
    try {
      for (const locale of i18n.locales) {
        i18n.setLocale(locale);
        expect(summary.textContent).toContain(i18n.t("ai.step.clip"));
        expect(summary.textContent).toContain(i18n.t("ai.step.failures", { failed: 1, count: 6 }));
      }
    } finally {
      i18n.setLocale("en");
    }
    summary.focus();
    expect(document.activeElement).toBe(summary);
    fireEvent.click(summary);
    fireEvent(group, new Event("toggle"));
    expect(group.open).toBe(true);
    expect(group.textContent).toContain("private audio");
    expect(summary.textContent).not.toContain("private");
  });

  it("restores exposed thinking in order with tool work and omits private provider state", () => {
    const rows = restoredTranscript([
      { role: "user", content: "Find a drum loop" },
      { role: "assistant", content: null, thinking: [
        { text: "Find a dry loop before editing." },
        { text: "Do not display this", redacted: "encrypted-state" },
      ], tool_calls: [{ id: "s", type: "function", function: { name: "sample_search", arguments: '{"query":"dry drums"}' } }] },
      { role: "tool", tool_call_id: "s", content: '{"count":2}' },
      { role: "assistant", content: "Found two loops.", thinking: [{ text: "Check their licenses." }] },
    ]);
    const entries = stepTranscript(rows, false);
    expect(entries.map(entry => entry.kind)).toEqual(["message", "step", "message"]);
    const group = entries[1];
    if (group.kind !== "step") throw new Error("expected step");
    expect(group.rows.map(row => row.reasoning ?? row.tool?.name)).toEqual([
      "Find a dry loop before editing.", "sample_search", "Check their licenses.",
    ]);
    expect(group.toolCalls).toBe(1);
    expect(JSON.stringify(rows)).not.toContain("encrypted-state");
    expect(JSON.stringify(rows)).not.toContain("Do not display this");
  });

  it("restores legacy public reasoning without exposing opaque state", () => {
    const rows = restoredTranscript([
      { role: "assistant", content: "Done.", reasoning_content: "Read the score." },
      { role: "assistant", content: "Done.", reasoning: { encrypted: "opaque" } },
    ]);
    expect(rows.filter(row => row.reasoning).map(row => row.reasoning)).toEqual(["Read the score."]);
    expect(JSON.stringify(rows)).not.toContain("opaque");
  });

  it("starts at the user turn and closes at the next assistant message", () => {
    const entries = stepTranscript([
      row("user", 1000, "make it punchier"),
      row("tool", 1100, "tracks_list: {}"),
      row("tool", 1200, "tracks_mix: {}"),
      row("assistant", 3200, "Done."),
    ], false);
    expect(entries.map((entry) => entry.kind)).toEqual(["message", "step", "message"]);
    const step = entries[1];
    expect(step.kind).toBe("step");
    if (step.kind !== "step") return;
    expect(step.start).toBe(1000);
    expect(step.end).toBe(3200);
    expect(step.toolCalls).toBe(2);
    expect(step.running).toBe(false);
  });

  it("keeps the last group running while the turn works", () => {
    const entries = stepTranscript([
      row("user", 1000),
      row("tool", 1100),
    ], true);
    const step = entries.at(-1)!;
    expect(step.kind).toBe("step");
    if (step.kind !== "step") return;
    expect(step.running).toBe(true);
    expect(step.start).toBe(1000);
  });

  it("does not reopen completed history while a new human turn waits for its first reply", () => {
    for (const boundary of [row("user", 2000, "Continue"), row("system", 2000, "Provider failed")]) {
      const entries = stepTranscript([row("user", 1000), row("tool", 1100), boundary], true);
      const group = entries.find(entry => entry.kind === "step");
      expect(group?.kind === "step" && group.running).toBe(false);
    }
  });

  it("keeps the active group running while its audition delivery awaits a model reply", () => {
    const entries = stepTranscript([
      row("user", 1000), row("tool", 1100),
      { ...row("context", 1200, "Audition"), context: "audition" },
    ], true);
    const group = entries.find(entry => entry.kind === "step");
    expect(group?.kind === "step" && group.running).toBe(true);
  });

  it("starts the next group after an assistant preamble and closes it at the final answer", () => {
    const entries = stepTranscript([
      row("user", 1000),
      row("assistant", 2000, "Trying a gain cut."),
      row("tool", 2100),
      row("assistant", 3000, "Done."),
    ], false);
    expect(entries.map((entry) => entry.kind)).toEqual(["message", "message", "step", "message"]);
    const step = entries[2];
    if (step.kind !== "step") throw new Error("expected a step");
    expect(step.start).toBe(2000);
    expect(step.end).toBe(3000);
  });

  it("keeps live tool rounds in one group until assistant prose appears", () => {
    const think0 = { ...row("assistant", 1400, ""), reasoning: "First round" };
    const first = row("tool", 2100);
    const think1 = { ...row("assistant", 4400, ""), reasoning: "Second round" };
    const second = row("tool", 5100);
    const entries = stepTranscript([
      row("user", 1000),
      think0,
      first,
      think1,
      second,
      row("assistant", 6200, "Done."),
    ], false);
    const steps = entries.filter((entry) => entry.kind === "step");
    expect(steps).toHaveLength(1);
    if (steps[0].kind !== "step") return;
    expect(steps[0].rows.map((message) => message.reasoning ?? message.role)).toEqual([
      "First round", "tool", "Second round", "tool",
    ]);
    expect(steps[0].start).toBe(1000);
    expect(steps[0].end).toBe(6200);
    expect(steps[0].toolCalls).toBe(2);
  });

  it("closes the group when the user steers the turn", () => {
    const entries = stepTranscript([
      row("user", 1000, "first"),
      row("tool", 1100),
      row("user", 2000, "no, quieter"),
      row("tool", 2100),
      row("assistant", 3000, "Done."),
    ], false);
    const steps = entries.filter((entry) => entry.kind === "step");
    expect(steps).toHaveLength(2);
    if (steps[0].kind !== "step" || steps[1].kind !== "step") return;
    expect(steps[0].start).toBe(1000);
    expect(steps[0].end).toBe(1100);
    expect(steps[1].start).toBe(2000);
    expect(steps[1].end).toBe(3000);
  });

  it("keeps a thinking row inside the step and counts only tool calls", () => {
    const thinking: ChatMessage = { role: "assistant", content: "", reasoning: "Checking the mix.", timestamp: 1200 };
    const entries = stepTranscript([
      row("user", 1000),
      thinking,
      row("tool", 1300),
      row("assistant", 2000, "Done."),
    ], false);
    const step = entries[1];
    if (step.kind !== "step") throw new Error("expected a step");
    expect(step.rows.map((message) => message.role)).toEqual(["assistant", "tool"]);
    expect(step.toolCalls).toBe(1);
  });

  it("keeps a restored group's tool count without inventing a duration", () => {
    const entries = stepTranscript([
      row("user", undefined),
      row("tool", undefined),
      row("assistant", undefined, "Done."),
    ], false);
    const step = entries[1];
    if (step.kind !== "step") throw new Error("expected a step");
    expect(step.start).toBeNull();
    expect(step.end).toBeNull();
    expect(step.toolCalls).toBe(1);
  });

  it("formats seconds and minutes", () => {
    expect(stepDuration(999)).toBe("0s");
    expect(stepDuration(42_000)).toBe("42s");
    expect(stepDuration(62_000)).toBe("1m 02s");
  });

  it("shows the latest activity while a folded step is running", () => {
    const messages = [row("tool", 1100, "tracks_list: {}")];
    const view = render(() => (
      <AiStepGroup
        rows={messages}
        start={1000}
        end={null}
        toolCalls={2}
        running
        latest="render range"
        now={() => 62_000}
        render={(message) => <div>{message.content}</div>}
      />
    ));
    expect(view.container.textContent).toContain("Working · 1m 01s · render range");
    const details = view.container.querySelector("details") as HTMLDetailsElement;
    expect(details.open).toBe(true);
    details.open = false;
    fireEvent(details, new Event("toggle"));
    expect(view.container.textContent).toContain("Working · 1m 01s · render range");
  });

  it("keeps a running step folded while new tool rows land", () => {
    const [rows, setRows] = createSignal([row("tool", 1100, "first")]);
    const view = render(() => (
      <AiStepGroup
        rows={rows()}
        start={1000}
        end={null}
        toolCalls={rows().length}
        running
        latest="render range"
        now={() => 2000}
        render={(message) => <div class="step-row">{message.content}</div>}
      />
    ));
    const details = view.container.querySelector("details") as HTMLDetailsElement;
    expect(details.open).toBe(true);
    details.open = false;
    fireEvent(details, new Event("toggle"));
    expect(details.open).toBe(false);
    setRows([row("tool", 1200, "second")]);
    expect(details.open).toBe(false);
    expect(view.container.textContent).toContain("Working · 1s · render range");
  });

  it("renders a completed label and an expandable disclosure", () => {
    const messages = [row("tool", 1100, "tracks_list: {}")];
    const view = render(() => (
      <AiStepGroup
        rows={messages}
        start={1000}
        end={62_000}
        toolCalls={3}
        running={false}
        now={() => 0}
        render={(message) => <div class="step-row">{message.content}</div>}
      />
    ));
    expect(view.container.textContent).toContain("Completed in 1m 01s · 3 tool calls");
    const details = view.container.querySelector("details") as HTMLDetailsElement;
    expect(details.open).toBe(false);
    details.open = true;
    fireEvent(details, new Event("toggle"));
    expect(view.container.querySelector(".step-row")?.textContent).toContain("tracks_list");
  });
});
