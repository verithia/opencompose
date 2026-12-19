import { expect, it } from "vitest";
import { createOcpHighlighter } from "../editor/highlight";
import { editText, type TextEdit } from "../stores/editSubtree";
import { installSourceEdit, prepareSourceEdit } from "../utils/sourcePublication";

it.each([
  ["a\nb\nc", [[1, 1, ""], [0, 1, "b\nx\n"]]],
  ["a\nb\nc", [[1, 1, ""], [1, 1, ""]]],
  ["a\nb\nc", [[0, 2, ""], [3, 0, "\nlast"]]],
  ["a\nb\nc", [[0, 0, "first\n"], [5, 0, "last"]]],
  ["a\nb\nc\n", [[0, 0, "first\n"], [6, 0, "last"]]],
  ["a\nb\nc", [[0, 1, ""], [0, 4, ""]]],
] satisfies [string, TextEdit[]][])("paints joined, split and empty lines in %j", (before, edits) => {
  const pre = document.createElement("pre");
  const paint = createOcpHighlighter(pre);
  paint(before);
  const after = editText(before, 0, 0, "", edits);
  const reply = {};
  prepareSourceEdit(reply, before, after, edits);
  installSourceEdit(reply, before, after, false);
  paint(after, true);
  expect(pre.textContent).toBe(after + "\n");
});

it("clears an installed receipt on a replacement or a mismatched publication", () => {
  const pre = document.createElement("pre");
  const paint = createOcpHighlighter(pre);
  const before = 'Label\n// middle\nEnd';
  const after = 'Start\n// middle\nDone';
  const edits: TextEdit[] = [[0, 5, "Start"], [11, 3, "Done"]];
  const reply = {};
  prepareSourceEdit(reply, before, after, edits);
  installSourceEdit(reply, before + "_", after, false);
  paint(before);
  const middle = pre.querySelector(".syn-comment");
  paint(after, true);
  expect(pre.textContent).toBe(after + "\n");
  expect(pre.querySelector(".syn-comment")).not.toBe(middle);

  const replacement = {};
  paint(before);
  const prior = pre.querySelector(".syn-comment");
  prepareSourceEdit(replacement, before, after, edits);
  installSourceEdit(replacement, before, after, true);
  paint(after, true);
  expect(pre.textContent).toBe(after + "\n");
  expect(pre.querySelector(".syn-comment")).not.toBe(prior);
});

it("matches a fresh highlight after consecutive disjoint splices", () => {
  const parts = ["", "\n", "xx", "C4\n", "// note", " @track \n", "\n\n", "|", "\nC5 f\n"];
  let seed = 31;
  function pick(limit: number) {
    seed = (Math.imul(1664525, seed) + 1013904223) >>> 0;
    return seed % limit;
  }

  const pre = document.createElement("pre");
  const paint = createOcpHighlighter(pre);
  let before = "a\nb\nc";
  paint(before);
  for (let i = 0; i < 96; i++) {
    const edits: TextEdit[] = [];
    let remaining = before.length;
    const count = 2 + pick(4);
    for (let j = 0; j < count; j++) {
      const retain = pick(remaining + 1);
      const remove = pick(remaining - retain + 1);
      remaining -= retain + remove;
      edits.push([retain, remove, parts[pick(parts.length)]]);
    }
    const after = editText(before, 0, 0, "", edits);
    const reply = {};
    prepareSourceEdit(reply, before, after, edits);
    installSourceEdit(reply, before, after, false);
    paint(after, true);
    const fresh = document.createElement("pre");
    createOcpHighlighter(fresh)(after);
    expect(pre.innerHTML, JSON.stringify({ i, before, edits, after })).toBe(fresh.innerHTML);
    before = after;
  }
});
