import { createComputed, createRoot, createSignal, onCleanup } from "solid-js";
import { expect, it, vi } from "vitest";
import { createStoreScope } from "../../stores/storeScope";

it("owns the project, network, and AI stats computations at module initialization", async () => {
  const warn = vi.spyOn(console, "warn");
  try {
    await import("../../stores/project");
    await import("../../stores/network");
    await import("../../stores/aiStats");
    expect(warn.mock.calls.flat()).not.toContainEqual(
      expect.stringContaining("computations created outside a `createRoot` or `render`"),
    );
  } finally {
    warn.mockRestore();
  }
});

it("keeps singleton computations active after a view unmount and disposes them on hot replacement", () => {
  const disposals: (() => void)[] = [];
  const cleanup = vi.fn();
  const [value, setValue] = createSignal(0);
  const seen: number[] = [];

  const unmount = createRoot(dispose => {
    const initialize = createStoreScope({ dispose: stop => disposals.push(() => stop({})) });
    initialize(() => createComputed(() => { seen.push(value()); }));
    initialize(() => onCleanup(cleanup));
    return dispose;
  });
  unmount();
  setValue(1);
  expect(seen).toEqual([0, 1]);
  expect(cleanup).not.toHaveBeenCalled();

  expect(disposals).toHaveLength(1);
  disposals[0]();
  setValue(2);
  expect(seen).toEqual([0, 1]);
  expect(cleanup).toHaveBeenCalledOnce();
});
