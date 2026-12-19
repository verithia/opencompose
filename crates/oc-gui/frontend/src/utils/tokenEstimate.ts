// The heuristic assigns one unit to narrow characters and four to wide
// ones. Round only at the end so splitting a source never changes the count.
export const CHARACTERS_PER_TOKEN = 4;
const WIDE = /[\u3040-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff\uac00-\ud7af]/;

export function tokenUnits(text: string): number {
  let units = 0;
  for (const character of text) units += WIDE.test(character) ? CHARACTERS_PER_TOKEN : 1;
  return units;
}

export function estimateTokens(text: string): number {
  return Math.ceil(tokenUnits(text) / CHARACTERS_PER_TOKEN);
}

/** Keep at most the current source. Rejected or superseded replies must
 * never change the estimate for the installed publication. */
export function sourceCounter(count = tokenUnits) {
  let current: { text: string; units: number } | undefined;
  const pending = new WeakMap<object, number>();
  return {
    read(text: string) {
      if (current?.text !== text) current = { text, units: count(text) };
      return current.units;
    },
    // The edit reader has already verified UTF-16 boundaries and ordering.
    prepare(reply: object, before: string, edits: readonly [number, number, string][]) {
      if (!current || current.text !== before) return;
      let units = current.units;
      let cursor = 0;
      for (const [retain, remove, insert] of edits) {
        const start = cursor + retain;
        cursor = start + remove;
        units += count(insert) - count(before.slice(start, cursor));
      }
      pending.set(reply, units);
    },
    install(reply: object, text: string) {
      const units = pending.get(reply);
      pending.delete(reply);
      if (units !== undefined) current = { text, units };
      else if (current?.text !== text) current = undefined;
    },
  };
}

export const projectTokens = sourceCounter();
