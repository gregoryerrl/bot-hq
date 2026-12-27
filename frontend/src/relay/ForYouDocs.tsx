import { useMutation, useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Fragment, useLayoutEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { ActionItemBodyView, ActionItemView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { docPreview } from "../lib/plainLine";
import { rowToTop } from "./inView";
import { once } from "./once";
import { NEWEST_CHARS, RelayMarkdown } from "./RelayMarkdown";
import { relayDocPath } from "./shellSetting";
import { useAim } from "./useAim";
import { STATION_DOCS_MAX, type StationDocsRead } from "./useRelayData";
import { When } from "./When";

/**
 * FOR YOU documents, a row each, on Day and at a Driver's station: a row opens
 * its document in place, one at a time. Done beside it is the user's own mark
 * and nothing but these rows sets it. `undo` offers it back once the row is
 * gone, where no list of the done ones stands below. `opened`: the document
 * the user picked to come here. `above`: what stands above the rows and moves
 * them when it changes.
 */
export function DocRows({
  items,
  done,
  undo = false,
  opened = null,
  above = "",
}: {
  items: ActionItemView[];
  done: boolean;
  undo?: boolean;
  opened?: number | null;
  above?: string;
}) {
  const client = useQueryClient();
  const [openId, setOpenId] = useState(opened);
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
  const [text, setText] = useState<{ id: number; at: string } | null>(null);
  const readAt = (d: ActionItemView) => (d.id !== openId ? d.updated_at : text?.id === d.id ? text.at : undefined);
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
      <ul className="rl-foryou">
        {items.map((d) => (
          <Fragment key={d.id}>
            <li>
              <button
                type="button"
                className="rl-arow rl-opens"
                data-rl-item
                aria-expanded={d.id === openId}
                onClick={once(() => setOpenId(d.id === openId ? null : d.id))}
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
                <DocText item={d} done={done} onShown={setShown} onRead={setText} />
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
  onShown,
  onRead,
}: {
  item: ActionItemView;
  done: boolean;
  onShown: (what: string) => void;
  /** Which revision the text that stands here is; `null` while there is none. */
  onRead: (text: { id: number; at: string } | null) => void;
}) {
  const read = useTauriQuery<ActionItemBodyView | null>(
    "read_action_item",
    { id: item.id },
    { staleTime: Infinity, gcTime: 0, refetchOnWindowFocus: false },
  );
  const doc = read.data;
  const text = useRef<HTMLElement>(null);
  // Again once its text stands there: under a last row there was nothing yet
  // to scroll to.
  useLayoutEffect(() => rowToTop(text.current?.closest("li")?.previousElementSibling), [read.isPending]);
  // What it shows moves the rows under it: told each time that changes.
  const rewritten = !!doc && item.updated_at > doc.updated_at;
  useLayoutEffect(() => onShown(`${read.status} ${read.dataUpdatedAt} ${rewritten}`), [onShown, read.status, read.dataUpdatedAt, rewritten]);
  const at = doc?.updated_at;
  useLayoutEffect(() => onRead(at ? { id: item.id, at } : null), [onRead, item.id, at]);
  return (
    <section className="rl-doc" aria-label={item.slug} ref={text}>
      {read.isPending && <p className="rl-empty">Reading the document…</p>}
      {read.isError && (
        <p className="rl-alert" role="alert">
          Could not read the document: {errorMessage(read.error)}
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
        <Link to={relayDocPath(item.session_id, item.slug)}>its session&apos;s page</Link>.
      </small>
    </section>
  );
}

/** The open documents of what stands at one station. */
export function StationDocs({
  docs,
  read,
  opened,
  above,
}: {
  docs: ActionItemView[];
  read: StationDocsRead;
  opened: number | null;
  above: string;
}) {
  if (read.items === undefined)
    return read.failed ? (
      <p className="rl-alert" role="alert">
        Could not read the FOR YOU documents.
      </p>
    ) : (
      <p className="rl-empty">Reading the documents…</p>
    );
  return (
    <div className="rl-stationdocs">
      <p className="rl-note">What the sessions here wrote for you to act on.</p>
      {docs.length === 0 && <p className="rl-empty">No open FOR YOU documents.</p>}
      <DocRows items={docs} done={false} undo opened={opened} above={above} />
      {read.cut && (
        <p className="rl-note">
          Only the {STATION_DOCS_MAX} written last are looked through here; Day lists every one.
        </p>
      )}
    </div>
  );
}
