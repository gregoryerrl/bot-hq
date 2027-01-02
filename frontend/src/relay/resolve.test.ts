import { describe, expect, it } from "vitest";
import { ownerOf, projectOfDriver, registeredOf } from "./projectContract";
import { askedOf, searchFor } from "./resolve";
import { projectAt, projectDocPath, projectPath, SECTIONS } from "./shellSetting";

describe("a project's address", () => {
  it("opens its Driver, and keeps any name and section", () => {
    expect(projectPath("alpha")).toBe("/relay/projects/alpha");
    for (const project of ["alpha", "a/b c", "50%", "unassigned", "queue", null]) {
      for (const section of SECTIONS) expect(projectAt(projectPath(project, section))).toEqual({ project, section });
    }
  });

  it("names a document by its session too", () => {
    expect(projectDocPath("alpha", "s-1", "plan@2")).toBe("/relay/projects/alpha/documents?session=s-1&slug=plan%402");
  });

  it("is no other page's", () => {
    for (const path of ["/relay", "/relay/projects", "/relay/projects/", "/relay/projects/%E0", "/relay/classic/projects/alpha", "/relay/unassignedly"]) {
      expect(projectAt(path)).toBeNull();
    }
    expect(projectAt("/relay/projects/alpha/nowhere")).toEqual({ project: "alpha", section: "driver" });
  });
});

describe("what an address asks for by id", () => {
  it("reads every older way to a session, a station, a card and a document", () => {
    const asked = (address: string) => {
      const url = new URL(address, "http://x");
      return askedOf(url.pathname, url.search);
    };
    expect(asked("/relay/sessions/s%2D1")).toEqual({ kind: "session", id: "s-1", doc: null });
    for (const nowhere of ["?at=", "?at=x", "?at=-5", "?when=", "?when=x", "?at=&when="]) {
      expect(asked(`/relay/sessions/s-1${nowhere}`)).toEqual({ kind: "session", id: "s-1", doc: null });
    }
    expect(asked("/relay/sessions/s-1?doc=plan%403")).toEqual({ kind: "session", id: "s-1", doc: "plan@3" });
    expect(asked("/relay/classic/sessions/s-1")).toEqual({ kind: "session", id: "s-1", doc: null });
    expect(asked("/relay?radio=s-1&pane=log")).toEqual({ kind: "radio", id: "s-1", section: "log" });
    expect(asked("/relay?radio=s-1&pane=cards")).toEqual({ kind: "radio", id: "s-1", section: "queue" });
    expect(asked("/relay?radio=s-1&pane=docs")).toEqual({ kind: "radio", id: "s-1", section: "documents" });
    expect(asked("/relay?radio=s-1")).toEqual({ kind: "radio", id: "s-1", section: "driver" });
    expect(asked("/relay?open=c-1")).toEqual({ kind: "card", id: "c-1" });
    expect(asked("/relay/day?open=c-1")).toEqual({ kind: "card", id: "c-1" });
    expect(asked("/relay/queue?card=c-1")).toEqual({ kind: "card", id: "c-1" });
    expect(asked("/relay?doc=12")).toEqual({ kind: "document", id: 12 });
  });

  it("leaves a page that is itself, a place in the record and a project's own address alone", () => {
    const pages: [string, string][] = [
      ["/relay", ""],
      ["/relay", "?doc=plan"],
      ["/relay/day", ""],
      ["/relay/queue", ""],
      ["/relay/sessions/s-1", "?at=12"],
      ["/relay/sessions/s-1", "?when=12"],
      ["/relay/sessions/s-1", "?at=x&when=12"],
      ["/relay/sessions/%E0", ""],
      ["/relay/projects/alpha/queue", "?card=c-1"],
      ["/relay/classic/sessions", ""],
      ["/relay/classic/settings", "?open=x"],
    ];
    for (const [path, search] of pages) expect(askedOf(path, search)).toBeNull();
  });

  it("spends the words that asked, and keeps the rest", () => {
    expect(searchFor("?open=c-1&from=day&doc=3", { card: "c-1" })).toBe("?from=day&card=c-1");
    expect(searchFor("?radio=s-1&pane=log")).toBe("");
    expect(searchFor("?at=x&when=")).toBe("");
  });
});

describe("the registry", () => {
  const row = (name: string, over: object = {}) => ({ name, display_name: "", working_repo_path: null, description: null, cl_path: null, registered: true, driver_session_id: null, driver_worked: false, ...over });
  const projects = registeredOf([
    row("alpha", { display_name: "Alpha", driver_session_id: "s-a", driver_worked: true }),
    row("beta"),
    row("gone", { registered: false, driver_session_id: "s-g" }),
  ]);

  it("holds the registered projects alone, each by its stable name", () => {
    expect(projects).toEqual([
      { name: "alpha", label: "Alpha", driverId: "s-a", worked: true },
      { name: "beta", label: "beta", driverId: null, worked: false },
    ]);
  });

  it("owns a Driver by the registry, others by their read, and never guesses", () => {
    expect(projectOfDriver(projects, "s-a")).toBe("alpha");
    expect(projectOfDriver(projects, "s-g")).toBeUndefined();
    // Its folder says another project; the registry decides.
    expect(ownerOf(projects, "s-a", "beta")).toBe("alpha");
    expect(ownerOf(projects, "s-1", "beta")).toBe("beta");
    expect(ownerOf(projects, "s-1", "gone")).toBeNull();
    expect(ownerOf(projects, "s-1", null)).toBeNull();
    expect(ownerOf(projects, "s-1", undefined)).toBeUndefined();
  });
});
