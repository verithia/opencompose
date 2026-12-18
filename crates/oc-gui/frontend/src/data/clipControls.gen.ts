// @generated from oc-device-schema::clip_controls. Do not edit by hand.
export type ClipControlAccepts =
  | { kind: "within"; min: number; max: number }
  | { kind: "positive" }
  | { kind: "finite" };
export interface ClipControlRange {
  min: number;
  max: number;
  step: number;
  default: number;
  curve: "linear" | "log";
  accepts: ClipControlAccepts;
}
export const CLIP_CONTROLS = {
  sendLevelDb: { min: -60, max: 12, step: 0.5, default: 0, curve: "linear", accepts: { kind: "within", min: -120, max: 12 } },
  outputGainDb: { min: -60, max: 24, step: 0.5, default: 0, curve: "linear", accepts: { kind: "within", min: -120, max: 24 } },
  pan: { min: -1, max: 1, step: 0.01, default: 0, curve: "linear", accepts: { kind: "within", min: -1, max: 1 } },
  sampleGainDb: { min: -60, max: 24, step: 0.5, default: 0, curve: "linear", accepts: { kind: "finite" } },
  sampleSpeed: { min: 0.25, max: 4, step: 0.01, default: 1, curve: "log", accepts: { kind: "positive" } },
  sampleStretch: { min: 0.25, max: 4, step: 0.01, default: 1, curve: "log", accepts: { kind: "positive" } },
  samplePitchSt: { min: -24, max: 24, step: 0.1, default: 0, curve: "linear", accepts: { kind: "within", min: -24, max: 24 } },
  sampleFormantSt: { min: -12, max: 12, step: 0.1, default: 0, curve: "linear", accepts: { kind: "within", min: -12, max: 12 } },
  sampleSourceTempoBpm: { min: 1, max: 999, step: 1, default: 120, curve: "log", accepts: { kind: "positive" } },
} as const satisfies Record<string, ClipControlRange>;
