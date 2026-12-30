/**
 * Storage page: SoundFont count and folder, plugin counts by format, the sample
 * cache with its clear action, the audition archive with its purge, the data
 * kept per project, the other app folders, and the preferences file path.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@solidjs/testing-library";
import { askDialogMock, expectInvoked, invokeMock } from "./setup";
import { StoragePage } from "../components/preferences/StoragePage";
import { PreferencesModal } from "../components/PreferencesModal";
import { storageStore } from "../stores/storage";
import { preferencesStore } from "../stores/preferencesBundle";
import { i18n } from "../stores/i18n";
import type { StorageReport } from "../stores/api";

function report(overrides: Partial<StorageReport> = {}): StorageReport {
  return {
    soundfonts: {
      dir: "/Users/me/.opencompose/soundfonts",
      installed: 3,
      files: 4,
      bytes: 4_000_000,
    },
    plugins: {
      by_format: [
        { format: "CLAP", count: 2, bytes: 60_000_000 },
        { format: "VST3", count: 5, bytes: 120_000_000 },
      ],
      folders: [{ path: "/Library/Audio/Plug-Ins/VST3", count: 5, bytes: 120_000_000 }],
      bytes: 180_000_000,
    },
    sessions: {
      root: "/Users/me/.opencompose/ai/sessions",
      workspaces: [
        {
          path: "/Users/me/songs",
          key: "abc123",
          sessions: [
            { id: "s1", title: "intro idea", bytes: 5_000_000, updated: "2026-10-28T09:00:00Z" },
            { id: "s2", title: "punchier kick", bytes: 3_000_000, updated: "2026-10-29T09:00:00Z" },
          ],
          bytes: 8_000_000,
        },
      ],
      audio_bytes: 3_500_000,
      auditions: {
        media: {
          dir: "/Users/me/.opencompose/ai/sessions/audition-media",
          files: 2,
          bytes: 2_000_000,
        },
        renders: {
          dir: "/Users/me/.opencompose/ai/sessions/audition-renders",
          files: 1,
          bytes: 1_500_000,
        },
        budget_bytes: 256 * 1024 * 1024,
      },
      total_bytes: 9_000_000,
    },
    samples: {
      dir: "/Users/me/song/media/samples",
      files: 4,
      bytes: 3 * 1024 * 1024,
    },
    preferences: "/Users/me/.opencompose/gui-settings.yaml",
    ...overrides,
  };
}

let cleared = false;
let clearedAuditions = false;
let clearedHistory = false;

function mockStorage(initial: StorageReport = report()) {
  cleared = false;
  clearedAuditions = false;
  clearedHistory = false;
  invokeMock.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "storage_report") return initial;
    if (cmd === "review_project_media") {
      if (args?.confirmation === "checked") cleared = true;
      return { files: 3, bytes: 1024, review: "checked" };
    }
    if (cmd === "storage_scan" && args?.section === "samples") {
      return { ...initial.samples, files: 0, bytes: 0 };
    }
    if (cmd === "clear_audition_archive") {
      clearedAuditions = true;
      return {
        ...initial,
        sessions: {
          ...initial.sessions,
          audio_bytes: 0,
          auditions: {
            ...initial.sessions.auditions,
            media: { ...initial.sessions.auditions.media, files: 0, bytes: 0 },
            renders: { ...initial.sessions.auditions.renders, files: 0, bytes: 0 },
          },
        },
      };
    }
    if (cmd === "sessions_clear_all_history") {
      clearedHistory = true;
      return { sessions: 2, dropped_records: 5, removed_assets: 1, freed_bytes: 2048 };
    }
    if (cmd === "open_storage_folder") return undefined;
    return undefined;
  });
}

async function renderPage() {
  const rendered = render(() => <StoragePage onClose={() => {}} />);
  await vi.waitFor(() =>
    expect(rendered.container.querySelector(".preferences-soundfont-count")).toBeTruthy(),
  );
  return rendered;
}

beforeEach(() => {
  i18n.setLocale("en");
  storageStore.reset();
  preferencesStore.reset();
  invokeMock.mockReset();
  askDialogMock.mockReset();
  mockStorage();
});

afterEach(() => cleanup());

describe("the Storage page", () => {
  it("reports the SoundFont count and its folder", async () => {
    const { container } = await renderPage();

    expect(container.querySelector(".preferences-soundfont-count")?.textContent).toBe(
      i18n.t("preferences.storage.installedCount", { count: 3 }),
    );
    expect(container.querySelector(".preferences-soundfonts-path")?.textContent).toContain(
      "/Users/me/.opencompose/soundfonts",
    );
  });

  it("sends folder changes to the Folders page", async () => {
    const rendered = render(() => <PreferencesModal open page="storage" onClose={() => {}} />);
    const manage = await vi.waitFor(() => {
      const button = document.querySelector<HTMLButtonElement>(".preferences-manage-folders");
      expect(button).toBeTruthy();
      return button!;
    });
    expect(manage.textContent).toBe(i18n.t("folders.manage"));
    fireEvent.click(manage);
    await vi.waitFor(() =>
      expect(document.querySelector('[data-page="folders"]')?.getAttribute("aria-current")).toBe("page"),
    );
    expect(document.body.textContent).toContain(i18n.t("folders.intro"));
    expect(invokeMock).toHaveBeenCalledWith("local_content_listing");
    expect(invokeMock).not.toHaveBeenCalledWith("local_content_summary");
    rendered.unmount();
  });

  it("distinguishes an unrequested plugin measurement from an empty disk", async () => {
    mockStorage(report({ plugins: { measured: false, folders: [], by_format: [], bytes: 0 } }));
    const { container } = await renderPage();
    expect(container.textContent).toContain(i18n.t("guide.discovery"));
    expect(invokeMock).not.toHaveBeenCalledWith("storage_scan", { section: "plugins" });
    const pluginBlock = container.querySelector(".preferences-plugin-count")!.closest(".preferences-block")!;
    fireEvent.click(pluginBlock.querySelector("button")!);
    expect(invokeMock).toHaveBeenCalledWith("storage_scan", { section: "plugins" });
  });

  it("reports plugin counts by format and the searched folders", async () => {
    const { container } = await renderPage();

    const formats = [...container.querySelectorAll(".preferences-plugin-format")].map(
      (node) => node.textContent,
    );
    // Each chip now carries its own size as well as its count.
    expect(formats[0]?.startsWith(i18n.t("preferences.storage.formatCount", { count: 2, format: "CLAP" }))).toBe(true);
    expect(formats[1]?.startsWith(i18n.t("preferences.storage.formatCount", { count: 5, format: "VST3" }))).toBe(true);
    expect(container.textContent).toContain("/Library/Audio/Plug-Ins/VST3");
  });

  it("shows cache disk usage without double-counting open files and rescans or clears unused files", async () => {
    const mib = 1024 * 1024;
    const pcm: NonNullable<StorageReport["clip_pcm"]> = {
      decoded: {
        dir: "/cache/decoded",
        cached_bytes: 20 * mib,
        open_cached_bytes: 5 * mib,
        live_temporary_bytes: 3 * mib,
        temporary_bytes: 5 * mib,
        budget_bytes: 100 * mib,
      },
      processed: {
        dir: "/cache/processed",
        cached_bytes: 7 * mib,
        open_cached_bytes: 0,
        live_temporary_bytes: 0,
        budget_bytes: 80 * mib,
      },
    };
    invokeMock.mockImplementation(async (command) => {
      if (command === "storage_report") return report({ clip_pcm: pcm });
      if (command === "storage_scan") {
        return { ...pcm, decoded: { ...pcm.decoded, live_temporary_bytes: 0, temporary_bytes: 0 } };
      }
      if (command === "clear_clip_pcm_cache") {
        return {
          decoded: { ...pcm.decoded, cached_bytes: 5 * mib, live_temporary_bytes: 0, temporary_bytes: 0 },
          processed: { ...pcm.processed, cached_bytes: 0 },
        };
      }
      return undefined;
    });
    const { container } = await renderPage();
    const block = container.querySelector(".preferences-clip-cache")!;
    expect(block.querySelector(".preferences-size")?.textContent).toBe("32.0 MB");
    expect(block.textContent).toContain(i18n.t("preferences.storage.clipCacheUsage", {
      cached: "20.0 MB", open: "5.0 MB", temporary: "5.0 MB", playing: "3.0 MB", budget: "100.0 MB",
    }));
    fireEvent.click(block.querySelector(".preferences-scan")!);
    await vi.waitFor(() => {
      expectInvoked("storage_scan", { section: "clip_pcm" });
      expect(block.querySelector(".preferences-size")?.textContent).toBe("27.0 MB");
    });
    const clear = block.querySelector(".preferences-clear-clip-cache")!;
    askDialogMock.mockResolvedValueOnce(false);
    fireEvent.click(clear);
    await vi.waitFor(() => expect(askDialogMock).toHaveBeenCalledTimes(1));
    expect(invokeMock.mock.calls.some(([command]) => command === "clear_clip_pcm_cache")).toBe(false);
    askDialogMock.mockResolvedValueOnce(true);
    fireEvent.click(clear);
    await vi.waitFor(() => {
      expectInvoked("clear_clip_pcm_cache");
      expect(block.querySelector(".preferences-size")?.textContent).toBe("5.0 MB");
    });
  });

  it("shows the sample cache size, clears it, and opens the folder", async () => {
    askDialogMock.mockResolvedValue(true);
    const { container } = await renderPage();

    expect(container.querySelector(".preferences-sample-count")?.textContent).toBe(
      i18n.t("preferences.storage.sampleUsage", { files: 4, size: "3.0 MB" }),
    );

    fireEvent.click(container.querySelector(".preferences-open-samples")!);
    await vi.waitFor(() =>
      expectInvoked("open_storage_folder", { path: "/Users/me/song/media/samples" }),
    );

    fireEvent.click(container.querySelector(".preferences-clear-samples")!);
    await vi.waitFor(() => expect(cleared).toBe(true));
    await vi.waitFor(() =>
      expect(container.querySelector(".preferences-sample-count")?.textContent).toBe(
        i18n.t("preferences.storage.sampleUsage", { files: 0, size: "0.0 MB" }),
      ),
    );
    expect(container.querySelector(".preferences-cleared")?.textContent).toBe(
      i18n.t("preferences.storage.cleared"),
    );
  });

  it("leaves the sample cache alone when the operator cancels", async () => {
    askDialogMock.mockResolvedValue(false);
    const { container } = await renderPage();

    fireEvent.click(container.querySelector(".preferences-clear-samples")!);
    await vi.waitFor(() => expect(askDialogMock).toHaveBeenCalled());
    expect(askDialogMock.mock.calls[0][0]).toBe(
      i18n.t("preferences.storage.clearSamplesConfirm", { files: 3, size: "1.0 KiB" }),
    );
    expect(cleared).toBe(false);
    expect(
      invokeMock.mock.calls.some(([command, args]) => command === "review_project_media" && !!args?.confirmation),
    ).toBe(false);
  });

  it("does not ask for confirmation when there are no candidates", async () => {
    const { container } = await renderPage();
    invokeMock.mockResolvedValueOnce({ files: 0, bytes: 0, review: "empty" });
    fireEvent.click(container.querySelector(".preferences-review-prints")!);
    await vi.waitFor(() => expect(container.textContent).toContain(i18n.t("preferences.storage.mediaEmpty")));
    expect(askDialogMock).not.toHaveBeenCalled();
    expect(cleared).toBe(false);
  });

  it("reports a stale confirmation without retrying the deletion", async () => {
    const { container } = await renderPage();
    askDialogMock.mockResolvedValueOnce(true);
    invokeMock.mockResolvedValueOnce({ files: 3, bytes: 1024, review: "old" })
      .mockRejectedValueOnce(new Error("Review unused files again."));
    fireEvent.click(container.querySelector(".preferences-clear-samples")!);
    await vi.waitFor(() => expect(container.querySelector(".preferences-error")?.textContent)
      .toContain("Review unused files again."));
    expect(invokeMock.mock.calls.filter(([cmd]) => cmd === "review_project_media")).toHaveLength(2);
    expect(storageStore.clearing()).toBe(false);
    expect(cleared).toBe(false);
  });

  it("reviews generated prints separately and submits only the confirmed review", async () => {
    askDialogMock.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
    const { container } = await renderPage();
    const review = container.querySelector<HTMLButtonElement>(".preferences-review-prints")!;
    fireEvent.click(review);
    await vi.waitFor(() => expect(askDialogMock).toHaveBeenCalledTimes(1));
    expectInvoked("review_project_media", { kind: "prints", confirmation: null });
    expect(askDialogMock.mock.calls[0][0]).toBe(
      i18n.t("preferences.storage.clearPrintsConfirm", { files: 3, size: "1.0 KiB" }),
    );
    expect(cleared).toBe(false);
    fireEvent.click(review);
    await vi.waitFor(() => expectInvoked("review_project_media", { kind: "prints", confirmation: "checked" }));
    expect(invokeMock).not.toHaveBeenCalledWith("storage_scan", { section: "samples" });
  });

  it("clears old conversation history after confirming", async () => {
    askDialogMock.mockResolvedValue(true);
    const { container } = await renderPage();

    fireEvent.click(container.querySelector(".preferences-clear-history")!);
    await vi.waitFor(() => expect(askDialogMock).toHaveBeenCalled());
    expect(askDialogMock.mock.calls[0][0]).toBe(
      i18n.t("preferences.storage.clearHistoryConfirm"),
    );
    await vi.waitFor(() =>
      expect(container.querySelector(".preferences-history-cleared")).toBeTruthy(),
    );
    expect(clearedHistory).toBe(true);
  });

  it("leaves conversation history alone when the operator cancels", async () => {
    askDialogMock.mockResolvedValue(false);
    const { container } = await renderPage();

    fireEvent.click(container.querySelector(".preferences-clear-history")!);
    await vi.waitFor(() => expect(askDialogMock).toHaveBeenCalled());
    expect(clearedHistory).toBe(false);
  });

  it("states that the sample cache needs a saved project", async () => {
    storageStore.reset();
    invokeMock.mockReset();
    mockStorage(report({ samples: { dir: null, files: 0, bytes: 0 } }));
    const { container } = await renderPage();

    expect(container.querySelector(".preferences-sample-count")?.textContent).toBe(
      i18n.t("preferences.storage.noProject"),
    );
    expect(container.querySelector(".preferences-clear-samples")).toBeNull();
  });

  it("shows both audition directories with their budget and purges them after a confirmation", async () => {
    askDialogMock.mockResolvedValue(true);
    const { container } = await renderPage();

    const media = container.querySelector(".preferences-audition-media");
    const renders = container.querySelector(".preferences-audition-renders");
    expect(media?.textContent).toContain("/ai/sessions/audition-media");
    expect(renders?.textContent).toContain("/ai/sessions/audition-renders");
    expect(media?.textContent).toContain(
      i18n.t("preferences.storage.auditionUsage", {
        files: 2,
        size: "1.9 MB",
        budget: "256.0 MB",
      }),
    );
    expect(renders?.textContent).toContain(
      i18n.t("preferences.storage.auditionUsage", {
        files: 1,
        size: "1.4 MB",
        budget: "256.0 MB",
      }),
    );

    fireEvent.click(container.querySelector(".preferences-clear-auditions")!);
    await vi.waitFor(() => expect(askDialogMock).toHaveBeenCalled());
    await vi.waitFor(() => expect(clearedAuditions).toBe(true));
    await vi.waitFor(() =>
      expect(container.querySelector(".preferences-audition-media")?.textContent).toContain(
        i18n.t("preferences.storage.auditionUsage", {
          files: 0,
          size: "0.0 MB",
          budget: "256.0 MB",
        }),
      ),
    );
    expect(container.querySelector(".preferences-auditions-cleared")?.textContent).toBe(
      i18n.t("preferences.storage.auditionsCleared"),
    );
  });

  it("lists project data by project, gone data first, and removes only gone items after a confirmation", async () => {
    const projectData: NonNullable<StorageReport["project_data"]> = {
      stale_after_days: 30,
      total_bytes: 7 * 1024 * 1024,
      items: [
        { kind: "note", key: "aaaaaaaaaaaaaaaa", path: "/songs/live.ocp", bytes: 1024 * 1024, count: 1, gone: false, due: false },
        { kind: "history", key: "aaaaaaaaaaaaaaaa", path: "/songs/live.ocp", bytes: 2 * 1024 * 1024, count: 4, gone: false, due: false },
        { kind: "history", key: "bbbbbbbbbbbbbbbb", path: "/songs/old.ocp", bytes: 3 * 1024 * 1024, count: 9, gone: true, due: true },
        { kind: "recovery", key: "bbbbbbbbbbbbbbbb", path: "/songs/old.ocp", bytes: 1024 * 1024, count: 2, gone: true, due: false },
      ],
    };
    const removed: unknown[] = [];
    invokeMock.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "storage_report") return report({ project_data: projectData });
      if (command === "remove_project_data") {
        removed.push(args);
        return { ...projectData, items: projectData.items.filter((item) => item.kind !== "history" || !item.gone) };
      }
      return undefined;
    });
    const { container } = await renderPage();
    const block = container.querySelector(".preferences-project-data")!;
    expect(block.textContent).toContain(i18n.t("preferences.storage.projectDataHint", { days: 30 }));
    const groups = [...block.querySelectorAll(".preferences-data-group")];
    expect(groups.map((group) => group.querySelector(".preferences-path")?.textContent))
      .toEqual(["/songs/old.ocp", "/songs/live.ocp"]);
    expect([...groups[1].querySelectorAll(".preferences-data-row")].map((row) => row.getAttribute("data-kind")))
      .toEqual(["history", "note"]);
    // The open or present project offers no removal.
    expect(groups[1].querySelector(".preferences-remove-data")).toBeNull();
    expect(groups[0].textContent).toContain(i18n.t("preferences.storage.dataDue"));
    expect(groups[0].textContent).toContain(i18n.t("preferences.storage.dataGone"));

    const remove = groups[0].querySelector('[data-kind="history"] .preferences-remove-data')!;
    askDialogMock.mockResolvedValueOnce(false);
    fireEvent.click(remove);
    await vi.waitFor(() => expect(askDialogMock).toHaveBeenCalledTimes(1));
    expect(removed).toEqual([]);
    askDialogMock.mockResolvedValueOnce(true);
    fireEvent.click(remove);
    await vi.waitFor(() => expect(removed).toEqual([{ kind: "history", key: "bbbbbbbbbbbbbbbb" }]));
    await vi.waitFor(() =>
      expect(container.querySelector('.preferences-data-group [data-kind="history"] .preferences-remove-data')).toBeNull(),
    );
  });

  it("lists the other app folders with their usage and rescans them", async () => {
    const folders: NonNullable<StorageReport["app_folders"]> = [
      { id: "runtimes", path: "/config/runtimes", files: 3, bytes: 2 * 1024 * 1024 },
      { id: "logs", path: "/config/logs", files: 0, bytes: 0 },
    ];
    invokeMock.mockImplementation(async (command: string) => {
      if (command === "storage_report") return report({ app_folders: folders });
      if (command === "storage_scan") return [{ ...folders[0], files: 1, bytes: 1024 * 1024 }];
      return undefined;
    });
    const { container } = await renderPage();
    const block = container.querySelector(".preferences-app-folders")!;
    const runtimes = block.querySelector('[data-folder="runtimes"]')!;
    expect(runtimes.textContent).toContain(i18n.t("preferences.storage.folder.runtimes"));
    expect(runtimes.textContent).toContain(i18n.t("preferences.storage.folderUsage", { files: 3, size: "2.0 MiB" }));
    expect(block.querySelector<HTMLButtonElement>('[data-folder="logs"] .preferences-open-folder')?.disabled).toBe(true);
    fireEvent.click(runtimes.querySelector(".preferences-open-folder")!);
    await vi.waitFor(() => expectInvoked("open_storage_folder", { path: "/config/runtimes" }));
    fireEvent.click(block.querySelector(".preferences-scan")!);
    await vi.waitFor(() => {
      expectInvoked("storage_scan", { section: "app_folders" });
      expect(container.querySelector('[data-folder="logs"]')).toBeNull();
    });
  });

  it("counts the vocal cache in the clip cache size", async () => {
    const mib = 1024 * 1024;
    const empty = { dir: null, cached_bytes: 0, open_cached_bytes: 0, live_temporary_bytes: 0, budget_bytes: 0 };
    invokeMock.mockImplementation(async (command: string) => {
      if (command === "storage_report") {
        return report({
          clip_pcm: {
            decoded: empty,
            processed: empty,
            vocal: { dir: "/cache/vocal", files: 2, bytes: 4 * mib, budget_bytes: 1024 * mib },
          },
        });
      }
      return undefined;
    });
    const { container } = await renderPage();
    const block = container.querySelector(".preferences-clip-cache")!;
    expect(block.querySelector(".preferences-size")?.textContent).toBe("4.0 MB");
    expect(block.querySelector(".preferences-vocal-cache")?.textContent).toContain(
      i18n.t("preferences.storage.vocalCacheUsage", { files: 2, size: "4.0 MB", budget: "1024.0 MB" }),
    );
    expect(block.querySelector<HTMLButtonElement>(".preferences-clear-clip-cache")?.disabled).toBe(false);
  });

  it("shows the preferences file path", async () => {
    const { container } = await renderPage();

    expect(container.textContent).toContain("/Users/me/.opencompose/gui-settings.yaml");
    expect(container.querySelector(".preferences-export-btn")).toBeTruthy();
    expect(container.querySelector(".preferences-import-btn")).toBeTruthy();
  });
});
