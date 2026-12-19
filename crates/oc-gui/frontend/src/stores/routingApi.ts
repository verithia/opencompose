import { scoreEdit } from "./scoreEditApi";
/**
 * Mixer routing: sends, track outputs, control routes and channel overrides.
 *
 * `api.ts` re-exports this module for existing callers.
 */

// ============================================================================
// Send routing
// ============================================================================

export const addSend = (
  trackIndex: number,
  busName: string,
  amount: number,
  preFader: boolean,
  sourceOwner: string | null = null,
  sourceOutput: number | null = null,
  pan: number | null = null,
) => scoreEdit("add_send", {
  trackIndex, busName, amount, preFader, sourceOwner, sourceOutput, pan,
});

export const setSend = (
  trackIndex: number,
  busName: string,
  amount: number | null,
  preFader: boolean | null,
  pan: number | null = null,
  sourceOwner: string | null = null,
  sourceOutput: number | null = null,
) => scoreEdit("set_send", {
  trackIndex, busName, amount, preFader, pan, sourceOwner, sourceOutput,
});

export const setTrackOutput = (trackIndex: number, output: string) =>
  scoreEdit("set_track_output", { trackIndex, output });

/** Route a track to one declared output port of its instrument (0-based). */
export const setTrackOutputPort = (trackIndex: number, port: number, pair?: number) =>
  scoreEdit("set_track_output_port", {
    trackIndex, port, ...(pair === undefined ? {} : { pair }),
  });

/** Connect a control source to a device control input in one mixer node. */
export const addControlRoute = (owner: string, target: string, source: string) =>
  scoreEdit("add_control_route", { owner, target, source });

/** Disconnect one device control input in a mixer node. */
export const removeControlRoute = (owner: string, target: string) =>
  scoreEdit("remove_control_route", { owner, target });

/** Move an existing send to another bus; level, tap and pan are untouched. */
export const setSendTarget = (
  trackIndex: number,
  fromBus: string,
  toBus: string,
  sourceOwner: string | null = null,
  sourceOutput: number | null = null,
) => scoreEdit("set_send_target", {
  trackIndex, fromBus, toBus, sourceOwner, sourceOutput,
});

export const removeSend = (
  trackIndex: number,
  busName: string,
  sourceOwner: string | null = null,
  sourceOutput: number | null = null,
) => scoreEdit("remove_send", {
  trackIndex, busName, sourceOwner, sourceOutput,
});

export const setTrackChannelOverrides = (
  trackIndex: number,
  displayName: string | null,
  color: string | null,
  soloSafe: boolean | null,
  polarityInverted: boolean | null,
) => scoreEdit("set_track_channel_overrides", {
  trackIndex, displayName, color, soloSafe, polarityInverted,
});
