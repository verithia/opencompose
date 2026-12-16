import { expect, it } from "vitest";
import { ClipSpanIndex } from "../../utils/clipSpanIndex";

it("queries only intersecting snapshot spans without rereading them", () => {
  const spans = [
    { start: 0, end: 4 },
    { start: 10, end: 12 },
    { start: 11, end: 30 },
    { start: 40, end: 41 },
  ];
  const index = new ClipSpanIndex(spans);
  let reads = 0;
  for (const item of spans) {
    for (const field of ["start", "end"] as const) {
      const value = item[field];
      Object.defineProperty(item, field, { configurable: true, get() { reads++; return value; } });
    }
  }
  expect(index.query(5, 11)).toEqual([1, 2]);
  expect(index.query(20, 39)).toEqual([2]);
  expect(index.query(31, 39)).toEqual([]);
  expect(reads).toBe(0);
});
