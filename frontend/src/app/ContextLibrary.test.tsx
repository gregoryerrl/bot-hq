import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { ContextLibrary } from "./ContextLibrary";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

const entry = (id: number, project_id: string, file_path: string) => ({
  id, project_id, file_path, description: "", tags: null, created_at: "", updated_at: "",
});
let calls: [string, unknown][];
/** The registry: none of its projects has an indexed file. */
let empty: unknown[];
let readRegistry: (() => Promise<unknown[]>) | undefined;
/** What a read of the whole index waits for. */
let readIndex: (() => Promise<unknown>) | undefined;

beforeEach(() => {
  localStorage.clear();
  calls = [];
  empty = [];
  readRegistry = undefined;
  readIndex = undefined;
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    calls.push([command, args]);
    if (command === "cl_index_search") {
      const all = [entry(1, "alpha", "notes.md"), entry(2, "alpha", "ui/a & b.md"), entry(3, "beta", "notes.md")];
      const { query } = args as { query: string | null };
      if (!query) await readIndex?.();
      return query ? all.filter((e) => e.file_path.includes(query)) : all;
    }
    if (command === "cl_read_file") {
      const { project, filePath } = args as { project: string; filePath: string };
      const content = `the text of ${project} ${filePath}`;
      return { project, file_path: filePath, content, size_bytes: content.length, truncated: false, binary: false };
    }
    if (command === "list_projects") return readRegistry ? readRegistry() : empty;
    if (command === "cl_rescan") return { added: [], touched: [], orphaned: [] };
    return [];
  });
});

function draw(at: string, only?: string) {
  const router = createMemoryRouter([{ path: "/cl", element: <ContextLibrary only={only} /> }], { initialEntries: [at] });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const drawn = render(
    <QueryClientProvider client={client}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { ...drawn, router, client };
}
const address = (project: string, file: string) => `/cl?${new URLSearchParams({ project, file })}`;
const text = () => screen.findByLabelText<HTMLTextAreaElement>("File content editor");
const read = () => calls.filter(([command]) => command === "cl_read_file");
const asked = () => [...new Set(calls.map(([command]) => command))].sort();

describe("the Library's page", () => {
  it("is without an address as it was: no file opened, no line, the subtab he left", async () => {
    const first = draw("/cl");
    await waitFor(() => expect(calls.some(([c]) => c === "cl_folder_search")).toBe(true));
    await screen.findAllByText("alpha");
    expect(asked()).toEqual(["cl_folder_search", "cl_index_search", "list_projects"]);
    expect(calls.filter(([c]) => c === "cl_index_search")).toEqual([["cl_index_search", { project: null, query: null }]]);
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByLabelText("File content editor")).toBeNull();
    first.unmount();

    localStorage.setItem("bot-hq.cl.subtab", "manager");
    draw("/cl");
    expect(screen.getByRole("tab", { name: "Context Manager" })).toHaveAttribute("aria-selected", "true");
  });

  it("kept to one project shows its files alone, and opens its own of a name that two projects have", async () => {
    localStorage.setItem("bot-hq.cl.subtab", "manager");
    const own = draw("/cl?file=notes.md", "beta");
    expect(await text()).toHaveValue("the text of beta notes.md");
    expect(read()).toEqual([["cl_read_file", { project: "beta", filePath: "notes.md" }]]);
    expect(screen.queryByText("alpha")).toBeNull();
    for (const other of ["Global", "System"]) expect(screen.queryByText(other)).toBeNull();
    expect(screen.queryByRole("tab", { name: "Context Manager" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Register project" })).toBeNull();
    own.unmount();
    // The page by itself has all of it.
    localStorage.clear();
    draw("/cl");
    await screen.findAllByText("alpha");
    for (const there of ["beta", "Global", "System"]) expect(screen.getAllByText(there).length).toBeGreaterThan(0);
    expect(screen.getByRole("tab", { name: "Context Manager" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Register project" })).toBeInTheDocument();
  });

  it("rescans empty registered projects and existing indexed projects once each", async () => {
    const rescanned = () => calls.filter(([c]) => c === "cl_rescan").map(([, a]) => a);
    empty = [
      { name: "gamma", display_name: "gamma", working_repo_path: "/repo/gamma", registered: true },
      { name: "alpha", display_name: "alpha", registered: true },
      { name: "beta", display_name: "beta", registered: false },
      { name: "unregistered", display_name: "unregistered", registered: false },
    ];
    const own = draw("/cl", "gamma");
    const again = await screen.findByRole("button", { name: "Rescan this project" });
    await waitFor(() => expect(again).toBeEnabled());
    fireEvent.click(again);
    await waitFor(() => expect(rescanned()).toEqual([{ project: "gamma" }]));
    own.unmount();
    calls = [];
    draw("/cl");
    await screen.findAllByText("gamma");
    fireEvent.click(screen.getByRole("button", { name: "Rescan all projects" }));
    await waitFor(() => expect(rescanned()).toEqual([{ project: "alpha" }, { project: "beta" }, { project: "gamma" }]));
  });

  it("holds all-project rescan until the registry arrives and offers retry after failure", async () => {
    let rejectFirst!: (error: Error) => void;
    const request = vi.fn<() => Promise<unknown[]>>()
      .mockImplementationOnce(() => new Promise((_, reject) => { rejectFirst = reject; }))
      .mockResolvedValue([{ name: "gamma", display_name: "gamma", registered: true }]);
    readRegistry = request;
    draw("/cl");
    await screen.findAllByText("alpha");
    await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
    const rescan = screen.getByRole("button", { name: "Rescan all projects" });
    expect(rescan).toBeDisabled();
    fireEvent.click(rescan);
    expect(calls.some(([cmd]) => cmd === "cl_rescan")).toBe(false);

    rejectFirst(new Error("registry read failed"));
    expect(await screen.findByRole("alert")).toHaveTextContent("The project list could not be loaded.");
    expect(rescan).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Retry project list" }));
    await waitFor(() => expect(rescan).toBeEnabled());
    fireEvent.click(rescan);
    await waitFor(() => expect(calls.filter(([cmd]) => cmd === "cl_rescan").map(([, args]) => args))
      .toEqual([{ project: "alpha" }, { project: "beta" }, { project: "gamma" }]));
  });

  it("rescans every project whatever is searched for, also when nothing is found", async () => {
    empty = [{ name: "gamma", display_name: "gamma", registered: true }];
    draw("/cl");
    await screen.findAllByText("alpha");
    const all = [{ project: "alpha" }, { project: "beta" }, { project: "gamma" }];
    for (const typed of ["ui/", "no such file"]) {
      calls = [];
      fireEvent.change(screen.getByPlaceholderText(/search/i), { target: { value: typed } });
      await waitFor(() => expect(calls).toContainEqual(["cl_index_search", { project: null, query: typed }]));
      await waitFor(() => expect(screen.queryAllByText("beta")).toEqual([]));
      const rescan = screen.getByRole("button", { name: "Rescan all projects" });
      await waitFor(() => expect(rescan).toBeEnabled());
      fireEvent.click(rescan);
      await waitFor(() => expect(calls.filter(([cmd]) => cmd === "cl_rescan").map(([, args]) => args)).toEqual(all));
    }
  });

  it("holds all-project rescan until the index has come, and offers to read it again when it did not", async () => {
    empty = [{ name: "gamma", display_name: "gamma", registered: true }];
    let fail!: (error: Error) => void;
    readIndex = vi.fn<() => Promise<unknown>>()
      .mockImplementationOnce(() => new Promise((_, reject) => { fail = reject; }))
      .mockResolvedValue(undefined);
    draw("/cl");
    await waitFor(() => expect(calls.some(([cmd]) => cmd === "list_projects")).toBe(true));
    const rescan = screen.getByRole("button", { name: "Rescan all projects" });
    await new Promise((done) => setTimeout(done, 20));
    expect(rescan).toBeDisabled();
    fail(new Error("index read failed"));
    expect(await screen.findByRole("alert")).toHaveTextContent("The file index could not be loaded.");
    expect(rescan).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Retry file index" }));
    await waitFor(() => expect(rescan).toBeEnabled());
    expect(screen.queryByRole("alert")).toBeNull();
    fireEvent.click(rescan);
    await waitFor(() => expect(calls.filter(([cmd]) => cmd === "cl_rescan").map(([, args]) => args))
      .toEqual([{ project: "alpha" }, { project: "beta" }, { project: "gamma" }]));
  });

  it.each([["list_projects", "project list"], ["cl_index_search", "file index"]])(
    "goes by no older answer once a refresh of %s failed",
    async (command, words) => {
      empty = [{ name: "gamma", display_name: "gamma", registered: true }];
      const { client } = draw("/cl");
      const rescan = screen.getByRole("button", { name: "Rescan all projects" });
      await waitFor(() => expect(rescan).toBeEnabled());
      const fails = async () => { throw new Error("no answer"); };
      if (command === "list_projects") readRegistry = fails;
      else readIndex = fails;
      await act(() => client.refetchQueries({ queryKey: [command] }));
      expect(await screen.findByRole("alert")).toHaveTextContent(`The ${words} could not be loaded.`);
      expect(rescan).toBeDisabled();
      // The tree stands as it was read.
      expect(screen.getAllByText("alpha").length).toBeGreaterThan(0);
      readRegistry = readIndex = undefined;
      fireEvent.click(screen.getByRole("button", { name: `Retry ${words}` }));
      await waitFor(() => expect(rescan).toBeEnabled());
      expect(screen.queryByRole("alert")).toBeNull();
    },
  );

  it("keeps single-project rescan available when the registry fails", async () => {
    const request = vi.fn(async () => { throw new Error("registry read failed"); });
    readRegistry = request;
    draw("/cl", "alpha");
    await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
    const rescan = screen.getByRole("button", { name: "Rescan this project" });
    await waitFor(() => expect(rescan).toBeEnabled());
    expect(screen.queryByText("The project list could not be loaded.")).not.toBeInTheDocument();
    fireEvent.click(rescan);
    await waitFor(() => expect(calls.filter(([cmd]) => cmd === "cl_rescan").map(([, args]) => args))
      .toEqual([{ project: "alpha" }]));
  });

  it("half an address is none", async () => {
    draw("/cl?file=notes.md");
    await screen.findAllByText("alpha");
    expect([read(), screen.queryByRole("status")]).toEqual([[], null]);
  });

  it("opens the file its address names, by the page's own reads", async () => {
    localStorage.setItem("bot-hq.cl.subtab", "manager");
    draw(address("alpha", "ui/a & b.md"));
    expect(await text()).toHaveValue("the text of alpha ui/a & b.md");
    expect(screen.getByRole("tab", { name: "Library Tree" })).toHaveAttribute("aria-selected", "true");
    expect(read()).toEqual([["cl_read_file", { project: "alpha", filePath: "ui/a & b.md" }]]);
    expect(calls.filter(([c]) => c === "cl_index_search")).toHaveLength(1);
    // What he last chose here is still what the page remembers.
    expect(localStorage.getItem("bot-hq.cl.subtab")).toBe("manager");
  });

  it("leaves a tab closed, keeps what he typed, and opens the file again when it is asked for again", async () => {
    const { router } = draw(address("alpha", "notes.md"));
    fireEvent.change(await text(), { target: { value: "his draft" } });
    // A search in the tree hides the other file from the page's list.
    fireEvent.change(screen.getByPlaceholderText(/search/i), { target: { value: "ui/" } });
    await waitFor(() => expect(calls).toContainEqual(["cl_index_search", { project: null, query: "ui/" }]));
    await router.navigate(address("beta", "notes.md"));
    await waitFor(() => expect(screen.getAllByLabelText("File content editor")).toHaveLength(2));
    await router.navigate(address("alpha", "notes.md"));
    expect(screen.getAllByLabelText("File content editor").map((e) => (e as HTMLTextAreaElement).value)).toEqual([
      "his draft",
      "the text of beta notes.md",
    ]);
    fireEvent.click(screen.getAllByRole("button", { name: /Close notes\.md/ })[1]!);
    await waitFor(() => expect(screen.getAllByLabelText("File content editor")).toHaveLength(1));
    await router.navigate(address("beta", "notes.md"));
    await waitFor(() => expect(screen.getAllByLabelText("File content editor")).toHaveLength(2));
  });

  it("says so when there is no such file, and is the page as before", async () => {
    draw(address("alpha", "../secret.md"));
    expect(await screen.findByRole("status")).toHaveTextContent("There is no file ../secret.md of alpha in the Library.");
    expect(screen.getAllByText("alpha").length).toBeGreaterThan(0);
    expect(read()).toEqual([]);
  });

  it("says so when the list of files cannot be read", async () => {
    vi.mocked(invoke).mockImplementation(async (command) => {
      if (command === "cl_index_search") throw { kind: "DbError", message: "no list" };
      return [];
    });
    draw(address("alpha", "notes.md"));
    expect(await screen.findByRole("status")).toHaveTextContent("The file notes.md of alpha could not be looked up: no list");
  });
});
