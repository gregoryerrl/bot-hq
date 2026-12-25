import { Fragment, memo, type ReactNode } from "react";
import { codePieces, holds } from "../lib/codePieces";

/**
 * Code that wraps between its words (`lib/codePieces.ts`). Only how it is drawn
 * changes: what is read out, selected or copied is the text itself. The place
 * around it sets `overflow-wrap`, which breaks a piece longer than its line.
 *
 * A mark and the character after it are kept on one line, never a whole word as
 * a box of its own: a line may go on at both sides of a box, so that `(` or `.`
 * around code in a sentence stood on another line than the code.
 */
export const CodeText = memo(function CodeText({ text }: { text: string }) {
  return (
    <>
      {codePieces(text).map((p, i) => (
        <Fragment key={i}>
          {p.held ? holding(p.text) : p.text}
          {p.joint && <wbr />}
        </Fragment>
      ))}
    </>
  );
});

const holding = (piece: string): ReactNode[] =>
  holds(piece).map(({ at, text, hold }) =>
    hold ? (
      <span key={at} className="whitespace-nowrap">
        {text}
      </span>
    ) : (
      text
    ),
  );
