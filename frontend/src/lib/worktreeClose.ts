import type { NamedFiles, SessionDirty } from "./bindings";

/** One line of a close dialog about the session's worktree, with its names. */
export type WorktreeLine = { text: string; names: string[] };

/** What both close dialogs read before they ask (`check_session_dirty`). */
export type AtClose = Pick<SessionDirty, "dirty_count"> & Partial<SessionDirty>;

const names = (files: NamedFiles) => [
  ...files.shown.map((f) => `${f.name} (${f.size})`),
  ...(files.more > 0 ? [`${files.more} more`] : []),
];

/**
 * What closing does with the files git ignores in the session's worktree
 * (`core::worktree_close`). Uncommitted changes have a line of their own in
 * each dialog, and keep the worktree whole.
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

/** Is there a file the second button, "Close and delete these too", would delete? */
export function canDeleteToo(seen: AtClose | null): boolean {
  const worktree = seen?.worktree;
  return !!seen && !!worktree && seen.dirty_count === 0 && !worktree.kept_whole && names(worktree.files).length > 0;
}

export const DELETE_TOO = "Close and delete these too";
