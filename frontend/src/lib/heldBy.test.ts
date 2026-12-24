import { describe, expect, it } from "vitest";
import { driverMoves, haltAuthor, heldBy } from "./heldBy";

describe("heldBy", () => {
  it("names the controller of a held halt", () => {
    expect(heldBy("controller:s-1/hands")).toEqual({ session: "s-1", slug: "hands" });
  });

  it("is null for every other declarer", () => {
    for (const by of ["hands", "system", "eyes-2", "controller", ""]) expect(heldBy(by)).toBeNull();
  });
});

describe("a halt's author and whose move it is", () => {
  it("names a hold's Driver, and any other declarer by its label", () => {
    expect(haltAuthor("controller:s-1/hands", (a) => a.toUpperCase())).toBe("its Driver");
    expect(haltAuthor("hands", (a) => a.toUpperCase())).toBe("HANDS");
  });

  it("is the Driver's move only while the Driver can be woken", () => {
    const driver = { session_id: "s-1", held: false, cannot_be_woken: null };
    expect(driverMoves(driver)).toBe(true);
    expect(driverMoves({ ...driver, cannot_be_woken: "paused" })).toBe(false);
    expect(driverMoves(null)).toBe(false);
  });
});
