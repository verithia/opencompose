/** Completion controls automatic startup. Help can resume any page independently. */
import { createSignal } from "solid-js";
import type { I18nKey } from "./i18n";

const STORAGE_KEY = "opencompose.onboarding.v1";
const BOOKMARK_KEY = "opencompose.onboarding.page.v1";

export const guideSections = [
  { label: "guide.compose", pages: ["welcome", "preset", "clip", "move"] },
  { label: "panel.mixer", pages: ["mix", "sidechain"] },
  { label: "onboarding.scan.sounds", pages: ["scan", "picks"] },
  { label: "panel.ai", pages: ["ai", "ask"] },
  { label: "guide.terminal", pages: ["start", "attach"] },
] as const satisfies readonly { label: I18nKey; pages: readonly string[] }[];

export type GuidePage = (typeof guideSections)[number]["pages"][number];
export const guidePages: readonly GuidePage[] = guideSections.flatMap(section => [...section.pages]);

function readPending(): boolean {
  try {
    return window.localStorage.getItem(STORAGE_KEY) === null;
  } catch {
    return false;
  }
}

function readPage(): GuidePage {
  try {
    const saved = window.localStorage.getItem(BOOKMARK_KEY);
    return guidePages.find(page => page === saved) ?? "welcome";
  } catch {
    return "welcome";
  }
}

const [pending, setPending] = createSignal(readPending());
const [page, setPage] = createSignal(readPage());

function bookmark(next: GuidePage) {
  setPage(next);
  try {
    window.localStorage.setItem(BOOKMARK_KEY, next);
  } catch {
    // Keep the in-memory bookmark when local storage is unavailable.
  }
}

function complete() {
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify({ completed_at: new Date().toISOString() }));
  } catch {}
  setPending(false);
}

function reset() {
  try {
    window.localStorage.removeItem(STORAGE_KEY);
    window.localStorage.removeItem(BOOKMARK_KEY);
  } catch {}
  setPage("welcome");
  setPending(true);
}

export const onboardingStore = {
  pending, complete, reset, storageKey: STORAGE_KEY, page, bookmark,
  reopen: () => setPending(true),
  defer: () => setPending(false),
};
