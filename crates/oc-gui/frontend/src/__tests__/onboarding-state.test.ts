import { afterEach, expect, it, vi } from "vitest";

const restart = async () => {
  vi.resetModules();
  return (await import("../stores/onboarding")).onboardingStore;
};

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

it("persists a page independently of dismissal and recovers from an unknown page", async () => {
  const storage = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  const first = await restart();
  expect(first.pending()).toBe(true);
  first.bookmark("sidechain");
  const interrupted = await restart();
  expect(interrupted.pending()).toBe(true);
  expect(interrupted.page()).toBe("sidechain");
  interrupted.complete();
  const returning = await restart();
  expect(returning.pending()).toBe(false);
  returning.reopen();
  expect(returning.pending()).toBe(true);
  expect(returning.page()).toBe("sidechain");
  expect((await restart()).pending()).toBe(false);
  storage.set("opencompose.onboarding.page.v1", "obsolete");
  expect((await restart()).page()).toBe("welcome");
});

it("allows manual reentry when storage is blocked", async () => {
  const fail = () => { throw new Error(); };
  vi.stubGlobal("localStorage", { getItem: fail, setItem: fail, removeItem: fail });
  const guide = await restart();
  expect(guide.pending()).toBe(false);
  guide.reopen();
  guide.bookmark("move");
  guide.complete();
  guide.reopen();
  expect(guide.page()).toBe("move");
  expect(guide.pending()).toBe(true);
});
