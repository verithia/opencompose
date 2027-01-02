/**
 * Interactive ADSR envelope editor for OpenSynth Amp, Filter, Env 3, and Env 4.
 *
 * Built on the shared `CurveCanvas` and `evaluateBentSegment` math:
 * - Drag Attack peak horizontally (`attack`)
 * - Drag Decay/Sustain corner horizontally (`decay`) and vertically (`sustain`)
 * - Drag Release end horizontally (`release`)
 * - Drag the curve bend diamond vertically (`curve`); double-click to reset linear
 * - Live draft updates keep the sliders below synchronized; release commits atomically
 */
import { createMemo, createSignal } from "solid-js";
import { i18n } from "../../stores/i18n";
import {
  bendToMidRatio,
  evaluateBentSegment,
  midRatioToBend,
} from "../../utils/curveShapes";
import { CurveCanvas, type CurveMidpoint, type CurveNode } from "../CurveCanvas";

const VIEW_WIDTH = 100;
const VIEW_HEIGHT = 52;
const PAD_TOP = 6;
const PAD_BOTTOM = 6;
const DEFAULT_ATTACK_MAX = 10;
const DEFAULT_DECAY_MAX = 32;
const DEFAULT_RELEASE_MAX = 20;
const LOG_GAIN = 30;

const ATTACK_START = 0.02;
const ATTACK_SPAN = 0.27;
const DECAY_MIN_GAP = 0.03;
const DECAY_SPAN = 0.28;
const SUSTAIN_HOLD_SPAN = 0.12;
const RELEASE_MIN_GAP = 0.03;
const RELEASE_SPAN = 0.24;

export type EnvField = "attack" | "decay" | "sustain" | "release" | "curve";
export type EnvUpdates = Partial<Record<EnvField, number>>;

const clamp = (value: number, low: number, high: number) =>
  Math.min(high, Math.max(low, value));

const roundTime = (seconds: number, maxSeconds: number) =>
  Number(clamp(seconds, 0, maxSeconds).toFixed(3));

const roundUnit = (value: number) => Number(clamp(value, 0, 1).toFixed(3));
const roundCurve = (value: number) => Number(clamp(value, -1, 1).toFixed(2));

/** Perceptual time-to-width curve parameterized by each stage's schema max. */
function normTime(seconds: number, maxSeconds: number): number {
  const span = Math.max(0.01, maxSeconds);
  return Math.log1p(clamp(seconds, 0, span) * LOG_GAIN) / Math.log1p(span * LOG_GAIN);
}

function invNormTime(normalized: number, maxSeconds: number): number {
  const span = Math.max(0.01, maxSeconds);
  return Math.expm1(clamp(normalized, 0, 1) * Math.log1p(span * LOG_GAIN)) / LOG_GAIN;
}

function formatMsOrSec(seconds: number): string {
  if (seconds < 1) return `${Math.round(seconds * 1000)} ms`;
  return `${seconds.toFixed(2)} s`;
}

export interface SynthEnvelopeEditorProps {
  label: string;
  attack: number;
  decay: number;
  sustain: number;
  release: number;
  curve: number;
  attackMax?: number;
  decayMax?: number;
  releaseMax?: number;
  disabled?: boolean;
  onDraft: (updates: EnvUpdates) => void;
  onClearDraft: (fields: readonly EnvField[]) => void;
  onCommit: (updates: EnvUpdates) => void;
}

export function SynthEnvelopeEditor(props: SynthEnvelopeEditorProps) {
  const [selected, setSelected] = createSignal<string | null>(null);
  const [status, setStatus] = createSignal<string | null>(null);
  let pendingUpdates: EnvUpdates | null = null;
  let dragAnchorX = 0;

  const attackMax = () => props.attackMax ?? DEFAULT_ATTACK_MAX;
  const decayMax = () => props.decayMax ?? DEFAULT_DECAY_MAX;
  const releaseMax = () => props.releaseMax ?? DEFAULT_RELEASE_MAX;
  const bend = () => clamp((1 - clamp(props.curve, -1, 1)) * 0.5, 0, 1);

  const geometry = createMemo(() => {
    const xA = ATTACK_START + normTime(props.attack, attackMax()) * ATTACK_SPAN;
    const xD = xA + DECAY_MIN_GAP + normTime(props.decay, decayMax()) * DECAY_SPAN;
    const xS = xD + SUSTAIN_HOLD_SPAN;
    const xR = Math.min(0.99, xS + RELEASE_MIN_GAP + normTime(props.release, releaseMax()) * RELEASE_SPAN);
    const sustain = clamp(props.sustain, 0, 1);
    return { xA, xD, xS, xR, sustain };
  });

  const paths = createMemo(() => {
    const { xA, xD, xS, xR, sustain } = geometry();
    const q = bend();
    const bottom = VIEW_HEIGHT - PAD_BOTTOM;
    const usable = bottom - PAD_TOP;
    const toX = (x: number) => (clamp(x, 0, 1) * VIEW_WIDTH).toFixed(2);
    const toY = (y: number) => (bottom - clamp(y, 0, 1) * usable).toFixed(2);

    const coords: string[] = [`0.00,${toY(0)}`];
    const pushSegment = (x0: number, y0: number, x1: number, y1: number, segBend: number) => {
      const steps = Math.abs(segBend - 0.5) < 1e-3 || Math.abs(y1 - y0) < 1e-3 ? 1 : 18;
      for (let step = 1; step <= steps; step += 1) {
        const u = step / steps;
        const shaped = evaluateBentSegment(u, segBend);
        coords.push(`${toX(x0 + (x1 - x0) * u)},${toY(y0 + (y1 - y0) * shaped)}`);
      }
    };

    // Match `oc-synth-core`'s EnvelopeCurve: attack rises along `evaluateBentSegment(u, q)`,
    // while decay and release fall along `1 - evaluateBentSegment(u, q)` (same `q`).
    pushSegment(0, 0, xA, 1, q);
    pushSegment(xA, 1, xD, sustain, q);
    coords.push(`${toX(xS)},${toY(sustain)}`);
    pushSegment(xS, sustain, xR, 0, q);

    const line = `M${coords[0]} L${coords.slice(1).join(" L")}`;
    const fill = `${line} L${toX(xR)},${bottom.toFixed(2)} L0.00,${bottom.toFixed(2)} Z`;
    return { line, fill };
  });

  const nodes = createMemo<CurveNode[]>(() => {
    const { xA, xD, xR, sustain } = geometry();
    return [
      {
        id: "attack",
        x: xA,
        y: 1,
        lockY: true,
        ariaLabel: i18n.t("curve.envAttackHandle", { name: props.label }),
      },
      {
        id: "decay_sustain",
        x: xD,
        y: sustain,
        ariaLabel: i18n.t("curve.envDecaySustainHandle", { name: props.label }),
      },
      {
        id: "release",
        x: xR,
        y: 0,
        lockY: true,
        ariaLabel: i18n.t("curve.envReleaseHandle", { name: props.label }),
      },
    ];
  });

  // Place the bend diamond on the decay stage when sustain drops below peak,
  // otherwise on the attack stage so it always has vertical room to drag.
  const midpoints = createMemo<CurveMidpoint[]>(() => {
    const { xA, xD, sustain } = geometry();
    const ratio = bendToMidRatio(bend());
    if (sustain < 0.92) {
      return [{
        id: "decay_curve",
        x: (xA + xD) / 2,
        y: 1 + (sustain - 1) * ratio,
        ariaLabel: i18n.t("curve.envBendHandle", { name: props.label }),
      }];
    }
    return [{
      id: "attack_curve",
      x: xA / 2,
      y: ratio,
      ariaLabel: i18n.t("curve.envBendHandle", { name: props.label }),
    }];
  });

  const handleNodeSelect = (id: string | number) => {
    const key = String(id);
    setSelected(key);
    const { xA, xS } = geometry();
    if (key === "decay_sustain") dragAnchorX = xA;
    else if (key === "release") dragAnchorX = xS;
  };

  const handleNodeDrag = (
    id: string | number,
    x: number,
    y: number,
    modifiers: { shiftKey: boolean },
  ) => {
    const key = String(id);
    if (key === "attack") {
      const nextAttack = roundTime(invNormTime((x - ATTACK_START) / ATTACK_SPAN, attackMax()), attackMax());
      pendingUpdates = { attack: nextAttack };
      props.onDraft(pendingUpdates);
      setStatus(`A ${formatMsOrSec(nextAttack)}`);
      return;
    }
    if (key === "decay_sustain") {
      const baseXA = dragAnchorX || geometry().xA;
      const nextDecay = roundTime(invNormTime((x - baseXA - DECAY_MIN_GAP) / DECAY_SPAN, decayMax()), decayMax());
      const nextSustain = roundUnit(modifiers.shiftKey ? y : Math.round(y * 100) / 100);
      pendingUpdates = { decay: nextDecay, sustain: nextSustain };
      props.onDraft(pendingUpdates);
      setStatus(`D ${formatMsOrSec(nextDecay)} · S ${Math.round(nextSustain * 100)}%`);
      return;
    }
    if (key === "release") {
      const baseXS = dragAnchorX || geometry().xS;
      const nextRelease = roundTime(invNormTime((x - baseXS - RELEASE_MIN_GAP) / RELEASE_SPAN, releaseMax()), releaseMax());
      pendingUpdates = { release: nextRelease };
      props.onDraft(pendingUpdates);
      setStatus(`R ${formatMsOrSec(nextRelease)}`);
    }
  };

  const finishDrag = (committed: boolean) => {
    const updates = pendingUpdates;
    pendingUpdates = null;
    dragAnchorX = 0;
    setStatus(null);
    if (!updates) return;
    if (committed) {
      props.onCommit(updates);
    } else {
      props.onClearDraft(Object.keys(updates) as EnvField[]);
    }
  };

  const handleMidpointDrag = (
    id: string | number,
    y: number,
    modifiers: { shiftKey: boolean },
  ) => {
    const { sustain } = geometry();
    const ratio = id === "decay_curve"
      ? (y - 1) / Math.min(-0.08, sustain - 1)
      : y;
    const nextBend = midRatioToBend(ratio);
    let nextCurve = roundCurve(1 - 2 * nextBend);
    if (!modifiers.shiftKey && Math.abs(nextCurve) < 0.05) nextCurve = 0;
    pendingUpdates = { curve: nextCurve };
    props.onDraft(pendingUpdates);
    const sign = nextCurve > 0 ? "+" : "";
    setStatus(`${sign}${nextCurve.toFixed(2)}`);
  };

  const handleNodeKeyStep = (id: string | number, dx: number, dy: number) => {
    const key = String(id);
    if (key === "attack") {
      const next = roundTime(invNormTime(normTime(props.attack, attackMax()) + dx * 2, attackMax()), attackMax());
      if (next !== roundTime(props.attack, attackMax())) props.onCommit({ attack: next });
    } else if (key === "decay_sustain") {
      const updates: EnvUpdates = {};
      if (dx !== 0) {
        const nextDecay = roundTime(invNormTime(normTime(props.decay, decayMax()) + dx * 2, decayMax()), decayMax());
        if (nextDecay !== roundTime(props.decay, decayMax())) updates.decay = nextDecay;
      }
      if (dy !== 0) {
        const nextSustain = roundUnit(props.sustain + dy);
        if (nextSustain !== roundUnit(props.sustain)) updates.sustain = nextSustain;
      }
      if (Object.keys(updates).length) props.onCommit(updates);
    } else if (key === "release") {
      const next = roundTime(invNormTime(normTime(props.release, releaseMax()) + dx * 2, releaseMax()), releaseMax());
      if (next !== roundTime(props.release, releaseMax())) props.onCommit({ release: next });
    }
  };

  const handleMidpointKeyStep = (id: string | number, dy: number) => {
    // Decay drops left-to-right, so raising the handle reduces positive exponential drop.
    const sign = id === "decay_curve" ? -1 : 1;
    const nextCurve = roundCurve(props.curve + dy * sign * 2);
    if (nextCurve !== roundCurve(props.curve)) props.onCommit({ curve: nextCurve });
  };

  return (
    <CurveCanvas
      class="synth-envelope-display"
      ariaLabel={i18n.t("synth.ui.envelopeDisplay", { name: props.label })}
      path={paths().line}
      fillPath={paths().fill}
      gridCols={4}
      gridRows={2}
      viewWidth={VIEW_WIDTH}
      viewHeight={VIEW_HEIGHT}
      padTop={PAD_TOP}
      padBottom={PAD_BOTTOM}
      nodes={nodes()}
      midpoints={midpoints()}
      selectedNodeId={selected()}
      disabled={props.disabled}
      statusText={status()}
      onNodeSelect={handleNodeSelect}
      onNodeDrag={handleNodeDrag}
      onNodeDragEnd={(_id, committed) => finishDrag(committed)}
      onNodeKeyStep={handleNodeKeyStep}
      onMidpointDrag={handleMidpointDrag}
      onMidpointDragEnd={(_id, committed) => finishDrag(committed)}
      onMidpointDoubleClick={() => props.onCommit({ curve: 0 })}
      onMidpointKeyStep={handleMidpointKeyStep}
    />
  );
}
