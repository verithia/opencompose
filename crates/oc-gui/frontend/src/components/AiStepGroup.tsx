import { For, Show, createMemo, type JSX } from "solid-js";
import { i18n } from "../stores/i18n";
import { stepActivity } from "../ai/activity";
import type { ChatMessage } from "../ai/transcript";
import { LazyDetails } from "./LazyDetails";

/** `xx m xx s`, or seconds only under a minute. */
export function stepDuration(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return minutes > 0 ? `${minutes}m ${String(seconds).padStart(2, "0")}s` : `${seconds}s`;
}

/**
 * The disclosure above a run of tool work. It stays open while the turn works
 * and folds when the next assistant message closes the step; a restored step
 * with no timestamps still shows its tool count.
 */
export function AiStepGroup(props: {
  rows: ChatMessage[];
  start: number | null;
  end: number | null;
  toolCalls: number;
  running: boolean;
  /** The pending phase, shared with the live status row. */
  latest?: string;
  now: () => number;
  render: (message: ChatMessage) => JSX.Element;
}) {
  const elapsed = createMemo(() => {
    if (props.start === null) return null;
    const end = props.running ? props.now() : props.end;
    if (end === null) return null;
    return Math.max(0, end - props.start);
  });
  const summary = createMemo(() => {
    const activities = new Set<string>();
    let failures = 0;
    for (const row of props.rows) {
      if (row.role !== "tool") continue;
      if (row.error) failures++;
      const activity = row.tool && stepActivity(row.tool.name);
      if (activity) activities.add(activity);
      else if (row.tool?.changes?.changes.length) activities.add(i18n.t("ai.step.edit"));
    }
    return { failures, activities: [...activities].join(" · ") };
  });
  const label = createMemo(() => {
    const one = props.toolCalls === 1;
    const duration = elapsed();
    if (props.running) {
      const elapsed = duration === null ? "0s" : stepDuration(duration);
      if (props.latest) {
        return i18n.t("ai.step.runningLatest", { duration: elapsed, latest: props.latest });
      }
      return i18n.t(one ? "ai.step.runningOne" : "ai.step.running", {
        duration: elapsed,
        count: props.toolCalls,
      });
    }
    if (props.toolCalls === 0) return i18n.t("ai.step.notes");
    if (summary().failures) {
      const failed = i18n.t("ai.step.failures", { failed: summary().failures, count: props.toolCalls });
      return duration === null ? failed : [failed, stepDuration(duration)].join(" · ");
    }
    if (duration === null) {
      return i18n.t(one ? "ai.step.completedNoTimeOne" : "ai.step.completedNoTime", {
        count: props.toolCalls,
      });
    }
    return i18n.t(one ? "ai.step.completedOne" : "ai.step.completed", {
      duration: stepDuration(duration),
      count: props.toolCalls,
    });
  });
  return (
    <LazyDetails
      class="ai-step-group"
      open={props.running}
      summary={
        <span class="ai-step-label">
          <span classList={{ "ai-step-failed": !props.running && summary().failures > 0 }}>{label()}</span>
          <Show when={!props.running && summary().activities}>
            <span class="ai-step-activities">{summary().activities}</span>
          </Show>
        </span>
      }
    >
      <For each={props.rows}>{props.render}</For>
    </LazyDetails>
  );
}
