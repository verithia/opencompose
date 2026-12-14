import type { Page } from "@playwright/test";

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
