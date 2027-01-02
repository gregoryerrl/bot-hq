import { useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Fragment, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { ContextMeter } from "../components/ContextMeter";
import { MeetingDialog } from "../components/MeetingDialog";
import { ScheduledRuns } from "../components/ScheduledRuns";
import { SessionPolicyPanel } from "../app/SessionPolicyPanel";
import { useTauriQuery } from "../hooks/useInvoke";
import { useSessionDocument, useSessionDocuments } from "../hooks/useSessionDocuments";
import { HALT_REFRESH_MS } from "../hooks/useSessionHalts";
import type { ContextReadingView, SessionTrayView } from "../lib/bindings";
import { authorLabel, participantRuntime, useParticipantLabels } from "../lib/participants";
import { useResized } from "../hooks/useResized";
import { useContextStore, type AgentContext } from "../stores/context";
import { OnlyYouOf } from "./CardRow";
import { rowToTop } from "./inView";
import { newestHaltFirst } from "./model";
import { once } from "./once";
import { newestPart, RelayMarkdown } from "./RelayMarkdown";
import { Roster } from "./Roster";
import { SessionControls } from "./SessionControls";
import { relayDocPath, relaySessionPath } from "./shellSetting";
import type { Station, Undriven } from "./stations";
import { RowReason, When } from "./When";

/** The slug of the document a Driver keeps its log in. */
export const DRIVER_LOG_SLUG = "driver-log";

const sessionPath = relaySessionPath;

/** A document's body, its Markdown drawn; of a long one the newest part, with
 *  the way to all of it. */
export function DocBody({ read }: { read: ReturnType<typeof useSessionDocument> }) {
  const { doc, error, retry } = read;
  const { text, cut } = useMemo(() => newestPart(doc?.body ?? ""), [doc?.body]);
  const problem = error && (
    <p role="alert" className="rl-alert">
      {error} <button type="button" onClick={retry}>Try again</button>
    </p>
  );
  if (!doc) return problem || <p className="rl-empty">Reading document…</p>;
  return (
    <section className="rl-doc" aria-label={doc.slug}>
      {problem}
      <small>
        {doc.slug} · updated <When at={doc.updated_at} />
      </small>
      {cut && (
        <p className="rl-earlier">
          Its newest part. Earlier entries are in <Link to={relayDocPath(doc.session_id, doc.slug)}>the whole document</Link>.
        </p>
      )}
      <RelayMarkdown text={text} />
    </section>
  );
}

/** The tuned Driver's log: its `driver-log` document, as it stands, opened
 *  at its newest end — Drivers write newest last, and a log runs to megabytes.
 *  Only the opening is placed: a later refresh leaves the user's scroll be.
 *  How old it is stands over the pane, in view at either end. */
export function RadioLog({ station }: { station: Station }) {
  const docs = useSessionDocuments(station.sessionId);
  const log = docs.data?.find((d) => d.slug === DRIVER_LOG_SLUG);
  const pane = useRef<HTMLDivElement>(null);
  const placed = useRef<string | null>(null);
  const read = useSessionDocument(station.sessionId, log?.slug ?? null, log);
  const hasLog = !!read.doc;
  useLayoutEffect(() => {
    const el = pane.current;
    if (!hasLog) {
      placed.current = null;
      return;
    }
    if (!el || placed.current === station.sessionId) return;
    placed.current = station.sessionId;
    el.scrollTop = el.scrollHeight;
  }, [hasLog, station.sessionId]);
  return (
    <>
      {log && (
        <p className="rl-logage">
          Last written <When at={read.doc?.updated_at ?? log.updated_at} age />
        </p>
      )}
      <div className="rl-rscroll" ref={pane} data-testid="radio-log">
        {docs.isError && (
          <p role="alert" className="rl-alert">
            Could not read this Driver's documents.
          </p>
        )}
        {docs.isPending && <p className="rl-empty">Reading its documents…</p>}
        {log ? <DocBody read={read} /> : docs.isSuccess && (
          <p className="rl-empty">
            This Driver keeps no <code>{DRIVER_LOG_SLUG}</code> document.
          </p>
        )}
      </div>
    </>
  );
}

function Reading({ reading, name, recorded }: { reading: AgentContext; name: string; recorded?: string }) {
  const at = recorded ?? reading.receivedAt;
  return (
    <span className="rl-skin rl-reading">
      <ContextMeter context={reading} name={name} />
      {reading.compactsAt ? " of the way to its compaction" : " of its context window"}
      {at && <small>{recorded ? "Recorded " : "Received "}<When at={at} /></small>}
    </span>
  );
}

/** The live meter starts empty at each start of bot-hq and fills when a turn
 *  ends. Until then: the last reading on record, with its time, or why there
 *  is none. */
function StoredReading({ sessionId, slug, name }: { sessionId: string; slug: string; name: string }) {
  const { data, isPending, isError } = useTauriQuery<ContextReadingView[]>("list_participant_context_readings", { sessionId, slug });
  if (isPending) return <span> — reading its record…</span>;
  if (isError) return <span> — its record could not be read</span>;
  const last = data.at(-1);
  if (!last) return <span> — no reading yet: one is taken when a turn ends</span>;
  if (last.verdict !== "usable" || last.used_tokens === null || last.reported_window === null) {
    return (
      <span>
        {" — its last turn, "}
        <When at={last.created_at} />, gave no usable reading
      </span>
    );
  }
  return (
    <Reading
      reading={{ usedTokens: last.used_tokens, contextWindow: last.reported_window, compactsAt: last.compacts_at }}
      name={name}
      recorded={last.created_at}
    />
  );
}

/** One session's approved runs that wait for their window, each with its
 *  Cancel, which asks first (the classic `ScheduledRuns`). */
function Scheduled({ sessionId, rows }: { sessionId: string; rows: SessionTrayView[] }) {
  const client = useQueryClient();
  const { labels, hues } = useParticipantLabels(sessionId);
  return (
    <div className="rl-skin">
      <ScheduledRuns
        rows={rows}
        label={(agent) => authorLabel(agent, labels)}
        hues={hues}
        onCancel={async (choiceId) => {
          await invoke("cancel_scheduled_gate", { choiceId });
          await client.invalidateQueries({ queryKey: ["list_scheduled_gates"] });
        }}
      />
    </div>
  );
}

/** The sessions of a place under their Driver's own: a row each, which opens
 *  that session's Pause, Resume and Close, one at a time, its name at the top
 *  of the pane; an approved run that waits for its window stands under its row
 *  without a click. */
function SessionsUnder({ place, own, above }: { place: Pick<Station, "items" | "yours">; own?: string; above: string }) {
  const [openId, setOpenId] = useState<string | null>(null);
  const list = useRef<HTMLElement>(null);
  useLayoutEffect(() => rowToTop(list.current?.querySelector('.rl-opens[aria-expanded="true"]')), [openId]);
  const gates = useTauriQuery<SessionTrayView[]>("list_scheduled_gates", {}, { refetchInterval: HALT_REFRESH_MS });
  const gatesOf = (id: string) => (gates.data ?? []).filter((g) => g.session_id === id);
  const sessions = place.items.flatMap((i) => i.members).filter((m) => m.kind === "session").sort(newestHaltFirst);
  // Standing counts work items, and several sessions can share one.
  const items = place.items.filter((i) => i.members.some((m) => m.kind === "session")).length;
  const tasks = place.items.flatMap((i) => i.members).filter((m) => m.kind === "task").length;
  return (
    <section aria-label="Sessions here" ref={list}>
      {gates.isError && (
        <p role="alert" className="rl-alert">
          The approved runs that wait for their time could not be read.
        </p>
      )}
      {own && gatesOf(own).length > 0 && <Scheduled sessionId={own} rows={gatesOf(own)} />}
      <h3 className="rl-sect">
        Sessions here · {sessions.length}
        {items < sessions.length && ` in ${items} work item${items === 1 ? "" : "s"}`}
      </h3>
      {tasks > 0 && (
        <p className="rl-note">
          {tasks === 1 ? "1 planner task stands here too, not counted: it is controlled on its" : `${tasks} planner tasks stand here too, not counted: each is controlled on its`}{" "}
          own page.
        </p>
      )}
      {sessions.length === 0 && <p className="rl-empty">No session stands here.</p>}
      {sessions.map((s, i) => (
        <Fragment key={s.id}>
          <button
            type="button"
            className="rl-rcard rl-opens"
            aria-expanded={s.id === openId}
            onClick={once(() => setOpenId(s.id === openId ? null : s.id))}
          >
            {s.title}
            {/* Two lines of it: whole, a few halts pushed Context out of reach. */}
            {s.id !== openId && (
              <RowReason row={s}>
                <OnlyYouOf rows={place.yours.cards} sessionId={s.id} />
              </RowReason>
            )}
          </button>
          {gatesOf(s.id).length > 0 && <Scheduled sessionId={s.id} rows={gatesOf(s.id)} />}
          {s.id === openId && (
            <>
              <SessionControls
                sessionId={s.id}
                noun="session"
                title={s.title}
                beside={[
                  above,
                  ...sessions.slice(0, i).map((above) => `${above.id} ${above.spoken} ${above.reason}`),
                  ...[own, ...sessions.slice(0, i + 1).map((above) => above.id)].map((id) => (id ? gatesOf(id).length : 0)),
                  gates.isError,
                ].join(" ")}
              />
              <p className="rl-rfoot">
                <Link to={sessionPath(s.id)}>Open the whole session</Link>
              </p>
            </>
          )}
        </Fragment>
      ))}
    </section>
  );
}

/** The controls of what stands under no Driver: its sessions' alone. */
export function UndrivenControl({ place, above }: { place: Undriven; above: string }) {
  return (
    <div className="rl-rscroll">
      <SessionsUnder place={place} above={above} />
    </div>
  );
}

/**
 * A project's Driver's controls: Pause and Resume (`SessionControls`, the
 * classic session's own commands; bot-hq keeps a Driver for each project, so
 * there is no Close), who is in it, its meeting and its settings; Pause, Resume
 * and Close of each session under it; each Driver participant's context meter (the
 * classic `ContextMeter`); and links to its handoff documents. No card is
 * answered here. `above`: what the radio draws above its panes.
 */
export function RadioControl({ station, above }: { station: Station; above: string }) {
  const sessionId = station.sessionId;
  const { participants, labels } = useParticipantLabels(sessionId);
  const context = useContextStore((s) => s.bySession[sessionId]);
  const docs = useSessionDocuments(sessionId);
  const drivers = participants.filter((p) => station.slugs.includes(p.slug));
  const handoffs = (docs.data ?? []).filter((d) => station.slugs.some((s) => d.slug === `handoff-${s}`));

  const [open, setOpen] = useState<"meeting" | "settings" | null>(null);

  // A new reading can move Pause and the controls of every session below.
  const meter = useRef<HTMLElement>(null);
  const [height, setHeight] = useState(0);
  useResized(meter, () => setHeight(meter.current?.offsetHeight ?? 0));
  const position = `${above} ${height}`;

  return (
    <div className="rl-rscroll">
      <section className="rl-record" aria-label="Context" ref={meter}>
        <h3>Context</h3>
        {drivers.length === 0 && <p className="rl-empty">Reading its roster…</p>}
        {drivers.map((p) => {
          const name = labels[p.slug] ?? "Driver";
          const reading = participantRuntime(context, participants, p);
          return (
            <p key={p.slug} className="rl-meter">
              {name}
              {reading ? (
                <Reading reading={reading} name={name} />
              ) : (
                <StoredReading sessionId={sessionId} slug={p.slug} name={name} />
              )}
            </p>
          );
        })}
      </section>
      {/* Keyed: a Close confirmation opened on one station must not carry
          over to the next station's session. */}
      <SessionControls key={sessionId} sessionId={sessionId} noun="Driver session" title={station.title} beside={position} closes={false} />
      <section className="rl-record" aria-label="Who is in it">
        <h3>Who is in it</h3>
        <div className="rl-sessnow">
          <Roster sessionId={sessionId} meters={false} />
        </div>
        <div className="rl-controls">
          <button type="button" className="rl-soft" onClick={() => setOpen("meeting")}>
            Meeting
          </button>
          <button type="button" className="rl-soft" onClick={() => setOpen("settings")}>
            Session settings
          </button>
        </div>
      </section>
      <SessionsUnder place={station} own={sessionId} above={position} />
      <section className="rl-record" aria-label="Handoff">
        <h3>Handoff</h3>
        {docs.isError && (
          <p role="alert" className="rl-alert">
            Could not read its handoff document.
          </p>
        )}
        {docs.isPending && <p>Reading its documents…</p>}
        {docs.isSuccess && handoffs.length === 0 && <p>No handoff document yet.</p>}
        {handoffs.map((d) => (
          <p key={d.slug}>
            <Link to={relayDocPath(sessionId, d.slug)}>{d.slug}</Link>, updated <When at={d.updated_at} />
          </p>
        ))}
      </section>
      <div key={`over ${sessionId}`} className="rl-skin rl-over">
        <MeetingDialog sessionId={sessionId} open={open === "meeting"} onClose={() => setOpen(null)} />
        <SessionPolicyPanel sessionId={sessionId} open={open === "settings"} onClose={() => setOpen(null)} />
      </div>
    </div>
  );
}
