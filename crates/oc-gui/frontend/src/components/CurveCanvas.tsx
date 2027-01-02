/**
 * Reusable interactive SVG curve canvas with draggable breakpoint nodes
 * and segment midpoint curvature handles.
 *
 * Uses `beginPointerDrag` for single-owner drags, Escape/blur cancellation,
 * and pointer capture; overlays crisp HTML handles so dots and diamonds stay
 * geometrically circular/square at any canvas aspect ratio or UI scale.
 */
import { For, Show, createEffect, createMemo, createSignal, on, onCleanup } from "solid-js";
import { isSecondaryClick } from "../stores/gesture";
import { beginPointerDrag } from "../utils/pointerDrag";
import "../styles/curve-canvas.css";

export interface CurveNode {
  /** Stable primitive key for SolidJS `<For>`. */
  id: string | number;
  /** Normalized horizontal coordinate in `0..1` (left to right). */
  x: number;
  /** Normalized vertical coordinate in `0..1` (bottom to top). */
  y: number;
  /** Accessible name for this breakpoint handle. */
  ariaLabel: string;
  /** Prevent horizontal movement while dragging. */
  lockX?: boolean;
  /** Prevent vertical movement while dragging. */
  lockY?: boolean;
  /** Disable dragging for an immutable anchor (for example TransferShaper zero). */
  locked?: boolean;
}

export interface CurveMidpoint {
  /** Stable primitive key for SolidJS `<For>`. */
  id: string | number;
  /** Normalized horizontal coordinate in `0..1` (segment center). */
  x: number;
  /** Normalized vertical coordinate in `0..1` (curve value at segment center). */
  y: number;
  /** Accessible name for this curvature handle. */
  ariaLabel: string;
}

export interface CurveCanvasProps {
  /** Extra CSS classes for the outer canvas container (for example `.synth-lfo-display`). */
  class?: string;
  /** Accessible description for the SVG curve image. */
  ariaLabel: string;
  /** SVG stroke path `d` in viewBox coordinates. */
  path: string;
  /** Optional closed area-fill path `d` under the curve. */
  fillPath?: string;
  /** Optional custom grid SVG path `d`. Overrides `gridCols`/`gridRows` when provided. */
  gridPath?: string;
  /** Number of vertical grid divisions when `gridPath` is omitted. */
  gridCols?: number;
  /** Number of horizontal grid divisions when `gridPath` is omitted. */
  gridRows?: number;
  /** SVG coordinate space width (default `100`). */
  viewWidth?: number;
  /** SVG coordinate space height (default `52`). */
  viewHeight?: number;
  /** Top plot margin in viewBox units (default `6`). */
  padTop?: number;
  /** Bottom plot margin in viewBox units (default `6`). */
  padBottom?: number;
  /** Draggable breakpoint nodes. */
  nodes?: readonly CurveNode[];
  /** Draggable segment midpoint curvature handles. */
  midpoints?: readonly CurveMidpoint[];
  /** Currently selected node ID. */
  selectedNodeId?: string | number | null;
  /** Disable all pointer and keyboard edits. */
  disabled?: boolean;
  /** When `false`, render the SVG curve without interactive handles. */
  interactive?: boolean;
  /** Optional transient readout pill displayed in the corner during active edits. */
  statusText?: string | null;
  /** Changing this key cancels any active drag (for example on external undo or target switch). */
  dragResetKey?: string | number;
  onNodeSelect?: (id: string | number) => void;
  onNodeDrag?: (id: string | number, x: number, y: number, modifiers: { shiftKey: boolean }) => void;
  onNodeDragEnd?: (id: string | number, committed: boolean) => void;
  onNodeDoubleClick?: (id: string | number) => void;
  onNodeDelete?: (id: string | number) => void;
  onNodeKeyStep?: (id: string | number, dx: number, dy: number) => void;
  onMidpointDrag?: (id: string | number, y: number, modifiers: { shiftKey: boolean }) => void;
  onMidpointDragEnd?: (id: string | number, committed: boolean) => void;
  onMidpointDoubleClick?: (id: string | number) => void;
  onMidpointKeyStep?: (id: string | number, dy: number) => void;
  onCanvasDoubleClick?: (x: number, y: number) => void;
  onCanvasClick?: (x: number, y: number) => void;
}

const clamp01 = (n: number) => Math.min(1, Math.max(0, n));

export function CurveCanvas(props: CurveCanvasProps) {
  let host!: HTMLDivElement;
  let stopDrag: (() => void) | undefined;
  let shiftHeld = false;
  const [draggingKey, setDraggingKey] = createSignal<string | null>(null);

  const trackShift = (event: KeyboardEvent) => {
    shiftHeld = event.shiftKey;
  };
  onCleanup(() => {
    stopDrag?.();
    window.removeEventListener("keydown", trackShift, true);
    window.removeEventListener("keyup", trackShift, true);
  });

  const viewWidth = () => props.viewWidth ?? 100;
  const viewHeight = () => props.viewHeight ?? 52;
  const padTop = () => props.padTop ?? 6;
  const padBottom = () => props.padBottom ?? 6;
  const interactive = () => (props.interactive ?? true) && !props.disabled;

  createEffect(() => {
    if (!interactive()) stopDrag?.();
  });

  createEffect(on(() => props.dragResetKey, () => {
    stopDrag?.();
  }, { defer: true }));

  const nodeMap = createMemo(() => {
    const map = new Map<string | number, CurveNode>();
    for (const node of props.nodes ?? []) map.set(node.id, node);
    return map;
  });
  const nodeIds = createMemo(() => (props.nodes ?? []).map((node) => node.id));

  const midpointMap = createMemo(() => {
    const map = new Map<string | number, CurveMidpoint>();
    for (const mid of props.midpoints ?? []) map.set(mid.id, mid);
    return map;
  });
  const midpointIds = createMemo(() => (props.midpoints ?? []).map((mid) => mid.id));

  const gridPath = createMemo(() => {
    if (props.gridPath !== undefined) return props.gridPath;
    const w = viewWidth();
    const h = viewHeight();
    const top = padTop();
    const bottom = h - padBottom();
    const usableH = Math.max(1, bottom - top);
    const cols = Math.max(0, props.gridCols ?? 4);
    const rows = Math.max(0, props.gridRows ?? 2);
    const parts: string[] = [];
    parts.push(`M0 ${bottom}H${w}`);
    for (let r = 1; r <= rows; r += 1) {
      const y = (bottom - (r / rows) * usableH).toFixed(2);
      parts.push(`M0 ${y}H${w}`);
    }
    for (let c = 1; c < cols; c += 1) {
      const x = ((c / cols) * w).toFixed(2);
      parts.push(`M${x} 0V${h}`);
    }
    return parts.join(" ");
  });

  const leftPct = (x: number) => `${(clamp01(x) * 100).toFixed(3)}%`;
  const topPct = (y: number) => {
    const h = viewHeight();
    const top = padTop();
    const bottom = h - padBottom();
    const py = bottom - clamp01(y) * Math.max(1, bottom - top);
    return `${((py / h) * 100).toFixed(3)}%`;
  };

  const clientToNormalized = (clientX: number, clientY: number) => {
    const box = host.getBoundingClientRect();
    if (!box.width || !box.height) return { x: 0.5, y: 0.5 };
    const x = clamp01((clientX - box.left) / box.width);
    const topPx = (padTop() / viewHeight()) * box.height;
    const bottomPx = ((viewHeight() - padBottom()) / viewHeight()) * box.height;
    const usablePx = Math.max(1, bottomPx - topPx);
    const y = clamp01((bottomPx - (clientY - box.top)) / usablePx);
    return { x, y };
  };

  const startNodeDrag = (
    event: PointerEvent & { currentTarget: HTMLButtonElement },
    id: string | number,
  ) => {
    if (!interactive() || isSecondaryClick(event) || event.button !== 0) return;
    const node = nodeMap().get(id);
    if (!node || node.locked) return;
    stopDrag?.();
    event.preventDefault();
    event.stopPropagation();
    event.currentTarget.focus({ preventScroll: true });
    props.onNodeSelect?.(id);
    shiftHeld = event.shiftKey;
    window.addEventListener("keydown", trackShift, true);
    window.addEventListener("keyup", trackShift, true);
    const startX = event.clientX;
    const startY = event.clientY;
    let moved = false;
    const dragKey = `node:${String(id)}`;
    setDraggingKey(dragKey);
    stopDrag = beginPointerDrag({
      element: event.currentTarget,
      pointerId: event.pointerId,
      cursor: "grabbing",
      onMove: (clientX, clientY) => {
        if (!moved && Math.hypot(clientX - startX, clientY - startY) < 2) return;
        moved = true;
        const pos = clientToNormalized(clientX, clientY);
        const current = nodeMap().get(id);
        const nextX = current?.lockX ? current.x : pos.x;
        const nextY = current?.lockY ? current.y : pos.y;
        props.onNodeDrag?.(id, nextX, nextY, { shiftKey: shiftHeld });
      },
      onEnd: (committed) => {
        stopDrag = undefined;
        window.removeEventListener("keydown", trackShift, true);
        window.removeEventListener("keyup", trackShift, true);
        setDraggingKey((current) => (current === dragKey ? null : current));
        if (moved) props.onNodeDragEnd?.(id, committed);
      },
    });
  };

  const startMidpointDrag = (
    event: PointerEvent & { currentTarget: HTMLButtonElement },
    id: string | number,
  ) => {
    if (!interactive() || isSecondaryClick(event) || event.button !== 0) return;
    stopDrag?.();
    event.preventDefault();
    event.stopPropagation();
    event.currentTarget.focus({ preventScroll: true });
    shiftHeld = event.shiftKey;
    window.addEventListener("keydown", trackShift, true);
    window.addEventListener("keyup", trackShift, true);
    const startY = event.clientY;
    let moved = false;
    const dragKey = `mid:${String(id)}`;
    setDraggingKey(dragKey);
    stopDrag = beginPointerDrag({
      element: event.currentTarget,
      pointerId: event.pointerId,
      cursor: "ns-resize",
      onMove: (clientX, clientY) => {
        if (!moved && Math.abs(clientY - startY) < 2) return;
        moved = true;
        const pos = clientToNormalized(clientX, clientY);
        props.onMidpointDrag?.(id, pos.y, { shiftKey: shiftHeld });
      },
      onEnd: (committed) => {
        stopDrag = undefined;
        window.removeEventListener("keydown", trackShift, true);
        window.removeEventListener("keyup", trackShift, true);
        setDraggingKey((current) => (current === dragKey ? null : current));
        if (moved) props.onMidpointDragEnd?.(id, committed);
      },
    });
  };

  const handleNodeKeyDown = (event: KeyboardEvent, id: string | number) => {
    if (!interactive()) return;
    const node = nodeMap().get(id);
    if (!node || node.locked) return;
    if (event.key === "Delete" || event.key === "Backspace") {
      if (props.onNodeDelete) {
        event.preventDefault();
        event.stopPropagation();
        props.onNodeDelete(id);
      }
      return;
    }
    const step = event.shiftKey ? 0.01 : 0.05;
    let dx = 0;
    let dy = 0;
    if (event.key === "ArrowLeft") dx = -step;
    else if (event.key === "ArrowRight") dx = step;
    else if (event.key === "ArrowUp") dy = step;
    else if (event.key === "ArrowDown") dy = -step;
    else return;
    if ((dx !== 0 && node.lockX) || (dy !== 0 && node.lockY)) return;
    event.preventDefault();
    event.stopPropagation();
    props.onNodeKeyStep?.(id, dx, dy);
  };

  const handleMidpointKeyDown = (event: KeyboardEvent, id: string | number) => {
    if (!interactive()) return;
    if (event.key === "Delete" || event.key === "Backspace" || event.key === "0") {
      if (props.onMidpointDoubleClick) {
        event.preventDefault();
        event.stopPropagation();
        props.onMidpointDoubleClick(id);
      }
      return;
    }
    const step = event.shiftKey ? 0.02 : 0.08;
    if (event.key === "ArrowUp") {
      event.preventDefault();
      event.stopPropagation();
      props.onMidpointKeyStep?.(id, step);
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      event.stopPropagation();
      props.onMidpointKeyStep?.(id, -step);
    }
  };

  return (
    <div
      ref={host}
      class={props.class ? `curve-canvas ${props.class}` : "curve-canvas"}
      classList={{
        "curve-canvas-interactive": interactive(),
        "curve-canvas-dragging": draggingKey() !== null,
      }}
      onClick={(event) => {
        if (!interactive() || !props.onCanvasClick) return;
        if (event.target instanceof Element && event.target.closest("button")) return;
        const pos = clientToNormalized(event.clientX, event.clientY);
        props.onCanvasClick(pos.x, pos.y);
      }}
      onDblClick={(event) => {
        if (!interactive() || !props.onCanvasDoubleClick) return;
        if (event.target instanceof Element && event.target.closest("button")) return;
        event.preventDefault();
        const pos = clientToNormalized(event.clientX, event.clientY);
        props.onCanvasDoubleClick(pos.x, pos.y);
      }}
    >
      <svg
        class="curve-canvas-svg"
        viewBox={`0 0 ${viewWidth()} ${viewHeight()}`}
        preserveAspectRatio="none"
        role="img"
        aria-label={props.ariaLabel}
      >
        <Show when={gridPath()}>
          <path class="curve-canvas-grid" d={gridPath()} />
        </Show>
        <Show when={props.fillPath}>
          <path class="curve-canvas-fill" d={props.fillPath} />
        </Show>
        <Show when={props.path}>
          <path class="curve-canvas-line" d={props.path} />
        </Show>
      </svg>
      <Show when={interactive()}>
        <For each={midpointIds()}>
          {(id) => {
            const mid = () => midpointMap().get(id);
            return (
              <Show when={mid()}>
                {(point) => (
                  <button
                    type="button"
                    class="curve-canvas-midpoint"
                    classList={{ "is-dragging": draggingKey() === `mid:${String(id)}` }}
                    style={{ left: leftPct(point().x), top: topPct(point().y) }}
                    aria-label={point().ariaLabel}
                    onPointerDown={(event) => startMidpointDrag(event, id)}
                    onDblClick={(event) => {
                      event.preventDefault();
                      event.stopPropagation();
                      props.onMidpointDoubleClick?.(id);
                    }}
                    onKeyDown={(event) => handleMidpointKeyDown(event, id)}
                  >
                    <span class="curve-canvas-midpoint-dot" aria-hidden="true" />
                  </button>
                )}
              </Show>
            );
          }}
        </For>
        <For each={nodeIds()}>
          {(id) => {
            const node = () => nodeMap().get(id);
            return (
              <Show when={node()}>
                {(point) => (
                  <button
                    type="button"
                    class="curve-canvas-node"
                    classList={{
                      "is-selected": props.selectedNodeId === id,
                      "is-locked": !!point().locked,
                      "is-dragging": draggingKey() === `node:${String(id)}`,
                    }}
                    style={{ left: leftPct(point().x), top: topPct(point().y) }}
                    aria-label={point().ariaLabel}
                    aria-pressed={props.selectedNodeId === id}
                    disabled={point().locked}
                    onPointerDown={(event) => startNodeDrag(event, id)}
                    onClick={(event) => {
                      event.stopPropagation();
                      props.onNodeSelect?.(id);
                    }}
                    onDblClick={(event) => {
                      event.preventDefault();
                      event.stopPropagation();
                      props.onNodeDoubleClick?.(id);
                    }}
                    onKeyDown={(event) => handleNodeKeyDown(event, id)}
                  >
                    <span class="curve-canvas-node-dot" aria-hidden="true" />
                  </button>
                )}
              </Show>
            );
          }}
        </For>
      </Show>
      <Show when={props.statusText}>
        <span class="curve-canvas-status" aria-hidden="true">{props.statusText}</span>
      </Show>
    </div>
  );
}
