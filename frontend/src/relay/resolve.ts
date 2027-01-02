/**
 * Addresses that name a thing by its id alone: a session that may be a
 * project's Driver, a station of the former radio, an open card, a document
 * for the user. Each has one destination, found before any page is drawn
 * (`Resolving.tsx`).
 */
import { recordSpot } from "./findModel";
import { HOSTED_BASE, RELAY_BASE, type Section } from "./shellSetting";

export type Asked =
  /** `doc`: one of its documents by name. */
  | { kind: "session"; id: string; doc: string | null }
  | { kind: "radio"; id: string; section: Section }
  | { kind: "card"; id: string }
  | { kind: "document"; id: number };

/** The former radio's panes. */
const PANE: Record<string, Section> = {
  chat: "driver",
  standing: "standing",
  cards: "queue",
  docs: "documents",
  log: "log",
  watches: "watches",
  control: "control",
};

/** The words of an address that are spent once it is resolved. Left in, they
 *  would ask again at the destination. */
const SPENT = ["open", "card", "radio", "pane", "doc", "at", "when"];

/** What is left of an address's search, with what the destination adds. */
export function searchFor(search: string, add: Record<string, string> = {}): string {
  const left = new URLSearchParams(search);
  SPENT.forEach((name) => left.delete(name));
  for (const [name, value] of Object.entries(add)) left.set(name, value);
  const text = left.toString();
  return text && `?${text}`;
}

const decoded = (part: string): string | null => {
  try {
    return decodeURIComponent(part);
  } catch {
    return null;
  }
};

/** What an address asks for by id, or `null` for a page that is itself. */
export function askedOf(pathname: string, search: string): Asked | null {
  const query = new URLSearchParams(search);
  const hosted = pathname === HOSTED_BASE || pathname.startsWith(`${HOSTED_BASE}/`);
  const open = query.get("open");
  if (open && !hosted) return { kind: "card", id: open };
  const radio = query.get("radio");
  if (radio && !hosted) return { kind: "radio", id: radio, section: PANE[query.get("pane") ?? ""] ?? "driver" };
  const card = query.get("card");
  if (card && pathname === `${RELAY_BASE}/queue`) return { kind: "card", id: card };
  const doc = query.get("doc");
  if (doc && pathname === RELAY_BASE && /^\d{1,15}$/.test(doc)) return { kind: "document", id: Number(doc) };
  const session = new RegExp(`^(?:${HOSTED_BASE}|${RELAY_BASE})/sessions/([^/]+)/?$`).exec(pathname)?.[1];
  const id = session && decoded(session);
  // A place in the record is read there, a Driver's too. What is one, the
  // session's page asks the same way: what it cannot read there is no place.
  if (!id || (!hosted && recordSpot(query))) return null;
  return { kind: "session", id, doc };
}
