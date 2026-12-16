/**
 * First-run splash and guide: the scan page with its progress and results,
 * the suggestions shown only when little is found, the AI handoff, and the
 * once-per-machine marker.
 */
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import * as textExport from "../ai/export";
import { DEFAULT_PROVIDERS, aiConfig, loadConfig } from "../ai/config";
import { Onboarding, SetupInstallNotice, Splash } from "../components/Onboarding";
import { Show } from "solid-js";
import { guideInstall } from "../stores/onboardingInstall";
import { resetAllBindings, setBinding } from "../stores/keymap";
import { i18n } from "../stores/i18n";
import { guidePages, onboardingStore, type GuidePage } from "../stores/onboarding";
import { preferencesUi } from "../stores/preferencesUi";
import { pluginStore } from "../stores/pluginStore";
import { localScan } from "../stores/localScan";
import { networkStore } from "../stores/network";
import { soundPacks } from "../stores/soundPacks";
import type {
  FolderOrigin,
  PluginCatalog,
  PluginCatalogEntry,
  SoundPackListing,
  SoundfontListing,
  LocalContentSummary,
  LocalScanProgress,
  SoundfontItem,
  SoundfontProgress,
  SoundPackItem,
  SoundPackProgress,
} from "../stores/api";
import { aiConfigWire, invokeMock, listenMock, openDialogMock } from "./setup";

const ENTRY = {
  id: "surge-synth-team.surge-xt",
  name: "Surge XT",
  vendor: "Surge Synth Team",
  version: "1.3.4",
  description: "A free hybrid synthesizer with a large modulation matrix.",
  license: "GPL-3.0",
  tags: ["synth", "open-source"],
  installs: [
    {
      kind: "direct",
      platform: "macos-aarch64",
      format: "vst3",
      url: "https://example.test/surge.zip",
      bytes: 120_000_000,
    },
  ],
  installable: true,
  installed: false,
} satisfies PluginCatalogEntry;

const item = (name: string, format: string, detail = "", readable = true) => ({
  name,
  detail,
  format,
  path: `/plugins/${name}.${format}`,
  readable,
});

function pack(
  id: string,
  name: string,
  content: SoundPackItem["content"],
  overrides: Partial<SoundPackItem> = {},
): SoundPackItem {
  return {
    id,
    name,
    publisher: "FreePats",
    homepage: "https://example.test/publisher",
    version: "1.0.0",
    description: "A free starter pack.",
    content,
    archive: "zip",
    bytes: 32_319_396,
    unpacked_bytes: 120_000_000,
    license: { name: "CC0-1.0", url: "https://example.test/license", text: "" },
    installed: false,
    installed_version: null,
    path: null,
    source: "index",
    ...overrides,
  };
}

const GENERAL_USER = pack("christian-collins.generaluser-gs", "GeneralUser GS", "soundfont", {
  publisher: "S. Christian Collins",
  archive: "file",
  bytes: 32_319_396,
  unpacked_bytes: 32_319_396,
  license: { name: "GeneralUser GS License v2.0", url: "https://example.test/generaluser", text: "" },
});

const MULDJORD = pack("freepats.muldjordkit-sf2", "MuldjordKit", "soundfont", {
  archive: "7z",
  bytes: 54_877_940,
  unpacked_bytes: 69_000_000,
  license: { name: "CC-BY-4.0", url: "https://example.test/cc-by", text: "Drum samples by Mads Muldjord." },
});

const AKWF = pack("adventurekid.akwf", "AKWF waveforms", "samples", {
  publisher: "Adventure Kid",
  bytes: 6_007_440,
  unpacked_bytes: 6_007_440,
});

const PACKS: SoundPackItem[] = [GENERAL_USER, MULDJORD, AKWF];

const UPRIGHT: SoundfontItem = {
  id: "upright-piano",
  name: "Upright Piano",
  version: "1.0.0",
  description: "A small sampled upright piano.",
  bytes: 12 * 1024 * 1024,
  license: { name: "CC0-1.0", url: "", text: "" },
  installed: false,
  installed_version: null,
  installed_bytes: null,
  path: null,
  source: "index",
};

/** A machine with little on it: the guide suggests plugins and sounds. */
const SUMMARY: LocalContentSummary = {
  plugins: {
    total: 3,
    formats: [{ format: "vst3", count: 2 }, { format: "clap", count: 1 }],
    folders: [
      { path: "/Library/Audio/Plug-Ins/VST3", origin: "standard", exists: true, count: 2 },
      { path: "/Users/me/Library/Application Support/REAPER/UserPlugins/FX", origin: "host_settings", exists: true, count: 1 },
      { path: "/Library/Audio/Plug-Ins/LV2", origin: "standard", exists: false, count: 0 },
    ],
    items: [item("Broken", "vst3", "", false), item("Echo", "clap", "Acme"), item("Synth", "vst3", "Acme")],
    truncated: false,
  },
  instruments: {
    total: 1,
    formats: [{ format: "sf2", count: 1 }],
    folders: [{ path: "/Users/me/Music/SoundFonts", origin: "standard", exists: true, count: 1 }],
    items: [{ name: "Piano", detail: "/Users/me/Music/SoundFonts", format: "sf2", path: "/Users/me/Music/SoundFonts/Piano.sf2", readable: true }],
    truncated: false,
  },
  samples: {
    total: 12,
    formats: [],
    folders: [{ path: "/Users/me/Music/SoundFonts", origin: "standard", exists: true, count: 12 }],
    items: [],
    truncated: false,
  },
  scanning: false,
};

/** A well-stocked machine: no suggestion page. */
const PLENTY: LocalContentSummary = {
  ...SUMMARY,
  plugins: {
    ...SUMMARY.plugins,
    total: 40,
    items: Array.from({ length: 40 }, (_, index) => item(`Plugin ${index}`, "vst3", "Acme")),
  },
  instruments: { ...SUMMARY.instruments, total: 20 },
  samples: { ...SUMMARY.samples, total: 5_000 },
};

let installed = false;
let summary: LocalContentSummary = SUMMARY;

function jump(value: GuidePage) {
  fireEvent.change(screen.getByRole("combobox", { name: i18n.t("guide.jump") }), { target: { value } });
}

function startScan() {
  jump("scan");
  fireEvent.click(screen.getByRole("button", { name: i18n.t("guide.scanNow") }));
}

async function openPicksStep() {
  startScan();
  await screen.findByText("Found on this computer");
  fireEvent.click(screen.getByRole("button", { name: "Continue" }));
  await screen.findByText("Recommended");
  fireEvent.click(screen.getByRole("button", { name: "Load catalog" }));
}

beforeEach(() => {
  installed = false;
  summary = SUMMARY;
  localScan.reset();
  networkStore.reset();
  onboardingStore.reset();
  guideInstall.reset();
  i18n.setLocale("en");
  preferencesUi.close();
  pluginStore.reset();
  soundPacks.reset();
  invokeMock.mockImplementation(async (command: string, args?: unknown) => {
    if (command === "plugin_catalog") {
      return {
        platform: "macos-aarch64",
        entries: [{ ...ENTRY, installed }],
        installed: installed ? [{ name: "Surge XT", format: "vst3", path: "/plugins/Surge XT.vst3" }] : [],
        source: "cache",
      } satisfies PluginCatalog;
    }
    if (command === "plugin_index_status") return null;
    if (command === "local_content_scan" || command === "local_content_summary") return summary;
    if (command === "soundfonts_list") return { dir: "", items: [] } satisfies SoundfontListing;
    if (command === "sound_packs_list") return { dir: "/sounds", items: PACKS } satisfies SoundPackListing;
    if (command === "sound_pack_install") {
      const id = (args as { id: string }).id;
      return { id, name: id, version: "1.0.0", path: `/sounds/${id}`, bytes: 1, unpacked_bytes: 2, files: 1 };
    }
    if (command === "sound_pack_cancel") return undefined;
    if (command === "open_url") return undefined;
    if (command === "plugin_store_install") {
      installed = true;
      return { status: "installed", path: "/plugins/Surge XT.vst3", message: "Installed" };
    }
    return undefined;
  });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  resetAllBindings();
  i18n.setLocale("en");
  vi.restoreAllMocks();
  invokeMock.mockReset();
  listenMock.mockImplementation(async () => () => {});
  preferencesUi.close();
  pluginStore.reset();
  localScan.reset();
  networkStore.reset();
  soundPacks.reset();
});

describe("first-run onboarding", () => {
  it.each(i18n.locales)("browses all pages in %s without scanning, downloading or editing", locale => {
    i18n.setLocale(locale);
    const scan = vi.spyOn(localScan, "start");
    invokeMock.mockClear();
    const view = render(() => <Onboarding onDone={() => {}} />);
    for (const page of guidePages) {
      jump(page);
      expect(onboardingStore.page()).toBe(page);
      expect(screen.getByRole("dialog")).toHaveAccessibleName(screen.getByRole("heading", { level: 1 }).textContent!);
      expect(view.container.textContent).not.toMatch(/\{\w+\}/);
    }
    expect(scan).not.toHaveBeenCalled();
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("uses complete projects verified by the documentation snippet checks in both books", () => {
    const view = render(() => <Onboarding onDone={() => {}} />);
    for (const page of ["clip", "mix", "sidechain"] as const) {
      jump(page);
      const source = view.container.querySelector(".guide-example code")!.textContent;
      for (const book of ["docs", "docs-zh/src"]) {
        const chapter = page === "clip" ? "first-run" : "mixer-routing";
        const text = readFileSync(`../../../${book}/${chapter}.md`, "utf8");
        expect(text).toContain("```ocp\n" + source + "\n```");
      }
    }
  });

  it("shows read-only startup and binds every attach and detach to the selected project", () => {
    const view = render(() => <Onboarding onDone={() => {}} />);
    const commands = () => [...view.container.querySelectorAll(".guide-example code")]
      .flatMap(element => element.textContent!.split("\n"));
    const binding = 'ocp session --host "$host" --session "$conversation" --workspace "$work" --project "$project"';
    jump("start");
    expect(commands()).toEqual([
      'ocp session start --workspace "$work" --project "$work/song.ocp" --title Sketch --clips',
      binding + " status", binding + " shutdown",
    ]);
    jump("attach");
    expect(commands()).toEqual(["ocp session discover", binding + " attach", binding + " detach"]);
    expect(view.container).toHaveTextContent("OPENCOMPOSE_SESSION_ATTACH=1");
    expect(view.container).toHaveTextContent("+ (New conversation) to start one without a provider");
  });

  it("reflects a changed key binding while the guide is open", () => {
    render(() => <Onboarding onDone={() => {}} />);
    expect(screen.getByText("C")).toBeVisible();
    expect(setBinding("view.toggleClips", { key: "u", shift: true, mod: true, alt: true }).ok).toBe(true);
    expect(screen.queryByText("C")).toBeNull();
    expect(screen.getByText(/Shift.*U$/)).toBeVisible();
  });

  it("copies only on request and keeps an example selectable if copying fails", async () => {
    const writeText = vi.spyOn(textExport, "copyToClipboard").mockRejectedValueOnce(new Error()).mockResolvedValue(undefined);
    const view = render(() => <Onboarding onDone={() => {}} />);
    jump("clip");
    const copy = screen.getByRole("button", { name: "Copy example" });
    expect(writeText).not.toHaveBeenCalled();
    fireEvent.click(copy);
    expect(await screen.findByRole("alert")).toHaveTextContent(i18n.t("guide.copyFailed"));
    const code = view.container.querySelector(".selectable code")!.textContent;
    expect(code).toContain("clip: line [2:1 - 3:1], name: reply");
    fireEvent.click(copy);
    await screen.findByText("Copied");
    expect(writeText).toHaveBeenLastCalledWith(code + "\n");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("reports an unavailable folder picker and allows another try", async () => {
    openDialogMock.mockRejectedValueOnce(new Error("unavailable")).mockResolvedValueOnce(null);
    render(() => <Onboarding onDone={() => {}} />);
    jump("scan");
    const add = screen.getByRole("button", { name: "Add sound folder…" });
    fireEvent.click(add);
    expect(await screen.findByRole("alert")).toHaveTextContent("unavailable");
    fireEvent.click(add);
    await waitFor(() => expect(add).toBeEnabled());
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("follows an existing job without restarting it or polling the catalog", async () => {
    let finish!: (value: LocalContentSummary) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "local_content_scan") return new Promise(resolve => { finish = resolve; });
      return original(command, ...args);
    });
    const run = localScan.start();
    const start = vi.spyOn(localScan, "start");
    render(() => <Onboarding onDone={() => {}} />);
    jump("scan");
    await waitFor(() => expect(finish).toBeDefined());
    expect(screen.getAllByRole("progressbar")).toHaveLength(2);
    jump("picks");
    expect(start).not.toHaveBeenCalled();
    finish(PLENTY);
    await run;
    expect(screen.getByRole("combobox")).toHaveValue("picks");
    expect(invokeMock.mock.calls.filter(([command]) => command === "local_content_scan")).toHaveLength(1);
    expect(invokeMock).not.toHaveBeenCalledWith("plugin_catalog");
  });

  it("marks provisional counts and joins the current inventory pass only on request", async () => {
    localScan.update({ ...SUMMARY, scanning: true });
    invokeMock.mockClear();
    render(() => <Onboarding onDone={() => {}} />);
    jump("scan");
    expect(screen.queryByText("Found on this computer")).toBeNull();
    expect(screen.getByText(/plugin inventory was still updating/)).toBeVisible();
    const update = screen.getByRole("button", { name: "Update counts" });
    expect(invokeMock).not.toHaveBeenCalled();
    fireEvent.click(update);
    expect(update).toBeDisabled();
    fireEvent.click(update);
    await screen.findByText("Found on this computer");
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "local_content_scan"))
      .toEqual([["local_content_scan", { rescan: false }]]);
    expect(screen.queryByText(/plugin inventory was still updating/)).toBeNull();
    expect(screen.getByRole("button", { name: "Scan again" })).toBeEnabled();
  });

  it("keeps the chosen page when a scan changes the available suggestions", () => {
    render(() => <Onboarding onDone={() => {}} />);
    jump("ask");
    localScan.update(PLENTY);
    expect(screen.getByRole("status")).toHaveTextContent("Step 9 of 11");
    expect(screen.getByRole("combobox")).toHaveValue("ask");
    localScan.update(SUMMARY);
    jump("picks");
    localScan.update(PLENTY);
    expect(screen.getByRole("combobox")).toHaveValue("picks");
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByRole("heading", { level: 1 })).toHaveFocus();
    expect(screen.getByRole("combobox")).toHaveValue("scan");
  });

  it("keeps Retry focused through two failed attempts and waits for a connection test", async () => {
    const original = invokeMock.getMockImplementation()!;
    let attempts = 0;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog") return { platform: "linux-x86_64", entries: [], installed: [], source: "none" };
      if (command === "plugin_index_refresh") {
        attempts++;
        throw { stage: "network", message: "offline" };
      }
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    await screen.findByRole("alert");
    const retry = screen.getByRole("button", { name: "Try again" });
    retry.focus();
    for (let i = 2; i <= 3; i++) {
      fireEvent.click(retry);
      expect(retry).toHaveAttribute("aria-disabled", "true");
      fireEvent.click(retry);
      await screen.findByRole("alert");
      expect(attempts).toBe(i);
      expect(retry).toHaveFocus();
      expect(retry).toHaveAttribute("aria-disabled", "false");
    }
    expect(invokeMock).not.toHaveBeenCalledWith("network_diagnose");
  });

  it.each([true, false])("recovers focus from a failed proxy retry only if the user stayed (%s)", async stayed => {
    const original = invokeMock.getMockImplementation()!;
    let fail!: () => void;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog") return { platform: "linux-x86_64", entries: [], installed: [], source: "none" };
      if (command === "plugin_index_refresh") {
        if ((args[0] as { force: boolean }).force) {
          return new Promise((_, reject) => { fail = () => reject({ stage: "network", message: "still offline" }); });
        }
        throw { stage: "network", message: "offline" };
      }
      if (command === "network_diagnose") return {
        current: { kind: "system", ok: false, url: null, ms: 5, error: "offline" },
        routes: [{ kind: "proxy", ok: true, url: "http://127.0.0.1:7897", ms: 2, error: null }],
      };
      if (command === "network_save") return (args[0] as { settings: unknown }).settings;
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    fireEvent.click(await screen.findByRole("button", { name: "Find a proxy" }));
    const proxy = await screen.findByRole("button", { name: "Use this proxy" });
    proxy.focus();
    fireEvent.click(proxy);
    await waitFor(() => expect(fail).toBeDefined());
    const skip = screen.getByRole("button", { name: "Skip setup" });
    if (!stayed) skip.focus();
    fail();
    expect(await screen.findByRole("alert")).toHaveTextContent("still offline");
    expect(stayed ? screen.getByRole("button", { name: "Try again" }) : skip).toHaveFocus();
  });

  it("keeps focus on the catalog action through a late instrument list failure", async () => {
    const original = invokeMock.getMockImplementation()!;
    let fail!: () => void;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "soundfonts_list") {
        return new Promise((_, reject) => { fail = () => reject(new Error("instrument list unavailable")); });
      }
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    jump("picks");
    const action = screen.getByRole("button", { name: "Load catalog" });
    action.focus();
    fireEvent.click(action);
    await screen.findByText(GENERAL_USER.name);
    fail();
    expect(await screen.findByRole("alert")).toHaveTextContent("instrument list unavailable");
    expect(screen.getByRole("button", { name: "Try again" })).toHaveFocus();
  });

  it.each(["soundfonts_list", "sound_packs_list"])("retries only the failed %s and retains the other downloads", async failed => {
    const original = invokeMock.getMockImplementation()!;
    let attempts = 0;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === failed && attempts++ === 0) throw new Error("list unavailable");
      if (command === "soundfonts_list") return { dir: "", items: [UPRIGHT] };
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    expect(await screen.findByRole("alert")).toHaveTextContent("list unavailable");
    const visible = failed === "soundfonts_list" ? GENERAL_USER.name : UPRIGHT.name;
    expect(await screen.findByText(visible)).toBeVisible();
    expect(screen.getByText(ENTRY.name)).toBeVisible();
    invokeMock.mockClear();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(screen.getByText(visible)).toBeVisible();
    await screen.findByText(failed === "soundfonts_list" ? UPRIGHT.name : GENERAL_USER.name);
    expect(invokeMock.mock.calls.map(([command]) => command)).toEqual([failed]);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });

  it("leaves a running install cancellable after Skip and shows the outcome", async () => {
    const original = invokeMock.getMockImplementation()!;
    let reject!: (error: string) => void;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_store_install") return new Promise((_, fail) => { reject = fail; });
      if (command === "install_cancel") reject("cancelled");
      return original(command, ...args);
    });
    render(() => <Show when={onboardingStore.pending()} fallback={<SetupInstallNotice />}>
      <Onboarding onDone={onboardingStore.complete} />
    </Show>);
    await openPicksStep();
    const card = (await screen.findByText("Surge XT")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));
    fireEvent.click(screen.getByRole("button", { name: "Skip setup" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(invokeMock).toHaveBeenCalledWith("install_cancel", { id: ENTRY.id });
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Install cancelled."));
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByRole("status")).toBeNull();
  });

  for (const [name, progress, install, cancel] of [
    [UPRIGHT.name, "soundfont_progress", "soundfont_install", "install_cancel"],
    [GENERAL_USER.name, "sound_pack_install_progress", "sound_pack_install", "sound_pack_cancel"],
  ]) {
    it.each([true, false])(`cancels ${name} before progress connects (after Skip: %s)`, async skip => {
      const stop = vi.fn();
      let connect!: () => void;
      const original = invokeMock.getMockImplementation()!;
      invokeMock.mockImplementation(async (command: string, ...args: unknown[]) =>
        command === "soundfonts_list" ? { dir: "", items: [UPRIGHT] } : original(command, ...args));
      listenMock.mockImplementation(async (event: string) => event === progress
        ? new Promise<() => void>(resolve => { connect = () => resolve(stop); })
        : () => {});
      render(() => <Show when={onboardingStore.pending()} fallback={<SetupInstallNotice />}>
        <Onboarding onDone={onboardingStore.complete} />
      </Show>);
      await openPicksStep();
      const card = (await screen.findByText(name)).closest("article")!;
      invokeMock.mockClear();
      fireEvent.click(within(card).getByRole("button", { name: "Install" }));
      expect(connect).toBeDefined();
      if (skip) fireEvent.click(screen.getByRole("button", { name: "Skip setup" }));
      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
      await waitFor(() => expect(guideInstall.locked()).toBe(false));
      connect();
      await waitFor(() => expect(stop).toHaveBeenCalledTimes(1));
      const commands = invokeMock.mock.calls.map(([command]) => command);
      expect(commands).not.toContain(install);
      expect(commands).not.toContain(cancel);
      expect(commands).not.toContain("local_content_scan");
      if (skip) {
        expect(screen.getByRole("status")).toHaveTextContent("Install cancelled.");
      } else {
        expect(within(card).getByText("Install cancelled.")).toBeInTheDocument();
        expect(within(card).getByRole("button", { name: "Install" })).toBeEnabled();
      }
    });
  }

  it("reopens a running soundfont install and retains cancellation failures after Skip", async () => {
    let reject!: (cause: Error) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "soundfonts_list") return { dir: "", items: [UPRIGHT] };
      if (command === "soundfont_install") return new Promise((_, fail) => { reject = fail; });
      if (command === "install_cancel") throw new Error("unavailable");
      return original(command, ...args);
    });
    render(() => <Show when={onboardingStore.pending()} fallback={<SetupInstallNotice />}>
      <Onboarding onDone={onboardingStore.complete} />
    </Show>);
    await openPicksStep();
    const card = (await screen.findByText(UPRIGHT.name)).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));
    await waitFor(() => expect(reject).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: "Skip setup" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("unavailable");
    onboardingStore.reopen();
    expect(screen.getByRole("combobox")).toHaveValue("picks");
    expect(screen.getByRole("alert")).toHaveTextContent("unavailable");
    expect(screen.getByRole("button", { name: "Cancel" })).toBeEnabled();
    expect(invokeMock.mock.calls.filter(([command]) => command === "soundfont_install")).toHaveLength(1);
    reject(new Error("offline"));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("offline"));
  });

  it("identifies the app on launch without announcing decorative graphics as progress", () => {
    render(() => <Splash />);
    const splash = screen.getByRole("status", { name: "Starting OpenCompose" });
    expect(within(splash).getByRole("img")).toHaveAccessibleName("OpenCompose");
    expect(within(splash).queryByRole("progressbar")).toBeNull();
  });

  it("starts a scan on request and reports progress for plugins, then sounds", async () => {
    let emit!: (payload: LocalScanProgress) => void;
    listenMock.mockImplementation(async (event: string, handler: (event: { payload: LocalScanProgress }) => void) => {
      if (event === "local_content_scan_progress") {
        emit = (payload) => handler({ payload });
      }
      return () => {};
    });
    let finish!: (value: LocalContentSummary) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, ...args: unknown[]) =>
      command === "local_content_scan" ? new Promise((resolve) => { finish = resolve; }) : original(command, ...args));

    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    expect(screen.getByText("Looking for plugins and sounds")).toBeInTheDocument();
    expect(screen.getByText("Step 7 of 12")).toBeInTheDocument();
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("local_content_scan", { rescan: false }));
    await waitFor(() => expect(emit).toBeDefined());

    emit({ phase: "plugins", done: 3, total: 12, current: "Kontakt.vst3" });
    const plugins = screen.getByRole("progressbar", { name: "Plugins" });
    await waitFor(() => expect(plugins).toHaveAttribute("aria-valuenow", "25"));
    expect(screen.getByText("Reading Kontakt.vst3 · 3 of 12")).toBeInTheDocument();
    expect(screen.getByText("Starts after plugins")).toBeInTheDocument();

    emit({ phase: "sounds", done: 1, total: 4, current: "/Users/me/Music/SoundFonts" });
    await screen.findByText("Searching /Users/me/Music/SoundFonts · 2 of 4");
    expect(screen.getByRole("progressbar", { name: "Sounds" })).toHaveAttribute("aria-valuenow", "25");

    finish(SUMMARY);
    expect(await screen.findByText("Found on this computer")).toBeInTheDocument();
    // The finished scan gives way to its result.
    expect(screen.queryByRole("progressbar")).toBeNull();
    expect(screen.getByText("Plugins (3)")).toBeInTheDocument();
  });

  it("shows counts and folded lists of what was found", async () => {
    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    await screen.findByText("Found on this computer");

    expect(screen.getByText("VST3 2 · CLAP 1")).toBeInTheDocument();
    expect(screen.getByText("SF2 1")).toBeInTheDocument();
    const pluginList = screen.getByText("Plugins (3)").closest("details")!;
    expect(pluginList).not.toHaveAttribute("open");
    expect(within(pluginList).getByText("Synth")).toBeInTheDocument();
    const broken = within(pluginList).getByText("Broken").closest("li")!;
    expect(broken).toHaveClass("unreadable");
    expect(within(broken).getByText("Could not be read")).toBeInTheDocument();
    expect(screen.getByText("Instruments (1)").closest("details")).toBeInTheDocument();

    // A standard folder that does not exist is searched but not listed.
    expect(screen.getByText("Folders searched (3)")).toBeInTheDocument();
    expect(screen.queryByText("/Library/Audio/Plug-Ins/LV2")).toBeNull();
    expect(screen.getByText("Usual locations not on this computer: 1")).toBeInTheDocument();
    expect(screen.getByText("From another app")).toBeInTheDocument();
    expect(screen.getByText("Instruments 1 · Samples 12")).toBeInTheDocument();
    expect(screen.getByText(/Add the folder where your plugins or sounds are kept/)).toBeInTheDocument();
  });

  it.each(i18n.locales)("shows a refusal once above folded results in %s and clears it after a successful retry", async locale => {
    i18n.setLocale(locale);
    const folders = [{ path: "/Music/Samples", origin: "standard" as const, exists: true, count: 0, refused: 1 }];
    const sounds = { total: 0, items: [], formats: [], folders, truncated: false };
    // Samples and instruments carry the same folder diagnostics from one walk.
    summary = { ...SUMMARY, instruments: sounds, samples: sounds };
    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    const message = await screen.findByText(i18n.t("folders.details.refusedOne"));
    expect(message.closest("details")).toBeNull();
    const warning = message.closest('[role="status"]')!;
    expect(warning).toHaveTextContent("/Music/Samples");
    expect(warning).toHaveTextContent(i18n.t("guide.scan.partial"));
    expect(warning).not.toHaveTextContent("macOS");
    expect(screen.queryByText(i18n.t("onboarding.local.folders", { count: "3" }))).toBeNull();
    summary = SUMMARY;
    fireEvent.click(screen.getByRole("button", { name: i18n.t("onboarding.scan.again") }));
    await waitFor(() => expect(warning).not.toBeInTheDocument());
    expect(screen.getByText(i18n.t("onboarding.local.folders", { count: "3" }))).toBeInTheDocument();
  });

  it("distinguishes guarded refusals from timeouts and a missing user folder", () => {
    const folders = [
      { path: "/Documents/Sounds", origin: "standard" as const, exists: true, count: 2,
        refused: 2, refused_area: "documents" as const, unreadable: 1 },
      { path: "/Media/Offline", origin: "user" as const, exists: false, count: 0 },
    ];
    localScan.update({
      ...SUMMARY,
      instruments: { ...SUMMARY.instruments, folders },
      samples: { ...SUMMARY.samples, folders },
    });
    render(() => <Onboarding onDone={() => {}} />);
    jump("scan");
    const message = screen.getByText(/macOS denied access to 2 folders/);
    expect(message.closest("li")).toHaveTextContent("/Documents/Sounds");
    expect(message.closest("li")).toHaveTextContent("One folder did not answer in time");
    expect(screen.getByText("/Media/Offline").closest("li")).toHaveTextContent("Not found");
    expect(invokeMock).not.toHaveBeenCalledWith("open_folder_privacy_settings");
  });

  it("labels the folder OpenCompose installed and ignores an unknown origin", async () => {
    summary = {
      ...SUMMARY,
      instruments: {
        ...SUMMARY.instruments,
        folders: [
          ...SUMMARY.instruments.folders,
          {
            path: "/Users/me/Library/Application Support/OpenCompose/Sounds",
            origin: "managed",
            exists: true,
            count: 2,
          },
          { path: "/future/place", origin: "future" as FolderOrigin, exists: true, count: 1 },
        ],
      },
    };
    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    await screen.findByText("Found on this computer");

    expect(screen.getByText("Installed by OpenCompose")).toBeInTheDocument();
    expect(screen.getByText("/future/place")).toBeInTheDocument();
  });

  it("adds a plugin folder the user picks, then scans again", async () => {
    openDialogMock.mockResolvedValueOnce("/Volumes/Studio/Plugins");
    const added: LocalContentSummary = {
      ...SUMMARY,
      plugins: {
        ...SUMMARY.plugins,
        total: 5,
        formats: [...SUMMARY.plugins.formats, { format: "lv2", count: 2 }],
        folders: [
          ...SUMMARY.plugins.folders,
          { path: "/Volumes/Studio/Plugins", origin: "user", exists: true, count: 2 },
        ],
      },
    };
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_folder_add") {
        summary = added;
        return added;
      }
      if (command === "plugin_folder_remove") {
        summary = SUMMARY;
        return SUMMARY;
      }
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    await screen.findByText("Found on this computer");

    fireEvent.click(screen.getByRole("button", { name: "Add plugin folder…" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("plugin_folder_add", { path: "/Volumes/Studio/Plugins" }),
    );
    expect(await screen.findByText("VST3 2 · CLAP 1 · LV2 2")).toBeInTheDocument();
    await waitFor(() =>
      expect(invokeMock.mock.calls.filter(([command]) => command === "local_content_scan")).toHaveLength(2),
    );
    expect(screen.getByText("Added")).toBeInTheDocument();

    const remove = await screen.findByRole("button", { name: "Stop searching /Volumes/Studio/Plugins" });
    await waitFor(() => expect(remove).toBeEnabled());
    fireEvent.click(remove);
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("plugin_folder_remove", { path: "/Volumes/Studio/Plugins" }),
    );
    const scan = await screen.findByRole("button", { name: "Scan this computer" });
    expect(invokeMock.mock.calls.filter(([command]) => command === "local_content_scan")).toHaveLength(2);
    expect(screen.queryByText("VST3 2 · CLAP 1 · LV2 2")).toBeNull();
    fireEvent.click(scan);
    expect(await screen.findByText("VST3 2 · CLAP 1")).toBeInTheDocument();
  });

  it("reports a sound folder the backend refuses and keeps the counts", async () => {
    openDialogMock.mockResolvedValueOnce("/Users/me/Empty");
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "sound_folder_add") {
        throw { code: "no_sounds", message: "no audio samples or instrument files found under '/Users/me/Empty'" };
      }
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    await screen.findByText("Found on this computer");

    fireEvent.click(screen.getByRole("button", { name: "Add sound folder…" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Could not add the folder: That folder has no audio samples and no SoundFont, SFZ or sampler files.",
    );
    expect(screen.getByText("SF2 1")).toBeInTheDocument();
  });

  it("does nothing when the folder picker is cancelled", async () => {
    openDialogMock.mockResolvedValueOnce(null);
    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    await screen.findByText("Found on this computer");
    fireEvent.click(screen.getByRole("button", { name: "Add plugin folder…" }));
    await waitFor(() => expect(openDialogMock).toHaveBeenCalled());
    expect(invokeMock.mock.calls.some(([command]) => command === "plugin_folder_add")).toBe(false);
  });

  it("rescans every plugin on request", async () => {
    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    await screen.findByText("Found on this computer");
    fireEvent.click(screen.getByRole("button", { name: "Scan again" }));
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("local_content_scan", { rescan: true }));
  });

  it("suggests free plugins and starter sounds when little is found", async () => {
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();

    expect(screen.getByText("Only a few plugins or sounds were found on this computer. These free ones are a good start.")).toBeInTheDocument();
    expect(await screen.findByText("Surge XT")).toBeInTheDocument();
    expect(screen.getByText("Starter sounds")).toBeInTheDocument();
    // Instruments are few (1) and samples are few (12): both kinds are offered.
    expect(await screen.findByText("GeneralUser GS")).toBeInTheDocument();
    expect(screen.getByText("AKWF waveforms")).toBeInTheDocument();
    expect(screen.getByText("52 MB, 66 MB unpacked")).toBeInTheDocument();
    expect(screen.getByText("Drum samples by Mads Muldjord.")).toBeInTheDocument();

    const card = screen.getByText("GeneralUser GS").closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Read the GeneralUser GS License v2.0 license" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("open_url", { url: "https://example.test/generaluser" }),
    );
  });

  it("shows loading, not an empty catalog, before the first answer", async () => {
    let finishCatalog!: (catalog: unknown) => void;
    let finishRefresh!: (outcome: unknown) => void;
    const original = invokeMock.getMockImplementation()!;
    const status = {
      source: "none",
      generated_at: null,
      fetched_at: null,
      stale_days: null,
      stale_warning: false,
      last_error: null,
      catalog_version: null,
      min_app_version: null,
      next_refresh_in_seconds: 0,
    };
    invokeMock.mockImplementation((command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog") {
        return new Promise((resolve) => { finishCatalog = resolve; });
      }
      if (command === "plugin_index_status") return Promise.resolve(status);
      if (command === "plugin_index_refresh") {
        return new Promise((resolve) => { finishRefresh = resolve; });
      }
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();

    expect(await screen.findByText("Reading the plugin index…")).toBeInTheDocument();
    expect(screen.queryByText(/This index has no recommendations/)).toBeNull();
    expect(
      screen.queryByText("Connect to the internet to see free plugin and sound suggestions."),
    ).toBeNull();

    finishCatalog({ platform: "macos-aarch64", entries: [], installed: [], source: "none" });
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("plugin_index_refresh", { force: false }));
    finishRefresh({ performed: false, changed: false, status });
  });

  it("fetches the index once on a fresh install and shows loading until it answers", async () => {
    let catalogDownloaded = false;
    let refreshes = 0;
    let finishRefresh!: (outcome: unknown) => void;
    const original = invokeMock.getMockImplementation()!;
    const status = (source: "none" | "cache") => ({
      source,
      generated_at: null,
      fetched_at: null,
      stale_days: null,
      stale_warning: false,
      last_error: null,
      catalog_version: null,
      min_app_version: null,
      next_refresh_in_seconds: 0,
    });
    invokeMock.mockImplementation((command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog") {
        return Promise.resolve({
          platform: "macos-aarch64",
          entries: catalogDownloaded ? [{ ...ENTRY, installed }] : [],
          installed: [],
          source: catalogDownloaded ? "cache" : "none",
        });
      }
      if (command === "plugin_index_status") return Promise.resolve(status(catalogDownloaded ? "cache" : "none"));
      if (command === "plugin_index_refresh") {
        refreshes += 1;
        return new Promise((resolve) => {
          finishRefresh = (outcome) => {
            catalogDownloaded = true;
            resolve(outcome);
          };
        });
      }
      if (command === "sound_packs_list") {
        return Promise.resolve({ dir: "/sounds", items: catalogDownloaded ? PACKS : [] });
      }
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();

    expect(await screen.findByText("Reading the plugin index…")).toBeInTheDocument();
    expect(
      screen.queryByText("Connect to the internet to see free plugin and sound suggestions."),
    ).toBeNull();
    expect(screen.queryByText(/This index has no recommendations/)).toBeNull();
    await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("plugin_index_refresh", { force: false }));
    expect(refreshes).toBe(1);

    finishRefresh({ performed: true, changed: true, status: status("cache") });
    expect(await screen.findByText("Surge XT")).toBeInTheDocument();
    expect(screen.queryByText("Reading the plugin index…")).toBeNull();
  });

  it("allows a failed local catalog read to retry during an index cooldown", async () => {
    const original = invokeMock.getMockImplementation()!;
    let failed = true;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog" && failed) throw new Error("inventory unavailable");
      if (command === "plugin_index_status") return { next_refresh_in_seconds: 299 };
      return original(command, ...args);
    });
    await pluginStore.loadStatus();
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    expect(await screen.findByRole("alert")).toHaveTextContent("inventory unavailable");
    const retry = screen.getByRole("button", { name: "Try again" });
    expect(retry).toHaveAttribute("aria-disabled", "false");
    expect(screen.queryByRole("button", { name: "Find a proxy" })).toBeNull();
    failed = false;
    fireEvent.click(retry);
    await screen.findByText(ENTRY.name);
    await screen.findByText(GENERAL_USER.name);
    expect(invokeMock.mock.calls.map(([cmd]) => cmd)).not.toContain("plugin_index_refresh");
  });

  it("retries a local listing after a successful index update without another fetch", async () => {
    const original = invokeMock.getMockImplementation()!;
    let updated = false;
    let reads = 0;
    const status = () => ({ next_refresh_in_seconds: updated ? 299 : 0 });
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog") {
        reads++;
        if (!updated) return { platform: "macos-aarch64", entries: [], installed: [], source: "none" };
        if (reads === 2) throw new Error("inventory unavailable");
      }
      if (command === "plugin_index_status") return status();
      if (command === "plugin_index_refresh") {
        updated = true;
        return { performed: true, changed: true, status: status() };
      }
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    expect(await screen.findByRole("alert")).toHaveTextContent("inventory unavailable");
    const retry = screen.getByRole("button", { name: "Try again" });
    expect(retry).toHaveAttribute("aria-disabled", "false");
    expect(screen.queryByRole("button", { name: "Find a proxy" })).toBeNull();
    fireEvent.click(retry);
    await screen.findByText(ENTRY.name);
    expect(reads).toBe(3);
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "plugin_index_refresh")).toHaveLength(1);
  });

  it("waits for the reported index cooldown after a proxy change and a policy rejection", async () => {
    vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
    const original = invokeMock.getMockImplementation()!;
    const refreshes: boolean[] = [];
    let remaining = 0;
    let available = false;
    const status = () => ({
      source: available ? "cache" : "none",
      generated_at: null, fetched_at: null, stale_days: null, stale_warning: false,
      last_error: null, catalog_version: null, min_app_version: null, next_refresh_in_seconds: remaining,
    });
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog" && !available) {
        return { platform: "macos-aarch64", entries: [], installed: [], source: "none" };
      }
      if (command === "plugin_index_status") return status();
      if (command === "plugin_index_refresh") {
        refreshes.push((args[0] as { force: boolean }).force);
        if (refreshes.length === 1) {
          remaining = 299;
          throw { stage: "network", message: "offline" };
        }
        if (refreshes.length === 2) {
          remaining = 61;
          throw { stage: "policy", message: "wait" };
        }
        available = true;
        return { performed: true, changed: true, status: status() };
      }
      if (command === "network_diagnose") return {
        current: { kind: "system", ok: false, url: null, ms: 1, error: "offline" },
        routes: [{ kind: "proxy", ok: true, url: "http://127.0.0.1:7897", ms: 2, error: null }],
      };
      if (command === "network_save") return (args[0] as { settings: unknown }).settings;
      return original(command, ...args);
    });
    const view = render(() => <Onboarding onDone={onboardingStore.complete} />);
    await openPicksStep();
    await screen.findByRole("alert");
    const retry = () => screen.getByRole("button", { name: "Try again" });
    expect(retry()).toHaveAttribute("aria-disabled", "true");
    expect(retry()).toHaveAccessibleDescription("Refresh available in 5 min");
    fireEvent.click(retry());
    fireEvent.click(screen.getByRole("button", { name: "Find a proxy" }));
    const proxy = await screen.findByRole("button", { name: "Use this proxy" });
    proxy.focus();
    fireEvent.click(proxy);
    await waitFor(() => expect(retry()).toHaveFocus());
    expect(refreshes).toEqual([false]);
    vi.advanceTimersByTime(59_000);
    expect(retry()).toHaveAccessibleDescription("Refresh available in 4 min");
    fireEvent.click(screen.getByRole("button", { name: "Skip setup" }));
    expect(onboardingStore.pending()).toBe(false);
    view.unmount();
    vi.advanceTimersByTime(239_000);
    onboardingStore.reopen();
    render(() => <Onboarding onDone={() => {}} />);
    expect(retry()).toHaveAccessibleDescription("Refresh available in 1 min");
    vi.advanceTimersByTime(1_000);
    expect(retry()).toHaveAttribute("aria-disabled", "false");
    expect(refreshes).toEqual([false]);
    fireEvent.click(retry());
    expect(await screen.findByRole("alert")).toHaveTextContent("policy");
    expect(retry()).toHaveAccessibleDescription("Refresh available in 2 min");
    fireEvent.click(retry());
    vi.advanceTimersByTime(61_000);
    expect(refreshes).toEqual([false, true]);
    remaining = 0;
    fireEvent.click(retry());
    await screen.findByText(ENTRY.name);
    expect(refreshes).toEqual([false, true, true]);
  });

  it("shows the automatic refresh error and retries on the manual path", async () => {
    let catalogDownloaded = false;
    const refreshes: boolean[] = [];
    const original = invokeMock.getMockImplementation()!;
    const status = (source: "none" | "cache") => ({
      source,
      generated_at: null,
      fetched_at: null,
      stale_days: null,
      stale_warning: false,
      last_error: null,
      catalog_version: null,
      min_app_version: null,
      next_refresh_in_seconds: 0,
    });
    const rateLimit = {
      stage: "policy",
      message: "Plugin catalog refresh is limited to once every 5 minutes; try again in 120 seconds",
    };
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog") {
        return {
          platform: "macos-aarch64",
          entries: catalogDownloaded ? [{ ...ENTRY, installed }] : [],
          installed: [],
          source: catalogDownloaded ? "cache" : "none",
        };
      }
      if (command === "plugin_index_status") return status(catalogDownloaded ? "cache" : "none");
      if (command === "plugin_index_refresh") {
        const force = (args[0] as { force?: boolean } | undefined)?.force ?? false;
        refreshes.push(force);
        if (!force) throw rateLimit;
        catalogDownloaded = true;
        return { performed: true, changed: true, status: status("cache") };
      }
      if (command === "sound_packs_list") {
        return { dir: "/sounds", items: catalogDownloaded ? PACKS : [] };
      }
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();

    expect(
      await screen.findByText("Connect to the internet to see free plugin and sound suggestions."),
    ).toBeInTheDocument();
    expect(await screen.findByText(/Catalog refresh failed:/)).toHaveTextContent("5 minutes");
    expect(screen.queryByText("Free plugins")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));

    await waitFor(() => expect(refreshes).toEqual([false, true]));
    expect(await screen.findByText("Surge XT")).toBeInTheDocument();
    expect(
      screen.queryByText("Connect to the internet to see free plugin and sound suggestions."),
    ).toBeNull();
  });

  it("offers a verified proxy after the index fetch fails and retries the index", async () => {
    let catalogDownloaded = false;
    const refreshes: boolean[] = [];
    const original = invokeMock.getMockImplementation()!;
    const status = {
      source: "none",
      generated_at: null,
      fetched_at: null,
      stale_days: null,
      stale_warning: false,
      last_error: null,
      catalog_version: null,
      min_app_version: null,
      next_refresh_in_seconds: 0,
    };
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "plugin_catalog") {
        return {
          platform: "macos-aarch64",
          entries: catalogDownloaded ? [{ ...ENTRY, installed }] : [],
          installed: [],
          source: catalogDownloaded ? "cache" : "none",
        };
      }
      if (command === "plugin_index_status") return status;
      if (command === "plugin_index_refresh") {
        const force = (args[0] as { force?: boolean } | undefined)?.force ?? false;
        refreshes.push(force);
        if (!force) throw { stage: "network", message: "tls handshake eof" };
        catalogDownloaded = true;
        return { performed: true, changed: true, status: { ...status, source: "cache" } };
      }
      if (command === "network_diagnose") {
        return {
          current: { kind: "system", url: null, ok: false, ms: 5, error: "tls handshake eof" },
          routes: [
            { kind: "proxy", url: "http://127.0.0.1:7897", ok: true, ms: 30, error: null },
            { kind: "direct", url: null, ok: false, ms: 2000, error: "timeout" },
          ],
        };
      }
      if (command === "network_save") {
        return (args[0] as { settings: unknown }).settings;
      }
      if (command === "sound_packs_list") {
        return { dir: "/sounds", items: catalogDownloaded ? PACKS : [] };
      }
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();

    fireEvent.click(await screen.findByRole("button", { name: "Find a proxy" }));
    expect(
      await screen.findByText("Proxy http://127.0.0.1:7897 works."),
    ).toBeInTheDocument();
    expect(invokeMock).toHaveBeenCalledWith("network_diagnose");
    expect(screen.getByRole("button", { name: "Use this proxy" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Use this proxy" }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("network_save", {
        settings: { proxyMode: "manual", proxyUrl: "http://127.0.0.1:7897" },
      }),
    );
    await waitFor(() => expect(refreshes).toEqual([false, true]));
    expect(await screen.findByText("Surge XT")).toBeInTheDocument();
  });

  it("installs a starter sound pack with one click and scans again", async () => {
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = (await screen.findByText("GeneralUser GS")).closest("article")!;

    fireEvent.click(within(card).getByRole("button", { name: "Install" }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("sound_pack_install", {
        id: "christian-collins.generaluser-gs",
      }),
    );
    expect(await within(card).findByText("Installed")).toBeInTheDocument();
    await waitFor(() =>
      expect(invokeMock.mock.calls.filter(([command]) => command === "local_content_scan").length).toBeGreaterThanOrEqual(2),
    );
  });

  it("shows download, verify and unpack progress while a starter pack installs", async () => {
    let emit!: (progress: SoundPackProgress) => void;
    listenMock.mockImplementation(async (event: string, handler: (payload: { payload: SoundPackProgress }) => void) => {
      if (event === "sound_pack_install_progress") {
        emit = (progress) => handler({ payload: progress });
      }
      return () => {};
    });
    let finish!: (value: unknown) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, ...args: unknown[]) =>
      command === "sound_pack_install"
        ? new Promise((resolve) => { finish = resolve; })
        : original(command, ...args));

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = (await screen.findByText("GeneralUser GS")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));

    const bar = await within(card).findByRole("progressbar");
    await waitFor(() => expect(emit).toBeDefined());
    emit({
      id: "christian-collins.generaluser-gs",
      phase: "download",
      done: 25,
      total: 100,
    });
    await waitFor(() => expect(bar).toHaveAttribute("aria-valuenow", "25"));
    expect(within(card).getByText("Downloading…")).toBeInTheDocument();

    emit({
      id: "christian-collins.generaluser-gs",
      phase: "verify",
      done: 100,
      total: 100,
    });
    await waitFor(() => expect(bar).toHaveAttribute("aria-valuenow", "100"));
    expect(within(card).getByText("Verifying…")).toBeInTheDocument();

    emit({
      id: "christian-collins.generaluser-gs",
      phase: "extract",
      done: 0,
      total: 0,
    });
    await waitFor(() => expect(within(card).getByText("Unpacking…")).toBeInTheDocument());
    expect(bar).not.toHaveAttribute("aria-valuenow");

    finish({ id: "christian-collins.generaluser-gs", name: "GeneralUser GS", version: "1.0.0", path: "/sounds/generaluser", bytes: 1, unpacked_bytes: 2, files: 1 });
    expect(await within(card).findByText("Installed")).toBeInTheDocument();
  });

  it("reports a failed starter install and offers it again", async () => {
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "sound_pack_install") throw "Download failed";
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = (await screen.findByText("GeneralUser GS")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));

    expect(await within(card).findByRole("alert")).toHaveTextContent("Install failed: Download failed");
    await waitFor(() => expect(within(card).getByRole("button", { name: "Install" })).toBeEnabled());
  });

  it("cancels a starter install and reports it", async () => {
    let rejectInstall!: (reason: string) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, ...args: unknown[]) => {
      if (command === "sound_pack_install") {
        return new Promise((_, reject) => { rejectInstall = reject; });
      }
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = (await screen.findByText("GeneralUser GS")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("sound_pack_install", {
        id: "christian-collins.generaluser-gs",
      }),
    );
    fireEvent.click(await within(card).findByRole("button", { name: "Cancel" }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("sound_pack_cancel", {
        id: "christian-collins.generaluser-gs",
      }),
    );
    rejectInstall("cancelled");
    expect(await within(card).findByText("Install cancelled.")).toBeInTheDocument();
    await waitFor(() => expect(within(card).getByRole("button", { name: "Install" })).toBeEnabled());
  });

  it("keeps the add-folder action available when the starter list fails", async () => {
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "sound_packs_list") throw "The signed catalog is unavailable";
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const section = (await screen.findByText("Starter sounds")).closest("section")!;

    expect(within(section).getByRole("button", { name: "Add sound folder…" })).toBeEnabled();
    expect(within(section).queryByRole("article")).toBeNull();
  });

  it("skips the suggestions on a well-stocked computer", async () => {
    summary = PLENTY;
    render(() => <Onboarding onDone={() => {}} />);
    startScan();
    await screen.findByText("Found on this computer");
    expect(screen.getByText("Step 7 of 11")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(screen.getByText("Model settings")).toBeInTheDocument();
  });

  it("explains score shortcuts and navigates back to the start", async () => {
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    fireEvent.click(screen.getByRole("button", { name: "Install later" }));
    expect(screen.getByText("Model settings")).toBeInTheDocument();
    expect(screen.getByText("Step 9 of 12")).toBeInTheDocument();
    jump("welcome");
    expect(screen.getByText("C")).toBeInTheDocument();
    expect(screen.getByText("P")).toBeInTheDocument();
    expect(screen.getByText("R")).toBeInTheDocument();
  });

  it("hands the model step to Preferences and finishes", async () => {
    const done = vi.fn();
    summary = PLENTY;
    render(() => <Onboarding onDone={done} />);
    jump("ai");
    expect(screen.getByText("Model settings")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Open AI settings" }));
    expect(preferencesUi.page()).toBe("ai");
    preferencesUi.close();
    jump("attach");
    fireEvent.click(screen.getByRole("button", { name: "Finish" }));
    expect(done).toHaveBeenCalledOnce();
    expect(preferencesUi.open()).toBe(false);
  });

  it("installs a recommended plugin from the catalog and reports it installed", async () => {
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();

    const card = (await screen.findByText("Surge XT")).closest("article")!;
    expect(screen.getByText("GPL-3.0")).toBeInTheDocument();
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("plugin_store_install", {
        id: "surge-synth-team.surge-xt",
        overwrite: false,
      }),
    );
    await waitFor(() => expect(screen.getByText("Installed")).toBeInTheDocument());
    await waitFor(() =>
      expect(invokeMock.mock.calls.filter(([command]) => command === "local_content_scan").length).toBeGreaterThanOrEqual(2),
    );
  });

  it("keeps navigation locked while a plugin install runs but lets Skip pass", async () => {
    let rejectInstall!: (reason: Error) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, ...args: unknown[]) => {
      if (command === "plugin_store_install") {
        return new Promise((_, reject) => { rejectInstall = reject; });
      }
      return original(command, ...args);
    });
    const done = vi.fn();
    render(() => <Onboarding onDone={done} />);
    await openPicksStep();
    const card = (await screen.findByText("Surge XT")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));
    for (const name of ["Back", "Install later"]) {
      expect(screen.getByRole("button", { name })).toBeDisabled();
      fireEvent.click(screen.getByRole("button", { name }));
    }
    fireEvent.keyDown(document, { key: "Escape" });
    expect(done).not.toHaveBeenCalled();
    expect(screen.getByText("Recommended")).toBeInTheDocument();
    const skip = screen.getByRole("button", { name: "Skip setup" });
    expect(skip).toBeEnabled();
    fireEvent.click(skip);
    expect(done).toHaveBeenCalledOnce();

    rejectInstall(new Error("Download failed"));
    await screen.findByText(/Install failed/);
    expect(screen.getByRole("button", { name: "Install later" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Back" })).toBeEnabled();
  });

  it("cancels a plugin install and reports it", async () => {
    let rejectInstall!: (reason: string) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, ...args: unknown[]) => {
      if (command === "plugin_store_install") {
        return new Promise((_, reject) => { rejectInstall = reject; });
      }
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = (await screen.findByText("Surge XT")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("plugin_store_install", {
        id: "surge-synth-team.surge-xt",
        overwrite: false,
      }),
    );
    fireEvent.click(await within(card).findByRole("button", { name: "Cancel" }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("install_cancel", { id: "surge-synth-team.surge-xt" }),
    );
    rejectInstall("surge-synth-team.surge-xt was cancelled");
    expect(await within(card).findByText("Install cancelled.")).toBeInTheDocument();
    await waitFor(() => expect(within(card).getByRole("button", { name: "Install" })).toBeEnabled());
  });

  it("lists the saved providers without testing credentials", async () => {
    // The guide lists what the user saved; the catalogue is not their list.
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) =>
      command === "load_ai_config" ? aiConfigWire([DEFAULT_PROVIDERS[0]]) : original(command, ...args));
    await loadConfig();
    const first = aiConfig.config.providers[0];
    summary = PLENTY;
    // Count only what the guide asks for, not the load that seeded the store.
    invokeMock.mockClear();
    render(() => <Onboarding onDone={() => {}} />);
    jump("ai");
    expect(screen.getByText(first.name)).toBeVisible();
    expect(screen.getByText(first.model)).toBeVisible();
    expect(invokeMock.mock.calls.some(([command]) => String(command).startsWith("ai_"))).toBe(false);
  });

  it("asks for a provider instead of listing the catalogue when none is saved", async () => {
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) =>
      command === "load_ai_config" ? aiConfigWire([]) : original(command, ...args));
    await loadConfig();
    summary = PLENTY;
    render(() => <Onboarding onDone={() => {}} />);
    jump("ai");
    expect(screen.getByText("No provider yet — add one in AI settings.")).toBeVisible();
    expect(screen.queryByRole("button", { pressed: true })).toBeNull();
  });

  it("finishes through the skip control and records the marker", async () => {
    const done = vi.fn();
    render(() => <Onboarding onDone={done} />);
    fireEvent.click(screen.getByRole("button", { name: "Skip setup" }));
    expect(done).toHaveBeenCalledOnce();
    onboardingStore.complete();
    expect(onboardingStore.pending()).toBe(false);
  });

  it.each([
    [ENTRY.name, "plugin_store_install", "plugin_catalog"],
    [UPRIGHT.name, "soundfont_install", "soundfonts_list"],
  ])("keeps %s installed when its inventory refresh fails and retries the listing alone", async (name, install, list) => {
    const original = invokeMock.getMockImplementation()!;
    let fail = false;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === install) fail = true;
      if (command === list && fail) throw new Error("inventory unavailable");
      if (command === "plugin_index_status") return { next_refresh_in_seconds: 299 };
      if (command === "soundfonts_list") return { dir: "", items: [{ ...UPRIGHT, installed }] };
      if (command === "soundfont_install") { installed = true; return { id: UPRIGHT.id }; }
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = () => within(screen.getByText(name).closest("article")!);
    await screen.findByText(name);
    fireEvent.click(card().getByRole("button", { name: "Install" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("inventory unavailable");
    expect(await card().findByText("Installed")).toBeVisible();
    expect(card().queryByRole("button", { name: "Install" })).toBeNull();
    const retry = screen.getByRole("button", { name: "Try again" });
    expect(retry).toHaveAttribute("aria-disabled", "false");
    fireEvent.click(retry);
    await waitFor(() => expect(guideInstall.indexBusy()).toBe(false));
    expect(screen.getByRole("alert")).toHaveTextContent("inventory unavailable");
    expect(card().getByText("Installed")).toBeVisible();
    fail = false;
    fireEvent.click(retry);
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    await waitFor(() => expect(guideInstall.indexBusy()).toBe(false));
    expect(card().getByText("Installed")).toBeVisible();
    expect(card().queryByRole("button", { name: "Install" })).toBeNull();
    const calls = invokeMock.mock.calls.map(([command]) => command);
    expect(calls.filter(command => command === install)).toHaveLength(1);
    expect(calls.filter(command => command === list)).toHaveLength(4);
    expect(calls).not.toContain("plugin_index_refresh");
    installed = false;
    if (list === "plugin_catalog") await pluginStore.load(true);
    else await guideInstall.loadCatalog();
    expect(card().getByRole("button", { name: "Install" })).toBeEnabled();
  });

  it("offers an index sound pack beside the starter sounds and scans again after it installs", async () => {
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "soundfonts_list") return { dir: "", items: [UPRIGHT] };
      if (command === "soundfont_install") return { id: "upright-piano" };
      return original(command, ...args);
    });
    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();

    expect(await screen.findByText("Upright Piano")).toBeInTheDocument();
    expect(screen.getByText("Sound pack")).toBeInTheDocument();
    const card = screen.getByText("Upright Piano").closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("soundfont_install", { id: "upright-piano" }),
    );
    await waitFor(() =>
      expect(invokeMock.mock.calls.filter(([command]) => command === "local_content_scan").length).toBeGreaterThanOrEqual(2),
    );
    const refreshed = within(screen.getByText(UPRIGHT.name).closest("article")!);
    expect(refreshed.getByText("Installed")).toBeVisible();
    expect(refreshed.queryByRole("button", { name: "Install" })).toBeNull();
  });

  it("shows download progress and then verification for an index sound pack", async () => {
    let emit!: (progress: SoundfontProgress) => void;
    listenMock.mockImplementation(async (event: string, handler: (payload: { payload: SoundfontProgress }) => void) => {
      if (event === "soundfont_progress") {
        emit = (progress) => handler({ payload: progress });
      }
      return () => {};
    });
    let finish!: (value: unknown) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, ...args: unknown[]) => {
      if (command === "soundfonts_list") return Promise.resolve({ dir: "", items: [UPRIGHT] });
      if (command === "soundfont_install") return new Promise((resolve) => { finish = resolve; });
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = (await screen.findByText("Upright Piano")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));

    const bar = await within(card).findByRole("progressbar");
    await waitFor(() => expect(emit).toBeDefined());
    emit({ id: "upright-piano", received: 6 * 1024 * 1024, total: 12 * 1024 * 1024 });
    await waitFor(() => expect(bar).toHaveAttribute("aria-valuenow", "50"));
    expect(within(card).getByText("Downloading…")).toBeInTheDocument();

    emit({ id: "upright-piano", received: 12 * 1024 * 1024, total: 12 * 1024 * 1024 });
    await waitFor(() => expect(within(card).getByText("Verifying…")).toBeInTheDocument());
    expect(bar).toHaveAttribute("aria-valuenow", "100");

    finish({ id: "upright-piano" });
  });

  it("cancels an index sound pack install and reports it", async () => {
    let rejectInstall!: (reason: string) => void;
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation((command: string, ...args: unknown[]) => {
      if (command === "soundfonts_list") return Promise.resolve({ dir: "", items: [UPRIGHT] });
      if (command === "soundfont_install") {
        return new Promise((_, reject) => { rejectInstall = reject; });
      }
      if (command === "install_cancel") return undefined;
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = (await screen.findByText("Upright Piano")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));
    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("soundfont_install", { id: "upright-piano" }),
    );
    fireEvent.click(await within(card).findByRole("button", { name: "Cancel" }));

    await waitFor(() =>
      expect(invokeMock).toHaveBeenCalledWith("install_cancel", { id: "upright-piano" }),
    );
    rejectInstall("upright-piano was cancelled");
    expect(await within(card).findByText("Install cancelled.")).toBeInTheDocument();
    await waitFor(() => expect(within(card).getByRole("button", { name: "Install" })).toBeEnabled());
  });

  it("reports a failed index sound pack install", async () => {
    const original = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
      if (command === "soundfonts_list") return { dir: "", items: [UPRIGHT] };
      if (command === "soundfont_install") throw "Download failed";
      return original(command, ...args);
    });

    render(() => <Onboarding onDone={() => {}} />);
    await openPicksStep();
    const card = (await screen.findByText("Upright Piano")).closest("article")!;
    fireEvent.click(within(card).getByRole("button", { name: "Install" }));

    expect(await within(card).findByRole("alert")).toHaveTextContent("Install failed: Download failed");
    await waitFor(() => expect(within(card).getByRole("button", { name: "Install" })).toBeEnabled());
  });
});
