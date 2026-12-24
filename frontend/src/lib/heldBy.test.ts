import { describe, expect, it } from "vitest";
import { heldBy } from "./heldBy";

describe("heldBy", () => {
  it("names the controller of a held halt", () => {
    expect(heldBy("controller:s-1/hands")).toEqual({ session: "s-1", slug: "hands" });
  });

  it("is null for every other declarer", () => {
    for (const by of ["hands", "system", "eyes-2", "controller", ""]) expect(heldBy(by)).toBeNull();
  });
});
