/**
 * A small reader of `relay.css`'s rules, for `relayCss.test.ts` (the same
 * shape as `lib/fonts.ts` beside `fonts.test.ts`): enough CSS to check what
 * the stylesheet promises, not a parser for CSS at large.
 */

export const stripCssComments = (css: string) => css.replace(/\/\*[\s\S]*?\*\//g, "");

/** One rule: the text before its `{`, and its body. */
export interface CssRule {
  prelude: string;
  body: string;
}

/**
 * Every rule in source order. A `@media` rule is listed AND its inner rules
 * after it; a `@keyframes` rule is listed with its body unread (its `from` and
 * `50%` are not selectors).
 */
export function cssRules(css: string): CssRule[] {
  const out: CssRule[] = [];
  const walk = (from: number, to: number) => {
    let start = from;
    let i = from;
    while (i < to) {
      const c = css[i];
      if (c === "{") {
        const prelude = css.slice(start, i).trim();
        let depth = 1;
        let j = i + 1;
        while (depth > 0 && j < to) {
          if (css[j] === "{") depth++;
          else if (css[j] === "}") depth--;
          j++;
        }
        out.push({ prelude, body: css.slice(i + 1, j - 1) });
        if (prelude.startsWith("@media")) walk(i + 1, j - 1);
        i = j;
        start = i;
      } else if (c === "}" || c === ";") {
        i++;
        start = i;
      } else i++;
    }
  };
  walk(0, css.length);
  return out;
}

/** A rule's selectors, split on top-level commas. */
export const selectorsOf = (prelude: string) => prelude.split(",").map((s) => s.trim());
