import type { Project, TimeRange } from "../types/project";
import { createProjectClock } from "./projectClock";

export function automationClipRange(
  properties: Project["properties"],
  cursor: number,
  selection: { start: number; end: number } | null,
): TimeRange {
  const clock = createProjectClock(properties);
  if (selection) return { start: clock.barBeatAt(selection.start), end: clock.barBeatAt(selection.end) };
  const bar = clock.barBeatAt(cursor).bar;
  return { start: { bar, beat: 1, subdivision: 0 }, end: { bar: bar + 1, beat: 1, subdivision: 0 } };
}
