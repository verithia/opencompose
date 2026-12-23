import type { LaneTiming } from "./automationRow";
import { clipQuarterAtSeconds, clipSeconds } from "./clipRows";
import type { ProjectClock } from "./projectClock";

/** A trimmed view can start to the right of the authored clip's origin. */
export function clipAutomationTiming(clock: ProjectClock, origin: number, scale: number): LaneTiming {
  return {
    timeAt: x => clipSeconds(clock, origin + x / scale),
    xAt: time => (clipQuarterAtSeconds(clock, time) - origin) * scale,
    seams: (start, end) => clock.tempoQuartersBetween(origin + start / scale, origin + end / scale)
      .map(quarter => (quarter - origin) * scale),
  };
}
