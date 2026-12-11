import { describe, expect, it } from "vitest";
import { LINK_FORMULAS } from "../utils/controlLinkFormula";

describe("control link formula catalog", () => {
  it("names every backend LinkFormula value and exposes inverse in the menu", () => {
    expect(LINK_FORMULAS.map((formula) => formula.value)).toEqual([
      "linear",
      "inverse",
      "exponential",
      "logarithmic",
      "midi_unit",
      "midi_centered",
    ]);
    expect(LINK_FORMULAS.find((formula) => formula.value === "inverse")?.label).toBe("inverse");
  });
});
