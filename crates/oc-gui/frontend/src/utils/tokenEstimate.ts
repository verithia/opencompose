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
