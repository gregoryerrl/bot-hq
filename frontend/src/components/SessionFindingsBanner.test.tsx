import { render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { FindingView } from "../lib/bindings";
import { SessionFindingsBanner } from "./SessionFindingsBanner";

let data: FindingView[] = [];
vi.mock("../hooks/useInvoke", () => ({ useTauriQuery: () => ({ data }) }));

const finding = (id: number, over: Partial<FindingView> = {}): FindingView => ({
  id, session_id: "s-1", finding_uid: `f-${id}`, agent: "eyes", severity: "blocking", summary: "x", code_ref: null,
  status: "open", disposition_reason: null, disposed_by: null, created_at: "", updated_at: "", raise_count: 1,
  reviewer_approved: false, stopped_gate: null, ...over,
});
const STOPPED = { stopped_gate: "1a2b3c4d-0000-4000-8000-000000000000" };

describe("SessionFindingsBanner", () => {
  beforeEach(() => {
    data = [];
  });

  it("names the card a finding stopped, and does not call it an open stop for commits", () => {
    data = [finding(1, STOPPED)];
    const { container } = render(<SessionFindingsBanner sessionId="s-1" />);
    expect(container).toHaveTextContent("Stopped gate 1a2b3c4d");
    expect(container).not.toHaveTextContent("unresolved");
    expect(screen.getByTitle(/does not stop commits/)).toBeInTheDocument();
  });

  it("counts only the findings that stop commits", () => {
    data = [finding(1, STOPPED), finding(2)];
    const { container } = render(<SessionFindingsBanner sessionId="s-1" />);
    expect(container).toHaveTextContent("1 unresolved finding");
  });

  it("says nothing of it once it is answered", () => {
    data = [finding(1, { ...STOPPED, status: "fixed" })];
    const { container } = render(<SessionFindingsBanner sessionId="s-1" />);
    expect(container).toBeEmptyDOMElement();
  });
});
