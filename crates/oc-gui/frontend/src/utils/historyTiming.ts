/** Keep the latest sample per phase in the webview's User Timing track. */
export function measureHistory(phase: string, start: number, detail?: string): void {
  const name = `history:${phase}`;
  performance.clearMeasures?.(name);
  performance.measure?.(name, { start, detail });
}
