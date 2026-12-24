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

const sizes = { min_width: 640, max_width: 1920, min_height: 360, max_height: 1080 };
const choices = {
  defaults: { video: { mode: "quality", crf: 20 }, audio_kbps: 192 },
  quality_levels: [23, 20, 17],
  audio_kbps: [128, 192, 256, 320],
  min_video_kbps: 250,
  max_video_kbps: 50000,
  initial_video_kbps: 4000,
};

describe("PlaythroughDialog", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.restoreAllMocks();
    i18n.setLocale("en");
    playthroughStore.close();
    mocks.listen.mockResolvedValue(() => {});
    mocks.playthroughCapabilities.mockResolvedValue({ available: true, encoder: "libx264", sizes, encoding: choices, reason: null });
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
      encoding: choices.defaults,
    });

    vi.spyOn(store, "transport").mockReturnValue({ ...store.transport(), duration_seconds: 11 });
    const onClose = vi.fn();
    const { container, findByText, getByText } = render(() => <PlaythroughDialog onClose={onClose} />);
    expect(container.textContent).toContain("Estimated arrangement length 0:11.");
    expect(container.textContent).toContain("audio tails");

    // Choose 1080p and 60 fps.
    await fireEvent.click(getByText("1080p"));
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
      encoding: choices.defaults,
    });
    expect(container.textContent).toContain("1920 × 1080 · 60 fps");
    expect(container.textContent).toContain("CRF 20");
    expect(container.textContent).toContain("192 kbps");
    expect(getByText("0:13")).toBeInTheDocument();
    expect(container.textContent).not.toContain("Estimated arrangement length");

    const showBtn = container.querySelector(".export-audio-show-file") as HTMLButtonElement;
    await fireEvent.click(showBtn);
    expect(mocks.revealExport).toHaveBeenCalledWith("/tmp/demo-playthrough.mp4");
  });

  it("validates typed targets, updates the estimate and preserves choices across mode switches", async () => {
    vi.spyOn(store, "transport").mockReturnValue({ ...store.transport(), duration_seconds: 8 });
    mocks.save.mockResolvedValue("/tmp/target.mp4");
    const view = render(() => <PlaythroughDialog onClose={() => {}} />);
    const quality = await view.findByRole("radio", { name: "Standard · 20" });
    await fireEvent.keyDown(quality, { key: "ArrowRight" });
    const high = view.getByRole("radio", { name: "High · 17" });
    expect(high).toHaveFocus();
    expect(high).toHaveAttribute("aria-checked", "true");
    await fireEvent.click(view.getByRole("radio", { name: "256" }));
    await fireEvent.click(view.getByRole("radio", { name: "Target bitrate" }));
    const input = () => view.getByRole("spinbutton", { name: "Video bitrate" });
    await fireEvent.click(view.getByRole("button", { name: "Choose…" }));
    const record = view.getByRole("button", { name: "Record MP4" });
    await waitFor(() => expect(record).toBeEnabled());
    for (const value of ["", "249", "250.5", "50001"]) {
      await fireEvent.input(input(), { target: { value } });
      expect(record).toBeDisabled();
      expect(input()).toHaveAttribute("aria-invalid", "true");
      expect(view.container.textContent).not.toContain("MiB");
    }
    expect(mocks.beginAudioExport).not.toHaveBeenCalled();
    await fireEvent.input(input(), { target: { value: "2000" } });
    expect(view.container.textContent).toContain("2.2 MiB");
    await fireEvent.click(view.getByRole("radio", { name: "Constant quality" }));
    expect(view.container.textContent).not.toContain("MiB");
    expect(view.getByRole("radio", { name: "High · 17" })).toHaveAttribute("aria-checked", "true");
    await fireEvent.click(view.getByRole("radio", { name: "Target bitrate" }));
    expect(input()).toHaveValue(2000);
    mocks.exportPlaythrough.mockRejectedValueOnce(new Error("file busy"));
    await fireEvent.click(record);
    await waitFor(() => expect(mocks.exportPlaythrough).toHaveBeenCalledWith(expect.objectContaining({
      encoding: { video: { mode: "target", kbps: 2000 }, audio_kbps: 256 },
    })));
    await view.findByText(/file busy/);
    expect(input()).toHaveValue(2000);
  });

  it("only offers modes the encoder supports and waits for its capabilities", async () => {
    mocks.save.mockResolvedValue("/tmp/auto.mp4");
    let ready!: (value: unknown) => void;
    mocks.playthroughCapabilities.mockReturnValue(new Promise((resolve) => { ready = resolve; }));
    const view = render(() => <PlaythroughDialog onClose={() => {}} />);
    await fireEvent.click(view.getByRole("button", { name: "Choose…" }));
    await view.findByText("/tmp/auto.mp4");
    const record = view.getByRole("button", { name: "Record MP4" });
    expect(record).toBeDisabled();
    ready({ available: true, encoder: "mpeg4", sizes, encoding: {
      ...choices, quality_levels: [], defaults: { video: { mode: "automatic" }, audio_kbps: 192 },
    } });
    await view.findByRole("radio", { name: "Automatic" });
    expect(record).toBeEnabled();
    expect(view.container.textContent).not.toContain("CRF");
    await fireEvent.click(view.getByRole("radio", { name: "Target bitrate" }));
    expect(view.getByRole("spinbutton")).toHaveValue(4000);
  });

  it("accepts exact custom dimensions and refuses fractional, odd or out-of-bounds pixels", async () => {
    mocks.save.mockResolvedValue("/tmp/square.mp4");
    const view = render(() => <PlaythroughDialog onClose={() => {}} />);
    await fireEvent.click(view.getByRole("button", { name: "Choose…" }));
    await view.findByText("/tmp/square.mp4");
    await fireEvent.click(view.getByRole("radio", { name: "1080p" }));
    await fireEvent.click(view.getByRole("radio", { name: "Custom" }));
    const record = view.getByRole("button", { name: "Record MP4" });
    const width = view.getByRole("spinbutton", { name: "Width" });
    const height = view.getByRole("spinbutton", { name: "Height" });
    expect(width).toHaveValue(1920);
    expect(height).toHaveValue(1080);
    for (const value of ["", "642.5", "639", "641", "1922"]) {
      await fireEvent.input(width, { target: { value } });
      expect(record).toBeDisabled();
      expect(width).toHaveAttribute("aria-invalid", "true");
    }
    expect(view.container.textContent).toContain("Width 640–1920, height 360–1080");
    await fireEvent.input(width, { target: { value: "1080" } });
    await fireEvent.input(height, { target: { value: "1081" } });
    expect(record).toBeDisabled();
    await fireEvent.input(height, { target: { value: "1080" } });
    expect(record).toBeEnabled();
    mocks.exportPlaythrough.mockRejectedValueOnce(new Error("file busy"));
    await fireEvent.click(record);
    await waitFor(() => expect(mocks.exportPlaythrough).toHaveBeenCalledWith(
      expect.objectContaining({ width: 1080, height: 1080 }),
    ));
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
