/** The fence of the code block that `text` ends inside; empty outside one. Only
 *  the same character, at least as often and alone on its line, closes it. */
export function openFence(text: string): string {
  let open = "";
  for (const [, mark, rest] of text.matchAll(/^[ \t]*(`{3,}|~{3,})(.*)$/gm)) {
    if (!open) open = mark[0] === "`" && rest.includes("`") ? "" : mark;
    else if (mark[0] === open[0] && mark.length >= open.length && !rest.trim()) open = "";
  }
  return open;
}
