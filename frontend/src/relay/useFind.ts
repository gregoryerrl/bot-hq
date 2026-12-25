import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { FindAnswer, FindHit, FindOlder, FindOrder, FindPage, FindQuestion, FindState } from "../lib/bindings";
import { NO_FILTERS, toQuestion, type Filters } from "./findModel";

/** How long after the last key the question is asked. */
export const ASK_AFTER_MS = 200;
/** How long until a question the index was not ready for is asked again. */
export const AGAIN_MS = 1000;
/** Rows read for one page; the backend reads no more at a time. */
const PAGE = 50;

/** An answer and how far its hits are read. */
export interface Found {
  question: FindQuestion;
  /** The numbers of its rows, those of the pages read so far. */
  rows: number[];
  read: number;
  older: FindOlder | null;
  total: number | null;
  hits: FindHit[];
  /** The index was not complete when it was asked. */
  partial: boolean;
}

export type Asking = "nothing" | "asking" | "not_yet" | "answered" | { failed: string };

const NOT_YET = Symbol("the index is not open");
const ask = (question: FindQuestion, older: FindOlder | null) => invoke<FindAnswer>("find_in_record", { question, older });

/** The next hits of `found`: at least one, unless none are left. */
async function nextHits(found: Found): Promise<Found> {
  let { rows, read, older } = found;
  const hits: FindHit[] = [];
  while (hits.length === 0) {
    if (read >= rows.length) {
      if (!older) break;
      const answer = await ask(found.question, older);
      if (answer.kind !== "found") throw NOT_YET;
      rows = [...rows, ...answer.rows];
      older = answer.rows.length > 0 ? answer.older : null;
      continue;
    }
    const page = await invoke<FindPage>("find_page", { typed: found.question.typed, rows: rows.slice(read, read + PAGE) });
    // The index was closed between the answer and its page.
    if (page.read === 0) throw NOT_YET;
    hits.push(...page.hits);
    read += page.read;
  }
  return { ...found, rows, read, older, hits: [...found.hits, ...hits] };
}

/**
 * A question on the record and its answer. What it asks is what `setTyped` and
 * the filters were given: nothing is read from the address or from storage, and
 * nothing is kept there. It lives as long as the shell, so the dialog finds its
 * question, its list and its place again.
 */
export function useFind(open: boolean) {
  const [typed, setTyped] = useState("");
  const [filters, setFilters] = useState<Filters>(NO_FILTERS);
  const [order, setOrder] = useState<FindOrder>("best");
  const [asking, setAsking] = useState<Asking>("nothing");
  const [found, setFound] = useState<Found | null>(null);
  const [picked, setPicked] = useState(0);
  const [reading, setReading] = useState(false);
  const [round, setRound] = useState(0);
  const question = useMemo(() => toQuestion(typed, filters, order), [typed, filters, order]);
  const state = useTauriQuery<FindState>("find_state", {}, {
    enabled: open,
    staleTime: 0,
    refetchInterval: (q) => (q.state.data?.kind === "complete" ? 10_000 : 1000),
  });
  const complete = useRef(false);
  complete.current = state.data?.kind === "complete";
  // Every question, and every answer to it, carries the number it was asked
  // under: one that is not the newest is dropped.
  const newest = useRef(0);

  useEffect(() => {
    const mine = ++newest.current;
    setReading(false);
    if (question.typed.trim() === "") {
      setAsking("nothing");
      setFound(null);
      return;
    }
    setAsking("asking");
    const wait = setTimeout(async () => {
      const partial = !complete.current;
      try {
        const answer = await ask(question, null);
        if (newest.current !== mine) return;
        if (answer.kind === "nothing") {
          setAsking("nothing");
          setFound(null);
          return;
        }
        if (answer.kind !== "found") throw NOT_YET;
        const { rows, total, older } = answer;
        const first = await nextHits({ question, rows, read: 0, older, total, hits: [], partial });
        if (newest.current !== mine) return;
        setFound(first);
        setPicked(0);
        setAsking("answered");
      } catch (e) {
        if (newest.current === mine) setAsking(e === NOT_YET ? "not_yet" : { failed: errorMessage(e) });
      }
    }, ASK_AFTER_MS);
    return () => clearTimeout(wait);
  }, [question, round]);

  const again = useCallback(() => setRound((n) => n + 1), []);
  useEffect(() => {
    if (!open || asking !== "not_yet") return;
    const wait = setTimeout(again, AGAIN_MS);
    return () => clearTimeout(wait);
  }, [open, asking, again]);

  const more = found !== null && (found.read < found.rows.length || found.older !== null);
  const readMore = useCallback(async () => {
    if (!found || !more || reading || asking !== "answered") return;
    const mine = newest.current;
    setReading(true);
    try {
      const next = await nextHits(found);
      if (newest.current === mine) setFound(next);
    } catch (e) {
      if (newest.current === mine) setAsking(e === NOT_YET ? "not_yet" : { failed: errorMessage(e) });
    } finally {
      if (newest.current === mine) setReading(false);
    }
  }, [found, more, reading, asking]);

  const clear = useCallback(() => {
    setTyped("");
    setFilters(NO_FILTERS);
  }, []);

  return {
    typed, setTyped, filters, setFilters, order, setOrder, clear,
    asking, found, picked, setPicked, more, reading, readMore, again,
    state: state.data,
    stateFailed: state.isError ? errorMessage(state.error) : null,
  };
}
