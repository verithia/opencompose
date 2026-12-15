import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import type { Page } from "@playwright/test";
import { capture, withLayoutDiagnostics, writePassingLayoutArtifact } from "./capture";

const transient = new Error("page.screenshot: Protocol error (Page.captureScreenshot): Unable to capture screenshot");
let artifactDir: string | undefined;

function tempArtifactDir() {
  artifactDir = mkdtempSync(path.join(tmpdir(), "oc-layout-"));
  return artifactDir;
}

function fixture() {
  const png = new Uint8Array(24);
  const header = new DataView(png.buffer);
  png.set([137, 80, 78, 71, 13, 10, 26, 10]);
  header.setUint32(16, 1280);
  header.setUint32(20, 860);
  const screenshot = vi.fn().mockResolvedValue(png);
  const evaluate = vi.fn().mockResolvedValue(undefined);
  const close = vi.fn().mockResolvedValue(undefined);
  const viewportSize = () => ({ width: 1280, height: 860 });
  const page = { screenshot, evaluate, viewportSize, close } as unknown as Page;
  return { page, screenshot, evaluate, close, png };
}

afterEach(() => {
  if (artifactDir) {
    rmSync(artifactDir, { recursive: true, force: true });
    artifactDir = undefined;
  }
  vi.unstubAllEnvs();
  vi.restoreAllMocks();
});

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

it("runs passing artifact work only when a directory is configured", async () => {
  const write = vi.fn();
  vi.stubEnv("OCP_LAYOUT_ARTIFACT_DIR", undefined);
  await writePassingLayoutArtifact("fixture.html", write);
  expect(write).not.toHaveBeenCalled();

  const dir = tempArtifactDir();
  vi.stubEnv("OCP_LAYOUT_ARTIFACT_DIR", dir);
  await writePassingLayoutArtifact("fixture.html", write);
  expect(write).toHaveBeenCalledExactlyOnceWith(path.join(dir, "fixture.html"));
});

it("captures before closing and rethrows the original check error", async () => {
  const { page, screenshot, close } = fixture();
  const error = new Error("layout assertion");
  const check = vi.fn().mockRejectedValue(error);
  let started!: () => void;
  const capturing = new Promise<void>(resolve => { started = resolve; });
  let finish!: () => void;
  const pendingCapture = new Promise<void>(resolve => { finish = resolve; });
  screenshot.mockImplementationOnce(() => {
    started();
    return pendingCapture;
  });
  const dir = tempArtifactDir();
  vi.stubEnv("OCP_LAYOUT_FAILURE_ARTIFACT_DIR", dir);
  vi.spyOn(console, "info").mockImplementation(() => {});
  const result = expect(withLayoutDiagnostics(page, () => "fixture", check)).rejects.toBe(error);
  await capturing;
  expect(close).not.toHaveBeenCalled();
  finish();
  await result;
  expect(screenshot).toHaveBeenCalledExactlyOnceWith({
    path: path.join(dir, "fixture-failure.png"),
    type: "png",
    animations: "disabled",
    timeout: 5_000,
  });
  expect(close).toHaveBeenCalledOnce();
  expect(check).toHaveBeenCalledOnce();
});

it("keeps the check error when both screenshot and close fail", async () => {
  const { page, screenshot, close } = fixture();
  const error = new Error("layout assertion");
  screenshot.mockRejectedValue(new Error("compositor unavailable"));
  close.mockRejectedValue(new Error("browser unavailable"));
  vi.stubEnv("OCP_LAYOUT_FAILURE_ARTIFACT_DIR", tempArtifactDir());
  vi.spyOn(console, "warn").mockImplementation(() => {});
  await expect(withLayoutDiagnostics(page, () => "fixture", () => Promise.reject(error))).rejects.toBe(error);
  expect(screenshot).toHaveBeenCalledOnce();
  expect(close).toHaveBeenCalledOnce();
});
