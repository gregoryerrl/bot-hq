import { Markdown } from "../components/Markdown";
import { cn } from "../lib/cn";
import type { MarkRange } from "../lib/markRanges";
import { openFence } from "../lib/openFence";

/** Text written in Markdown, drawn by the classic renderer in Relay's palette
 *  (`rl-skin`), at the size of what surrounds it. */
export function RelayMarkdown({
  text,
  className,
  marks,
}: {
  text: string;
  className?: string;
  /** Ranges of `text` to mark in what is drawn. */
  marks?: readonly MarkRange[];
}) {
  return (
    <div className={cn("rl-skin rl-md", className)}>
      <Markdown marks={marks}>{text}</Markdown>
    </div>
  );
}

/** How much of a long document is drawn: a Driver's log can run to megabytes,
 *  and rendering all of it would hold the window. */
export const NEWEST_CHARS = 40_000;

/**
 * The newest part of a document that is written newest last: all of it, or its
 * end from the first whole paragraph (else line) within `max` characters. A
 * code block the cut falls into is opened again, so what follows is not read
 * inside out.
 */
export function newestPart(body: string, max = NEWEST_CHARS): { text: string; cut: boolean } {
  if (body.length <= max) return { text: body, cut: false };
  const from = body.length - max;
  const at = [body.indexOf("\n\n", from) + 2, body.indexOf("\n", from) + 1].find((i) => i > from && i < body.length) ?? from;
  const fence = openFence(body.slice(0, at));
  return { text: (fence && `${fence}\n`) + body.slice(at), cut: true };
}
