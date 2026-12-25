import type { NamedFile, SessionDirty } from "./bindings";

/** One line of a close dialog about the session's worktree, with its names. */
export type WorktreeLine = { text: string; names: string[] };

/** What both close dialogs read before they ask (`check_session_dirty`), and
 *  what a close answers that deleted and closed nothing (`close_session`). */
export type AtClose = Pick<SessionDirty, "dirty_count"> & Partial<SessionDirty>;

const names = (files: NamedFile[]) => files.map((f) => `${f.name} (${f.size})`);

/**
 * What closing does with the files git ignores in the session's worktree
 * (`core::worktree_close`), with every name: the second button deletes what
 * stands here. Uncommitted changes have a line of their own in each dialog, and
 * keep the worktree whole.
 */
export function worktreeLines(seen: AtClose | null): WorktreeLine[] {
  const worktree = seen?.worktree;
  if (!seen || !worktree || seen.dirty_count > 0) return [];
  if (worktree.kept_whole) return [{ text: `Its worktree is kept whole: ${worktree.kept_whole}.`, names: [] }];
  const kept = names(worktree.files);
  const gone = names(worktree.build);
  return [
    ...(kept.length > 0 ? [{ text: "Kept in its worktree:", names: kept }] : []),
    ...(gone.length > 0
      ? [{ text: kept.length > 0 ? "Deleted as build output:" : "Deleted with its worktree, as build output:", names: gone }]
      : []),
  ];
}

/** The word of the second button, "Close and delete these too": the digest of the
 *  list that stands in the dialog. `null` where there is no file it would delete. */
export function deleteWord(seen: AtClose | null): string | null {
  const worktree = seen?.worktree;
  if (!seen || !worktree || seen.dirty_count > 0 || worktree.kept_whole || worktree.files.length === 0) return null;
  return worktree.digest;
}

export const DELETE_TOO = "Close and delete these too";

export const LIST_CHANGED =
  "The files in its worktree have changed since they were listed here. Nothing was deleted, and the session is still open.";
