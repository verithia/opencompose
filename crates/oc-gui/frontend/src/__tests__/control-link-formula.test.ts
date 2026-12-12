import { describe, expect, it } from "vitest";
import fixture from "../../../../oc-dsl/tests/fixtures/link-formulas.json";
import { LINK_FORMULAS } from "../utils/controlLinkFormula";

describe("control link formula catalog", () => {
  it("matches the shared backend wire-name fixture and exposes inverse", () => {
    expect(LINK_FORMULAS.map((formula) => formula.value)).toEqual(fixture);
    expect(LINK_FORMULAS.find((formula) => formula.value === "inverse")?.label).toBe("inverse");
  });
});
