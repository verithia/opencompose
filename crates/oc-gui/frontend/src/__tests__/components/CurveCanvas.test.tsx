import { createSignal } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@solidjs/testing-library";
import { CurveCanvas } from "../../components/CurveCanvas";
import { SynthEnvelopeEditor } from "../../components/synth/SynthEnvelopeEditor";
import { SynthLfoCurveEditor } from "../../components/synth/SynthLfoCurveEditor";
import { synthPointer } from "../helpers/synthRange";

afterEach(cleanup);

describe("CurveCanvas", () => {
  it("drags nodes, cancels on Escape, inserts on canvas double-click, and deletes on Backspace", () => {
    const onNodeDrag = vi.fn();
    const onNodeDragEnd = vi.fn();
    const onNodeDelete = vi.fn();
    const onCanvasDoubleClick = vi.fn();
    const onMidpointDrag = vi.fn();
    const onMidpointDragEnd = vi.fn();
    const onMidpointDoubleClick = vi.fn();

    const { container } = render(() => (
      <CurveCanvas
        ariaLabel="Test curve"
        path="M0,46 L50,6 L100,46"
        nodes={[
          { id: 0, x: 0, y: 0, ariaLabel: "Point 1" },
          { id: 1, x: 0.5, y: 1, ariaLabel: "Point 2" },
          { id: 2, x: 1, y: 0, ariaLabel: "Point 3", locked: true },
        ]}
        midpoints={[{ id: "m0", x: 0.25, y: 0.5, ariaLabel: "Segment 1 bend" }]}
        selectedNodeId={1}
        onNodeDrag={onNodeDrag}
        onNodeDragEnd={onNodeDragEnd}
        onNodeDelete={onNodeDelete}
        onCanvasDoubleClick={onCanvasDoubleClick}
        onMidpointDrag={onMidpointDrag}
        onMidpointDragEnd={onMidpointDragEnd}
        onMidpointDoubleClick={onMidpointDoubleClick}
      />
    ));

    const host = container.querySelector(".curve-canvas") as HTMLDivElement;
    vi.spyOn(host, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 200, 100));

    // Drag Point 2 and commit on pointerup.
    const point2 = screen.getByRole("button", { name: "Point 2" });
    synthPointer(point2, "pointerdown", 1, 10, { clientX: 100 });
    synthPointer(window, "pointermove", 1, 50, { clientX: 150 });
    synthPointer(window, "pointerup", 1, 50, { clientX: 150 });
    expect(onNodeDrag).toHaveBeenCalled();
    expect(onNodeDrag.mock.calls.at(-1)?.[0]).toBe(1);
    expect(onNodeDrag.mock.calls.at(-1)?.[1]).toBeCloseTo(0.75, 2);
    expect(onNodeDragEnd).toHaveBeenLastCalledWith(1, true);

    // Drag midpoint and cancel with Escape => committed === false.
    const mid = screen.getByRole("button", { name: "Segment 1 bend" });
    synthPointer(mid, "pointerdown", 2, 50, { clientX: 50 });
    synthPointer(window, "pointermove", 2, 20, { clientX: 50 });
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onMidpointDrag).toHaveBeenCalled();
    expect(onMidpointDragEnd).toHaveBeenLastCalledWith("m0", false);

    // Double-click midpoint resets curve.
    fireEvent.dblClick(mid);
    expect(onMidpointDoubleClick).toHaveBeenCalledWith("m0");

    // Double-click empty canvas inserts a point.
    fireEvent.dblClick(host, { clientX: 60, clientY: 50 });
    expect(onCanvasDoubleClick).toHaveBeenCalledTimes(1);
    expect(onCanvasDoubleClick.mock.calls[0][0]).toBeCloseTo(0.3, 2);

    // Backspace deletes focused unlocked node.
    fireEvent.keyDown(point2, { key: "Backspace" });
    expect(onNodeDelete).toHaveBeenCalledWith(1);

    // Locked node cannot be dragged.
    const locked = screen.getByRole("button", { name: "Point 3" });
    expect(locked).toBeDisabled();
  });

  it("hides handles when interactive is false", () => {
    render(() => (
      <CurveCanvas
        ariaLabel="Read-only curve"
        path="M0,46 L100,6"
        interactive={false}
        nodes={[{ id: 0, x: 0, y: 0, ariaLabel: "Point 1" }]}
      />
    ));
    expect(screen.getByRole("img", { name: "Read-only curve" })).toBeVisible();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("reverts LFO draft to stored shape when onCommitShape refuses the edit", async () => {
    const onCommitShape = vi.fn(async () => "refused");
    const { container } = render(() => (
      <SynthLfoCurveEditor
        lfoIndex={1}
        label="LFO 1"
        shapeType={0}
        xVals={[0, 0.5, 1]}
        yVals={[0, 1, 0]}
        curveVals={[0.5, 0.5, 0.5]}
        points={3}
        onCommitShape={onCommitShape}
      />
    ));
    const host = container.querySelector(".curve-canvas") as HTMLDivElement;
    vi.spyOn(host, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 200, 100));

    const point2 = container.querySelectorAll<HTMLButtonElement>(".curve-canvas-node")[1];
    const initialLeft = point2.style.left;
    synthPointer(point2, "pointerdown", 5, 10, { clientX: 100 });
    synthPointer(window, "pointermove", 5, 50, { clientX: 150 });
    expect(point2.style.left).not.toBe(initialLeft);
    synthPointer(window, "pointerup", 5, 50, { clientX: 150 });

    await vi.waitFor(() => {
      expect(onCommitShape).toHaveBeenCalledTimes(1);
      expect(point2.style.left).toBe(initialLeft);
    });
  });

  it("shows bend handles only in Curve mode (0), hides them in Path mode (1), and switches preset stamps to Curve", () => {
    const onCommitShape = vi.fn();
    const [shapeType, setShapeType] = createSignal(0);
    const { container } = render(() => (
      <SynthLfoCurveEditor
        lfoIndex={1}
        label="LFO 1"
        shapeType={shapeType()}
        xVals={[0, 0.25, 0.5, 0.75]}
        yVals={[0, 1, 0.2, 0.8]}
        curveVals={[0.25, 0.75, 0.25, 0.75]}
        points={4}
        onCommitShape={onCommitShape}
      />
    ));
    // Curve mode (0) renders interior + wrap-around bend handles (4 segments).
    expect(container.querySelectorAll(".curve-canvas-midpoint")).toHaveLength(4);
    const curvePath = container.querySelector(".curve-canvas-line")?.getAttribute("d");

    // Path mode (1) hides bend handles and switches to Catmull-Rom preview.
    setShapeType(1);
    expect(container.querySelectorAll(".curve-canvas-midpoint")).toHaveLength(0);
    const pathModePath = container.querySelector(".curve-canvas-line")?.getAttribute("d");
    expect(pathModePath).not.toBe(curvePath);

    // Stamping a Curve preset while in Path mode requests shapeType: 0 atomically.
    fireEvent.click(container.querySelector<HTMLButtonElement>('[data-curve-preset="sine"]')!);
    expect(onCommitShape).toHaveBeenCalledWith(expect.objectContaining({ shapeType: 0 }));
  });

  it("keeps >64-point LFO shapes read-only without truncating and cancels drags when disabled mid-drag", () => {
    const denseX = Array.from({ length: 80 }, (_, i) => i / 79);
    const denseY = denseX.map((x) => Math.sin(x * Math.PI));
    const denseView = render(() => (
      <SynthLfoCurveEditor
        lfoIndex={1}
        label="LFO 1"
        shapeType={0}
        xVals={denseX}
        yVals={denseY}
        curveVals={Array(80).fill(0.5)}
        points={80}
        onCommitShape={() => {}}
      />
    ));
    expect(denseView.container.querySelectorAll(".curve-canvas-node")).toHaveLength(0);
    expect(denseView.container.querySelectorAll(".curve-canvas-midpoint")).toHaveLength(0);
    expect(denseView.container.querySelector(".curve-canvas-line")?.getAttribute("d")).toBeTruthy();

    const onNodeDragEnd = vi.fn();
    const [disabled, setDisabled] = createSignal(false);
    const dragView = render(() => (
      <CurveCanvas
        ariaLabel="Disable test"
        path="M0,46 L50,6 L100,46"
        disabled={disabled()}
        nodes={[{ id: 0, x: 0.5, y: 1, ariaLabel: "Handle 1" }]}
        onNodeDrag={() => {}}
        onNodeDragEnd={onNodeDragEnd}
      />
    ));
    const host = dragView.container.querySelector(".curve-canvas") as HTMLDivElement;
    vi.spyOn(host, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 200, 100));
    const btn = dragView.getByRole("button", { name: "Handle 1" });
    synthPointer(btn, "pointerdown", 9, 10, { clientX: 100 });
    synthPointer(window, "pointermove", 9, 30, { clientX: 120 });
    setDisabled(true);
    expect(onNodeDragEnd).toHaveBeenLastCalledWith(0, false);
  });

  it("respects schema stage max bounds above 10s in SynthEnvelopeEditor", () => {
    const onCommit = vi.fn();
    const { container } = render(() => (
      <SynthEnvelopeEditor
        label="Amp"
        attack={0.5}
        decay={25}
        sustain={0.5}
        release={18}
        curve={0}
        attackMax={10}
        decayMax={32}
        releaseMax={20}
        onDraft={() => {}}
        onClearDraft={() => {}}
        onCommit={onCommit}
      />
    ));
    const nodes = container.querySelectorAll<HTMLButtonElement>(".curve-canvas-node");
    // Nudging Decay (already at 25s) rightward keeps decay > 10s (up to 32s).
    fireEvent.keyDown(nodes[1], { key: "ArrowRight" });
    expect(onCommit).toHaveBeenCalledTimes(1);
    expect(onCommit.mock.calls[0][0].decay).toBeGreaterThan(25);
    expect(onCommit.mock.calls[0][0].decay).toBeLessThanOrEqual(32);

    // Nudging Release (already at 18s) rightward keeps release > 10s (up to 20s).
    fireEvent.keyDown(nodes[2], { key: "ArrowRight" });
    expect(onCommit).toHaveBeenCalledTimes(2);
    expect(onCommit.mock.calls[1][0].release).toBeGreaterThan(18);
    expect(onCommit.mock.calls[1][0].release).toBeLessThanOrEqual(20);
  });

  it("cancels active drags on dragResetKey changes, preserves Shift on superseding drag, and skips no-op envelope commits", () => {
    const onNodeDrag = vi.fn();
    const onNodeDragEnd = vi.fn();
    const [resetKey, setResetKey] = createSignal("v1");
    const { container } = render(() => (
      <CurveCanvas
        ariaLabel="Reset key test"
        path="M0,46 L50,6 L100,46"
        dragResetKey={resetKey()}
        nodes={[
          { id: 0, x: 0.25, y: 0.5, ariaLabel: "Node A" },
          { id: 1, x: 0.75, y: 0.5, ariaLabel: "Node B" },
        ]}
        onNodeDrag={onNodeDrag}
        onNodeDragEnd={onNodeDragEnd}
      />
    ));
    const host = container.querySelector(".curve-canvas") as HTMLDivElement;
    vi.spyOn(host, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 200, 100));
    const nodeA = screen.getByRole("button", { name: "Node A" });
    const nodeB = screen.getByRole("button", { name: "Node B" });

    // Superseding an active drag cancels Node A and keeps Shift tracking on Node B.
    synthPointer(nodeA, "pointerdown", 1, 50, { clientX: 50 });
    synthPointer(window, "pointermove", 1, 40, { clientX: 60 });
    synthPointer(nodeB, "pointerdown", 2, 50, { clientX: 150 });
    expect(onNodeDragEnd).toHaveBeenCalledWith(0, false);
    fireEvent.keyDown(window, { key: "Shift", shiftKey: true });
    synthPointer(window, "pointermove", 2, 30, { clientX: 170 });
    expect(onNodeDrag.mock.calls.at(-1)?.[3]).toEqual({ shiftKey: true });

    // External dragResetKey update cancels Node B cleanly.
    setResetKey("v2");
    expect(onNodeDragEnd).toHaveBeenLastCalledWith(1, false);

    // SynthEnvelopeEditor skips no-op keyboard commits at stage maxima and fits Release at 99% x.
    const onCommit = vi.fn();
    const envView = render(() => (
      <SynthEnvelopeEditor
        label="Amp"
        attack={10}
        decay={32}
        sustain={1}
        release={20}
        curve={0}
        attackMax={10}
        decayMax={32}
        releaseMax={20}
        onDraft={() => {}}
        onClearDraft={() => {}}
        onCommit={onCommit}
      />
    ));
    const envNodes = envView.container.querySelectorAll<HTMLButtonElement>(".curve-canvas-node");
    expect(Number.parseFloat(envNodes[2].style.left)).toBeCloseTo(99, 1);
    fireEvent.keyDown(envNodes[2], { key: "ArrowRight" });
    expect(onCommit).not.toHaveBeenCalled();
  });
});
