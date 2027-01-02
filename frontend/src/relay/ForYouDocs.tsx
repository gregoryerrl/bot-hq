import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Fragment, useId, useLayoutEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import type { ActionItemBodyView, ActionItemView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { docPreview } from "../lib/plainLine";
import { useTextPlace } from "./inView";
import { once } from "./once";
import { NEWEST_CHARS, RelayMarkdown } from "./RelayMarkdown";
import { relayDocPath } from "./shellSetting";
import { useAim } from "./useAim";
import { useKept } from "./useKeptScroll";
import { When } from "./When";

/** The one row that stands open, and its text once that is read. They are one
 *  record: whatever takes the row's place takes its text with it. */
type Open = { id: number; doc?: ActionItemBodyView };

/**
 * FOR YOU documents, a row each, on Day and in a project's Documents: a row opens
 * its document in place, one at a time. Done beside it is the user's own mark
 * and nothing but these rows sets it. `undo` offers it back once the row is
 * gone, where no list of the done ones stands below. `opened`: the document
 * the user picked to come here. `above`: what stands above the rows and moves
 * them when it changes. `list`: what a project's list they stand in is kept to.
 * `keep`: the name under which the open one is found again, text and all.
 * `place`: the list whose kept place they are found at.
 */
export function DocRows({
  items,
  done,
  undo = false,
  opened = null,
  above = "",
  list,
  keep,
  place,
}: {
  items: ActionItemView[];
  done: boolean;
  undo?: boolean;
  opened?: number | null;
  above?: string;
  list?: Record<string, string>;
  keep?: string;
  place?: string;
}) {
  const client = useQueryClient();
  const [open, setOpen] = useKept<Open | null>(keep, null, opened === null ? null : { id: opened });
  const openId = open?.id ?? null;
  // Opened in this visit, by an address or by hand, a row is brought to the top.
  // One that stands open as it was left is not, nor in the other list.
  const visit = useRef({ place, opened: opened !== null });
  if (visit.current.place !== place) visit.current = { place, opened: false };
  // Opened without its text, a row reads it anew.
  const toggle = (id: number) => {
    visit.current.opened = true;
    setOpen(id === openId ? null : { id });
  };
  const hold = (id: number, doc?: ActionItemBodyView) => {
    if (open?.id === id && open.doc !== doc) setOpen({ id, doc });
  };
  // Gone from the list, done or taken off, it leaves no text behind.
  const gone = openId !== null && !items.some((d) => d.id === openId);
  useLayoutEffect(() => {
    if (gone) hold(openId);
  });
  const mark = useMutation({
    mutationFn: (m: { doc: ActionItemView; done: boolean; read?: string }) =>
      invoke("set_action_item_done", { id: m.doc.id, done: m.done, ...(m.done && { read: m.read }) }),
    onSettled: () => client.invalidateQueries({ queryKey: ["list_action_items"] }),
  });
  const marked = mark.isSuccess && mark.variables.done ? mark.variables.doc : null;
  // Done acts at one click, and what opens, closes, comes or goes here moves
  // the rows: it waits for the mouse as an open card does.
  const [shown, setShown] = useState("");
  // Done is of what the user has read, and says which revision that is: the
  // row's while the document is closed, else the open text's, also where this
  // list is older or newer than it. It waits while no text stands there, and
  // when the document was written again since.
  const readAt = (d: ActionItemView) => (d.id !== openId ? d.updated_at : open?.doc?.updated_at);
  const unread = (d: ActionItemView) => {
    const at = readAt(d);
    return at === undefined || d.updated_at > at;
  };
  const aim = useAim([above, mark.isError, shown, ...items.map((d) => d.id)].join(" "), { afterClick: true });
  const waits = cn("rl-soft", aim.unaimed && "rl-unaimed");
  return (
    <>
      {aim.hint}
      {mark.isError && (
        <p className="rl-alert" role="alert">
          Could not mark {mark.variables.doc.slug}: {errorMessage(mark.error)}
        </p>
      )}
      {undo && marked && !items.some((d) => d.id === marked.id) && (
        <p className="rl-note" role="status">
          “{marked.slug}” is marked done.{" "}
          <button
            type="button"
            className={waits}
            onClickCapture={aim.onClickCapture}
            onClick={once(() => mark.mutate({ doc: marked, done: false }))}
          >
            Not done
          </button>
        </p>
      )}
      <ul className="rl-foryou" data-rl-list>
        {items.map((d) => (
          <Fragment key={d.id}>
            <li data-rl-head={`text ${d.id}`}>
              <button
                type="button"
                className="rl-arow rl-opens"
                data-rl-item
                aria-expanded={d.id === openId}
                onClick={once(() => toggle(d.id))}
              >
                <span className="rl-docname">
                  <span className="rl-atitle" title={d.slug}>{d.slug}</span>
                  <When at={d.updated_at} />
                </span>
                {/* Open, its first line stands under it. */}
                {d.id !== openId && <span className="rl-preview">{docPreview(d.first_line)}</span>}
                <small className="rl-source" title={d.title}>{d.title}</small>
              </button>
              <button
                type="button"
                className={waits}
                aria-label={`${done ? "Not done" : "Done"}: ${d.slug}`}
                disabled={mark.isPending || (!done && unread(d))}
                onClickCapture={aim.onClickCapture}
                onClick={once(() => mark.mutate({ doc: d, done: !done, read: readAt(d) }))}
              >
                {done ? "Not done" : "Done"}
              </button>
            </li>
            {d.id === openId && (
              <li>
                <DocText item={d} done={done} list={list} kept={open?.doc} opened={visit.current.opened} onShown={setShown} onRead={hold} />
              </li>
            )}
          </Fragment>
        ))}
      </ul>
    </>
  );
}

/** One document, whole, as it stood when it was opened: a rewrite is said and
 *  read on the user's click, never put in place of what is being read. It is
 *  shown from its row on, at the top of the pane, like a card that opens. */
function DocText({
  item,
  done,
  list,
  kept,
  opened,
  onShown,
  onRead,
}: {
  item: ActionItemView;
  done: boolean;
  list?: Record<string, string>;
  /** Its text as it was read before another page was open. On the way back it
   *  is there at once, and the place the page was left at is found over it. */
  kept?: ActionItemBodyView;
  /** In this visit, by an address or by hand. */
  opened: boolean;
  onShown: (what: string) => void;
  /** The text that stands here; none while there is none. */
  onRead: (id: number, doc?: ActionItemBodyView) => void;
}) {
  const read = useQuery({
    // Of this opening alone: the next one, however soon, finds nothing of it.
    queryKey: ["read_action_item", { id: item.id }, useId()],
    queryFn: () => invoke<ActionItemBodyView | null>("read_action_item", { id: item.id }),
    initialData: kept,
    staleTime: Infinity,
    gcTime: 0,
    refetchOnWindowFocus: false,
  });
  const doc = read.data;
  const text = useRef<HTMLElement>(null);
  useTextPlace(text, opened, read.isPending);
  // What it shows moves the rows under it: told each time that changes.
  const rewritten = !!doc && item.updated_at > doc.updated_at;
  useLayoutEffect(() => onShown(`${read.status} ${read.dataUpdatedAt} ${rewritten}`), [onShown, read.status, read.dataUpdatedAt, rewritten]);
  useLayoutEffect(() => onRead(item.id, doc ?? undefined));
  return (
    <section className="rl-doc" aria-label={item.slug} data-rl-part={`text ${item.id}`} ref={text}>
      {read.isPending && <p className="rl-empty">Reading the document…</p>}
      {read.isError && (
        <p className="rl-alert" role="alert">
          Could not read the document: {errorMessage(read.error)}{" "}
          <button type="button" className="rl-soft" disabled={read.isFetching} onClick={() => void read.refetch()}>
            Try again
          </button>
        </p>
      )}
      {doc === null && <p className="rl-empty">It is not a document for you any more.</p>}
      {doc && (
        <>
          {rewritten && (
            <p className="rl-changed" role="status">
              It was written again at <When at={item.updated_at} />, after you opened it.{!done && " Done waits until you have read it again."}{" "}
              <button type="button" className="rl-soft" disabled={read.isFetching} onClick={() => void read.refetch()}>
                Read it again
              </button>
            </p>
          )}
          <RelayMarkdown text={doc.body.slice(0, NEWEST_CHARS)} />
        </>
      )}
      <small>
        {doc && doc.body.length > NEWEST_CHARS ? "This is its first part; the whole is on " : "It is also on "}
        <Link to={relayDocPath(item.session_id, item.slug, list)}>its session&apos;s page</Link>.
      </small>
    </section>
  );
}
