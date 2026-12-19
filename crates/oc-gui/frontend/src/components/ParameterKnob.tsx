import { createEffect, createSignal, on, onCleanup } from "solid-js";
import { useDocumentDraft, type DraftReader } from "../stores/documentAdmission";
import type { ClipControlRange } from "../data/clipControls.gen";
import { createParameterGesture } from "../utils/parameterGesture";
import { parameterFromPosition, parameterPosition, parameterValue } from "./synth/numericRange";
import { SynthParameterButton } from "./synth/SynthParameterButton";
import "../styles/synth.css";

/** Receives a confirmed value; `undefined` clears an optional setting. */
export type KnobWrite = (value: number | undefined) => unknown;

/** True when the document format accepts a written value. */
export function controlAccepts(range: ClipControlRange, value: number): boolean {
  if (!Number.isFinite(value)) return false;
  const { accepts } = range;
  return accepts.kind === "finite" || (accepts.kind === "positive" ? value > 0
    : value >= accepts.min && value <= accepts.max);
}

/** One step from `current`. An authored value outside the dial never moves
 * further out, and stepping back in lands on the nearest dial value. */
export function knobKeyValue(range: ClipControlRange, current: number, key: string): number | null {
  if (key === "Home") return range.min;
  if (key === "End") return range.max;
  const direction = key === "ArrowRight" || key === "ArrowUp" ? 1
    : key === "ArrowLeft" || key === "ArrowDown" ? -1 : 0;
  if (!direction) return null;
  const base = Number.isFinite(current) ? current : current < 0 ? range.min - range.step : range.max + range.step;
  if ((base > range.max && direction > 0) || (base < range.min && direction < 0)) return null;
  return parameterValue(range, base + direction * range.step);
}

export interface ParameterKnobProps {
  label: string;
  /** Authored value, shown as written even outside the dial. */
  value: number | undefined;
  /** Dial value while the setting is unset. */
  fallback?: number;
  format: (value: number | undefined) => string;
  range: ClipControlRange;
  /** Optional neutral value at the midpoint of a linear dial. */
  center?: number;
  disabled: boolean;
  /** Exact entry may submit an empty field to clear the setting. */
  clearable?: boolean;
  /** Capture the write target when a gesture or exact entry starts. */
  capture: (owner?: DraftReader) => KnobWrite;
  /** Keep the owning clip draft protected until the setting is confirmed or cancelled. */
  draftBlocked?: (owner?: DraftReader) => boolean;
  /** A change of this source ends any gesture in progress. */
  interruptOn?: () => unknown;
}

/** The shared dial for clip mixer and sample settings: hover shows the value,
 * wheel and arrows step, a held vertical drag shows a side indicator,
 * double-click or F2 opens exact entry, Enter confirms and Escape cancels. */
export function ParameterKnob(props: ParameterKnobProps) {
  const [draft, setDraft] = createSignal<number>();
  const [submitting, setSubmitting] = createSignal(false);
  const [exact, setExact] = createSignal<string>();
  const owner = props.draftBlocked ? useDocumentDraft(() => exact() ?? draft(), "clip") : undefined;
  const disabled = () => props.disabled || (!submitting() && props.draftBlocked?.(owner) === true);
  const shown = () => draft() ?? props.value;
  const current = () => shown() ?? props.fallback ?? props.range.default;
  const write = (value: number | undefined, commit: KnobWrite) => {
    if (value === props.value) return;
    return commit(value);
  };
  const gesture = createParameterGesture({
    value: current,
    draft: setDraft,
    clearDraft: () => setDraft(undefined),
    commit: () => {},
    captureCommit: () => {
      const commit = props.capture(owner);
      // Dial arithmetic accumulates binary error; exact entry keeps what was typed.
      return async value => {
        try { await write(Number(value.toFixed(6)), commit); }
        finally { setDraft(undefined); }
      };
    },
    surface: () => null,
    quarter: () => 0,
  });
  onCleanup(gesture.dispose);
  if (props.interruptOn) createEffect(on(props.interruptOn, gesture.interrupt, { defer: true }));
  const position = () => parameterPosition(props.range, current(), props.center);
  const fromPosition = (raw: number) => parameterFromPosition(props.range, raw, props.center);
  const step = (key: string) => {
    const next = knobKeyValue(props.range, current(), key);
    if (next === null) return false;
    gesture.discrete(next);
    return true;
  };

  function numericEditor(close: (restoreFocus?: boolean) => void) {
    const commit = props.capture(owner);
    const [invalid, setInvalid] = createSignal(false);
    const accepts = props.range.accepts;
    const initial = props.value;
    onCleanup(() => setExact(undefined));
    return <input type="number" step="any" aria-label={props.label} aria-invalid={invalid()}
      min={accepts.kind === "within" ? accepts.min : undefined}
      max={accepts.kind === "within" ? accepts.max : undefined}
      value={initial !== undefined && Number.isFinite(initial) ? initial : ""}
      disabled={disabled()} readOnly={submitting()} onInput={event => {
        if (submitting()) return;
        setInvalid(false);
        setExact(event.currentTarget.value);
      }}
      onKeyDown={event => {
        if (event.key !== "Enter" || event.repeat || event.isComposing || event.ctrlKey || event.metaKey || event.altKey) return;
        event.preventDefault();
        event.stopPropagation();
        if (submitting()) return;
        const input = event.currentTarget;
        const empty = input.value === "" && !input.validity.badInput;
        const value = input.valueAsNumber;
        if (empty ? !props.clearable : !controlAccepts(props.range, value)) {
          setInvalid(true);
          return;
        }
        const submitted = empty ? undefined : value;
        if (props.draftBlocked && submitted !== props.value) {
          setSubmitting(true);
          void Promise.resolve(write(submitted, commit)).finally(() => setSubmitting(false)).then(saved => {
            if (saved === true && input.isConnected) close(true);
          });
        } else {
          void write(submitted, commit);
          close(true);
        }
      }} />;
  }

  return <SynthParameterButton label={props.label} valueText={props.format(shown())} position={position()}
    disabled={disabled()} editable onStep={step} onClose={gesture.interrupt}
    onDragStart={gesture.pointerDown} onDragPosition={next => gesture.input(fromPosition(next))}
    onDragCancel={gesture.pointerCancel} numericEditor={numericEditor}>
    <input type="range" min={0} max={1} step="any" value={position()} aria-label={props.label}
      aria-valuetext={props.format(shown())} disabled={disabled()}
      onPointerDown={gesture.pointerDown} onPointerCancel={gesture.pointerCancel}
      onInput={event => gesture.input(fromPosition(event.currentTarget.valueAsNumber))}
      onChange={event => gesture.change(fromPosition(event.currentTarget.valueAsNumber))}
      onKeyDown={event => {
        if (event.ctrlKey || event.metaKey || event.altKey || !step(event.key)) return;
        event.preventDefault();
        event.stopPropagation();
      }} />
  </SynthParameterButton>;
}
