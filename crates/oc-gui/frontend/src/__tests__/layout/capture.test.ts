import { expect, it, vi } from "vitest";
import type { Page } from "@playwright/test";
import { capture } from "./capture";

const transient = new Error("page.screenshot: Protocol error (Page.captureScreenshot): Unable to capture screenshot");

function fixture() {
  const png = new Uint8Array(24);
  const header = new DataView(png.buffer);
  png.set([137, 80, 78, 71, 13, 10, 26, 10]);
  header.setUint32(16, 1280);
  header.setUint32(20, 860);
  const screenshot = vi.fn().mockResolvedValue(png);
  const evaluate = vi.fn().mockResolvedValue(undefined);
  const viewportSize = () => ({ width: 1280, height: 860 });
  const page = { screenshot, evaluate, viewportSize } as unknown as Page;
  return { page, screenshot, evaluate, png };
}

it("retries the same full-page shot once after Chromium missed a frame", async () => {
  const { page, screenshot, evaluate } = fixture();
  screenshot.mockRejectedValueOnce(transient);
  await capture(page, "example.png", true);
  expect(evaluate).toHaveBeenCalledOnce();
  expect(screenshot).toHaveBeenCalledTimes(2);
  expect(screenshot.mock.calls[1]).toEqual(screenshot.mock.calls[0]);
});

it("propagates persistent capture errors and unrelated failures", async () => {
  const { page, screenshot } = fixture();
  screenshot.mockRejectedValue(transient);
  await expect(capture(page, "example.png")).rejects.toBe(transient);
  expect(screenshot).toHaveBeenCalledTimes(2);
  const refused = new Error("write failed");
  screenshot.mockClear().mockRejectedValue(refused);
  await expect(capture(page, "example.png")).rejects.toBe(refused);
  expect(screenshot).toHaveBeenCalledOnce();
});

it("rejects a cropped frame without retrying", async () => {
  const { page, screenshot, png } = fixture();
  new DataView(png.buffer).setUint32(20, 40);
  await expect(capture(page, "example.png", true)).rejects.toThrow("full viewport PNG");
  expect(screenshot).toHaveBeenCalledOnce();
});
