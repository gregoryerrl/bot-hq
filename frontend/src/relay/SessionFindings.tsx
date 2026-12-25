import { useState } from "react";
import { SessionFindingsBanner } from "../components/SessionFindingsBanner";
import { Dialog } from "../components/ui/Dialog";
import { useTauriQuery } from "../hooks/useInvoke";
import type { FindingView } from "../lib/bindings";
import { RelayMarkdown } from "./RelayMarkdown";
import { When } from "./When";

const STATUS_WORDS: Record<string, string> = {
  open: "open",
  fixed: "fixed",
  rebutted: "answered, not changed",
};
const SEVERITY_WORDS: Record<string, string> = { blocking: "Blocks the commit", advisory: "Advisory" };
/** What a finding does: one that stopped a card stops that card alone. */
const severityWords = (f: FindingView) =>
  f.stopped_gate ? `Stopped gate ${f.stopped_gate.slice(0, 8)}` : (SEVERITY_WORDS[f.severity] ?? f.severity);
/** Blocking and open first: the order the user has to care in. */
const rank = (f: FindingView) => (f.status === "open" ? 0 : 2) + (f.severity === "blocking" ? 0 : 1);

/**
 * The classic findings line in a session's header ("2 advisories open"), as a
 * link to the findings themselves: what each one says, where, and what became
 * of it. Read only: a finding is answered by the participants.
 */
export function SessionFindings({ sessionId, nameOf }: { sessionId: string; nameOf: (agent: string) => string }) {
  const [open, setOpen] = useState(false);
  const read = useTauriQuery<FindingView[]>("list_session_findings", { sessionId }, { enabled: open });
  const findings = [...(read.data ?? [])].sort((a, b) => rank(a) - rank(b) || b.created_at.localeCompare(a.created_at));
  return (
    <>
      <span className="rl-sessfind">
        <SessionFindingsBanner sessionId={sessionId} onOpen={() => setOpen(true)} />
      </span>
      <div className="rl-skin rl-over">
        <Dialog open={open} onClose={() => setOpen(false)} title="Findings of this session" size="md">
          {read.isError && (
            <p role="alert" className="rl-alert">
              The findings could not be read: {read.error?.message}
            </p>
          )}
          {read.isPending && <p className="rl-empty">Reading the findings…</p>}
          <ul className="rl-findings">
            {findings.map((f) => (
              <li key={f.finding_uid} data-open={f.status === "open"}>
                <p className="rl-findhead">
                  <b>{severityWords(f)}</b> · {STATUS_WORDS[f.status] ?? f.status}
                  {f.raise_count >= 2 && ` · raised ${f.raise_count} times`} · {nameOf(f.agent)} ·{" "}
                  <When at={f.created_at} />
                </p>
                <RelayMarkdown text={f.summary} />
                {f.code_ref && <code>{f.code_ref}</code>}
                {f.disposition_reason && (
                  <div className="rl-findans">
                    {f.disposed_by && <b>{nameOf(f.disposed_by)} answered</b>}
                    <RelayMarkdown text={f.disposition_reason} />
                  </div>
                )}
              </li>
            ))}
          </ul>
        </Dialog>
      </div>
    </>
  );
}
