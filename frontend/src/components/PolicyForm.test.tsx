import { render, screen, fireEvent } from "@testing-library/react";
import { describe, it, expect, vi } from "vitest";
import type { Policy } from "../lib/bindings";
import { PolicyForm } from "./PolicyForm";

const EMPTY: Policy = {};

describe("PolicyForm", () => {
  it("renders the tier-agnostic fields", () => {
    render(<PolicyForm value={EMPTY} onChange={() => {}} />);
    expect(screen.getByText("Push gate")).toBeInTheDocument();
    expect(screen.getByText("Force push")).toBeInTheDocument();
    expect(screen.getByText("Per-action approval")).toBeInTheDocument();
    expect(screen.getByText("Branch pattern")).toBeInTheDocument();
    expect(screen.getByText("Round cap (laps)")).toBeInTheDocument();
  });

  // #217 C2b-1: the sandbox is read-only here — shown, never edited.
  it("shows the sandbox as off unless the policy says on, with no control", () => {
    const { rerender } = render(<PolicyForm value={EMPTY} onChange={() => {}} />);
    expect(screen.getByText("Claude Code sandbox")).toBeInTheDocument();
    expect(screen.getByTestId("policy-sandbox")).toHaveTextContent("Off");
    rerender(<PolicyForm value={{ sandbox: "on" }} onChange={() => {}} />);
    expect(screen.getByTestId("policy-sandbox")).toHaveTextContent("On");
    expect(screen.getByTestId("policy-sandbox").tagName).toBe("SPAN");
    // The network list: shown, never edited.
    expect(screen.getByTestId("policy-sandbox-network")).toHaveTextContent("None");
    rerender(<PolicyForm value={{ sandbox: "on", sandbox_network: ["github.com", "api.github.com"] }} onChange={() => {}} />);
    expect(screen.getByTestId("policy-sandbox-network")).toHaveTextContent("github.com, api.github.com");
    expect(screen.getByTestId("policy-sandbox-network").tagName).toBe("SPAN");
  });

  it("defaults the toggles to auto / allowed when the policy is empty", () => {
    render(<PolicyForm value={EMPTY} onChange={() => {}} />);
    // Active toggle carries the tone class; assert via aria — simplest is the
    // text presence + the onChange behavior below covers the wiring.
    expect(screen.getByText("Auto")).toBeInTheDocument();
    expect(screen.getByText("Allowed")).toBeInTheDocument();
  });

  it("flips push_gate to ask via onChange", () => {
    const onChange = vi.fn();
    render(<PolicyForm value={EMPTY} onChange={onChange} />);
    fireEvent.click(screen.getByText("Ask"));
    expect(onChange).toHaveBeenCalledWith(
      expect.objectContaining({ push_gate: "ask" }),
    );
  });

  it("flips force_push to blocked via onChange", () => {
    const onChange = vi.fn();
    render(<PolicyForm value={EMPTY} onChange={onChange} />);
    fireEvent.click(screen.getByText("Blocked"));
    expect(onChange).toHaveBeenCalledWith(
      expect.objectContaining({ force_push: "blocked" }),
    );
  });

  it("edits branch_pattern via onChange", () => {
    const onChange = vi.fn();
    render(<PolicyForm value={EMPTY} onChange={onChange} />);
    fireEvent.change(screen.getByPlaceholderText("(no constraint)"), {
      target: { value: "feature/.*" },
    });
    expect(onChange).toHaveBeenCalledWith(
      expect.objectContaining({ branch_pattern: "feature/.*" }),
    );
  });

  // The round cap is three-valued on the wire: null = inherit, 0 = off, n =
  // halt after n laps. An <input type="number"> only has strings, and
  // `Number("")` is 0 — the one value that means "never halt" — so the empty
  // box has to map to null explicitly or clearing the field disarms the
  // backstop instead of restoring the default.
  it("shows an empty round cap box as inherited rather than as 0", () => {
    render(<PolicyForm value={EMPTY} onChange={() => {}} />);
    const box = screen.getByPlaceholderText("500 (inherited)") as HTMLInputElement;
    expect(box.value).toBe("");
  });

  it("edits round_cap via onChange", () => {
    const onChange = vi.fn();
    render(<PolicyForm value={EMPTY} onChange={onChange} />);
    fireEvent.change(screen.getByPlaceholderText("500 (inherited)"), {
      target: { value: "40" },
    });
    expect(onChange).toHaveBeenCalledWith(
      expect.objectContaining({ round_cap: 40 }),
    );
  });

  it("keeps 0 as a real value and an empty box as null", () => {
    const onChange = vi.fn();
    render(<PolicyForm value={{ round_cap: 40 }} onChange={onChange} />);
    const box = screen.getByPlaceholderText("500 (inherited)");
    fireEvent.change(box, { target: { value: "0" } });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ round_cap: 0 }),
    );
    fireEvent.change(box, { target: { value: "" } });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ round_cap: null }),
    );
  });
});

describe("PolicyForm — the file-content list (#103)", () => {
  it("says an empty content list means the message list applies", () => {
    render(<PolicyForm value={{ forbidden_in_commits: ["Vendor"] }} onChange={() => {}} />);
    expect(screen.getByText("Forbidden words in file content")).toBeInTheDocument();
    expect(
      screen.getByText("None — the message list above applies to file content too."),
    ).toBeInTheDocument();
  });

  it("edits forbidden_in_content without touching the message list", () => {
    const onChange = vi.fn();
    render(
      <PolicyForm
        value={{ forbidden_in_commits: ["Vendor"], forbidden_in_content: ["Acme-Trailer"] }}
        onChange={onChange}
      />,
    );
    fireEvent.change(screen.getByDisplayValue("Acme-Trailer"), {
      target: { value: "Acme-Footer" },
    });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({
        forbidden_in_commits: ["Vendor"],
        forbidden_in_content: ["Acme-Footer"],
      }),
    );
  });
});

describe("PolicyForm — the two load-bearing fields that had no UI (round 8)", () => {
  it("edits forbidden_in_commits and commit_style via onChange", () => {
    const onChange = vi.fn();
    render(
      <PolicyForm
        value={{ forbidden_in_commits: ["Foo-Bar-Baz"], commit_style: "imperative" }}
        onChange={onChange}
      />,
    );
    // The list renders its existing entry and can take another.
    expect(screen.getByDisplayValue("Foo-Bar-Baz")).toBeInTheDocument();
    fireEvent.change(screen.getByPlaceholderText("e.g. imperative-mood, lowercase, conventional prefixes"), {
      target: { value: "imperative, lowercase" },
    });
    expect(onChange).toHaveBeenLastCalledWith(
      expect.objectContaining({ commit_style: "imperative, lowercase" }),
    );
  });
});
