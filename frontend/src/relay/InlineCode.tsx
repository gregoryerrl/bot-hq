import { CodeText } from "../components/CodeText";

/** Plain text with what stands between backticks drawn as code: a question is
 *  no Markdown document, but agents name files and branches in it that way. */
export function InlineCode({ text }: { text: string }) {
  // A split by a group puts what the group matched at the odd places.
  return text.split(/(`[^`\n]+`)/).map((part, i) =>
    i % 2 === 1 ? (
      <code key={i}>
        <CodeText text={part.slice(1, -1)} />
      </code>
    ) : (
      part
    ),
  );
}
