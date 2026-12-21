import { describe, expect, it } from "vitest";
import { PLAIN_CLASSIC_STATE, gateTarget, hosted, parseUiShell } from "./shellSetting";

const at = (pathname: string, search = "", hash = "", state: unknown = null) => ({ pathname, search, hash, state });

describe("parseUiShell", () => {
  it("reads only the exact word relay as Relay; everything else is classic", () => {
    expect(parseUiShell("relay")).toBe("relay");
    for (const v of ["classic", null, undefined, "", "Relay", "dark", 1]) {
      expect(parseUiShell(v)).toBe("classic");
    }
  });
});

describe("gateTarget under classic (rollback layer 1)", () => {
  it("leaves every classic path where it is", () => {
    for (const p of ["/", "/sessions/x", "/settings", "/projects/p/tasks/3", "/cl", "/relayed"]) {
      expect(gateTarget("classic", at(p, "?tab=models", "#top"))).toBeNull();
    }
  });
  it("sends a hosted page back to its classic path with search and hash", () => {
    expect(gateTarget("classic", at("/relay/classic/settings", "?tab=models", "#h"))).toBe("/settings?tab=models#h");
    expect(gateTarget("classic", at("/relay/classic"))).toBe("/");
  });
  it("sends any other Relay path to the classic home", () => {
    expect(gateTarget("classic", at("/relay"))).toBe("/");
    expect(gateTarget("classic", at("/relay/queue", "?c=1"))).toBe("/?c=1");
  });
});

describe("gateTarget under relay", () => {
  it("leaves Relay paths alone", () => {
    for (const p of ["/relay", "/relay/queue", "/relay/classic/sessions/x"]) {
      expect(gateTarget("relay", at(p))).toBeNull();
    }
  });
  it("sends the classic home to the Desk", () => {
    expect(gateTarget("relay", at("/"))).toBe("/relay");
  });
  it("hosts any other classic path, keeping search and hash", () => {
    expect(gateTarget("relay", at("/settings", "?tab=models", "#x"))).toBe("/relay/classic/settings?tab=models#x");
    expect(gateTarget("relay", at("/projects/p/tasks/3"))).toBe("/relay/classic/projects/p/tasks/3");
  });
  it("lets a plain-classic link through, and only that marker", () => {
    expect(gateTarget("relay", at("/cl", "", "", { [PLAIN_CLASSIC_STATE]: true }))).toBeNull();
    expect(gateTarget("relay", at("/cl", "", "", { [PLAIN_CLASSIC_STATE]: "yes" }))).toBe("/relay/classic/cl");
    expect(gateTarget("relay", at("/cl", "", "", { other: true }))).toBe("/relay/classic/cl");
  });
  it("round-trips a hosted page through a switch to classic and back", () => {
    expect(gateTarget("relay", at("/sessions/s-1", "?a=1", "#b"))).toBe("/relay/classic/sessions/s-1?a=1#b");
    expect(gateTarget("classic", at("/relay/classic/sessions/s-1", "?a=1", "#b"))).toBe("/sessions/s-1?a=1#b");
  });
});

describe("hosted", () => {
  it("prefixes a classic path", () => {
    expect(hosted("/sessions/x")).toBe("/relay/classic/sessions/x");
    expect(hosted("settings")).toBe("/relay/classic/settings");
  });
});
