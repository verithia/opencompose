/**
 * Real-layout guard for the first-run scan and suggestion pages.
 *
 * The guide is rendered in jsdom with each desktop platform's folders and the
 * bundled catalog, resolved for that platform the way the backend resolves it,
 * then measured in headless Chrome with the real stylesheet: nothing overflows
 * the card, long paths are clipped instead of widening a list, and a long list
 * scrolls inside its fold.
 *
 * Run with `npm run layout-check`. Set `OCP_LAYOUT_ARTIFACT_DIR` to keep
 * screenshots of passing fixtures.
 */
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { capture, withLayoutDiagnostics, writePassingLayoutArtifact } from "./capture";
import { cleanup, fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { readFileSync } from "node:fs";
import path from "node:path";
import { chromium, type Browser } from "@playwright/test";
import { guidePages, onboardingStore, type GuidePage } from "../../stores/onboarding";
import { LOGO_MARK } from "../../stores/branding";
import markSvg from "../../assets/logo/mark.svg?raw";
import { guideInstall } from "../../stores/onboardingInstall";
import { Onboarding } from "../../components/Onboarding";
import { i18n } from "../../stores/i18n";
import { localScan } from "../../stores/localScan";
import { networkStore } from "../../stores/network";
import { pluginStore } from "../../stores/pluginStore";
import { soundPacks } from "../../stores/soundPacks";
import type {
  FolderOrigin,
  FoundItem,
  LocalContentSummary,
  LocalScanProgress,
  PluginCatalogEntry,
  PluginInstall,
  SoundPackItem,
  SoundPackProgress,
} from "../../stores/pluginApi";
import { invokeMock, listenMock } from "../setup";

const STYLE_ROOT = path.resolve(process.cwd(), "src/styles");
const manifest = readFileSync(path.join(STYLE_ROOT, "daw.css"), "utf8");
const stylesheet = [...manifest.matchAll(/@import\s+"([^"]+)";/g)]
  .map((match) => readFileSync(path.resolve(STYLE_ROOT, match[1]), "utf8")).join("\n")
  + "\n" + readFileSync(path.join(STYLE_ROOT, "catppuccin.css"), "utf8");
// The signed index is published from this source catalog; the app never embeds it.
const catalogPath = path.resolve(process.cwd(), "../../../catalog/plugin-catalog.json");
const catalog = JSON.parse(readFileSync(catalogPath, "utf8")) as {
  entries: PluginCatalogEntry[];
  packs: (Omit<SoundPackItem, "installed" | "installed_version" | "path" | "source"> & { kind: string })[];
};

/** The bundled catalog's starter packs, as `sound_packs_list` reports them. */
const STARTER_PACKS: SoundPackItem[] = catalog.packs
  .filter((pack) => pack.kind === "sound_archive")
  .map((pack) => ({ ...pack, installed: false, installed_version: null, path: null, source: "index" }));

/** The backend's answer for one platform, in the resolver's terms: the
 *  best-ranked build installs when it is pinned, and only an unpacked bundle
 *  format installs without the vendor's installer. */
function resolved(platform: string): PluginCatalogEntry[] {
  const formatRank: Record<string, number> = { vst3: 0, clap: 1, vst2: 2, lv2: 3, au: 4, standalone: 5 };
  const rank = (install: PluginInstall) => (install.kind === "vendor_page" ? 10 : 0) + formatRank[install.format];
  return catalog.entries.map((entry) => {
    const chosen = entry.installs
      .filter((install) => install.platform === platform)
      .sort((left, right) => rank(left) - rank(right))[0] as
      (PluginInstall & { sha256?: string; wrapped?: boolean }) | undefined;
    const pinned = chosen && chosen.kind !== "vendor_page" && Boolean(chosen.sha256) ? chosen : undefined;
    // A disk image is unpacked headlessly on macOS unless it only wraps an
    // installer package.
    const archives = ["zip", "tar-gz", "tar-xz", "7z", ...(platform.startsWith("macos") ? ["dmg"] : [])];
    const unpacked = pinned?.archive
      ? archives.includes(pinned.archive)
      : /\.(zip|tar\.gz|tgz|tar\.xz|7z)$/i.test(pinned?.url ?? "");
    const headless = unpacked && !pinned?.wrapped && ["vst3", "vst2", "clap", "lv2"].includes(pinned?.format ?? "");
    return {
      ...entry,
      installed: false,
      installable: pinned !== undefined,
      install_mode: pinned ? (headless ? "extract" : "installer") : undefined,
    };
  });
}

interface PlatformFolders {
  plugins: [string, number, FolderOrigin][];
  /** Path, instruments, samples, origin. */
  sounds: [string, number, number, FolderOrigin][];
  /** Plugin format per item, in the platform's common order. */
  formats: string[];
}

const LONG = "Studio Libraries/Third-party plugins/Instruments";

const FOLDERS: Record<string, PlatformFolders> = {
  "macos-aarch64": {
    plugins: [
      ["/Library/Audio/Plug-Ins/VST3", 14, "standard"],
      ["/Library/Audio/Plug-Ins/CLAP", 8, "standard"],
      ["/Library/Audio/Plug-Ins/Components", 12, "standard"],
      ["/Users/you/Library/Audio/Plug-Ins/VST3", 3, "standard"],
      ["/Users/you/Library/Application Support/REAPER/UserPlugins/FX", 2, "host_settings"],
      [`/Volumes/Sample Drive/${LONG}/VST3`, 1, "user"],
    ],
    sounds: [
      ["/Users/you/Music/SoundFonts", 3, 0, "standard"],
      ["/Users/you/Documents/MuseScore4/SoundFonts", 1, 0, "standard"],
      ["/Users/you/Music/Ableton/User Library", 2, 1840, "convention"],
      ["/Users/you/Sounds/Orchestra", 6, 412, "user"],
    ],
    formats: ["vst3", "clap", "au"],
  },
  "windows-x86_64": {
    plugins: [
      ["C:\\Program Files\\Common Files\\VST3", 16, "standard"],
      ["C:\\Program Files\\Common Files\\CLAP", 6, "standard"],
      ["C:\\Program Files\\VSTPlugins", 9, "standard"],
      ["C:\\Program Files\\VST3", 2, "convention"],
      ["D:\\Audio\\VST Plugins", 5, "host_settings"],
      [`E:\\${LONG.replaceAll("/", "\\")}\\VST3`, 1, "user"],
    ],
    sounds: [
      ["C:\\Users\\you\\Documents\\SoundFonts", 2, 0, "standard"],
      ["C:\\Users\\you\\Documents\\MuseScore4\\SoundFonts", 1, 0, "standard"],
      ["C:\\Users\\you\\Documents\\Image-Line", 0, 2210, "convention"],
      ["D:\\Samples\\Drums", 0, 640, "user"],
    ],
    formats: ["vst3", "clap", "vst2"],
  },
  "linux-x86_64": {
    plugins: [
      ["/home/you/.vst3", 7, "standard"],
      ["/home/you/.clap", 5, "standard"],
      ["/usr/lib/lv2", 21, "standard"],
      ["/usr/lib/vst3", 4, "standard"],
      ["/opt/audio/clap", 2, "environment"],
      [`/mnt/media/${LONG}/lv2`, 1, "user"],
    ],
    sounds: [
      ["/usr/share/sounds/sf2", 1, 0, "standard"],
      ["/usr/share/sounds/sf3", 1, 0, "standard"],
      ["/home/you/Documents/lmms/samples", 2, 960, "convention"],
      ["/home/you/Sounds/Orchestra", 6, 412, "user"],
    ],
    formats: ["lv2", "vst3", "clap"],
  },
};

/** Neutral names: the harness lists a plausible library, not real products. */
const NAMES = [
  "Analog Poly", "Bass Station", "Chorus Ensemble", "Drum Machine", "Echo Tape", "FM Keys",
  "Granular Cloud", "Hall Reverb", "Ink Compressor", "Juno Strings", "Kick Designer", "Lo-Fi Crusher",
  "Mono Lead", "Noise Gate", "Organ Rotary", "Plate Reverb", "Quad Delay", "Ring Modulator",
  "Spring Reverb", "Tube Saturator", "Unison Pad", "Vocal Tuner", "Wavetable Synth", "Xylo Mallets",
];

function summaryFor(platform: string, sparse: boolean): LocalContentSummary {
  const folders = FOLDERS[platform];
  const formats = folders.formats;
  const count = sparse ? 4 : NAMES.length;
  const plugins: FoundItem[] = NAMES.slice(0, count).map((name, index) => ({
    name,
    detail: index % 3 === 0 ? "Example Audio" : "Open Instruments Collective",
    format: formats[index % formats.length],
    path: `${folders.plugins[0][0]}/${name}`,
    readable: index !== 5,
  }));
  const formatCounts = (items: FoundItem[], order: string[]) =>
    order
      .map((format) => ({ format, count: items.filter((item) => item.format === format).length }))
      .filter((row) => row.count > 0);
  const instruments: FoundItem[] = (sparse ? ["Upright Piano"] : ["Concert Grand", "Felt Piano", "GM Bank", "Nylon Guitar", "Orchestra Strings", "Tape Choir"])
    .map((name, index) => ({
      name,
      detail: folders.sounds[index % folders.sounds.length][0],
      format: ["sf2", "sfz", "sf3"][index % 3],
      path: `${folders.sounds[0][0]}/${name}`,
      readable: true,
    }));
  const scale = (value: number) => (sparse ? Math.min(value, 1) : value);
  const soundFolders = (column: 1 | 2) =>
    folders.sounds.map(([folderPath, instrumentCount, sampleCount, origin]) => ({
      path: folderPath,
      origin,
      exists: true,
      count: scale(column === 1 ? instrumentCount : sampleCount),
      library_id: origin === "user" ? "library" : null,
    }));
  return {
    plugins: {
      total: plugins.length,
      formats: formatCounts(plugins, ["vst3", "clap", "au", "lv2", "vst2"]),
      folders: [
        ...folders.plugins.map(([folderPath, folderCount, origin]) => ({
          path: folderPath, origin, exists: true, count: sparse ? Math.min(folderCount, 1) : folderCount,
        })),
        { path: "/nonexistent", origin: "standard", exists: false, count: 0 },
      ],
      items: plugins,
      truncated: false,
    },
    instruments: {
      total: instruments.length,
      formats: formatCounts(instruments, ["sf2", "sf3", "sfz", "sampler_asset"]),
      folders: soundFolders(1),
      items: instruments,
      truncated: false,
    },
    samples: {
      total: sparse ? 4 : 5_062,
      formats: [],
      folders: soundFolders(2),
      items: [],
      truncated: false,
    },
    scanning: false,
  };
}

let browser: Browser;
beforeAll(async () => {
  browser = await chromium.launch({ headless: true });
});
afterAll(async () => { await browser?.close(); });
afterEach(() => {
  cleanup();
  pluginStore.reset();
  onboardingStore.reset();
  guideInstall.reset();
  localScan.reset();
  networkStore.reset();
  soundPacks.reset();
  listenMock.mockImplementation(async () => () => {});
  i18n.setLocale("en");
});

function scanPage() {
  const fixture = render(() => <Onboarding onDone={() => {}} />);
  fireEvent.change(screen.getByRole("combobox"), { target: { value: "scan" } });
  fireEvent.click(screen.getByRole("button", { name: i18n.t("guide.scanNow") }));
  return fixture;
}

function loadSuggestions() {
  fireEvent.click(screen.getByRole("button", { name: i18n.t("onboarding.next") }));
  fireEvent.click(screen.getByRole("button", { name: i18n.t("guide.load") }));
}

function answer(platform: string, summary: LocalContentSummary | Promise<LocalContentSummary>) {
  invokeMock.mockImplementation(async (command: string) => {
    if (command === "plugin_catalog") {
      return { platform, entries: resolved(platform), installed: [], source: "cache" };
    }
    if (command === "local_content_scan" || command === "local_content_summary") return summary;
    if (command === "soundfonts_list") return { dir: "", items: [] };
    if (command === "sound_packs_list") return { dir: "/sounds", items: STARTER_PACKS };
    return null;
  });
}

const markUrl = "data:image/svg+xml;base64," + btoa(String.fromCharCode(...new TextEncoder().encode(markSvg)));

/** innerHTML loses the live selection. The standalone document also has no
 * server for the relative URL of the alpha mask. Preserve both in the copy. */
function captureMarkup(container: HTMLElement, expected: GuidePage) {
  const live = container.querySelector("select")!;
  expect(live.value).toBe(expected);
  const copy = container.cloneNode(true) as HTMLElement;
  const options = copy.querySelector("select")!.options;
  for (const option of options) option.defaultSelected = option.index === live.selectedIndex;
  const mark = copy.querySelector<HTMLElement>(".onboarding-brand-mark")!;
  expect(mark.style.maskImage).toContain(LOGO_MARK);
  const mask = `url("${markUrl}")`;
  mark.style.setProperty("mask-image", mask);
  mark.style.setProperty("-webkit-mask-image", mask);
  return copy.innerHTML;
}

async function renderCapture(page: import("@playwright/test").Page, container: HTMLElement, expected: GuidePage) {
  const captured = await page.evaluate(async ({ html, url }) => {
    document.body.innerHTML = html;
    const mark = document.querySelector<HTMLElement>(".onboarding-brand-mark")!;
    const image = new Image();
    image.src = url;
    await image.decode();
    const select = document.querySelector("select")!;
    return {
      page: select.value,
      position: select.selectedIndex,
      heading: document.querySelector(".onboarding-title")!.textContent,
      logo: getComputedStyle(mark).maskImage.includes(url) && mark.offsetWidth > 0 && mark.offsetHeight > 0,
    };
  }, { html: captureMarkup(container, expected), url: markUrl });
  expect(captured).toEqual({
    page: expected,
    position: container.querySelector("select")!.selectedIndex,
    heading: container.querySelector(".onboarding-title")!.textContent,
    logo: true,
  });
}

async function shoot(container: HTMLElement, theme: string, name: string, checks: (page: import("@playwright/test").Page) => Promise<string[]>) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 1600 } });
  const artifact = `onboarding-${name}`;
  await withLayoutDiagnostics(page, () => artifact, async () => {
    await page.setContent(`<!doctype html><html data-theme="${theme}"><head>
      <meta charset="utf-8"><style>${stylesheet} html,body{margin:0}
      *,*::before,*::after{animation:none!important;transition:none!important}</style></head>
      <body></body></html>`);
    await renderCapture(page, container, container.querySelector(".onboarding-scan") ? "scan" : "picks");
    expect(await checks(page)).toEqual([]);
    await writePassingLayoutArtifact(`${artifact}.png`, file => capture(page, file, true));
  });
}

async function withPendingRequest(check: () => Promise<void>, settle: () => Promise<void>) {
  try {
    await check();
  } catch (error) {
    try {
      await settle();
    } catch (cleanupError) {
      console.warn("Could not settle the onboarding request.", cleanupError);
    }
    throw error;
  }
  await settle();
}

/** Everything that must stay inside the card, plus any page-specific checks. */
const fitsCard = (page: import("@playwright/test").Page, selectors: string) =>
  page.evaluate((selectors) => {
    const found: string[] = [];
    const card = document.querySelector(".onboarding-card")!.getBoundingClientRect();
    for (const element of document.querySelectorAll(selectors)) {
      const box = element.getBoundingClientRect();
      if (box.left < card.left - 1 || box.right > card.right + 1) {
        found.push(`overflows: ${element.className} ${element.textContent?.slice(0, 40)}`);
      }
    }
    const content = document.querySelector<HTMLElement>(".guide-content")!;
    const checkScroll = (element: HTMLElement) => {
      if (element.scrollHeight <= element.clientHeight + 1) return;
      if (element.tabIndex !== 0 || !["auto", "scroll"].includes(getComputedStyle(element).overflowY)) {
        found.push(`cannot scroll: ${element.className}`);
      }
    };
    checkScroll(content);
    for (const list of document.querySelectorAll<HTMLElement>(".onboarding-found-list, .onboarding-folder-list")) {
      if (!list.closest("details[open]")) continue;
      if (list.clientHeight > 200) found.push(`list does not scroll: ${list.className}`);
      checkScroll(list);
      const last = list.lastElementChild!;
      last.scrollIntoView({ block: "end", behavior: "instant" });
      const row = last.getBoundingClientRect();
      const middle = row.left + row.width / 2;
      const visible = (y: number) => last.contains(document.elementFromPoint(middle, y));
      if (row.height < 1 || !visible(row.top + 1) || !visible(row.bottom - 1)) {
        found.push(`last row inaccessible: ${list.className}`);
      }
      list.scrollTop = 0;
      content.scrollTop = 0;
    }
    return found;
  }, selectors);

describe("first-run scan progress bar", () => {
  it("carries a moving light while a directory read is outstanding", async () => {
    const page = await browser.newPage({ viewport: { width: 800, height: 200 } });
    const animated = async () => {
      await page.setContent(`<!doctype html><html data-theme="graphite"><head>
        <meta charset="utf-8"><style>${stylesheet}</style></head>
        <body><div class="onboarding-progress"><span class="onboarding-progress-bar busy"></span></div></body></html>`);
      return page.evaluate(() =>
        getComputedStyle(document.querySelector(".onboarding-progress-bar")!).animationName);
    };
    try {
      // A listing call can last minutes; the bar must show it is alive.
      expect(await animated()).toBe("onboarding-progress-sheen");
      await page.emulateMedia({ reducedMotion: "reduce" });
      expect(await animated()).toBe("none");
    } finally {
      await page.close();
    }
  });
});

describe("first-run scan page layout", () => {
  for (const locale of ["en", "zh-Hans"] as const) {
    it(`${locale}: progress shows both phases`, async () => {
      i18n.setLocale(locale);
      let emit!: (payload: LocalScanProgress) => void;
      listenMock.mockImplementation(async (event: string, handler: (event: { payload: LocalScanProgress }) => void) => {
        if (event === "local_content_scan_progress") {
          emit = (payload) => handler({ payload });
        }
        return () => {};
      });
      answer("macos-aarch64", new Promise<LocalContentSummary>(() => {}));
      const fixture = scanPage();
      await new Promise((resolve) => setTimeout(resolve, 0));
      await screen.findByRole("progressbar", { name: i18n.t("onboarding.scan.plugins") });
      emit({ phase: "plugins", done: 17, total: 41, current: "Wavetable Synth.vst3" });
      await screen.findByText(i18n.t("onboarding.scan.readingPlugin", { name: "Wavetable Synth.vst3", done: "17", total: "41" }));
      await shoot(fixture.container, "graphite", `progress-${locale}`, (page) =>
        fitsCard(page, ".onboarding-scan-phase, .onboarding-scan-add"));
    });
  }

  for (const locale of ["en", "zh-Hans", "ja"] as const) {
    it(`${locale}: the permission request is shown whole`, async () => {
      i18n.setLocale(locale);
      let emit!: (payload: LocalScanProgress) => void;
      listenMock.mockImplementation(async (event: string, handler: (event: { payload: LocalScanProgress }) => void) => {
        if (event === "local_content_scan_progress") {
          emit = (payload) => handler({ payload });
        }
        return () => {};
      });
      answer("macos-aarch64", new Promise<LocalContentSummary>(() => {}));
      const fixture = scanPage();
      await new Promise((resolve) => setTimeout(resolve, 0));
      await screen.findByRole("progressbar", { name: i18n.t("onboarding.scan.plugins") });
      emit({ phase: "plugins", done: 41, total: 41, current: null });
      emit({
        phase: "sounds", done: 4, total: 21, current: "/Users/qa/Documents/MuseScore4/SoundFonts",
        waiting: { reason: "permission", area: "volume" },
      });
      await screen.findByText(i18n.t("onboarding.scan.waitingVolume"));
      await shoot(fixture.container, "graphite", `asking-${locale}`, async (page) => [
        ...await fitsCard(page, ".onboarding-scan-phase, .onboarding-scan-status"),
        ...await page.evaluate(() => [...document.querySelectorAll<HTMLElement>(".onboarding-scan-status.asking")]
          .filter((status) => status.scrollWidth > status.clientWidth + 1 || status.scrollHeight > status.clientHeight + 1)
          .map((status) => `clipped: ${status.textContent}`)),
        ...await page.evaluate(() => document.querySelectorAll(".onboarding-scan-status.asking").length === 1
          ? [] : ["the request is not marked"]),
      ]);
    });
  }

  it("detects hidden overflow on either the results or their parent", async () => {
    answer("macos-aarch64", summaryFor("macos-aarch64", false));
    const fixture = scanPage();
    await screen.findByText(i18n.t("onboarding.scan.titleDone"));
    for (const fold of fixture.container.querySelectorAll("details")) fold.setAttribute("open", "");
    await shoot(fixture.container, "graphite", "scan-scroll", async page => {
      await page.setViewportSize({ width: 640, height: 400 });
      const selector = ".onboarding-folder-list";
      const list = page.locator(selector);
      await list.focus();
      await page.keyboard.press("End");
      await expect.poll(() => list.evaluate(element =>
        element.scrollHeight - element.scrollTop - element.clientHeight)).toBeLessThanOrEqual(1);
      const hidden = await page.addStyleTag({ content: ".onboarding-folder-list, .guide-content { overflow-y: hidden !important }" });
      const issues = await fitsCard(page, selector);
      expect(issues).toContain("cannot scroll: onboarding-folder-list");
      expect(issues).toContain("cannot scroll: guide-content");
      await hidden.evaluate(style => { style.parentNode?.removeChild(style); });
      return fitsCard(page, selector);
    });
  });

  for (const platform of Object.keys(FOLDERS)) {
    for (const locale of i18n.locales) {
      for (const theme of ["graphite", "ivory"]) {
        it(`${platform} ${locale} ${theme}: results and folders fit the card`, async () => {
          i18n.setLocale(locale);
          answer(platform, summaryFor(platform, false));
          const fixture = scanPage();
          await screen.findByText(i18n.t("onboarding.scan.titleDone"));
          for (const fold of fixture.container.querySelectorAll("details")) fold.setAttribute("open", "");
          await shoot(fixture.container, theme, `scan-${platform}-${locale}-${theme}`, (page) =>
            fitsCard(page, ".onboarding-local-card, .onboarding-found-list li, .onboarding-folder-list li"));
        });

        it(`${platform} ${locale} ${theme}: suggestions fit the card`, async () => {
          i18n.setLocale(locale);
          answer(platform, summaryFor(platform, true));
          const fixture = scanPage();
          await screen.findByText(i18n.t("onboarding.scan.titleDone"));
          loadSuggestions();
          await screen.findAllByRole("button", { name: i18n.t("onboarding.plugins.install") });
          await waitFor(() => expect(guideInstall.indexBusy()).toBe(false));
          await shoot(fixture.container, theme, `picks-${platform}-${locale}-${theme}`, async (page) => {
            const found = await fitsCard(page, ".onboarding-tool");
            const tools = await page.evaluate(() => document.querySelectorAll(".onboarding-tool").length);
            if (tools < 6) found.push(`only ${tools} suggestions`);
            return found;
          });
        });
      }
    }
  }

  for (const locale of ["en", "zh-Hans"] as const) {
    it(`${locale}: a long inaccessible path wraps above the results`, async () => {
      i18n.setLocale(locale);
      const summary = summaryFor("macos-aarch64", true);
      for (const kind of [summary.instruments, summary.samples]) {
        kind.folders.push({
          path: "/Volumes/" + "SampleLibrary".repeat(10), origin: "user", exists: true,
          count: 0, refused: 1, refused_area: "volume",
        });
      }
      answer("macos-aarch64", summary);
      const fixture = scanPage();
      await screen.findByText(i18n.t("folders.details.refusedGuardedOne"));
      await shoot(fixture.container, "graphite", `partial-${locale}`, async page => {
        await page.setViewportSize({ width: 640, height: 400 });
        return fitsCard(page, ".guide-folder-warnings, .guide-folder-warnings code, .guide-folder-warnings span");
      });
    });

    it(`${locale}: offline suggestions fit the card`, async () => {
      i18n.setLocale(locale);
      answer("macos-aarch64", summaryFor("macos-aarch64", true));
      const original = invokeMock.getMockImplementation()!;
      invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
        if (command === "plugin_catalog") {
          return { platform: "macos-aarch64", entries: [], installed: [], source: "none" };
        }
        if (command === "plugin_index_status") {
          return {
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
        }
        if (command === "plugin_index_refresh") {
          throw {
            stage: "policy",
            message: "Plugin catalog refresh is limited to once every 5 minutes; try again in 300 seconds",
          };
        }
        if (command === "sound_packs_list") return { dir: "/sounds", items: [] };
        return original(command, ...args);
      });
      const fixture = scanPage();
      await screen.findByText(i18n.t("onboarding.scan.titleDone"));
      loadSuggestions();
      await screen.findByText(i18n.t("onboarding.picks.offline"));
      await screen.findByRole("alert");
      await shoot(fixture.container, "graphite", `picks-offline-${locale}`, (page) =>
        fitsCard(page, ".onboarding-picks-offline, .onboarding-picks-offline .onboarding-tools-error, .onboarding-picks-offline .onboarding-scan-actions"));
    });

    it(`${locale}: an offline proxy offer fits the card`, async () => {
      i18n.setLocale(locale);
      answer("macos-aarch64", summaryFor("macos-aarch64", true));
      const original = invokeMock.getMockImplementation()!;
      invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
        if (command === "plugin_catalog") {
          return { platform: "macos-aarch64", entries: [], installed: [], source: "none" };
        }
        if (command === "plugin_index_status") {
          return {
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
        }
        if (command === "plugin_index_refresh") {
          throw { stage: "network", message: "tls handshake eof" };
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
        if (command === "sound_packs_list") return { dir: "/sounds", items: [] };
        return original(command, ...args);
      });
      const fixture = scanPage();
      await screen.findByText(i18n.t("onboarding.scan.titleDone"));
      loadSuggestions();
      fireEvent.click(await screen.findByRole("button", { name: i18n.t("network.findProxy") }));
      await screen.findByText(i18n.t("network.proxyWorks", { url: "http://127.0.0.1:7897" }));
      await screen.findByRole("button", { name: i18n.t("network.useThisProxy") });
      await shoot(fixture.container, "graphite", `picks-offline-offer-${locale}`, (page) =>
        fitsCard(page, ".onboarding-picks-offline, .connection-help, .connection-help-use, .connection-help-settings"));
    });

    it(`${locale}: a pending first index fetch fits the card`, async () => {
      i18n.setLocale(locale);
      let finish!: () => void;
      const pending = new Promise<void>(resolve => { finish = resolve; });
      answer("macos-aarch64", summaryFor("macos-aarch64", true));
      const original = invokeMock.getMockImplementation()!;
      invokeMock.mockImplementation(async (command: string, ...args: unknown[]) => {
        if (command === "plugin_catalog") {
          return { platform: "macos-aarch64", entries: [], installed: [], source: "none" };
        }
        if (command === "plugin_index_status") {
          return {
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
        }
        if (command === "plugin_index_refresh") {
          await pending;
          throw { stage: "network", message: "offline" };
        }
        if (command === "sound_packs_list") return { dir: "/sounds", items: [] };
        return original(command, ...args);
      });
      const fixture = scanPage();
      await screen.findByText(i18n.t("onboarding.scan.titleDone"));
      await withPendingRequest(async () => {
        loadSuggestions();
        await screen.findByText(i18n.t("onboarding.plugins.loading"));
        await waitFor(() => expect(pluginStore.refreshing()).toBe(true));
        await shoot(fixture.container, "graphite", `picks-loading-${locale}`, (page) =>
          fitsCard(page, ".onboarding-tools-loading"));
      }, async () => {
        // Requests survive the guide closing, so settle the fixture before the next case.
        finish();
        await waitFor(() => expect(guideInstall.indexBusy()).toBe(false));
      });
      await screen.findByText(i18n.t("onboarding.picks.offline"));
    });
  }

  for (const locale of ["en", "zh-Hans"] as const) {
    it(`${locale}: a starter pack install fits the card`, async () => {
      i18n.setLocale(locale);
      let emit!: (progress: SoundPackProgress) => void;
      listenMock.mockImplementation(async (event: string, handler: (event: { payload: SoundPackProgress }) => void) => {
        if (event === "sound_pack_install_progress") {
          emit = (progress) => handler({ payload: progress });
        }
        return () => {};
      });
      answer("macos-aarch64", summaryFor("macos-aarch64", true));
      const original = invokeMock.getMockImplementation()!;
      let finish!: () => void;
      const pending = new Promise<void>(resolve => { finish = resolve; });
      invokeMock.mockImplementation((command: string, ...args: unknown[]) =>
        command === "sound_pack_install" ? pending : original(command, ...args));
      const fixture = scanPage();
      await screen.findByText(i18n.t("onboarding.scan.titleDone"));
      loadSuggestions();

      const card = (await screen.findByText("GeneralUser GS")).closest("article")!;
      await withPendingRequest(async () => {
        fireEvent.click(card.querySelector(".onboarding-tool-action button")!);
        await waitFor(() => expect(emit).toBeDefined());
        emit({ id: "christian-collins.generaluser-gs", phase: "extract", done: 58, total: 100 });
        await waitFor(() => expect(card.querySelector('[role="progressbar"]')).toHaveAttribute("aria-valuenow", "58"));
        await screen.findByText(i18n.t("onboarding.starters.phase.extract"));
        await shoot(fixture.container, "graphite", `install-${locale}`, (page) =>
          fitsCard(page, ".onboarding-tool, .onboarding-progress, .onboarding-tool-attribution, .onboarding-tool-action"));
      }, async () => {
        finish();
        await waitFor(() => expect(soundPacks.active()).toBeNull());
        await waitFor(() => expect(guideInstall.active()).toBeNull());
      });
    });
  }
});

describe("localized lessons at high interface scale", () => {
  for (const locale of i18n.locales) {
    for (const theme of ["graphite", "ivory"]) {
      it(`${locale} ${theme}: content scrolls between visible navigation controls`, async () => {
        i18n.setLocale(locale);
        const fixture = render(() => <Onboarding onDone={() => {}} />);
        const page = await browser.newPage({ viewport: { width: 640, height: 400 }, reducedMotion: "reduce" });
        try {
          await page.setContent(`<!doctype html><html lang="${locale}" data-theme="${theme}"><head>
            <style>${stylesheet}</style></head><body></body></html>`);
          const select = screen.getByRole("combobox", { name: i18n.t("guide.jump") });
          for (const value of guidePages) {
            fireEvent.change(select, { target: { value } });
            await renderCapture(page, fixture.container, value);
            const errors = await page.evaluate(() => {
              const issue: string[] = [];
              const root = document.querySelector<HTMLElement>(".onboarding-backdrop")!;
              const content = root.querySelector<HTMLElement>(".guide-content")!;
              if (getComputedStyle(root).animationName !== "none") issue.push("motion");
              for (const item of root.querySelectorAll<HTMLElement>(".onboarding-card, .guide-content, pre, button, .onboarding-title")) {
                if (item.scrollWidth > item.clientWidth + 1) issue.push(item.className);
              }
              if (content.scrollHeight > content.clientHeight + 1 &&
                (content.tabIndex !== 0 || !["auto", "scroll"].includes(getComputedStyle(content).overflowY))) {
                issue.push("lesson cannot scroll");
              }
              content.scrollTop = content.scrollHeight;
              if (content.scrollTop + content.clientHeight < content.scrollHeight - 1) issue.push("unreachable text");
              for (const selector of [".onboarding-skip", ".onboarding-step-meta", ".onboarding-actions"]) {
                const bounds = root.querySelector(selector)!.getBoundingClientRect();
                if (bounds.top < 0 || bounds.bottom > innerHeight) issue.push(selector);
              }
              return issue;
            });
            expect(errors, value).toEqual([]);
          }
        } finally {
          await page.close();
        }
      });
    }
  }
});
