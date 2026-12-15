import { mkdirSync } from "node:fs";
import path from "node:path";
import type { Page } from "@playwright/test";

export async function writePassingLayoutArtifact(name: string, write: (file: string) => void | Promise<unknown>) {
  const dir = process.env.OCP_LAYOUT_ARTIFACT_DIR;
  if (!dir) return;
  mkdirSync(dir, { recursive: true });
  await write(path.join(dir, name));
}

/** Capture the failed page before cleanup and preserve the original check error. */
export async function withLayoutDiagnostics(page: Page, name: () => string, check: () => Promise<void>) {
  try {
    await check();
  } catch (error) {
    try {
      const dir = process.env.OCP_LAYOUT_FAILURE_ARTIFACT_DIR
        || path.resolve(process.cwd(), "../../../private/layout-check/failures");
      mkdirSync(dir, { recursive: true });
      const file = path.join(dir, `${name()}-failure.png`);
      await page.screenshot({ path: file, type: "png", animations: "disabled", timeout: 5_000 });
      console.info(`Saved layout failure screenshot to ${file}`);
    } catch (captureError) {
      console.warn("Could not capture the failed layout.", captureError);
    }
    try {
      await page.close();
    } catch (closeError) {
      console.warn("Could not close the failed layout page.", closeError);
    }
    throw error;
  }
  await page.close();
}

// Chromium can finish layout and font loading before the compositor has a
// surface to read. Keep the same page and scroll position for one more paint.
// Never retry the layout assertions, a navigation failure or a write error.
export async function capture(page: Page, path: string, fullPage = false) {
  const snapshot = () => page.screenshot({ path, fullPage, type: "png" });
  const png = await snapshot().catch(async (error: unknown) => {
    if (!(error instanceof Error) ||
      !error.message.includes("Protocol error (Page.captureScreenshot): Unable to capture screenshot")) throw error;
    await page.evaluate(() => new Promise<void>(done =>
      requestAnimationFrame(() => requestAnimationFrame(() => done()))));
    return snapshot();
  });
  const viewport = page.viewportSize();
  const header = new DataView(png.buffer, png.byteOffset, png.byteLength);
  if (!viewport || png.byteLength < 24 || header.getUint32(0) !== 0x89504e47 ||
    header.getUint32(4) !== 0x0d0a1a0a ||
    header.getUint32(16) !== viewport.width ||
    (fullPage ? header.getUint32(20) < viewport.height : header.getUint32(20) !== viewport.height)) {
    throw new Error("Expected a full viewport PNG at " + path);
  }
}
