import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQueryClient } from "@tanstack/react-query";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import { PauseIcon } from "./icons";
import { Button } from "./ui/Button";

/** Mirror of the Rust `MeetingHoldView` (raw invoke, so no binding needed). */
export interface MeetingHoldView {
  hold: { active: boolean; since: string | null; state_error: string | null };
  /** Participants still finishing a turn: "requested" until this empties. */
  busy: string[];
  /** An approved gated command is still running; a hold cannot stop it. */
  running_gate: boolean;
  /** Set on a change the live session did not acknowledge in time. */
  warning?: string | null;
}

/**
 * The meeting work hold (B(a), plan of s-fcf14763): shown whenever the
 * session's work is held, dialog open or not, with the ONE release — Resume
 * work. Closing the meeting, a gate answer or a Driver never releases it.
 *
 * "Hold requested" while a participant is still finishing its turn (the hold
 * waits for the turn boundary, it does not cut a turn); "Work held" once
 * nobody is busy. Unreadable meeting state holds too, and says why.
 */
export function WorkHoldBanner({
  sessionId,
  busyLabels,
}: {
  sessionId: string;
  /** The participants still finishing a turn, from the session's live busy
   *  map (the same store the composer reads), as display labels. */
  busyLabels: string[];
}) {
  const queryClient = useQueryClient();
  const queryKey = ["meeting_hold_get", { sessionId }];
  const { data } = useTauriQuery<MeetingHoldView>("meeting_hold_get", { sessionId });
  useTauriEvent<{ session_id: string }>(
    "meeting:hold",
    (p) => {
      if (p.session_id === sessionId) void queryClient.invalidateQueries({ queryKey });
    },
    [sessionId],
  );
  const [resuming, setResuming] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // A resume the session did not acknowledge in time: the hold is off, so the
  // banner would vanish with the one thing the user needs to know.
  const [notice, setNotice] = useState<string | null>(null);

  if (!data?.hold?.active) {
    return notice ? (
      <div role="alert" className="border-b border-outline-variant bg-surface-container-low px-3 py-2 font-code-sm text-code-sm text-error">
        {notice}
      </div>
    ) : null;
  }
  const busy = busyLabels;
  const resume = async () => {
    setResuming(true);
    setError(null);
    try {
      const next = await invoke<MeetingHoldView>("meeting_hold_set", { sessionId, on: false });
      setNotice(next.warning ?? null);
      queryClient.setQueryData(queryKey, next);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      setResuming(false);
    }
  };

  return (
    <div
      role="status"
      aria-label="Work hold"
      className="border-b border-outline-variant bg-surface-container-low px-3 py-2"
    >
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span className="font-label-caps text-label-caps text-primary">
          <PauseIcon className="mr-1 inline-block size-3 align-middle" />
          {busy.length > 0 ? "Hold requested" : "Work held for your meeting"}
        </span>
        <span className="min-w-0 flex-1 font-code-sm text-code-sm text-muted">
          {busy.length > 0
            ? `${busy.join(", ")} ${busy.length === 1 ? "is" : "are"} finishing a turn; nothing new starts until you resume.`
            : "No turn will start until you resume. Messages you send now are delivered then."}
          {data.running_gate && " An approved command is still running."}
        </span>
        <Button size="sm" onClick={() => void resume()} disabled={resuming}>
          {resuming ? "Resuming…" : "Resume work"}
        </Button>
      </div>
      {data.hold.state_error && (
        <p role="alert" className="mt-1 break-words font-code-sm text-code-sm text-error">
          Meeting state could not be read — work is held. Resume work to continue. ({data.hold.state_error})
        </p>
      )}
      {error && (
        <p role="alert" className="mt-1 break-words font-code-sm text-code-sm text-error">
          Not resumed: {error}
        </p>
      )}
    </div>
  );
}
