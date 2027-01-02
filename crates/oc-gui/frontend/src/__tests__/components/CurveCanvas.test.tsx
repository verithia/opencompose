import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@solidjs/testing-library";
import { CurveCanvas } from "../../components/CurveCanvas";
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
        shapeType={1}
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
});
