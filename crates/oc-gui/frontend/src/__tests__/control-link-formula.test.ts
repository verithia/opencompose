import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { LINK_FORMULAS } from "../utils/controlLinkFormula";

describe("control link formula catalog", () => {
  it("matches the shared backend wire-name fixture and exposes inverse", () => {
    const fixture = JSON.parse(
      readFileSync(
        `${process.cwd()}/../../../crates/oc-dsl/tests/fixtures/link-formulas.json`,
        "utf8",
      ),
    ) as string[];
    expect(LINK_FORMULAS.map((formula) => formula.value)).toEqual(fixture);
    expect(LINK_FORMULAS.find((formula) => formula.value === "inverse")?.label).toBe("inverse");
  });
});
