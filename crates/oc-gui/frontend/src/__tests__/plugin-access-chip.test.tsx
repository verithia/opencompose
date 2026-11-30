/**
 * The status-bar notice for plugin folders macOS keeps closed: it names the
 * location, reads again when the user answers, and opens the Folders page.
 */
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { PluginAccessChip } from "../components/PluginAccessChip";
import { i18n } from "../stores/i18n";
import type { BlockedFolder } from "../stores/api";
import { preferencesUi } from "../stores/preferencesUi";
import { invokeMock, listenMock } from "./setup";

let blocked: BlockedFolder[] = [];
/** The store listens once per session, so its handlers outlive one test. */
const handlers = new Map<string, () => void>();

beforeEach(() => {
  i18n.setLocale("en");
  blocked = [];
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (command: string) => {
    if (command === "blocked_plugin_folders") return blocked;
    throw new Error(`unexpected command ${command}`);
  });
  listenMock.mockImplementation(async (name: string, handler: () => void) => {
    handlers.set(name, handler);
    return () => {};
  });
});

afterEach(() => {
  cleanup();
  preferencesUi.close();
});

describe("PluginAccessChip", () => {
  it("names the location, opens the Folders page, and leaves once the user allows it", async () => {
    blocked = [{ path: "/Users/me/Documents/VST3", access: { state: "asking", area: "documents" } }];
    render(() => <PluginAccessChip />);
    const chip = await screen.findByRole("button", { name: "Plugins in Documents need access" });
    expect(chip.title).toContain("System Settings › Privacy & Security › Files and Folders");

    fireEvent.click(chip);
    expect(preferencesUi.open()).toBe(true);
    expect(preferencesUi.page()).toBe("folders");

    blocked = [];
    await waitFor(() => expect(handlers.has("folder_access_changed")).toBe(true));
    handlers.get("folder_access_changed")!();
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Plugins in Documents need access" })).toBeNull());
  });

  it("says several folders when they lie in different places", async () => {
    blocked = [
      { path: "/Users/me/Desktop/CLAP", access: { state: "refused", area: "desktop" } },
      { path: "/Volumes/Studio/VST3", access: { state: "asking", area: "volume" } },
    ];
    render(() => <PluginAccessChip />);
    expect(await screen.findByRole("button", { name: "Some plugin folders need access" })).toBeInTheDocument();
  });
});
