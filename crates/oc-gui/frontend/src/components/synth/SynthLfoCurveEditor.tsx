/**
 * Interactive LFO breakpoint & curvature editor for OpenSynth LFO 1–10.
 *
 * Built on the shared `CurveCanvas` and `CurvePresetStrip` primitives:
 * - Drag nodes to move breakpoints (sorted by phase, optional grid snap, Shift fine mode)
 * - Double-click empty canvas to insert a breakpoint; double-click or Delete/Backspace on a node to remove
 * - Drag midpoint diamonds to bend segment curves (`shape.curve[i]`); double-click to reset linear
 * - One-click preset shape stamps write `shape.x`, `shape.y`, `shape.curve`, `shape.points` atomically
 * - Procedural shapes (`shapeType >= 2`) render read-only without handles
 */
import { Show, createEffect, createMemo, createSignal, on } from "solid-js";
import { enumOptions } from "../../data/synthCatalog";
import { i18n } from "../../stores/i18n";
import { synthOptionLabel } from "../../utils/synthOptionLabel";
import {
  MAX_LFO_UI_POINTS,
  bendToMidRatio,
  buildBreakpointSvgPaths,
  buildPathSvgPaths,
  lfoBreakpointsFromArrays,
  midRatioToBend,
  presetLfoShape,
  type CurveBreakpoint,
  type CurvePresetId,
} from "../../utils/curveShapes";
import { CurveCanvas, type CurveMidpoint, type CurveNode } from "../CurveCanvas";
import { CurvePresetStrip } from "../CurvePresetStrip";

const LFO_SHAPES = enumOptions("lfoShape").map((option) => option.label);
const VIEW_WIDTH = 100;
const VIEW_HEIGHT = 52;
const PAD_TOP = 6;
const PAD_BOTTOM = 6;
const SNAP_OPTIONS = [0, 4, 8, 16] as const;

const clamp01 = (n: number) => Math.min(1, Math.max(0, n));
const round4 = (n: number) => Number(clamp01(n).toFixed(4));

function generatorPreviewPaths(kind: number): { line: string; fill: string } {
  // Illustrative contour for procedural shapes; audio comes from the engine.
  let state = 0x2545f491 ^ (kind * 0x9e3779b9);
  let smooth = 0.5;
  const coords: string[] = [];
  const bottom = VIEW_HEIGHT - PAD_BOTTOM;
  const usable = bottom - PAD_TOP;
  for (let index = 0; index < 128; index += 1) {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    const noise = (state >>> 0) / 0xffffffff;
    if (kind === 2) smooth = 0.75 * smooth + 0.25 * noise;
    else if (kind === 3) smooth = 0.55 * smooth + 0.45 * noise;
    else smooth = index % 16 === 0 ? noise : smooth;
    const x = ((index / 127) * VIEW_WIDTH).toFixed(2);
    const y = (bottom - smooth * usable).toFixed(2);
    coords.push(`${x},${y}`);
  }
  const line = `M${coords[0]} L${coords.slice(1).join(" L")}`;
  return { line, fill: `${line} L${VIEW_WIDTH},${bottom} L0,${bottom} Z` };
}

export interface SynthLfoCurveEditorProps {
  /** 1-based LFO slot (`1..=10`). */
  lfoIndex: number;
  label: string;
  shapeType: number;
  xVals: number[];
  yVals: number[];
  curveVals: number[];
  points: number;
  disabled?: boolean;
  /** Compact mode omits snap dropdown label text to fit narrow Amp cards cleanly. */
  compact?: boolean;
  onCommitShape: (
    shape: { x: number[]; y: number[]; curve: number[]; points: number; shapeType?: number },
  ) => Promise<string | null> | void;
}

export function SynthLfoCurveEditor(props: SynthLfoCurveEditorProps) {
  const [draft, setDraft] = createSignal<CurveBreakpoint[] | null>(null);
  const [selectedIndex, setSelectedIndex] = createSignal<number | null>(null);
  const [snapCols, setSnapCols] = createSignal<number>(0);
  const [status, setStatus] = createSignal<string | null>(null);
  let draftGeneration = 0;

  const setLiveDraft = (next: CurveBreakpoint[] | null) => {
    draftGeneration += 1;
    setDraft(next);
  };

  const editable = () => props.shapeType <= 1 && !props.disabled;

  const storedPoints = createMemo(() =>
    lfoBreakpointsFromArrays(props.xVals, props.yVals, props.curveVals, props.points),
  );

  // Compare serialized stored shape state so unrelated snapshot refreshes do
  // not discard an active drag draft.
  const storedSignature = createMemo(() =>
    `${props.lfoIndex}|${props.shapeType}|${props.points}|${props.xVals.join(",")}|${props.yVals.join(",")}|${props.curveVals.join(",")}`,
  );
  createEffect(on(storedSignature, () => {
    setLiveDraft(null);
    setStatus(null);
    setSelectedIndex((current) => (current !== null && current >= storedPoints().length ? null : current));
  }, { defer: true }));
  createEffect(on(() => props.lfoIndex, () => {
    setSelectedIndex(null);
  }, { defer: true }));

  const activePoints = () => draft() ?? storedPoints();

  const paths = createMemo(() => {
    if (props.shapeType >= 2) return generatorPreviewPaths(props.shapeType);
    // `lfo*.shape = 1` is Path (linear < 4 pts, cyclic Catmull-Rom >= 4 pts, ignoring `shape.curve`).
    if (props.shapeType === 1) {
      return buildPathSvgPaths(activePoints(), VIEW_WIDTH, VIEW_HEIGHT, PAD_TOP, PAD_BOTTOM);
    }
    return buildBreakpointSvgPaths(activePoints(), VIEW_WIDTH, VIEW_HEIGHT, PAD_TOP, PAD_BOTTOM);
  });

  const snapValue = (v: number, steps: number) =>
    steps > 0 ? clamp01(Math.round(v * steps) / steps) : clamp01(v);

  const commitPoints = (points: readonly CurveBreakpoint[]) => {
    const clean = points
      .slice(0, MAX_LFO_UI_POINTS)
      .map((pt) => ({ x: round4(pt.x), y: round4(pt.y), bend: round4(pt.bend) }));
    if (clean.length < 2) return;
    const generation = draftGeneration;
    void Promise.resolve(
      props.onCommitShape({
        x: clean.map((pt) => pt.x),
        y: clean.map((pt) => pt.y),
        curve: clean.map((pt) => pt.bend),
        points: clean.length,
      }),
    )
      .catch(() => "commit failed")
      .finally(() => {
        if (draftGeneration === generation) setDraft(null);
      });
  };

  // Cap interactive handle overlays when an externally authored shape has many dense samples.
  const canDragHandles = () => editable() && activePoints().length <= MAX_LFO_UI_POINTS;

  const nodes = createMemo<CurveNode[]>(() => {
    if (!canDragHandles()) return [];
    const pts = activePoints();
    return pts.map((pt, index) => ({
      id: index,
      x: pt.x,
      y: pt.y,
      ariaLabel: i18n.t("curve.pointHandle", { n: index + 1 }),
    }));
  });

  const midpoints = createMemo<CurveMidpoint[]>(() => {
    // Only Curve mode (`shapeType === 0`) evaluates `shape.curve` segment bends;
    // Path mode (`shapeType === 1`) uses linear / cyclic Catmull-Rom and ignores `shape.curve`.
    if (!canDragHandles() || props.shapeType !== 0) return [];
    const pts = activePoints();
    if (pts.length > 24) return [];
    const result: CurveMidpoint[] = [];
    for (let i = 0; i < pts.length - 1; i += 1) {
      const a = pts[i];
      const b = pts[i + 1];
      if (b.x - a.x < 0.04 || Math.abs(b.y - a.y) < 0.04) continue;
      const ratio = bendToMidRatio(a.bend);
      result.push({
        id: i,
        x: (a.x + b.x) / 2,
        y: a.y + (b.y - a.y) * ratio,
        ariaLabel: i18n.t("curve.bendHandle", { n: i + 1 }),
      });
    }
    // Expose the wrap-around segment bend when endpoints leave a visible wrap span.
    if (pts.length >= 2) {
      const first = pts[0];
      const last = pts[pts.length - 1];
      const wrapSpan = first.x + 1 - last.x;
      if (wrapSpan >= 0.04 && Math.abs(first.y - last.y) >= 0.04) {
        const ratio = bendToMidRatio(last.bend);
        const rawMidX = last.x + wrapSpan / 2;
        result.push({
          id: pts.length - 1,
          x: rawMidX >= 1 ? rawMidX - 1 : rawMidX,
          y: last.y + (first.y - last.y) * ratio,
          ariaLabel: i18n.t("curve.bendHandle", { n: pts.length }),
        });
      }
    }
    return result;
  });

  const updateNode = (index: number, rawX: number, rawY: number, shiftKey: boolean) => {
    const pts = activePoints().slice();
    if (index < 0 || index >= pts.length) return;
    const snap = shiftKey ? 0 : snapCols();
    const minX = index === 0 ? 0 : pts[index - 1].x;
    const maxX = index === pts.length - 1 ? 1 : pts[index + 1].x;
    const x = Math.min(maxX, Math.max(minX, snapValue(rawX, snap)));
    const y = snapValue(rawY, snap > 0 ? 8 : 0);
    pts[index] = { ...pts[index], x, y };
    setLiveDraft(pts);
    setSelectedIndex(index);
    setStatus(`${x.toFixed(2)} · ${y.toFixed(2)}`);
  };

  const updateMidpoint = (segIndex: number, rawY: number, shiftKey: boolean) => {
    const pts = activePoints().slice();
    if (pts.length < 2 || segIndex < 0 || segIndex >= pts.length) return;
    const a = pts[segIndex];
    const b = pts[(segIndex + 1) % pts.length];
    const dy = b.y - a.y;
    if (Math.abs(dy) < 1e-4) return;
    const ratio = (rawY - a.y) / dy;
    let bend = midRatioToBend(ratio);
    if (!shiftKey && Math.abs(bend - 0.5) < 0.025) bend = 0.5;
    pts[segIndex] = { ...a, bend };
    setLiveDraft(pts);
    setStatus(bend === 0.5 ? "0.50" : bend.toFixed(2));
  };

  const insertAt = (rawX: number, rawY: number) => {
    if (!editable()) return;
    const pts = activePoints().slice();
    if (pts.length >= MAX_LFO_UI_POINTS) return;
    const snap = snapCols();
    const x = snapValue(rawX, snap);
    const y = snapValue(rawY, snap > 0 ? 8 : 0);
    let at = pts.findIndex((pt) => pt.x > x);
    if (at < 0) at = pts.length;
    pts.splice(at, 0, { x, y, bend: 0.5 });
    setSelectedIndex(at);
    commitPoints(pts);
  };

  const removeAt = (index: number) => {
    if (!editable()) return;
    const pts = activePoints().slice();
    if (pts.length <= 2 || index < 0 || index >= pts.length) return;
    pts.splice(index, 1);
    setSelectedIndex(Math.min(index, pts.length - 1));
    commitPoints(pts);
  };

  const applyPreset = (preset: CurvePresetId) => {
    if (!editable()) return;
    const shape = presetLfoShape(preset);
    setLiveDraft(null);
    setSelectedIndex(null);
    void Promise.resolve(props.onCommitShape({
      x: shape.x,
      y: shape.y,
      curve: shape.curve,
      points: shape.x.length,
      // Curve presets (especially bent Sine / Pluck) author `shape.curve`;
      // switch Path mode back to Curve (`0`) so playback matches the preview.
      ...(props.shapeType === 1 ? { shapeType: 0 } : {}),
    })).catch(() => {});
  };

  const ariaLabel = () =>
    i18n.t("synth.ui.lfoShapeDisplay", {
      name: props.label,
      shape: synthOptionLabel(LFO_SHAPES[props.shapeType] ?? LFO_SHAPES[0]),
    });

  return (
    <div class="synth-lfo-curve-editor">
      <CurveCanvas
        class="synth-lfo-display"
        ariaLabel={ariaLabel()}
        path={paths().line}
        fillPath={paths().fill}
        gridCols={snapCols() || 4}
        gridRows={snapCols() ? 4 : 2}
        viewWidth={VIEW_WIDTH}
        viewHeight={VIEW_HEIGHT}
        padTop={PAD_TOP}
        padBottom={PAD_BOTTOM}
        nodes={nodes()}
        midpoints={midpoints()}
        selectedNodeId={selectedIndex()}
        disabled={props.disabled}
        interactive={canDragHandles()}
        dragResetKey={storedSignature()}
        statusText={status()}
        onNodeSelect={(id) => setSelectedIndex(Number(id))}
        onNodeDrag={(id, x, y, mod) => updateNode(Number(id), x, y, mod.shiftKey)}
        onNodeDragEnd={(_id, committed) => {
          const finalPoints = draft();
          setStatus(null);
          if (committed && finalPoints) commitPoints(finalPoints);
          else setLiveDraft(null);
        }}
        onNodeDoubleClick={(id) => removeAt(Number(id))}
        onNodeDelete={(id) => removeAt(Number(id))}
        onNodeKeyStep={(id, dx, dy) => {
          const idx = Number(id);
          const pt = activePoints()[idx];
          if (!pt) return;
          updateNode(idx, pt.x + dx, pt.y + dy, true);
          const finalPoints = draft();
          setStatus(null);
          if (finalPoints) commitPoints(finalPoints);
        }}
        onMidpointDrag={(id, y, mod) => updateMidpoint(Number(id), y, mod.shiftKey)}
        onMidpointDragEnd={(_id, committed) => {
          const finalPoints = draft();
          setStatus(null);
          if (committed && finalPoints) commitPoints(finalPoints);
          else setLiveDraft(null);
        }}
        onMidpointDoubleClick={(id) => {
          const idx = Number(id);
          const pts = activePoints().slice();
          if (idx < 0 || idx >= pts.length) return;
          pts[idx] = { ...pts[idx], bend: 0.5 };
          commitPoints(pts);
        }}
        onMidpointKeyStep={(id, dy) => {
          const idx = Number(id);
          const pts = activePoints().slice();
          if (pts.length < 2 || idx < 0 || idx >= pts.length) return;
          const a = pts[idx];
          const b = pts[(idx + 1) % pts.length];
          const dir = b.y >= a.y ? 1 : -1;
          const nextBend = clamp01(a.bend - dy * dir);
          pts[idx] = { ...a, bend: nextBend };
          commitPoints(pts);
        }}
        onCanvasDoubleClick={insertAt}
      />
      <Show when={props.shapeType <= 1}>
        <div class="curve-toolbar">
          <CurvePresetStrip disabled={props.disabled} onSelect={applyPreset} />
          <label class="curve-snap-group">
            <Show when={!props.compact}>
              <span>{i18n.t("curve.snap")}</span>
            </Show>
            <select
              aria-label={i18n.t("curve.snap")}
              disabled={props.disabled}
              value={String(snapCols())}
              onChange={(event) => setSnapCols(Number(event.currentTarget.value))}
            >
              {SNAP_OPTIONS.map((cols) => (
                <option value={String(cols)}>
                  {cols === 0 ? i18n.t("curve.snapOff") : `1/${cols}`}
                </option>
              ))}
            </select>
          </label>
        </div>
      </Show>
    </div>
  );
}
