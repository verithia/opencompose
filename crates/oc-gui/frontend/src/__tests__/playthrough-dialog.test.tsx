import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@solidjs/testing-library";

const mocks = vi.hoisted(() => ({
  save: vi.fn(),
  listen: vi.fn(),
  playthroughCapabilities: vi.fn(),
  beginAudioExport: vi.fn(),
  exportPlaythrough: vi.fn(),
  cancelExport: vi.fn(),
  exportTargetExists: vi.fn(),
  revealExport: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  save: mocks.save,
  open: vi.fn(),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: mocks.listen,
}));

vi.mock("../stores/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../stores/api")>();
  return {
    ...actual,
    playthroughCapabilities: mocks.playthroughCapabilities,
    beginAudioExport: mocks.beginAudioExport,
    exportPlaythrough: mocks.exportPlaythrough,
    cancelExport: mocks.cancelExport,
    exportTargetExists: mocks.exportTargetExists,
    revealExport: mocks.revealExport,
  };
});

import { PlaythroughDialog } from "../components/PlaythroughDialog";
import { i18n } from "../stores/i18n";
import { playthroughStore } from "../stores/playthrough";
import { store } from "../stores/project";
import { RenderAudioError } from "../stores/transportApi";

describe("PlaythroughDialog", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.restoreAllMocks();
    i18n.setLocale("en");
    playthroughStore.close();
    mocks.listen.mockResolvedValue(() => {});
    mocks.playthroughCapabilities.mockResolvedValue({ available: true, encoder: "libx264", reason: null });
    mocks.beginAudioExport.mockResolvedValue("exp-42");
    mocks.exportTargetExists.mockResolvedValue(false);
    mocks.cancelExport.mockResolvedValue(true);
    mocks.revealExport.mockResolvedValue(undefined);
  });

  afterEach(() => {
    cleanup();
    i18n.setLocale("en");
  });

  it("records a project playthrough MP4 and shows finished metadata", async () => {
    mocks.save.mockResolvedValue("/tmp/demo-playthrough.mp4");
    mocks.exportPlaythrough.mockResolvedValue({
      path: "/tmp/demo-playthrough.mp4",
      bytes: 1_048_576,
      duration_seconds: 12.5,
      width: 1920,
      height: 1080,
      fps: 60,
      frames: 750,
      sample_rate: 48000,
    });

    vi.spyOn(store, "transport").mockReturnValue({ ...store.transport(), duration_seconds: 11 });
    const onClose = vi.fn();
    const { container, findByText, getByText } = render(() => <PlaythroughDialog onClose={onClose} />);
    expect(container.textContent).toContain("Estimated arrangement length 0:11.");
    expect(container.textContent).toContain("audio tails");

    // Choose 1080p and 60 fps.
    await fireEvent.click(getByText("1920 × 1080 (1080p)"));
    await fireEvent.click(getByText("60 fps"));

    const chooseBtn = container.querySelector(".playthrough-choose-file") as HTMLButtonElement;
    await fireEvent.click(chooseBtn);
    await waitFor(() => expect(container.textContent).toContain("/tmp/demo-playthrough.mp4"));

    const recordBtn = container.querySelector(".playthrough-confirm") as HTMLButtonElement;
    expect(recordBtn.disabled).toBe(false);
    await fireEvent.click(recordBtn);

    await findByText("Playthrough saved");
    expect(mocks.exportPlaythrough).toHaveBeenCalledWith({
      output_path: "/tmp/demo-playthrough.mp4",
      export_id: "exp-42",
      width: 1920,
      height: 1080,
      fps: 60,
    });
    expect(container.textContent).toContain("1920 × 1080 · 60 fps");
    expect(getByText("0:13")).toBeInTheDocument();
    expect(container.textContent).not.toContain("Estimated arrangement length");

    const showBtn = container.querySelector(".export-audio-show-file") as HTMLButtonElement;
    await fireEvent.click(showBtn);
    expect(mocks.revealExport).toHaveBeenCalledWith("/tmp/demo-playthrough.mp4");
  });

  it("refuses recording upfront when FFmpeg is unavailable", async () => {
    mocks.playthroughCapabilities.mockResolvedValue({
      available: false,
      encoder: null,
      reason: "FFmpeg not found",
    });
    const { container } = render(() => <PlaythroughDialog onClose={() => {}} />);
    await waitFor(() => expect(container.textContent).toContain("FFmpeg not found"));
    const recordBtn = container.querySelector(".playthrough-confirm") as HTMLButtonElement;
    expect(recordBtn.disabled).toBe(true);
  });

  it("handles cancellation cleanly and returns to options", async () => {
    mocks.save.mockResolvedValue("/tmp/cancel-test.mp4");
    let rejectExport!: (err: unknown) => void;
    mocks.exportPlaythrough.mockImplementation(
      () => new Promise((_, reject) => {
        rejectExport = reject;
      }),
    );

    const { container } = render(() => <PlaythroughDialog onClose={() => {}} />);
    await fireEvent.click(container.querySelector(".playthrough-choose-file") as HTMLButtonElement);
    await waitFor(() => expect(container.textContent).toContain("/tmp/cancel-test.mp4"));
    await fireEvent.click(container.querySelector(".playthrough-confirm") as HTMLButtonElement);

    await waitFor(() => expect(container.querySelector(".export-audio-cancel")).not.toBeNull());
    await fireEvent.click(container.querySelector(".export-audio-cancel") as HTMLButtonElement);
    expect(mocks.cancelExport).toHaveBeenCalledWith("exp-42");

    rejectExport(new RenderAudioError("cancelled", "Export cancelled at encoding"));
    await waitFor(() => expect(container.textContent).toContain("Export cancelled at encoding"));
  });

  it("localizes Project Playthrough as 工程走带 in Simplified Chinese", () => {
    i18n.setLocale("zh-Hans");
    expect(i18n.t("toolbar.recordPlaythrough")).toBe("录制工程走带");
    expect(i18n.t("playthrough.title")).toBe("录制工程走带");
    expect(i18n.t("playthrough.finished")).toBe("工程走带已保存");

    i18n.setLocale("zh-Hant");
    expect(i18n.t("toolbar.recordPlaythrough")).toBe("錄製專案走帶");
  });
});
