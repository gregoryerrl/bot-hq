import { useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useId, useLayoutEffect, useRef, useState, type MouseEvent, type ReactNode, type SyntheticEvent } from "react";
import { stationDraft, useRelayDraft } from "../stores/relayDrafts";
import { Link } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import { useResized } from "../hooks/useResized";
import { usePromptcodes } from "../hooks/usePromptcodes";
import type { StagedResponseView } from "../lib/bindings";
import { expandComposerTokens } from "../lib/tokenExpand";
import { relaySessionPath } from "./shellSetting";
import { useStaged, useWorking } from "./useStaged";

/** Reserve the same space before and after the half-second delay. */
export function CheckingStage({ initial = "\u00a0" }: { initial?: string }) {
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    const timer = window.setTimeout(() => setSlow(true), 500);
    return () => window.clearTimeout(timer);
  }, []);
  return <span className="rl-checking">{slow ? "Checking…" : initial}</span>;
}

/** How tall the message field grows before it scrolls. */
const FIELD_MAX_PX = 180;

/**
 * The field's help shows while the field has the focus. It stands in the flow,
 * so taking it away moves the chat; a press takes the focus before the click
 * is made, and a chat that moves in between loses the click. So a focus lost
 * to a press keeps the help until the press is over and its click delivered.
 */
function useHelpWhileFocused() {
  const [helping, setHelping] = useState(false);
  const focused = useRef(false);
  const pressed = useRef(false);
  useEffect(() => {
    let after: number | undefined;
    const down = () => {
      pressed.current = true;
    };
    const up = () => {
      pressed.current = false;
      // The click follows the pointer's release in the same task.
      window.clearTimeout(after);
      after = window.setTimeout(() => setHelping(focused.current), 0);
    };
    window.addEventListener("pointerdown", down, true);
    window.addEventListener("pointerup", up, true);
    window.addEventListener("pointercancel", up, true);
    return () => {
      window.clearTimeout(after);
      window.removeEventListener("pointerdown", down, true);
      window.removeEventListener("pointerup", up, true);
      window.removeEventListener("pointercancel", up, true);
    };
  }, []);
  return {
    helping,
    onFocus: () => {
      focused.current = true;
      setHelping(true);
    },
    onBlur: () => {
      focused.current = false;
      if (!pressed.current) setHelping(false);
    },
  };
}

/**
 * One message to one session, sent in place with `broadcast_message` — the
 * classic session's Send — or, while a turn runs there, staged for the turn's
 * end: a Send would cut it, and Pause stays the only interrupt. A message never
 * answers a card (only a card's own controls do).
 */
export function MessageBox({
  sessionId,
  whose,
  label,
  sendLabel,
  placeholder,
  effect,
  onSent,
  more = <Link to={relaySessionPath(sessionId)}>Open the whole session</Link>,
  stopped = null,
}: {
  sessionId: string;
  /** The session as its notes name it: "This Driver", "This session". */
  whose: string;
  label: string;
  sendLabel: string;
  placeholder: string;
  /** What sending does to the session as it stands, said before the click. */
  effect: string | null;
  /** Told once a message was sent; not when it was staged. */
  onSent?: () => void;
  /** The way to what else the session holds. */
  more?: ReactNode;
  /** Why it takes no message any more: what was typed, staged or under way is
   *  still told, and nothing here sends, stages or takes back. */
  stopped?: string | null;
}) {
  const queryClient = useQueryClient();
  const draft = useRelayDraft(stationDraft(sessionId));
  const { text, busy, error } = draft;
  const working = useWorking(sessionId);
  const { staged, known, failed, retry, stage, takeBack } = useStaged(sessionId);
  // A message joins the answers that are staged, never another message; and
  // what waits for its delivery after the turn is not overtaken by a send.
  const held = !known || (working ? !!staged?.text.trim() : !!staged);
  const promptcodes = usePromptcodes();
  const helpId = useId();
  // The field grows with its text, upwards, up to a height it then scrolls in.
  const field = useRef<HTMLTextAreaElement>(null);
  const width = useRef(0);
  const fit = () => {
    const el = field.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight + 2, FIELD_MAX_PX)}px`;
    width.current = el.clientWidth;
  };
  useLayoutEffect(fit, [text]);
  useResized(field, () => {
    if (width.current !== field.current?.clientWidth) fit();
  });
  const { helping, onFocus, onBlur } = useHelpWhileFocused();

  const act = async (what: string, run: () => Promise<void>) => {
    if (!draft.begin(what)) return;
    draft.fail(null);
    try {
      await run();
    } catch (e) {
      draft.fail(`${what}: ${errorMessage(e)}`);
    } finally {
      draft.end();
    }
  };

  const send = (e: SyntheticEvent) => {
    e.preventDefault();
    if (!text.trim() || held || stopped !== null) return;
    // `/` promptcodes as in the session's composer; `#` documents stay there
    // (that read brings every document of the session whole).
    const body = expandComposerTokens(text.trim(), [], promptcodes);
    void act(working ? "Not staged" : "Not sent", async () => {
      if (working) {
        await stage(body, []);
        draft.clear();
        return;
      }
      await invoke("broadcast_message", { sessionId, text: body });
      draft.clear();
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["get_session_user_words", { sessionId }] }),
        queryClient.invalidateQueries({ queryKey: ["get_session_messages", { sessionId }] }),
      ]);
      onSent?.();
    });
  };

  return (
    <form className="rl-outbox" onSubmit={send}>
      {/* Above the field, and with no link in it: it comes and goes with the
          focus, which must never move what is being clicked
          (`useHelpWhileFocused`). */}
      {helping && stopped === null && (
        <small id={helpId} className="rl-help">
          Enter {working ? "stages" : "sends"}, Shift+Enter starts a new line; a /promptcode is sent as its prompt. Only a card&apos;s own
          controls answer a card; a message never does. Sending starts the session if it is not running. Drafts are lost on restart.
        </small>
      )}
      {failed && (
        <p className="rl-alert" role="alert">
          Could not check staged messages.{" "}
          <button type="button" className="rl-soft" onClick={() => void retry()}>Check again</button>
        </p>
      )}
      {staged && (
        <StagedNote
          staged={staged}
          working={working}
          busy={busy}
          onTakeBack={
            staged.text.trim() && stopped === null
              ? () =>
                  void act("Not taken back", async () => {
                    await takeBack(null, draft.restore);
                  })
              : undefined
          }
        />
      )}
      <div className="rl-compose">
        <textarea
          ref={field}
          className="rl-input"
          rows={1}
          value={text}
          onChange={(e) => draft.edit(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) send(e);
          }}
          onFocus={onFocus}
          onBlur={onBlur}
          aria-describedby={helping && stopped === null ? helpId : undefined}
          placeholder={stopped === null ? placeholder : "Takes no message any more"}
          aria-label={label}
          // Not `disabled`: that would drop the focus with every message sent.
          readOnly={busy || stopped !== null}
        />
        {stopped === null && <button
          type="submit"
          className="rl-solid rl-onewide"
          disabled={busy || !text.trim() || held}
        >
          {!known && !failed && !busy ? (
            <CheckingStage initial={working ? "Stage" : sendLabel} />
          ) : (
            <span>{working ? (busy ? "Staging…" : "Stage") : busy ? "Sending…" : sendLabel}</span>
          )}
          {/* As wide as its longest word, so a turn's end moves nothing. */}
          <span aria-hidden="true">{sendLabel}</span>
        </button>}
      </div>
      {error && (
        <p className="rl-alert" role="alert">
          {error}
        </p>
      )}
      {/* One place for what the button does now, two lines high either way:
          the field and the button stay where they are when a turn ends. */}
      <small className="rl-boxline">
        <span role="status">
          {stopped !== null ? (
            <>
              {stopped}
              {busy && " What you sent before is still under way."}
            </>
          ) : working ? (
            <span className="rl-claim">
              {whose} is working. If you stage a message now, it waits until the turn ends, so it cuts nothing.
            </span>
          ) : (
            effect
          )}
        </span>{" "}
        {text && !helping && "Drafts are lost on restart. "}
        {more}
      </small>
    </form>
  );
}

/** What is staged, and the way back for the part that belongs here: the box's
 *  message, or (`own`) a card's answer. */
export function StagedNote({
  staged,
  working,
  busy,
  own = false,
  onTakeBack,
}: {
  staged: StagedResponseView;
  working: boolean;
  busy: boolean;
  own?: boolean;
  onTakeBack?: (e: MouseEvent) => void;
}) {
  const answers = staged.picks.map((p) => `“${p.picked}”`).join(", ");
  return (
    <div className="rl-staged" role="status">
      <small>{working ? "Staged: delivered when its turn ends." : "Staged, and not delivered yet."}</small>
      {staged.text.trim() && <p>{staged.text.trim()}</p>}
      {answers && (
        <p>
          Answer: {answers}
          {!own && (staged.picks.length === 1 ? " (take it back on its card)" : " (take each answer back on its card)")}
        </p>
      )}
      {onTakeBack && (
        <button type="button" className="rl-soft" disabled={busy} onClick={onTakeBack}>
          Take it back
        </button>
      )}
    </div>
  );
}
