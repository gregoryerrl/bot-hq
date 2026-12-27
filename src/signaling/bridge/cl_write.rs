//! Direct Context Library writes for agents. `cl_write_file` (create, replace
//! or append) and `cl_edit_file` (an in-place old→new correction) are the two
//! agent write paths, and they share ONE guarded body: traversal guard,
//! size cap, shrink guard, advisory lints, atomic write, git snapshot, index
//! rescan and the close-out gate lift, so no separate `cl_rescan` call is
//! needed and no guard can reach one entry point and not the other.

use super::util::{normalize_cl_path_input, rel_key, replace_exactly};
use super::*;
use crate::policy::secret_scan::{self, SecretSpan};
use crate::storage::Project;
use anyhow::Context;

/// Hard cap on a single CL write. The CL is study notes, not a data store —
/// anything larger than the UI editor's 1 MB read cap (tauri_cmd/cl.rs)
/// would be unreadable there anyway.
const MAX_WRITE_BYTES: usize = 1_048_576; // 1 MiB

/// What a guarded CL write does to its target.
#[derive(Debug, Clone)]
pub(crate) enum WriteOp {
    /// Replace the whole body; creates the file when it does not exist.
    Replace(String),
    /// Add after a blank line; creates the file when it does not exist.
    Append(String),
    /// Replace exactly `expect` non-overlapping occurrences of `old` with
    /// `new` in a file that must already exist (feedback #30, week 35: a
    /// three-line correction cost a 38 KB re-emit, and the cheap alternative —
    /// an append — put the correction 296 lines below the claim it replaced).
    Edit {
        old: String,
        new: String,
        expect: usize,
    },
    /// Replace the whole body, but only over what the writer read: `expected`
    /// is that body, or `None` for "there was no file" (then the file is
    /// created). A file that changed, went away or appeared in between is
    /// refused, in the same critical section as the write
    /// ([`SignalingBridge::cl_write_file_if_unchanged`]).
    ReplaceIf {
        content: String,
        expected: Option<String>,
    },
}

/// What the write did, for the reply.
#[derive(Debug)]
enum Done {
    Created,
    Replaced,
    Appended,
    Edited {
        occurrences: usize,
        old_len: usize,
        new_len: usize,
    },
}

impl Done {
    /// The kind of write, as the snapshot subject records it. `create` and
    /// `replace` showed the writer the whole file; `append` and `edit` did not
    /// — which is what the replace guard's base turns on ([`dropped_lines`]).
    fn kind(&self) -> &'static str {
        match self {
            Done::Created => "create",
            Done::Replaced => "replace",
            Done::Appended => "append",
            Done::Edited { .. } => "edit",
        }
    }
}

/// Everything the blocking half of a write hands back to the reply.
struct Written {
    done: Done,
    lint: Option<String>,
    retired: Vec<String>,
    /// The target's never-versioned content, committed before the write.
    pre: Option<Snapshot>,
    /// Other files' pending changes, committed apart before the write.
    outside: Option<Snapshot>,
    /// The write's own commit.
    snapshot: Snapshot,
    /// Which lines the write changed (`changed_lines`), or "no change".
    changed: Option<String>,
    /// The file's size after the write.
    bytes: usize,
    /// What the reply says of the secrets in the text that was sent.
    secrets: String,
}

/// The file as a write would leave it, with the secrets in what the write
/// brings (`spans`, sorted and disjoint in `composed`) replaced by markers —
/// except one whose every line already stands in `old`, the file as it is now,
/// byte for byte (several lines: next to each other and in that order). Those
/// are left (the user's pick `0237d531`, feedback #251). Without an `old`
/// everything is replaced. Also returns what the reply says of both.
fn mask_new_secrets(composed: String, old: Option<&str>, spans: Vec<SecretSpan>) -> (String, String) {
    if spans.is_empty() {
        return (composed, String::new());
    }
    let held: std::collections::HashSet<&str> = old.map(|old| old.split('\n').collect()).unwrap_or_default();
    let framed = old.map(|old| format!("\n{old}\n"));
    let stands = |span: &SecretSpan| {
        let from = composed[..span.start].rfind('\n').map_or(0, |at| at + 1);
        // A span may end with its last line's break: the line it ends is meant.
        let last = span.end - 1;
        let to = composed.as_bytes()[last..].iter().position(|b| *b == b'\n').map_or(composed.len(), |at| last + at);
        let lines = &composed[from..to];
        if lines.contains('\n') {
            framed.as_ref().is_some_and(|old| old.contains(&format!("\n{lines}\n")))
        } else {
            held.contains(lines)
        }
    };
    let (left, masked): (Vec<_>, Vec<_>) = spans.into_iter().partition(stands);
    let (body, markers) = secret_scan::mask_spans(&composed, &masked);
    let mut note = String::new();
    if !masked.is_empty() {
        note.push_str(&secret_scan::redaction_note(masked.len(), &lines_of(&body, &markers)));
    }
    if !left.is_empty() {
        // Where a left string stands in `body`: as far before the next marker,
        // or before the end, as it stood before that span in `composed`.
        let offsets: Vec<usize> = left
            .iter()
            .map(|span| {
                let next = masked.partition_point(|m| m.start < span.start);
                match masked.get(next) {
                    Some(m) => markers[next] - (m.start - span.start),
                    None => body.len() - (composed.len() - span.start),
                }
            })
            .collect();
        let stops = secret_scan::stops_push(&composed, &left);
        note.push_str(&secret_scan::left_note(left.len(), &lines_of(&body, &offsets), stops));
    }
    (body, note)
}

/// The lines of `body` (1-based, ascending, each once) that hold the bytes at
/// `offsets` (ascending).
fn lines_of(body: &str, offsets: &[usize]) -> Vec<usize> {
    let (mut lines, mut line, mut seen) = (Vec::new(), 1, 0);
    for &offset in offsets {
        line += body.as_bytes()[seen..offset].iter().filter(|b| **b == b'\n').count();
        seen = offset;
        if lines.last() != Some(&line) {
            lines.push(line);
        }
    }
    lines
}

/// The bytes a body has when `places` of `old` in it became `new`, as sent.
fn edited_len(body: usize, old: usize, new: usize, places: usize) -> usize {
    places.saturating_mul(new).saturating_add(body.saturating_sub(places.saturating_mul(old)))
}

/// The refusal of a write whose result is over the cap; `grown` says how.
fn over_the_cap(grown: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{grown} — the CL write cap is 1 MiB. CL files are high-signal study \
         notes; prune first"
    )
}

impl SignalingBridge {
    /// Create or replace `file_path` under `project`'s CL root with `content`.
    /// Missing parent folders are created; the write is atomic (tmp+rename in
    /// the same directory). On success the project index is rescanned
    /// and the session's close-out gate is marked. A post-save index failure
    /// reports the retained write/snapshot and requests rescan, not a re-write.
    pub async fn cl_write_file(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        project: String,
        file_path: String,
        content: String,
        append: bool,
        confirm_shrink: bool,
    ) -> Result<String> {
        self.cl_write_file_with(session_id, agent, project, file_path, content, append, confirm_shrink, false)
            .await
    }

    /// [`Self::cl_write_file`] with the replace guard's override:
    /// `confirm_overwrite` lets a replace drop lines another writer added
    /// since this session last wrote the whole file (feedback #64 — see
    /// [`dropped_lines`]).
    #[allow(clippy::too_many_arguments)]
    pub async fn cl_write_file_with(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        project: String,
        file_path: String,
        content: String,
        append: bool,
        confirm_shrink: bool,
        confirm_overwrite: bool,
    ) -> Result<String> {
        // **F10: what an AGENT writes to the CL is redacted** (the user's pick
        // `c2ca371d`), so a secret an agent writes never reaches the file, the
        // library's git history or its remote. `write_cl` does it, for all
        // four callers: only in the text sent, and not on a line the file
        // already holds ([`mask_new_secrets`]). The Context Library tab saves
        // through `tauri_cmd::cl::cl_write_file`, not here, and stays as the
        // user typed it.
        let op = if append {
            WriteOp::Append(content)
        } else {
            WriteOp::Replace(content)
        };
        self.write_cl(session_id, agent, project, file_path, op, confirm_shrink, confirm_overwrite, None)
            .await
    }

    /// How the refusal of [`Self::cl_write_file_if_unchanged`] starts when the
    /// file is not as the writer read it. A caller tells that case (read
    /// again, redo the change) from every other refusal by it.
    pub const CL_WRITE_CONFLICT: &'static str = "write conflict";

    /// How the refusal of a library write starts when the file WAS saved and
    /// only the index rescan after it failed. A caller tells by it that
    /// nothing is to be written again.
    pub const CL_WRITTEN_NOT_INDEXED: &'static str = "written but NOT indexed";

    /// [`Self::cl_write_file`] for a writer that edits a file it has read: the
    /// replace lands only if the file is still exactly `expected` (the body
    /// that was read), or, with `None`, only if there is still no file. The
    /// comparison runs under the library lock, in the same critical section as
    /// the write, so nothing can land in between.
    ///
    /// This is the guard for writers the session-keyed replace guard
    /// ([`dropped_lines`]) cannot serve: one with no session row and no earlier
    /// whole-file write of its own has no base there, and a writer's own
    /// earlier lines are never protected from its own stale copy. A writer
    /// that passes here has seen the whole current file, so that guard has
    /// nothing to add and is not consulted. Every other guard applies as in
    /// [`Self::cl_write_file`], and the snapshot names the writer the same way.
    #[allow(clippy::too_many_arguments)]
    pub async fn cl_write_file_if_unchanged(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        project: String,
        file_path: String,
        content: String,
        expected: Option<String>,
        confirm_shrink: bool,
    ) -> Result<String> {
        // F10, as in `cl_write_file_with`: the new body is redacted; `expected`
        // must match the file as it is.
        let op = WriteOp::ReplaceIf { content, expected };
        self.write_cl(session_id, agent, project, file_path, op, confirm_shrink, true, None).await
    }

    /// [`Self::cl_write_file_if_unchanged`] pinned to the project folder the
    /// caller resolved and checked: when the project's library folder now
    /// resolves elsewhere, nothing is written and the refusal starts with
    /// [`Self::CL_WRITE_CONFLICT`] (an approved `prod_read_configure` writes
    /// only the file its card named — EYES `45638ad2`). Redacts like it.
    #[allow(clippy::too_many_arguments)]
    pub async fn cl_write_file_if_unchanged_at(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        project: String,
        project_root: PathBuf,
        file_path: String,
        content: String,
        expected: Option<String>,
    ) -> Result<String> {
        let op = WriteOp::ReplaceIf { content, expected };
        self.write_cl(session_id, agent, project, file_path, op, false, true, Some(project_root)).await
    }

    /// Replace `expect_occurrences` occurrences of `old_string` with
    /// `new_string` in an EXISTING `file_path` under `project`'s CL root —
    /// the same contract as an ordinary file-edit tool, behind every guard
    /// `cl_write_file` has. A count that differs from the expectation refuses
    /// and names the count, so a non-unique anchor is widened rather than
    /// guessed at; a result that loses more than half the file is refused
    /// without `confirm_shrink`, exactly like a replace.
    pub async fn cl_edit_file(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        project: String,
        file_path: String,
        old_string: String,
        new_string: String,
        expect_occurrences: usize,
        confirm_shrink: bool,
    ) -> Result<String> {
        if old_string.is_empty() {
            anyhow::bail!("old_string is empty — give the exact text to replace");
        }
        if old_string == new_string {
            anyhow::bail!("old_string and new_string are identical — nothing to change");
        }
        if expect_occurrences == 0 {
            anyhow::bail!("expect_occurrences must be at least 1");
        }
        // F10: only the REPLACEMENT is redacted — `old_string` must match the
        // file as it is, secrets included. So an edit that carries a user-typed
        // secret (raw in `old_string`, repeated in `new_string`) into a line it
        // changes rewrites it to its `[redacted: …]` marker; on a line that
        // comes out as the file held it, it stays.
        let op = WriteOp::Edit {
            old: old_string,
            new: new_string,
            expect: expect_occurrences,
        };
        // An edit names the text it changes, so it cannot drop a line it did
        // not name: the replace guard is not its business.
        self.write_cl(session_id, agent, project, file_path, op, confirm_shrink, false, None)
            .await
    }

    /// The library's root (`<data_dir>/library`), when the bridge has a data
    /// dir — the app's own save (`tauri_cmd::cl::cl_write_file`) snapshots
    /// through it.
    pub fn cl_library_root(&self) -> Option<PathBuf> {
        self.data_dir
            .as_ref()
            .map(|d| crate::paths::Paths::for_data_dir(d.clone()).cl_dir)
    }

    /// The app's own save of an existing CL file, already resolved inside its
    /// project root by the caller — under the library lock and committed as
    /// `(user)` ([`save_user_edit`]). Blocking: run it off the async runtime.
    pub fn cl_save_user_edit_blocking(&self, target: &Path, content: &str) -> Result<()> {
        save_user_edit(self.cl_library_root().as_deref(), target, content)
    }

    /// The one guarded write path both tools share. `op` brings the text as it
    /// was sent; its secrets are looked for here, once, before the lock, and
    /// replaced under it ([`mask_new_secrets`]) before any guard on the result
    /// reads it. The reply names their lines in the stored file.
    #[allow(clippy::too_many_arguments)]
    async fn write_cl(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        project: String,
        file_path: String,
        op: WriteOp,
        confirm_shrink: bool,
        confirm_overwrite: bool,
        pinned_root: Option<PathBuf>,
    ) -> Result<String> {
        if project.trim().is_empty() {
            anyhow::bail!("project is required");
        }
        if file_path.trim().is_empty() || file_path.starts_with('/') || file_path.contains("..") {
            anyhow::bail!("file_path must be a relative CL path within the project");
        }
        // The cap is re-checked on the RESULT inside the closure (an append or
        // an edit grows a file it never re-emits); this is the cheap early
        // refusal for a body that is over it on its own.
        let sent = match &op {
            WriteOp::Replace(c) | WriteOp::Append(c) | WriteOp::ReplaceIf { content: c, .. } => c,
            WriteOp::Edit { new, .. } => new,
        };
        let incoming = sent.len();
        if incoming > MAX_WRITE_BYTES {
            anyhow::bail!(
                "content is {incoming} bytes — the CL write cap is 1 MiB. CL files are \
                 high-signal study notes; trim or split instead"
            );
        }
        let found = secret_scan::find_redactable(sent);
        // Normalize the caller's separators to the stored `/` key form BEFORE
        // the guard below. Without this, an agent writing the natural
        // `agents/rain/notes.md` missed a row keyed `agents\rain\notes.md`,
        // `get_cl_index` returned Ok(None), the `if let Some(row)` never fired,
        // and the agent_visible check was SKIPPED — while Windows resolved both
        // spellings to the SAME FILE, so the write landed on a user-hidden
        // file. Runs after the `..` / leading-`/` validation above so those
        // rejections still see the raw input.
        let file_path = normalize_cl_path_input(&file_path);
        // User-hidden files (agent_visible = 0) refuse AGENT writes: an agent
        // that can't see a diary in search must not be able to overwrite it by
        // guessing its path. The Library UI edits bypass this (different path).
        let storage = self.storage.lock().await.clone();
        // When this session started: the replace guard's base when the session
        // never wrote the whole file (`dropped_lines`).
        let mut session_start = None;
        if let Some(storage) = storage {
            if let Some(row) = storage.get_cl_index(&project, &file_path).await? {
                if !row.agent_visible {
                    anyhow::bail!(
                        "'{file_path}' is marked user-only (hidden from agents) — \
                         ask the user to edit it or unhide it in the Library tab"
                    );
                }
            }
            session_start = storage
                .get_session(&session_id)
                .await
                .ok()
                .flatten()
                .map(|s| s.created_at);
        }
        let project_root = self
            .cl_project_root(&project)
            .await
            .ok_or_else(|| anyhow::anyhow!("bridge data_dir is not configured"))?;
        if let Some(pinned) = pinned_root {
            if pinned != project_root {
                anyhow::bail!(
                    "{}: project '{project}' now keeps its library in `{}`, not the `{}` this write was \
                     checked against, and nothing was written.",
                    Self::CL_WRITE_CONFLICT,
                    project_root.display(),
                    pinned.display()
                );
            }
        }
        // The whole library is one local git repo; every agent write snapshots
        // it (see `git_version_library`).
        let library_root = self.cl_library_root();
        let fp = file_path.clone();
        let proj = project.clone();
        let writer = (agent.clone(), session_id.clone());
        // #216 A3 (EYES 6baf14e7): the caller's commit fence rides into the
        // blocking write and is checked once the library lock is held — a
        // write queued behind another while the user paused writes nothing.
        let fence = crate::storage::current_commit_fence();
        let outcome = tokio::task::spawn_blocking(move || -> Result<Written> {
            // One write at a time, process-wide, from the first read to the
            // last commit (feedback #27/#28 put the git half under this lock;
            // since s-3158eb35 the read is under it too). The library is shared
            // by every project's sessions: a body read BEFORE the lock let an
            // append or an edit computed from it overwrite a change another
            // write landed in between, and the replace guard must see the file
            // as it is when the write happens, not as it was a moment before.
            let _library_git = LIBRARY_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            anyhow::ensure!(fence.as_ref().is_none_or(crate::storage::CommitFence::check), crate::storage::COMMIT_FENCE_REFUSAL);
            let root_real = project_root.canonicalize().map_err(|error| {
                let message = if error.kind() == std::io::ErrorKind::NotFound {
                    format!("project '{proj}' has no CL folder yet at {}. Create or register its folder in Context Library, then retry; nothing was written", project_root.display())
                } else {
                    format!("cannot open the CL folder for project '{proj}' at {}. Check that it is readable, then retry; nothing was written", project_root.display())
                };
                anyhow::Error::new(error).context(message)
            })?;
            let exists = root_real.join(&fp).exists();
            if !exists && matches!(op, WriteOp::Edit { .. }) {
                anyhow::bail!(
                    "no such file '{fp}' in project '{proj}' — cl_edit_file edits an \
                     existing file; create it with cl_write_file"
                );
            }
            let target = if exists {
                resolve_existing_file(&root_real, &fp)?
            } else {
                resolve_new_path(&root_real, &fp)?
            };
            assert_not_protected_globals_write(&proj, &root_real, &target)?;
            // The pre-write body, read ONCE: the append join, the edit and both
            // advisories all work from it. A create has none. An append or an
            // edit NEEDS it and fails on an unreadable target; a replace does
            // not — it keeps writing with the advisories skipped, as it always
            // did (the shrink guard reads metadata, not the body).
            let needs_body = matches!(
                op,
                WriteOp::Append(_) | WriteOp::Edit { .. } | WriteOp::ReplaceIf { expected: Some(_), .. }
            );
            let old_body = match (exists, needs_body) {
                (false, _) => None,
                (true, true) => Some(
                    std::fs::read_to_string(&target)
                        .with_context(|| format!("reading '{fp}' before editing it"))?,
                ),
                (true, false) => std::fs::read_to_string(&target).ok(),
            };
            // Create-vs-existing is keyed on `exists`, never on whether the
            // body could be read: a replace over an unreadable existing file
            // must still run the shrink guard and report "replaced".
            // `placed`: where the written text starts in the file — past the old
            // body for an append, once per occurrence for an edit. `composed`
            // still holds what was sent as it was sent.
            let mut placed = vec![0];
            let (mut done, composed) = match (op, exists, old_body.as_deref()) {
                (WriteOp::Append(content), true, Some(existing)) => {
                    let added = content.len();
                    let joined = if existing.trim_end().is_empty() {
                        content
                    } else {
                        format!("{}\n\n{content}", existing.trim_end())
                    };
                    placed = vec![joined.len() - added];
                    (Done::Appended, joined)
                }
                (WriteOp::Append(content), false, _) | (WriteOp::Replace(content), false, _) => {
                    (Done::Created, content)
                }
                (WriteOp::Replace(content), true, _) => (Done::Replaced, content),
                (WriteOp::Edit { old, new, expect }, true, Some(existing)) => {
                    // Before anything of it is built: a long text at many
                    // places is a thousand times the file, and this holds the
                    // lock of every library write. A count that is not the
                    // expected one is refused below, and builds nothing.
                    if existing.matches(old.as_str()).count() == expect {
                        let grown = edited_len(existing.len(), old.len(), new.len(), expect);
                        if grown > MAX_WRITE_BYTES {
                            return Err(over_the_cap(&format!("the edit would grow '{fp}' to {grown} bytes")));
                        }
                    }
                    // The exact-replace core is shared with `session_doc_edit`
                    // (`util::replace_exactly`), hint text included.
                    let edited = replace_exactly(existing, old.as_str(), new.as_str(), expect)
                        .map_err(|m| {
                            anyhow::anyhow!(
                                "found {} occurrence(s) of old_string in '{fp}', expected {expect} — {}",
                                m.found,
                                m.hint
                            )
                        })?;
                    placed = existing
                        .match_indices(old.as_str())
                        .enumerate()
                        .map(|(nth, (at, _))| at + nth * new.len() - nth * old.len())
                        .collect();
                    (
                        Done::Edited {
                            occurrences: expect,
                            old_len: existing.len(),
                            new_len: edited.len(),
                        },
                        edited,
                    )
                }
                // The conditional replace: each refusal starts with the marker
                // its caller looks for, and nothing has been written.
                (WriteOp::ReplaceIf { content, expected: None }, false, _) => (Done::Created, content),
                (WriteOp::ReplaceIf { expected: None, .. }, true, _) => anyhow::bail!(
                    "{}: '{fp}' already exists — it appeared since the writer looked, and nothing \
                     was written. Read it before deciding what to do with it.",
                    Self::CL_WRITE_CONFLICT
                ),
                (WriteOp::ReplaceIf { expected: Some(_), .. }, false, _) => anyhow::bail!(
                    "{}: '{fp}' is no longer there — it was renamed or removed since it was read, \
                     and nothing was written.",
                    Self::CL_WRITE_CONFLICT
                ),
                (WriteOp::ReplaceIf { content, expected: Some(expected) }, true, Some(existing)) => {
                    if existing != expected {
                        anyhow::bail!(
                            "{}: '{fp}' changed since it was read, and nothing was written. Read it \
                             again and redo the change.",
                            Self::CL_WRITE_CONFLICT
                        );
                    }
                    (Done::Replaced, content)
                }
                // An edit on a missing file was refused above, and an existing
                // file's body was read with `?` for every op that needs it.
                (WriteOp::Edit { .. }, _, _)
                | (WriteOp::Append(_), true, None)
                | (WriteOp::ReplaceIf { expected: Some(_), .. }, true, None) => {
                    unreachable!("an edit, an append or a conditional replace reaches here only with a body")
                }
            };
            // The secrets found in the text sent, at each place it stands. From
            // here on everything reads the file as it will be stored.
            let spans = placed
                .iter()
                .flat_map(|at| {
                    found.iter().map(move |s| SecretSpan {
                        start: at + s.start,
                        end: at + s.end,
                        reason: s.reason,
                    })
                })
                .collect();
            let (final_content, secrets) = mask_new_secrets(composed, old_body.as_deref(), spans);
            let bytes = final_content.len();
            if let Done::Edited { new_len, .. } = &mut done {
                *new_len = bytes;
            }
            if bytes > MAX_WRITE_BYTES {
                let grown = match done {
                    Done::Appended => format!("appending would grow '{fp}' to {bytes} bytes"),
                    Done::Edited { .. } => format!("the edit would grow '{fp}' to {bytes} bytes"),
                    Done::Created | Done::Replaced => format!("'{fp}' would be {bytes} bytes"),
                };
                return Err(over_the_cap(&grown));
            }
            // An edit that deletes more than half the file is the same accident
            // shape as a partial replace, and takes the same flag to confirm.
            if !confirm_shrink && matches!(done, Done::Replaced | Done::Edited { .. }) {
                assert_not_suspicious_shrink(&target, &fp, &final_content)
                    .map_err(|e| super::refused_body::RefusedReplace(e.to_string()))?;
            }
            // Both advisories compare against the pre-write body; neither ever
            // blocks the write.
            // Advisory status-flip lint (issues.md #19).
            let lint = old_body
                .as_deref()
                .and_then(|old| status_flip_warning(old, &final_content));
            // #119: only an explicit new retirement declaration seeds the
            // sweep. Creation and append can state one too; dropped report
            // vocabulary is never evidence of a deletion.
            let retired = retired_terms(old_body.as_deref().unwrap_or(""), &final_content);
            // Content on disk that never reached git (a bare Write/Bash) is
            // committed ALONE before this write replaces it — otherwise the
            // "rollback point" an agent records is a generation stale.
            let pre = match (library_root.as_deref(), exists) {
                (Some(lib), true) => snapshot_unversioned(lib, &target),
                _ => None,
            };
            // A failed pre-snapshot REFUSES the write (EYES b80187af): writing
            // anyway would destroy the only copy of content git never saw —
            // the very loss #27/#28 is about.
            if let Some(Snapshot::Failed(why)) = &pre {
                anyhow::bail!(
                    "'{fp}' holds content that was never versioned, and snapshotting it failed \
                     ({why}) — nothing was written, so that content is intact on disk. Tell the \
                     user; retry once the library's git works again."
                );
            }
            // Every OTHER pending change gets its own commit first (feedback
            // #65): this write's snapshot holds this write and nothing else,
            // and the user's own edits are still versioned and pushed. Its
            // failure is reported, never a refusal — this write touches none
            // of those files.
            let outside = library_root.as_deref().and_then(snapshot_outside_changes);
            // The replace guard (feedback #64): a replace that would drop
            // lines another writer added since this session last saw the
            // whole file is refused, unless the caller confirms it.
            if let (Done::Replaced, false, Some(lib)) = (&done, confirm_overwrite, library_root.as_deref()) {
                let dropped = dropped_lines(
                    lib,
                    &library_rel(lib, &target),
                    &writer.1,
                    session_start.as_deref(),
                    &final_content,
                );
                if !dropped.is_empty() {
                    anyhow::bail!(super::refused_body::RefusedReplace(replace_guard_refusal(&fp, &dropped)));
                }
            }
            atomic_write(&target, &final_content)?;
            // The last step of this write that may fail: past it, nothing may, but by this task breaking
            // off. The native library takes every other failure of a write for one made before anything
            // was saved (`native::library::made`), and tells its writer so.
            // The snapshot names the session and the kind of write (feedback
            // #65, #86): `git log` answers "who wrote this line, from which
            // session", and the replace guard reads the kind back to find
            // this session's last FULL write of the file.
            let summary = format!(
                "cl: {proj}/{fp} ({}, {}, {})",
                writer.0,
                writer.1,
                done.kind()
            );
            let snapshot = match library_root.as_deref() {
                Some(lib) => git_version_library(lib, &target, &summary),
                None => Snapshot::NotARepo,
            };
            let changed = match (&snapshot, library_root.as_deref()) {
                (Snapshot::Committed(sha), Some(lib)) => changed_lines(lib, sha, &library_rel(lib, &target)),
                (Snapshot::NothingToCommit, _) => Some("no change".to_string()),
                _ => None,
            };
            Ok(Written { done, lint, retired, pre, outside, snapshot, changed, bytes, secrets })
        })
        .await
        .context("CL write task panicked")??;
        // The file is saved: from here to this write's end nothing may return a failure but the word that
        // the index did not take it up (`CL_WRITTEN_NOT_INDEXED`), which the native library takes for a
        // save made (`native::library::made`; see the note at `atomic_write`).
        let Written { done, lint, retired, pre, outside, snapshot, changed, bytes, secrets } = outcome;
        self.record_retired_terms(&session_id, &project, retired, Some(&file_path)).await;
        self.record_cl_write(&session_id, &project, &file_path).await;
        // The reviewer's turn digest lists it (feedback #76).
        self.log_cl_write(
            &session_id,
            super::turn_digest::ClWriteRecord {
                at: crate::storage::now_utc(),
                agent: agent.clone(),
                project: project.clone(),
                file_path: file_path.clone(),
                kind: done.kind(),
                bytes,
                changed: changed.clone(),
            },
        );
        let library = self
            .data_dir
            .as_ref()
            .map(|d| crate::paths::Paths::for_data_dir(d.clone()).cl_dir.display().to_string())
            .unwrap_or_default();
        let concurrent = note_cl_writer(&library, &project, &file_path, &session_id);
        let index_error = self.cl_rescan_patiently(&project).await.err();
        if index_error.is_none() {
            // Only successful indexing earns successful-rescan bookkeeping.
            self.mark_cl_rescan(&session_id).await;
        }
        // …and back the library up (rc3 P6). The remote existed and nothing
        // ever pushed to it, so the library drifted from the first session
        // onward — a snapshot, not a backup. Detached, because a network round
        // trip must not sit inside the tool call an agent is waiting on, and
        // fail-open, because a library that cannot push is merely un-backed-up.
        // (Round 9: this line said "detached" while `.await`ing the push —
        // off the reactor thread, but still inside the call. It spawns now.)
        self.push_library_after_write(&session_id);
        let mut msg = match done {
            Done::Created => format!("created '{file_path}' in project '{project}'"),
            Done::Replaced => format!("replaced '{file_path}' in project '{project}'"),
            Done::Appended => format!("appended to '{file_path}' in project '{project}'"),
            Done::Edited {
                occurrences,
                old_len,
                new_len,
            } => format!(
                "edited '{file_path}' in project '{project}' — {occurrences} occurrence(s) \
                 replaced, {old_len} → {new_len} bytes"
            ),
        };
        // Which lines the write changed, from its own commit (feedback #86: a
        // session co-writing a file ran a comparison script after each of
        // three edits to prove it had touched only its half).
        if let Some(changed) = changed {
            msg.push_str(&format!(" — {changed}"));
        }
        // The snapshot's OUTCOME rides the reply (feedback #27/#28, week 35): an
        // agent recorded `git log -1 -- <path>` as its rollback point before a
        // full-file replace, and that commit was a generation stale because a
        // write had never been snapshotted at all. The sha here is the baseline
        // to record; "no snapshot" is a fact to act on, not a silent gap.
        // (A failed pre-snapshot refused the write above.)
        if let Some(Snapshot::Committed(sha)) = &pre {
            msg.push_str(&format!(
                " — the file held content that was never versioned (written outside \
                 cl_write_file); committed it first as {sha}, which holds what was there before \
                 this write"
            ));
        }
        match &outside {
            Some(Snapshot::Committed(sha)) => msg.push_str(&format!(
                " — other library files had changes made outside an agent write (the user's, \
                 or a bare Write); committed them first, apart from this write, as {sha}"
            )),
            Some(Snapshot::Failed(why)) => msg.push_str(&format!(
                " — ⚠ other library files have changes made outside an agent write, and \
                 committing them failed ({why}): they are on disk, unversioned"
            )),
            _ => {}
        }
        msg.push_str(&format!(" — {}", snapshot.describe()));
        if let Some(warning) = concurrent {
            msg.push_str(&warning);
        }
        if let Some(lint) = lint {
            msg.push_str(&lint);
        }
        // A focus.md write says what the file has become (feedback #92): its
        // size, its correction markers and the appends since the last fold —
        // at the moment something can be done about it, not only at the next
        // spawn.
        if file_path == "focus.md" {
            if let Some(root) = self.cl_project_root(&project).await {
                let library = self.library_root();
                if let Some((status, due)) = focus_status(&root.join("focus.md"), library.as_deref()) {
                    msg.push_str(&status);
                    // The advice once per session and file: it counts as given
                    // when a reply carried it, not at the first write.
                    if due && self.session_close_gate.lock().await.entry(session_id.clone()).or_default().focus_advised.insert(project.clone()) {
                        msg.push_str(&format!(" — ⚠ {}", crate::core::session::focus_reorganize_advice()));
                    }
                    msg.push('.');
                }
            }
        }
        msg.push_str(&secrets);
        if let Some(error) = index_error {
            let error = crate::policy::secret_scan::redact_string(format!("{error:#}"));
            anyhow::bail!("{}: {msg}. Indexing failed: {error}. The saved bytes are retained; snapshot status is shown above. Run cl_rescan for project {project:?}; do NOT repeat the write or append.", Self::CL_WRITTEN_NOT_INDEXED);
        }
        Ok(msg)
    }

    /// Scan-then-push the library, off the caller's thread (rc3 **P6**).
    ///
    /// **A refusal is posted as a row, not just logged.** P2's lesson applied
    /// to the user's own data: a scan that quietly declines to push is
    /// indistinguishable from one that never ran, and the failure mode it
    /// guards — a credential file tracked in the library — is one the user has
    /// to act on. Everything else is log-level: an offline machine, or a
    /// non-fast-forward from a concurrent session, is not the user's problem to
    /// fix mid-turn. Nothing here is auto-merged; a rejected push stays
    /// rejected rather than pulling someone else's library on top of this one.
    fn push_library_after_write(self: &Arc<Self>, session_id: &str) {
        let Some(dir) = self.data_dir.clone() else {
            return;
        };
        let bridge = Arc::clone(self);
        let session_id = session_id.to_string();
        let lock = Arc::clone(&self.library_push_lock);
        let handle = tokio::spawn(async move {
            // One push at a time (F7b): a second write's push must start after
            // the first has finished, so it never races the remote ref.
            let _serial = lock.lock().await;
            let root = crate::paths::Paths::for_data_dir(dir).cl_dir;
            let outcome = match tokio::task::spawn_blocking(move || {
                crate::signaling::bridge::scan_then_push(&root)
            })
            .await
            {
                Ok(o) => o,
                Err(e) => {
                    tracing::warn!(%e, "library push task panicked");
                    bridge.note_library_push(crate::signaling::bridge::LibraryPushSeen::broke(&e.to_string()));
                    return;
                }
            };
            // On record for whoever shows the library's backup, whichever way it went. Nothing
            // below reads it: what is logged and what is posted are as they were.
            bridge.note_library_push(crate::signaling::bridge::LibraryPushSeen::of(&outcome));
            match &outcome {
                crate::signaling::bridge::PushOutcome::RefusedSecrets(_) => {
                    let body = format!("[System: {}]", outcome.summary());
                    tracing::warn!(%body, "library push refused by the secret scan");
                    let storage = bridge.storage.lock().await.clone();
                    if let Some(storage) = storage {
                        crate::core::post_system_notice(
                            &storage,
                            Some(&bridge),
                            &session_id,
                            crate::storage::MessageKind::SystemNotice,
                            format!("⚠ {body}"),
                            None,
                        )
                        .await;
                    }
                }
                crate::signaling::bridge::PushOutcome::Failed(_) => {
                    tracing::warn!(summary = %outcome.summary(), "library push")
                }
                _ => tracing::info!(summary = %outcome.summary(), "library push"),
            }
        });
        // Keep the newest handle for the tests; a superseded one is simply
        // dropped — the task it names keeps running to completion (detached).
        *self.library_push.lock().unwrap_or_else(|p| p.into_inner()) = Some(handle);
    }

    /// What the last attempt to push the library came to, in this run of the
    /// app: see [`LibraryPushSeen`]. `None`: none has been tried yet, which
    /// says nothing about whether the library is level with its remote.
    pub fn library_push_seen(&self) -> Option<crate::signaling::bridge::LibraryPushSeen> {
        self.library_push_seen.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn note_library_push(&self, seen: crate::signaling::bridge::LibraryPushSeen) {
        *self.library_push_seen.lock().unwrap_or_else(|p| p.into_inner()) = Some(seen);
    }

    /// Await the most recent detached library push, if one was spawned. Tests
    /// that assert on the remote call this after `cl_write_file`; production
    /// never does — the point of the detachment is that the call returns first.
    #[cfg(test)]
    pub(crate) async fn await_library_push(&self) {
        let handle = self.library_push.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(h) = handle {
            let _ = h.await;
        }
    }
}

/// Uppercase status vocabulary for the flip lint (issues.md #19). Uppercase
/// only: that is how tracked statuses are written in practice, and lowercase
/// prose ("pending review", "work is done") would drown the lint in noise.
const PENDING_WORDS: [&str; 7] =
    ["PENDING", "STILL OWED", "OWED", "BLOCKED", "WAITING", "UNCONFIRMED", "IN PROGRESS"];
const RESOLVED_WORDS: [&str; 8] =
    ["RESOLVED", "DONE", "SHIPPED", "MERGED", "CLOSED", "FIXED", "COMPLETED", "COMPLETE"];

/// Advisory status-flip lint (issues.md #19, warn-not-block): a CL rewrite once
/// upgraded a PENDING-stakeholder question to "RESOLVED (keep both)" by
/// inference — the OPPOSITE of the stakeholder's actual decision (2026-07-24).
/// Detects lines whose pending-family status word disappeared while a matching
/// line gained a resolved-family word, and warns when no evidence marker (commit
/// sha, URL, or date) sits beside the upgrade. Returns None when clean.
fn status_flip_warning(old_body: &str, new_body: &str) -> Option<String> {
    // A line's identity anchor: its first `#123` issue-ref when present, else
    // its normalized leading text (markdown decoration stripped, lowercased).
    fn anchor(line: &str) -> Option<String> {
        if let Some(pos) = line.find('#') {
            let digits: String =
                line[pos + 1..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(format!("#{digits}"));
            }
        }
        let norm: String = line
            .trim_start_matches(['-', '*', '>', ' ', '\t', '.', ')'])
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(['.', ')', ' '])
            .trim()
            .trim_start_matches("**")
            .to_lowercase();
        // The anchor is the item's identity, so cut BEFORE the first status
        // word — otherwise "…refresh: BLOCKED" and "…refresh: DONE" normalize
        // to different anchors and the flip is never matched.
        let cut = PENDING_WORDS
            .iter()
            .chain(RESOLVED_WORDS.iter())
            .filter_map(|w| norm.find(&w.to_lowercase()))
            .min()
            .unwrap_or(norm.len());
        let ident = norm[..cut].trim_end();
        let head: String = if ident.len() >= 8 {
            ident.chars().take(24).collect()
        } else {
            norm.chars().take(24).collect()
        };
        (head.len() >= 8).then_some(head)
    }
    fn has_evidence(line: &str) -> bool {
        // Commit sha: 7+ hex chars containing at least one digit (filters
        // ordinary words like "deadbee"-free prose). URL or ISO date also count.
        let sha = line.split(|c: char| !c.is_ascii_hexdigit()).any(|tok| {
            tok.len() >= 7 && tok.chars().any(|c| c.is_ascii_digit())
        });
        sha || line.contains("http")
            || regex_lite_date(line)
    }
    // `20YY-MM-DD` without pulling a regex crate.
    fn regex_lite_date(line: &str) -> bool {
        line.as_bytes().windows(10).any(|w| {
            w[0] == b'2'
                && w[1] == b'0'
                && w[2].is_ascii_digit()
                && w[3].is_ascii_digit()
                && w[4] == b'-'
                && w[5].is_ascii_digit()
                && w[6].is_ascii_digit()
                && w[7] == b'-'
                && w[8].is_ascii_digit()
                && w[9].is_ascii_digit()
        })
    }

    let new_lines: Vec<&str> = new_body.lines().collect();
    let mut flags = Vec::new();
    for old_line in old_body.lines() {
        if !PENDING_WORDS.iter().any(|w| old_line.contains(w)) {
            continue;
        }
        // Still present verbatim (append path, untouched section): no flip.
        if new_body.contains(old_line.trim()) {
            continue;
        }
        let Some(key) = anchor(old_line) else { continue };
        for (i, new_line) in new_lines.iter().enumerate() {
            let same_item = anchor(new_line).is_some_and(|k| k == key);
            let resolved = RESOLVED_WORDS.iter().any(|w| new_line.contains(w));
            if same_item && resolved {
                let next = new_lines.get(i + 1).copied().unwrap_or("");
                if !has_evidence(new_line) && !has_evidence(next) {
                    flags.push(key.clone());
                }
                break;
            }
        }
    }
    if flags.is_empty() {
        return None;
    }
    flags.truncate(3);
    Some(format!(
        "\n⚠ status-lint: pending→resolved upgrade on {} with no evidence marker \
         (commit sha / URL / date) beside it. Status words need same-turn evidence \
         — cite the merge/message/query output next to the new status, or revert \
         the flip if it was inferred.",
        flags.join(", ")
    ))
}

/// The focus.md status a write reply ends with (feedback #92): size, line-start
/// `SUPERSEDES:` count, appends since the file's last replace (read off the
/// library's own snapshot subjects, which name the kind of write), and whether
/// the reorganize advice is due — by the spawn-time thresholds, so the two
/// surfaces never disagree. `None` when the file is unreadable.
fn focus_status(path: &Path, library_root: Option<&Path>) -> Option<(String, bool)> {
    let body = std::fs::read_to_string(path).ok()?;
    let supersedes = body.lines().filter(|l| l.starts_with("SUPERSEDES:")).count();
    let appends = library_root.map(|lib| appends_since_last_replace(lib, path)).unwrap_or(0);
    let status = format!(
        "\nfocus.md is now {:.1} KB with {} line-start `SUPERSEDES:` entr{} and {} append{} since its last replace",
        body.len() as f64 / 1024.0,
        supersedes,
        if supersedes == 1 { "y" } else { "ies" },
        appends,
        if appends == 1 { "" } else { "s" },
    );
    let due = body.len() > crate::core::session::FOCUS_ADVISORY_BYTES
        || supersedes >= crate::core::session::FOCUS_SUPERSEDES_ADVISORY;
    Some((status, due))
}

/// How many `append` snapshots of `target` the library holds since its last
/// `replace` or `create` one — the snapshot subjects end `(<agent>, <session>,
/// <kind>)`. A user's edit (`(user)`) is neither and does not reset the count.
/// Zero when the library is not a repository.
fn appends_since_last_replace(library_root: &Path, target: &Path) -> usize {
    if !library_root.join(".git").exists() {
        return 0;
    }
    let rel = library_rel(library_root, target);
    let Ok(out) = library_git(library_root, &["log", "--format=%s", "--", &rel]) else { return 0 };
    if !out.status.success() {
        return 0;
    }
    let mut appends = 0;
    for subject in String::from_utf8_lossy(&out.stdout).lines() {
        if subject.ends_with(", append)") {
            appends += 1;
        } else if subject.ends_with(", replace)") || subject.ends_with(", create)") {
            break;
        }
    }
    appends
}

/// Explicit retirement declarations, deliberately narrower than natural-language
/// inference (#119). A code span disappearing from a report proves nothing.
/// Recognize line-leading ``Retired `name` `` / ``Renamed `name` to ...`` and
/// `` `name` was retired `` forms, including list items. Ignore quoted examples,
/// fenced code, questions and modal/negated statements. Physical library-file
/// removals are detected separately from git; missing repo references remain
/// the job of `cl_stale_refs`.
fn declared_retirements(body: &str) -> std::collections::BTreeSet<String> {
    fn span(text: &str) -> Option<(&str, &str)> {
        let rest = text.strip_prefix('`')?;
        let (name, tail) = rest.split_once('`')?;
        (name.len() >= 3 && !name.contains(char::is_whitespace)
            && name.chars().any(char::is_alphabetic))
            .then_some((name, tail.trim_start()))
    }
    fn verb(text: &str) -> Option<(&str, &str)> {
        ["retired", "removed", "deleted", "renamed"].into_iter().find_map(|v| {
            let tail = text.strip_prefix(v)?;
            (tail.is_empty() || tail.starts_with(|c: char| c.is_whitespace() || c == ':' || c == '.'))
                .then_some((v, tail.trim_start_matches(':').trim_start()))
        })
    }
    let mut terms = std::collections::BTreeSet::new();
    let mut fence: Option<char> = None;
    for line in body.lines() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            let mark = line.chars().next().unwrap();
            if fence == Some(mark) { fence = None; }
            else if fence.is_none() { fence = Some(mark); }
            continue;
        }
        if fence.is_some() || line.starts_with('>') || line.contains('?') {
            continue;
        }
        let lower = line.to_lowercase();
        let line = lower.strip_prefix("- ").or_else(|| lower.strip_prefix("* ")).unwrap_or(&lower);
        let declaration = if let Some((v, rest)) = verb(line) {
            span(rest).map(|(name, tail)| (name, v, tail))
        } else {
            span(line).and_then(|(name, rest)| {
                let rest = rest.strip_prefix("was ").or_else(|| rest.strip_prefix("is "))
                    .or_else(|| rest.strip_prefix("has been ")).unwrap_or(rest);
                verb(rest).map(|(v, tail)| (name, v, tail))
            })
        };
        if let Some((name, v, tail)) = declaration {
            // Renaming must name the destination. Removing a name FROM a
            // report/list is not a declaration that the named thing is gone.
            if (v != "renamed" || tail.starts_with("to ")) && !tail.starts_with("from ") {
                terms.insert(name.to_string());
            }
        }
    }
    terms
}

/// Newly stated retirements only, at most twelve per write. Existing historical
/// declarations copied into a fresh EOD do not become this session's changes.
pub(super) fn retired_terms(old: &str, new: &str) -> Vec<String> {
    let before = declared_retirements(old);
    declared_retirements(new).difference(&before).take(12).cloned().collect()
}

/// Whether the source STILL declares this retirement. A later correction
/// retracting it must cancel the pending close-out warning.
pub(super) fn declares_retirement(body: &str, term: &str) -> bool {
    declared_retirements(body).contains(term)
}

/// Extensions a CL file names when it cites a FILE. An allow-list: `and/or`,
/// `I/P/A/V` and `github.com` are prose, and counting them as filename terms
/// brought back the very noise the sweep was narrowed to remove (EYES
/// 8179f7cc).
const FILE_EXTENSIONS: &[&str] = &[
    "md", "markdown", "txt", "json", "jsonl", "yaml", "yml", "toml", "ini", "cfg", "conf", "env",
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "py", "rb", "go", "java", "kt", "swift", "c",
    "h", "cpp", "hpp", "cs", "php", "sh", "zsh", "bash", "fish", "ps1", "sql", "csv", "tsv",
    "html", "htm", "css", "scss", "xml", "svg", "png", "jpg", "jpeg", "gif", "pdf", "lock",
    "log", "bak", "patch", "diff", "proto", "graphql", "vue", "svelte", "dart", "lua",
    "ipynb", "sqlite", "db", "plist", "dmg", "zip", "gz", "tgz",
];

/// A filename is a stem of 2+ characters with a KNOWN extension (so `e.g`,
/// `1.0.6`, `github.com` are not files); a path without a filename counts only
/// when it is anchored like one (`/…`, `./…`, `~/…`, `projects/…`) — so prose
/// slashes (`and/or`, `read/write`, `Added/Fixed/Changed`) never do. URLs are
/// not artifacts.
fn is_artifact(t: &str) -> bool {
    if t.len() < 4 || t.contains("://") || !t.chars().any(char::is_alphabetic) {
        return false;
    }
    let last = t.rsplit('/').next().unwrap_or(t);
    let is_file = last.rsplit_once('.').is_some_and(|(stem, ext)| {
        stem.chars().count() >= 2 && FILE_EXTENSIONS.contains(&ext)
    });
    let anchored = ["/", "./", "~/", "projects/"].iter().any(|p| t.starts_with(p));
    let is_path = anchored && t.split('/').filter(|seg| !seg.is_empty()).count() >= 2;
    is_file || is_path
}

/// Is `term` a filename/path term (vs a word)? The two match differently.
pub(super) fn is_artifact_term(term: &str) -> bool {
    term.contains('.') || term.contains('/')
}

/// Does `line` cite `term`? Words match a whole token, case-insensitively;
/// filenames/paths match as a case-insensitive substring bounded by
/// non-name characters (a `/` before is fine: `x/eod.md` cites `eod.md`).
pub(super) fn line_cites(line: &str, term: &str) -> bool {
    if !is_artifact_term(term) {
        return line
            .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
            .any(|tok| tok.trim_matches(['-', '_']).eq_ignore_ascii_case(term));
    }
    let lower = line.to_lowercase();
    let name_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let mut from = 0;
    while let Some(pos) = lower[from..].find(term) {
        let start = from + pos;
        let end = start + term.len();
        let before_ok = lower[..start].chars().next_back().is_none_or(|c| !name_char(c) || c == '/');
        let after_ok = lower[end..].chars().next().is_none_or(|c| !name_char(c) || c == '.' && lower[end + 1..].chars().next().is_none_or(|n| !name_char(n)));
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
        while !lower.is_char_boundary(from) {
            from += 1;
        }
    }
    false
}

/// Cap on the close-out sweep's reported hits — the point is to surface the
/// contradiction, not to paste the library back at the agent.
pub(super) const SWEEP_MAX_HITS: usize = 20;

/// Files the sweep never flags, because keeping an old term is their JOB:
/// `decisions.md` is append-only history (rewriting it is forbidden), and the
/// dated `learnings-*` / `notes-<date>-*` files are session records of what was
/// true when written. Flagging them would make every sweep noisy and train the
/// reader to skip it.
fn sweep_skips(file_name: &str) -> bool {
    super::cl_staleness::is_history_file(file_name)
}

/// A term the close-out sweep looks for, with the write that retired it
/// (`None`: a library file removed or renamed since the session began).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RetiredTerm {
    pub term: String,
    pub retired_by: Option<String>,
}

/// Where the sweep looks for WORD terms. Filenames and paths are always
/// looked for across the whole root: a renamed `eod.md` is cited from
/// anywhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WordScope {
    /// Every `.md` under the root (a project's own folder).
    Whole,
    /// The root's own top-level files plus one project folder — the
    /// `_globals` shape (feedback #87 a-i): a write to a root file used to
    /// have its ordinary words searched through every project's library
    /// ("follow-up" in Minecraft's notes, 263 hits in one close), when only
    /// the root files and the session's own project can be about it.
    RootAndProject(String),
}

/// Grep one CL root for surviving uses of `terms`. Returns
/// `"<file>:<line> — "<term>" (retired by your write to <file>)"` strings, at
/// most one per (file, term) so a term repeated through a file reports once.
/// Case-insensitive, whole-token match: substring matching would flag "duo"
/// inside "duologue".
pub(super) fn sweep_project(
    root: &Path,
    project: &str,
    terms: &[RetiredTerm],
    own_files: &[String],
    words: &WordScope,
) -> Vec<String> {
    fn md_files(dir: &Path, out: &mut Vec<PathBuf>, depth: usize, recurse: bool) {
        if depth > 4 || out.len() > 500 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if recurse {
                    md_files(&path, out, depth + 1, true);
                }
            } else if path.extension().is_some_and(|e| e == "md") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    md_files(root, &mut files, 0, true);
    files.sort();
    // The files whose WORDS are checked: all of them, or the root's own
    // top-level files plus the named project's folder.
    let word_files: std::collections::HashSet<PathBuf> = match words {
        WordScope::Whole => files.iter().cloned().collect(),
        WordScope::RootAndProject(own_project) => {
            let mut narrow = Vec::new();
            md_files(root, &mut narrow, 0, false);
            md_files(&root.join("projects").join(own_project), &mut narrow, 0, true);
            narrow.into_iter().collect()
        }
    };
    let mut hits = Vec::new();
    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if sweep_skips(name) {
            continue;
        }
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        // `/`-form so the reported hit path matches the CL key the reader will
        // search for, rather than a native `agents\rain\x.md` spelling.
        let rel = rel_key(&path, root).unwrap_or_else(|| path.display().to_string());
        let own = own_files.iter().any(|f| f == &rel);
        let words_here = word_files.contains(&path);
        for RetiredTerm { term, retired_by } in terms {
            // A file this session itself wrote is skipped for WORD terms (it
            // was just brought up to date by hand) — never for a filename or
            // path: a partly-updated file is exactly where a stale `eod.md`
            // survives (plan review M4). Word terms are also only looked for
            // inside the word scope.
            if !is_artifact_term(term) && (own || !words_here) {
                continue;
            }
            if let Some((lineno, _)) = body.lines().enumerate().find(|(_, line)| {
                let lower = line.to_lowercase();
                line_cites(line, term)
                    && !super::cl_staleness::RETIREMENT_MARKERS.iter().any(|m| lower.contains(m))
            }) {
                let by = match retired_by {
                    Some(source) => format!(" (explicitly retired in {source})"),
                    None => " (a library file removed or renamed this session)".to_string(),
                };
                hits.push(format!("  {project}/{rel}:{} — \"{term}\"{by}", lineno + 1));
            }
        }
    }
    hits
}

/// Refuse a replace that looks like accidental data loss: writing an empty
/// body over a non-empty file, or shrinking it by more than half. Both real
/// incidents from the 2026-07-27 archive study — `temp.md` truncated to 0
/// bytes, and an approved draft replaced wholesale. `confirm_shrink: true`
/// overrides when the shrink is intentional (pruning is legitimate CL work).
fn assert_not_suspicious_shrink(target: &Path, rel_path: &str, new_content: &str) -> Result<()> {
    let old_len = std::fs::metadata(target).map(|m| m.len()).unwrap_or(0);
    if old_len == 0 {
        return Ok(());
    }
    let new_len = new_content.len() as u64;
    if new_len == 0 {
        anyhow::bail!(
            "refusing to replace non-empty '{rel_path}' ({old_len} bytes) with EMPTY \
             content. If intentional, pass confirm_shrink: true; to add content \
             instead, use mode: \"append\""
        );
    }
    if new_len * 2 < old_len {
        anyhow::bail!(
            "refusing to shrink '{rel_path}' from {old_len} to {new_len} bytes \
             (>50% loss) — this shape is usually a partial rewrite that would destroy \
             the rest. Correct a passage in place with cl_edit_file, add with mode: \
             \"append\", write the full replacement, or pass confirm_shrink: true if \
             the prune is intentional"
        );
    }
    Ok(())
}

/// Version the library after a successful agent write: lazily `git init` the
/// library root, then stage-all + commit with a fixed synthetic identity (no
/// dependence on the user's git config). Fail-open at every step — versioning
/// must never break a CL write. This makes the history agents already assumed
/// existed (an agent replaced a user-approved draft while recording "archived
/// in git history"; the library was not a repo) actually exist.
///
/// Returns what the versioning did, so the tool reply can carry the commit
/// (the agent's real rollback point) or say plainly that there is none.
/// The library's HEAD sha, when the library is a git repo with a commit.
pub(super) fn library_head(library_root: &Path) -> Option<String> {
    if !library_root.join(".git").exists() {
        return None;
    }
    let out = library_git(library_root, &["rev-parse", "HEAD"]).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `(project, term)` for every CL file deleted or renamed since `head` —
/// committed or still only in the working tree — as the sweep's filename
/// terms: the basename, and the project-relative path when it is nested.
/// `projects/<p>/…` belongs to project `p`; anything else to `_globals`.
/// The library is shared, so another session's removals in the same window
/// are included — the sweep is advisory.
pub(super) fn library_files_removed_since(library_root: &Path, head: &str) -> Vec<(String, String)> {
    let Ok(out) = library_git(
        library_root,
        &["diff", "--no-ext-diff", "--name-status", "-M", "--diff-filter=DR", head],
    ) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut gone = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut cols = line.split('\t');
        let status = cols.next().unwrap_or("");
        let Some(old) = cols.next() else { continue };
        if !(status.starts_with('D') || status.starts_with('R')) {
            continue;
        }
        let (project, rel) = match old.strip_prefix("projects/").and_then(|r| r.split_once('/')) {
            Some((p, rest)) => (p.to_string(), rest.to_lowercase()),
            None => (crate::storage::Project::GLOBALS.to_string(), old.to_lowercase()),
        };
        let base = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        if is_artifact(&base) {
            gone.push((project.clone(), base.clone()));
        }
        if rel != base && is_artifact(&rel) {
            gone.push((project, rel));
        }
    }
    gone
}

/// How recently another session's write to the same CL file counts as
/// concurrent (feedback #44(3): two sessions edited the shared EOD files the
/// same afternoon, and one chased a "change" that was the other's write).
const CONCURRENT_WRITE_WINDOW: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// The last session to write each CL file, process-wide (every session runs in
/// this one app).
/// Keyed by (library root, project, file): one app has one library, and the
/// root keeps two libraries (tests, or a dev build beside a release) apart.
static CL_LAST_WRITER: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(String, String, String), (String, std::time::Instant)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Record this write and, when a DIFFERENT session wrote the same file within
/// [`CONCURRENT_WRITE_WINDOW`], return the warning the reply carries.
fn note_cl_writer(library: &str, project: &str, file_path: &str, session_id: &str) -> Option<String> {
    let mut map = CL_LAST_WRITER.lock().unwrap_or_else(|p| p.into_inner());
    let key = (library.to_string(), project.to_string(), file_path.to_string());
    let warning = match map.get(&key) {
        Some((other, at)) if other != session_id && at.elapsed() < CONCURRENT_WRITE_WINDOW => Some(format!(
            " — ⚠ another session ({other}) wrote this file {} min ago: re-read it before \
             relying on your copy, and check you did not replace its change (both versions are \
             in the library's git history)",
            at.elapsed().as_secs() / 60
        )),
        _ => None,
    };
    map.insert(key, (session_id.to_string(), std::time::Instant::now()));
    warning
}

/// Serialises every library git operation in this process (see the write
/// path): a sync mutex, held on the blocking thread for add + commit.
static LIBRARY_GIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `git` in the library the way bot-hq runs it on its own: the hardened
/// invocation (repo hooks and fsmonitor off — `core::git`) plus signing off,
/// so a global `commit.gpgsign` or a library hook cannot fail every CL
/// snapshot (EYES b80187af). Identity is passed per commit.
fn library_git(library_root: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    crate::core::git::hardened(library_root)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
}

/// Commit `target` ALONE when its on-disk content never reached git — written
/// with a bare `Write`/`Bash`, or left uncommitted by an interrupted write —
/// before a CL write replaces it (feedback #27/#28: a session recorded a
/// rollback point that was a generation stale because the latest content had
/// never been snapshotted). Only this path is committed (`git commit -- <p>`):
/// the library is shared, and another session's pending edits must not ride
/// along under this message. `None` when there is nothing to do.
fn snapshot_unversioned(library_root: &Path, target: &Path) -> Option<Snapshot> {
    if !library_root.join(".git").exists() {
        return None; // nothing was ever versioned, so nothing can be stale
    }
    let rel = library_rel(library_root, target);
    let git = |args: &[&str]| library_git(library_root, args);
    let status = git(&["status", "--porcelain", "--", &rel]).ok()?;
    if !status.status.success() || status.stdout.is_empty() {
        return None; // clean: the current content is already a commit
    }
    match git(&["add", "--", &rel]) {
        Ok(out) if out.status.success() => {}
        Ok(out) => return Some(Snapshot::Failed(format!(
            "git add: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
        Err(e) => return Some(Snapshot::Failed(e.to_string())),
    }
    let message = format!("cl: {rel} (unversioned content found before a write)");
    match git(&[
        "-c", "user.name=bot-hq", "-c", "user.email=bot-hq@local",
        "commit", "-q", "-m", &message, "--", &rel,
    ]) {
        Ok(out) if out.status.success() => Some(match git(&["rev-parse", "--short=7", "HEAD"]) {
            Ok(rev) if rev.status.success() => {
                Snapshot::Committed(String::from_utf8_lossy(&rev.stdout).trim().to_string())
            }
            _ => Snapshot::Committed("(sha unreadable)".into()),
        }),
        Ok(out) => Some(Snapshot::Failed(format!(
            "git commit: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
        Err(e) => Some(Snapshot::Failed(e.to_string())),
    }
}

/// `target`'s path inside the library, `/`-separated — the form git takes.
fn library_rel(library_root: &Path, target: &Path) -> String {
    let root = library_root.canonicalize().unwrap_or_else(|_| library_root.to_path_buf());
    target
        .strip_prefix(&root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| target.to_string_lossy().to_string())
}

/// Commit every pending change in the library, APART from the write about to
/// happen (feedback #65): until s-3158eb35 each snapshot was `git add -A`
/// under the writing agent's name, so the user's own edit of one file rode
/// another session's snapshot of another (`dcd290b`, `163f6a8`), and `git log`
/// could not say who changed what. Now this commit carries them, named for
/// what they are, and the write's own commit carries the write alone. Nothing
/// is dropped from the backup: this is the only thing that versions (and so
/// pushes) edits made outside a CL write.
///
/// A library that is not a repository yet is initialised here, so its first
/// commit is what was already there, not the first agent write. `None` when
/// there is nothing pending.
fn snapshot_outside_changes(library_root: &Path) -> Option<Snapshot> {
    let git = |args: &[&str]| library_git(library_root, args);
    if !library_root.join(".git").exists() {
        match git(&["init", "-q"]) {
            Ok(out) if out.status.success() => {}
            other => {
                tracing::warn!(?other, root = %library_root.display(), "CL git init failed; library writes are unversioned");
                return Some(Snapshot::Failed("git init failed".into()));
            }
        }
    }
    match git(&["add", "-A"]) {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            return Some(Snapshot::Failed(format!(
                "git add: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
        Err(e) => return Some(Snapshot::Failed(e.to_string())),
    }
    let names = match git(&["-c", "core.quotepath=off", "diff", "--cached", "--name-only"]) {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>(),
        Ok(out) => {
            return Some(Snapshot::Failed(format!(
                "git diff --cached: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
        Err(e) => return Some(Snapshot::Failed(e.to_string())),
    };
    if names.is_empty() {
        return None;
    }
    const LISTED: usize = 20;
    let subject = format!("cl: {} file(s) changed outside an agent write", names.len());
    let mut body = names.iter().take(LISTED).cloned().collect::<Vec<_>>().join("\n");
    if names.len() > LISTED {
        body.push_str(&format!("\n…and {} more", names.len() - LISTED));
    }
    match git(&[
        "-c", "user.name=bot-hq", "-c", "user.email=bot-hq@local",
        "commit", "-q", "-m", &subject, "-m", &body,
    ]) {
        Ok(out) if out.status.success() => Some(match git(&["rev-parse", "--short=7", "HEAD"]) {
            Ok(rev) if rev.status.success() => {
                Snapshot::Committed(String::from_utf8_lossy(&rev.stdout).trim().to_string())
            }
            _ => Snapshot::Committed("(sha unreadable)".into()),
        }),
        Ok(out) => Some(Snapshot::Failed(format!(
            "git commit: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
        Err(e) => Some(Snapshot::Failed(e.to_string())),
    }
}

/// Commit `target` — and only `target` — with `summary` (feedback #65: a
/// snapshot holds the write it names and nothing else; every other pending
/// change was committed apart by [`snapshot_outside_changes`] just before).
/// `git commit -- <path>` records that path's content and ignores anything
/// else in the index, so a half-finished outside commit cannot ride along.
fn git_version_library(library_root: &Path, target: &Path, summary: &str) -> Snapshot {
    let git = |args: &[&str]| library_git(library_root, args);
    if !library_root.join(".git").exists() {
        return Snapshot::Failed("the library is not a git repository".into());
    }
    let rel = library_rel(library_root, target);
    match git(&["add", "--", &rel]) {
        Ok(out) if out.status.success() => {}
        other => {
            tracing::warn!(?other, "CL git add failed; skipping version commit");
            return Snapshot::Failed("git add failed".into());
        }
    }
    // "Nothing to commit" is decided HERE, by git itself — not inferred from a
    // failed commit, which would report a lock clash or a hook refusal as "the
    // library already held this content" (feedback #27/#28).
    match git(&["diff", "--cached", "--quiet", "--", &rel]) {
        Ok(out) if out.status.success() => return Snapshot::NothingToCommit,
        Ok(out) if out.status.code() == Some(1) => {} // staged changes — commit them
        other => {
            tracing::warn!(?other, "CL git diff --cached failed; skipping version commit");
            return Snapshot::Failed("git diff --cached failed".into());
        }
    }
    match git(&[
        "-c",
        "user.name=bot-hq",
        "-c",
        "user.email=bot-hq@local",
        "commit",
        "-q",
        "-m",
        summary,
        "--",
        &rel,
    ]) {
        Ok(out) if out.status.success() => match git(&["rev-parse", "--short=7", "HEAD"]) {
            Ok(rev) if rev.status.success() => {
                Snapshot::Committed(String::from_utf8_lossy(&rev.stdout).trim().to_string())
            }
            _ => Snapshot::Committed("(sha unreadable)".into()),
        },
        // Staged changes and a failed commit: a real failure, said as one.
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            tracing::warn!(%stderr, "CL git commit failed");
            Snapshot::Failed(format!("git commit: {stderr}"))
        }
        Err(err) => {
            tracing::warn!(%err, "CL git commit failed");
            Snapshot::Failed(err.to_string())
        }
    }
}

/// What versioning a CL write did — the reply's rollback line (feedback #27).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Snapshot {
    /// A commit landed; the short sha is the baseline to record.
    Committed(String),
    /// The library was already at this content — no new commit, the previous
    /// HEAD is the baseline.
    NothingToCommit,
    /// Versioning failed (init / add / commit) — the write is on disk and
    /// UNVERSIONED until a later write sweeps it up.
    Failed(String),
    /// No library root resolved — the write is on disk and unversioned.
    NotARepo,
}

impl Snapshot {
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Committed(sha) => format!("snapshot {sha} (the rollback point to record)"),
            Self::NothingToCommit => "no new snapshot: the library already held this content \
                 (the previous commit is the rollback point)"
                .to_string(),
            Self::Failed(why) => format!(
                "NO SNAPSHOT TAKEN ({why}): the write is on disk but unversioned — do not \
                 record a rollback point from git log"
            ),
            Self::NotARepo => "NO SNAPSHOT TAKEN (no library root): the write is on disk but \
                 unversioned"
                .to_string(),
        }
    }
}

/// Which lines the commit `sha` changed in `rel`, for the reply (feedback
/// #86): the new-side line ranges of its hunks — at most four, then "and N
/// more" — and the +/− counts. A range like `after 75` is a pure deletion
/// following that line. `None` when git cannot say (the reply then just omits
/// it; the snapshot line already says what was versioned).
fn changed_lines(library_root: &Path, sha: &str, rel: &str) -> Option<String> {
    let git = |args: &[&str]| library_git(library_root, args).ok().filter(|o| o.status.success());
    let numstat = git(&["show", "--format=", "--numstat", "--no-renames", sha, "--", rel])?;
    let numstat = String::from_utf8_lossy(&numstat.stdout).to_string();
    let mut fields = numstat.lines().next()?.split('\t');
    let (added, removed) = (fields.next()?, fields.next()?);
    if added == "-" {
        return Some("a binary change".to_string());
    }
    let hunks = git(&["show", "--format=", "-U0", "--no-color", "--no-ext-diff", sha, "--", rel])?;
    let ranges: Vec<String> = String::from_utf8_lossy(&hunks.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("@@ -"))
        .filter_map(|l| {
            // `@@ -a[,b] +c[,d] @@`: the new side is `c[,d]`, d defaulting to 1.
            let new_side = l.split(' ').nth(1)?.strip_prefix('+')?;
            let (start, len) = match new_side.split_once(',') {
                Some((s, n)) => (s.parse::<u64>().ok()?, n.parse::<u64>().ok()?),
                None => (new_side.parse::<u64>().ok()?, 1),
            };
            Some(match len {
                0 => format!("after {start}"),
                1 => start.to_string(),
                n => format!("{start}–{}", start + n - 1),
            })
        })
        .collect();
    if ranges.is_empty() {
        return Some("no change".to_string());
    }
    const SHOWN: usize = 4;
    let mut listed = ranges.iter().take(SHOWN).cloned().collect::<Vec<_>>().join(", ");
    if ranges.len() > SHOWN {
        listed.push_str(&format!(" and {} more", ranges.len() - SHOWN));
    }
    let noun = if ranges.len() == 1 && !listed.contains('–') && !listed.starts_with("after") {
        "line"
    } else {
        "lines"
    };
    Some(format!("{noun} {listed} (+{added} −{removed})"))
}

/// Who a library commit's subject says made it — the replace guard's
/// attribution, read back from the subjects this file writes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Writer {
    /// `cl: <path> (<agent>, <session>, <kind>)` — an agent write since
    /// s-3158eb35. `full` = the kind was `create` or `replace`.
    Session { agent: String, session: String, full: bool },
    /// `cl: <path> (<agent>)` — an agent write from before the session was
    /// recorded.
    Agent(String),
    /// `cl: <path> (user)` — the app's own save.
    User,
    /// Content committed by [`snapshot_unversioned`] or
    /// [`snapshot_outside_changes`]: a bare Write, a script, or an editor
    /// outside the app.
    Outside,
    /// Anything else — a commit made by hand in the library.
    Other(String),
}

impl Writer {
    fn parse(subject: &str) -> Self {
        if subject.ends_with("(unversioned content found before a write)")
            || subject.ends_with("changed outside an agent write")
        {
            return Writer::Outside;
        }
        if subject.starts_with("cl: ") && subject.ends_with(" (user)") {
            return Writer::User;
        }
        let inner = subject
            .strip_prefix("cl: ")
            .and_then(|s| s.strip_suffix(')'))
            .and_then(|s| s.rsplit_once(" (").map(|(_, inner)| inner));
        match inner.map(|i| i.split(", ").collect::<Vec<_>>()).as_deref() {
            Some([agent, session, kind]) => Writer::Session {
                agent: agent.to_string(),
                session: session.to_string(),
                full: matches!(*kind, "create" | "replace"),
            },
            Some([agent]) => Writer::Agent(agent.to_string()),
            _ => Writer::Other(subject.to_string()),
        }
    }

    fn session(&self) -> Option<&str> {
        match self {
            Writer::Session { session, .. } => Some(session),
            _ => None,
        }
    }

    fn describe(&self) -> String {
        match self {
            Writer::Session { agent, session, .. } => format!("{agent}, {session}"),
            Writer::Agent(agent) => format!("{agent} (session not recorded)"),
            Writer::User => "the user, saved in the app".to_string(),
            Writer::Outside => "an edit outside the CL write tools".to_string(),
            Writer::Other(subject) => format!("commit \"{subject}\""),
        }
    }
}

/// A line another writer added that a replace would drop.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DroppedLine {
    /// 1-based, in the file as it is now.
    line: usize,
    text: String,
    writer: String,
    commit: String,
}

/// The replace guard (feedback #64): the lines of `rel` that another writer
/// added since THIS session last saw the whole file, which `new_body` would
/// drop.
///
/// The incident: a session replaced `_globals/eod-tldr.md` to redraft its half
/// of an EOD, and the replace silently deleted the other session's half,
/// written 33 minutes earlier. The shrink guard could not see it (2.5 KB of a
/// 12 KB file), and that content was already versioned, so nothing else could.
///
/// **The base is this session's last FULL write** — a `create` or a `replace`,
/// read back from the snapshot subjects — because bot-hq never sees an agent
/// READ a library file, and an append or an edit never showed the writer the
/// whole file (EYES, s-3158eb35: X appends to its half after Y added lines,
/// then replaces the file without them — with the append as the base, Y's
/// lines would not count). With no full write, the base is the session's
/// start. `git blame` from that base marks every line added after it.
///
/// A line counts only if it came after the base, is not this session's own,
/// is not blank or a bare separator, and appears in no line of the new body
/// (trimmed, whole-line equality — `- done` is inside many lines). Fail-open:
/// no repository, a git failure or no base → nothing counts, and the write
/// proceeds as it did before the guard existed.
///
/// **Content committed as "outside" counts like any other writer's**, with
/// one exception: the library's first commit, which versions everything that
/// was on disk before the library was a repository and would otherwise read
/// as written during whichever session made it. An outside commit's date is
/// when bot-hq VERSIONED the edit, not when it was made — but EYES measured
/// that gap in the live library (s-3158eb35, advisory `d3082979`): 5 of the
/// week's 6 outside snapshots were the shared EOD file, each followed by an
/// agent write the same second, and the library's commits land a median 17 s
/// apart. Ignoring outside commits against the session-start base (as this
/// guard first did) dropped the user's own edit of that file, unrefused, on a
/// session's first replace. Counting them errs the other way only for an
/// edit made before the session started and versioned after it: a refusal
/// that lists the lines, which the session can confirm.
fn dropped_lines(
    library_root: &Path,
    rel: &str,
    session_id: &str,
    session_start: Option<&str>,
    new_body: &str,
) -> Vec<DroppedLine> {
    let git = |args: &[&str]| library_git(library_root, args).ok().filter(|o| o.status.success());
    if !library_root.join(".git").exists() {
        return Vec::new();
    }
    let Some(log) = git(&["log", "--format=%H%x09%s", "--", rel]) else {
        return Vec::new();
    };
    let log = String::from_utf8_lossy(&log.stdout).to_string();
    let base = log.lines().find_map(|line| {
        let (sha, subject) = line.split_once('\t')?;
        match Writer::parse(subject) {
            Writer::Session { session, full: true, .. } if session == session_id => Some(sha.to_string()),
            _ => None,
        }
    });
    // Both bases become a commit, and the blame is `<base>..HEAD`: the lines
    // that range did not touch are `boundary`. For the session-start base it
    // is the library's newest commit at or before the start, found with the
    // start as a Unix epoch (`--before=@<seconds>`): git's own date parser
    // reads an ISO date it cannot place as nothing at all (year 2999 → no
    // commit found), and an empty answer here means "every line counts". No
    // commit that old means the whole history is newer than the session, so
    // the blame is of HEAD alone, with `--root` — git otherwise marks the
    // repository's first commit as a boundary whatever its date. Only there:
    // `--root` also overrides a range's own boundary when the base IS that
    // first commit, which would count every line of `<root>..HEAD`.
    let blame = match (&base, session_start) {
        (Some(sha), _) => git(&["blame", "--porcelain", &format!("{sha}..HEAD"), "--", rel]),
        (None, Some(start)) => {
            let Ok(start) = chrono::DateTime::parse_from_rfc3339(start) else {
                return Vec::new();
            };
            let before = format!("--before=@{}", start.timestamp());
            let Some(found) = git(&["rev-list", "-1", &before, "HEAD"]) else {
                return Vec::new();
            };
            match String::from_utf8_lossy(&found.stdout).trim() {
                "" => git(&["blame", "--porcelain", "--root", "HEAD", "--", rel]),
                sha => git(&["blame", "--porcelain", &format!("{sha}..HEAD"), "--", rel]),
            }
        }
        (None, None) => return Vec::new(),
    };
    let Some(blame) = blame else {
        return Vec::new();
    };
    let keep: std::collections::HashSet<&str> = new_body.lines().map(str::trim).collect();
    // The library's first commit(s): what was on disk before it was a
    // repository (see the doc above).
    let roots: std::collections::HashSet<String> = git(&["rev-list", "--max-parents=0", "HEAD"])
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::to_string).collect())
        .unwrap_or_default();
    let mut subjects: std::collections::HashMap<String, (String, bool)> = Default::default();
    let mut dropped = Vec::new();
    let mut current: Option<(String, usize)> = None;
    for line in String::from_utf8_lossy(&blame.stdout).lines() {
        if let Some(text) = line.strip_prefix('\t') {
            let Some((sha, line_no)) = current.take() else { continue };
            let Some((subject, boundary)) = subjects.get(&sha) else { continue };
            let t = text.trim();
            let writer = Writer::parse(subject);
            if *boundary
                || writer.session() == Some(session_id)
                || (writer == Writer::Outside && roots.contains(&sha))
                || t.is_empty()
                || t.chars().all(|c| "-=_*#~|:+.` ".contains(c))
                || keep.contains(t)
            {
                continue;
            }
            dropped.push(DroppedLine {
                line: line_no,
                text: t.to_string(),
                writer: writer.describe(),
                commit: sha.chars().take(7).collect(),
            });
            continue;
        }
        let mut words = line.split(' ');
        let first = words.next().unwrap_or("");
        if first.len() == 40 && first.bytes().all(|b| b.is_ascii_hexdigit()) {
            // `<sha> <orig line> <final line> [<lines in group>]`
            let final_line = words.nth(1).and_then(|n| n.parse().ok()).unwrap_or(0);
            subjects.entry(first.to_string()).or_insert_with(|| (String::new(), false));
            current = Some((first.to_string(), final_line));
        } else if let Some((sha, _)) = &current {
            if let Some(subject) = line.strip_prefix("summary ") {
                subjects.entry(sha.clone()).or_default().0 = subject.to_string();
            } else if line == "boundary" {
                subjects.entry(sha.clone()).or_default().1 = true;
            }
        }
    }
    dropped
}

/// The replace guard's refusal: which lines, whose, and the three ways on.
fn replace_guard_refusal(file_path: &str, dropped: &[DroppedLine]) -> String {
    const LISTED: usize = 8;
    let mut out = format!(
        "refused: this replace would drop {} line(s) that another writer added to '{file_path}' \
         after this session last wrote the whole file (or, if it never did, after it started) — \
         the library's git history says:\n",
        dropped.len()
    );
    for d in dropped.iter().take(LISTED) {
        let mut text = d.text.clone();
        if text.len() > 120 {
            let mut end = 120;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text = format!("{}…", &text[..end]);
        }
        out.push_str(&format!("  line {}: \"{text}\" — {}, {}\n", d.line, d.writer, d.commit));
    }
    if dropped.len() > LISTED {
        out.push_str(&format!("  …and {} more\n", dropped.len() - LISTED));
    }
    out.push_str(
        "Nothing was written. Re-read the file and keep those lines; or change only your part \
         with cl_edit_file; or, if dropping them is intended, repeat the write with \
         confirm_overwrite: true.",
    );
    out
}

/// The app's own save of a CL file — the Library tab and a session's Context
/// subtab both save through `tauri_cmd::cl::cl_write_file` (feedback #65c).
///
/// Under the library lock, so a save cannot land between an agent write's
/// snapshot and its write and be overwritten unversioned (EYES, s-3158eb35).
/// What was on disk is committed first if git never saw it, and the save is
/// committed alone as `(user)`, so `git log` tells the user's edits from an
/// agent's. Git failures are logged and never refuse the save: the user saw
/// the file in the editor and chose to save it. A library that is not a
/// repository is written without a snapshot (the next agent write initialises
/// it and versions everything).
pub(crate) fn save_user_edit(library_root: Option<&Path>, target: &Path, content: &str) -> Result<()> {
    let _library_git = LIBRARY_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let lib = library_root.filter(|lib| lib.join(".git").exists());
    if let Some(lib) = lib {
        if let Some(Snapshot::Failed(why)) = snapshot_unversioned(lib, target) {
            tracing::warn!(%why, path = %target.display(), "CL save: could not snapshot the content it replaces");
        }
    }
    atomic_write(target, content)?;
    if let Some(lib) = lib {
        let summary = format!("cl: {} (user)", library_rel(lib, target));
        if let Snapshot::Failed(why) = git_version_library(lib, target, &summary) {
            tracing::warn!(%why, path = %target.display(), "CL save: snapshot failed; the save is on disk, unversioned");
        }
    }
    Ok(())
}

/// bot-hq-owned `_globals` paths agents must not write: an agent rewriting
/// `custom-instructions.md` / `custom-general-rules.md` (or the legacy
/// `agents/` subtree) would be editing its own standing rules. The user edits
/// these in the Library UI; mirror of `assert_not_protected_globals_path`
/// (tauri_cmd/cl.rs), which guards the user-side rename/delete instead.
fn assert_not_protected_globals_write(
    project: &str,
    root_real: &Path,
    candidate: &Path,
) -> Result<()> {
    if project != Project::GLOBALS {
        return Ok(());
    }
    let agents = root_real.join("agents");
    if candidate == root_real.join("custom-general-rules.md")
        || candidate == root_real.join("custom-instructions.md")
        || candidate.starts_with(&agents)
    {
        anyhow::bail!(
            "protected bot-hq system file — agents may not rewrite their own \
             instructions; ask the user to edit it in the Context Library"
        );
    }
    Ok(())
}

/// Resolve a not-yet-existing target for creation, mkdir-p'ing missing parent
/// folders. Traversal is guarded against the deepest EXISTING ancestor before
/// anything is created, and re-checked on the final parent after creation (in
/// case an intermediate symlink pointed outside the root).
fn resolve_new_path(project_root_real: &Path, rel_path: &str) -> Result<PathBuf> {
    let joined = project_root_real.join(rel_path);
    let parent = joined
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid path: no parent"))?;
    let file_name = joined
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("invalid path: no final segment"))?;
    let mut probe = parent.to_path_buf();
    while !probe.exists() {
        probe = probe
            .parent()
            .ok_or_else(|| anyhow::anyhow!("invalid path: no existing ancestor"))?
            .to_path_buf();
    }
    let probe_real = probe
        .canonicalize()
        .with_context(|| format!("resolving existing ancestor of {rel_path}"))?;
    if !probe_real.starts_with(project_root_real) {
        anyhow::bail!("path traversal rejected — resolves outside project root");
    }
    std::fs::create_dir_all(parent)
        .with_context(|| format!("creating parent folders for {rel_path}"))?;
    let parent_real = parent
        .canonicalize()
        .with_context(|| format!("parent directory not found for {rel_path}"))?;
    if !parent_real.starts_with(project_root_real) {
        anyhow::bail!("path traversal rejected — resolves outside project root");
    }
    Ok(parent_real.join(file_name))
}

fn resolve_existing_file(project_root_real: &Path, rel_path: &str) -> Result<PathBuf> {
    let candidate = project_root_real
        .join(rel_path)
        .canonicalize()
        .with_context(|| format!("file '{rel_path}' not found"))?;
    if !candidate.starts_with(project_root_real) {
        anyhow::bail!("path traversal rejected — file resolves outside project root");
    }
    let meta = std::fs::metadata(&candidate).context("reading CL target metadata")?;
    if !meta.is_file() {
        anyhow::bail!("not a regular file");
    }
    Ok(candidate)
}

fn atomic_write(path: &Path, content: &str) -> Result<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".bot-hq-tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, content.as_bytes())
        .with_context(|| format!("writing temp file {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("renaming temp file into {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;
    use std::sync::Arc;

    async fn bridge_with_data_dir() -> (Arc<SignalingBridge>, Storage, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("library/projects/bot-hq")).unwrap();
        let bridge = SignalingBridge::new_with(None, Some(tmp.path().to_path_buf()));
        let storage = Storage::memory().await.unwrap();
        storage
            .upsert_project("bot-hq", "bot-hq", None, None, None)
            .await
            .unwrap();
        storage.create_session("s1", "CL write", None).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        (bridge, storage, tmp)
    }

    /// Give the fixture's library a bare `origin` it is level with, and return
    /// a reader for the remote's head.
    fn with_remote(tmp: &tempfile::TempDir) -> impl Fn() -> String {
        let root = tmp.path().join("library");
        let remote = tmp.path().join("remote.git");
        let git = move |root: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        std::process::Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&remote)
            .output()
            .unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.name", "bot-hq"],
            vec!["config", "user.email", "bot-hq@local"],
            vec!["commit", "-q", "--allow-empty", "-m", "seed"],
        ] {
            git(&root, &args);
        }
        git(&root, &["remote", "add", "origin", remote.to_str().unwrap()]);
        git(&root, &["push", "-q", "-u", "origin", "main"]);
        move || git(&root, &["rev-parse", "origin/main"])
    }

    /// rc3 **P6**: an agent's CL write reaches the remote — and a
    /// credential-shaped file stops it there.
    ///
    /// The wire is what this pins. The scanner and the push are each covered in
    /// `cl_push`, and both could pass while `cl_write_file` never calls either:
    /// that is precisely the state P6 describes — a remote that exists and
    /// nothing that pushes to it — so a green scanner would be no evidence at
    /// all. Deleting the call in `cl_write_file` turns this red.
    #[tokio::test]
    async fn a_cl_write_reaches_the_remote_unless_it_carries_a_credential() {
        use crate::signaling::bridge::LibraryPushKind;
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let remote_head = with_remote(&tmp);
        let before = remote_head();
        assert_eq!(bridge.library_push_seen(), None, "a push was on record before any was tried");

        bridge
            .cl_write_file(
                "s1".into(),
                "hands".into(),
                "bot-hq".into(),
                "notes.md".into(),
                "a learning worth keeping".into(),
                false,
                false,
            )
            .await
            .unwrap();
        // Round 9: the push is DETACHED — the call returns before the network
        // round trip; the test drains the spawned task before it looks.
        bridge.await_library_push().await;
        let after_write = remote_head();
        assert_ne!(before, after_write, "the CL write never reached the remote");
        let pushed = bridge.library_push_seen().expect("the push that was made is not on record");
        assert_eq!(pushed.kind, LibraryPushKind::Pushed, "{pushed:?}");

        // Now the case the order exists for: a credential lands in the library
        // (the `git add -f` an agent can do), and the next write's push must be
        // refused rather than carrying it off the machine.
        std::fs::write(tmp.path().join("library/prod.env"), "DB_PASSWORD=hunter2\n").unwrap();
        bridge
            .cl_write_file(
                "s1".into(),
                "hands".into(),
                "bot-hq".into(),
                "notes.md".into(),
                "a learning worth keeping, plus one more line".into(),
                false,
                false,
            )
            .await
            .unwrap();
        bridge.await_library_push().await;
        assert_eq!(
            remote_head(),
            after_write,
            "a library carrying a credential must not push"
        );
        // …and the refusal is visible, naming the file, rather than a silent
        // no-op the user would read as a successful backup.
        let notice = _storage
            .messages_for_session("s1", None)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.content.contains("refusing to push"))
            .expect("the refusal must leave a row");
        assert!(notice.content.contains("prod.env"), "got: {}", notice.content);
        // The same is on record for whoever has no session to read that row in: which file, and
        // nothing of what the file holds.
        let refused = bridge.library_push_seen().expect("the refusal is not on record");
        assert_eq!(refused.kind, LibraryPushKind::RefusedSecrets, "{refused:?}");
        assert!(refused.summary.contains("prod.env") && !refused.summary.contains("hunter2") && refused.at >= pushed.at, "{refused:?} after {pushed:?}");
    }

    /// EYES 6baf14e7: a CL write admitted while the session ran, then kept
    /// waiting behind the library lock while the user paused, writes nothing
    /// and says why; after Resume it writes.
    #[tokio::test]
    async fn a_cl_write_that_waited_for_the_library_lock_is_refused_by_a_pause_meanwhile() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let tracker = crate::core::activity::ActivityTracker::new(
            "s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), bridge.clone(), vec!["hands".into()],
        );
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        let fence = bridge.pause_admission("s1", false).await.expect("admitted");
        let target = tmp.path().join("library/projects/bot-hq/waited.md");
        let lock = LIBRARY_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let write = tokio::spawn({
            let bridge = bridge.clone();
            crate::storage::with_commit_fence(fence, async move {
                bridge.cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), "waited.md".into(), "x".into(), false, false).await
            })
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!write.is_finished(), "admitted, it waits for the library lock");
        tracker.set_paused(true);
        drop(lock);
        let refused = write.await.unwrap().unwrap_err();
        assert!(crate::storage::is_fenced_out(&refused), "{refused:#}");
        assert!(!target.exists(), "nothing written");
        tracker.set_paused(false);
        let fence = bridge.pause_admission("s1", false).await.expect("admitted");
        crate::storage::with_commit_fence(fence, bridge.cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), "waited.md".into(), "x".into(), false, false))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "x", "after Resume it writes");
    }

    #[tokio::test]
    async fn cl_write_file_creates_nested_file_and_indexes_it() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;

        let msg = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "plans/2026/handoff.md".to_string(),
                "nested body".to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("created"), "got: {msg}");
        assert_eq!(
            std::fs::read_to_string(
                tmp.path().join("library/projects/bot-hq/plans/2026/handoff.md")
            )
            .unwrap(),
            "nested body"
        );
        // The follow-up rescan indexed it — no separate cl_rescan needed.
        assert!(storage
            .get_cl_index("bot-hq", "plans/2026/handoff.md")
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn a_first_cl_write_registers_its_project_and_is_retrievable() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        std::fs::create_dir_all(tmp.path().join("library/projects/new-project")).unwrap();
        assert!(storage.get_project("new-project").await.unwrap().is_none());
        bridge.cl_write_file("s1".into(), "hands".into(), "new-project".into(), "focus.md".into(),
            "# Focus\n\nOrchid retrieval sentinel.\n".into(), false, false).await.unwrap();
        assert_eq!(storage.get_project("new-project").await.unwrap().unwrap().display_name, "new-project");
        let atoms = bridge.cl_retrieve("new-project", "Orchid", None, 1000, false).await.unwrap();
        assert!(atoms.iter().any(|a| a.body.contains("Orchid retrieval sentinel")));
    }

    #[tokio::test]
    async fn cl_rescan_recovers_an_orphan_without_changing_bytes_or_project_metadata() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        let root = tmp.path().join("library/projects/orphan"); std::fs::create_dir_all(&root).unwrap();
        let body = "# Old file\n\nOrchid orphan recovery.\n";
        std::fs::write(root.join("focus.md"), body).unwrap();
        let report = bridge.cl_rescan("orphan").await.unwrap();
        assert_eq!(report.added, ["focus.md"]);
        assert!(storage.get_cl_index("orphan", "focus.md").await.unwrap().is_some());
        assert_eq!(std::fs::read_to_string(root.join("focus.md")).unwrap(), body);
        let custom = tmp.path().join("custom-library"); std::fs::create_dir_all(&custom).unwrap();
        std::fs::write(custom.join("notes.md"), body).unwrap();
        storage.upsert_project("custom", "User display name", Some("/a/user/repo"), Some("User description"), Some(custom.to_str().unwrap())).await.unwrap();
        let before = serde_json::to_value(storage.get_project("custom").await.unwrap()).unwrap();
        bridge.cl_rescan("custom").await.unwrap();
        let after = serde_json::to_value(storage.get_project("custom").await.unwrap()).unwrap();
        assert_eq!(after, before, "rescan must not overwrite any registered metadata");
        assert!(storage.get_cl_index("custom", "notes.md").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn failed_indexing_reports_the_saved_append_without_claiming_rescan_success() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        let file = tmp.path().join("library/projects/bot-hq/focus.md");
        std::fs::write(&file, "# Focus\n\nOriginal.\n").unwrap();
        sqlx::query("CREATE TRIGGER reject_test_index BEFORE INSERT ON cl_index BEGIN SELECT RAISE(ABORT, 'test index unavailable'); END")
            .execute(storage.pool()).await.unwrap();
        let error = bridge.cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), "focus.md".into(),
            "Added exactly once.".into(), true, false).await.unwrap_err().to_string();
        assert!(error.starts_with("written but NOT indexed:"), "{error}");
        assert!(error.contains("cl_rescan") && error.contains("do NOT repeat"), "{error}");
        assert!(error.contains("snapshot") || error.contains("not a git"), "snapshot outcome must be retained: {error}");
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("Original.")); assert_eq!(saved.matches("Added exactly once.").count(), 1);
        assert!(!bridge.session_close_gate.lock().await.get("s1").is_some_and(|s| s.cl_written));
        sqlx::query("DROP TRIGGER reject_test_index").execute(storage.pool()).await.unwrap();
        bridge.cl_rescan("bot-hq").await.unwrap();
        assert!(storage.get_cl_index("bot-hq", "focus.md").await.unwrap().is_some());
        assert_eq!(std::fs::read_to_string(file).unwrap(), saved);
    }

    /// A bridge on a database file where a statement waits 30 ms for a lock,
    /// and a connection that takes the write lock now.
    async fn with_a_writer_in_the_way() -> (Arc<SignalingBridge>, Storage, tempfile::TempDir, sqlx::pool::PoolConnection<sqlx::Sqlite>) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("library/projects/bot-hq")).unwrap();
        let storage = Storage::open_waiting(&tmp.path().join("t.db"), std::time::Duration::from_millis(30)).await.unwrap();
        storage.upsert_project("bot-hq", "bot-hq", None, None, None).await.unwrap();
        storage.create_session("s1", "CL write", None).await.unwrap();
        let bridge = SignalingBridge::new_with(None, Some(tmp.path().to_path_buf()));
        bridge.set_storage(storage.clone()).await;
        let mut writer = storage.pool().acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();
        (bridge, storage, tmp, writer)
    }

    /// Feedback #265: under load a write answered "written but NOT indexed …
    /// database is locked". The index step waits the other writer out.
    #[tokio::test]
    async fn a_write_is_indexed_after_another_writer_lets_go() {
        let (bridge, storage, _tmp, mut writer) = with_a_writer_in_the_way().await;
        // The lock goes a moment after the file is saved, which takes git some
        // time: the index step has met it by then.
        let saved = Arc::clone(&bridge);
        let let_go = tokio::spawn(async move {
            while !saved.cl_write_log.lock().unwrap().contains_key("s1") {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            sqlx::query("ROLLBACK").execute(&mut *writer).await.unwrap();
        });
        let said = bridge.cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), "notes.md".into(),
            "# Notes\n\nWritten under load.\n".into(), false, false).await.unwrap();
        assert!(said.starts_with("created 'notes.md'"), "{said}");
        assert!(storage.get_cl_index("bot-hq", "notes.md").await.unwrap().is_some());
        assert!(bridge.session_close_gate.lock().await.get("s1").is_some_and(|s| s.cl_written), "it counts for the close");
        let_go.await.unwrap();
    }

    /// A lock that outlasts the tries: the answer is the one it always was,
    /// within a bound, and the bytes are there for a later rescan.
    #[tokio::test]
    async fn a_write_under_a_lasting_lock_says_it_is_not_indexed() {
        let (bridge, storage, tmp, mut writer) = with_a_writer_in_the_way().await;
        let began = std::time::Instant::now();
        let error = bridge.cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), "notes.md".into(),
            "# Notes\n".into(), false, false).await.unwrap_err().to_string();
        assert!(began.elapsed() >= std::time::Duration::from_millis(1700), "tried again: {:?}", began.elapsed());
        assert!(error.starts_with("written but NOT indexed:") && error.contains("database is locked") && error.contains("do NOT repeat"), "{error}");
        assert_eq!(std::fs::read_to_string(tmp.path().join("library/projects/bot-hq/notes.md")).unwrap(), "# Notes\n");
        sqlx::query("ROLLBACK").execute(&mut *writer).await.unwrap();
        bridge.cl_rescan("bot-hq").await.unwrap();
        assert!(storage.get_cl_index("bot-hq", "notes.md").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn refused_cl_write_does_not_register_a_project_or_create_its_folder() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        assert!(bridge.cl_write_file("s1".into(), "hands".into(), "new-project".into(), "../escape.md".into(),
            "refused".into(), false, false).await.is_err());
        let missing = bridge.cl_write_file("s1".into(), "hands".into(), "new-project".into(), "focus.md".into(),
            "refused".into(), false, false).await.unwrap_err().to_string();
        assert!(missing.contains("project 'new-project' has no CL folder yet"), "{missing}");
        assert!(missing.contains("Context Library") && missing.contains("nothing was written"), "{missing}");
        assert!(storage.get_project("new-project").await.unwrap().is_none());
        assert!(!tmp.path().join("library/projects/new-project").exists());
    }

    #[tokio::test]
    async fn cl_write_file_replaces_existing_content() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        std::fs::write(&path, "old body").unwrap();

        let msg = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "new full body".to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("replaced"), "got: {msg}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new full body");
        // F7a (feedback #27/#28): the reply names the snapshot it took — a
        // real short sha the agent can record as its rollback point — and it
        // is the library's HEAD.
        let sha = msg
            .split("snapshot ")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .expect("the reply carries `snapshot <sha>`");
        assert_eq!(sha.len(), 7, "short sha: {msg}");
        let head = std::process::Command::new("git")
            .args(["-C", tmp.path().join("library").to_str().unwrap(), "rev-parse", "--short=7", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), sha);
        // Writing the identical body again takes no new snapshot and says so,
        // instead of leaving the agent to infer a baseline from `git log`.
        let again = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "new full body".to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        assert!(again.contains("no new snapshot"), "got: {again}");
    }

    /// Feedback #27/#28: content written OUTSIDE cl_write_file (a bare Write
    /// the library's git never saw) is committed ALONE before a write replaces
    /// it — so the parent of the write's snapshot really holds what was there —
    /// and the reply says so. A clean file takes no pre-write snapshot.
    #[tokio::test]
    async fn unversioned_content_is_snapshotted_before_a_write_replaces_it() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let lib = tmp.path().join("library");
        let path = lib.join("projects/bot-hq/notes.md");
        // `confirm_overwrite`: the out-of-band body is another writer's lines
        // after this session's full write, which the replace guard protects
        // (its own tests below); this test is about the pre-write snapshot.
        let write = |body: &str| {
            let bridge = bridge.clone();
            let body = body.to_string();
            async move {
                bridge
                    .cl_write_file_with(
                        "s1".to_string(),
                        "hands".to_string(),
                        "bot-hq".to_string(),
                        "notes.md".to_string(),
                        body,
                        false,
                        false,
                        true,
                    )
                    .await
                    .unwrap()
            }
        };
        write("versioned body, the first generation\n").await;
        std::fs::write(&path, "OUT-OF-BAND body, the second generation\n").unwrap();
        let msg = write("the third generation, written by the tool\n").await;
        assert!(msg.contains("never versioned"), "the reply names the pre-write snapshot: {msg}");
        let show = |rev: &str| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&lib)
                .arg("show")
                .arg(format!("{rev}:projects/bot-hq/notes.md"))
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        assert_eq!(show("HEAD~1"), "OUT-OF-BAND body, the second generation\n");
        assert_eq!(show("HEAD"), "the third generation, written by the tool\n");
        let again = write("the fourth generation, written by the tool\n").await;
        assert!(!again.contains("never versioned"), "a clean file takes no pre-snapshot: {again}");
    }

    /// EYES b80187af: a library whose git would fail a plain commit (global
    /// or local `commit.gpgsign` with no usable signer, a repo hook) still
    /// versions CL writes — bot-hq's own invocation turns both off.
    #[tokio::test]
    async fn library_snapshots_ignore_signing_config_and_repo_hooks() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let lib = tmp.path().join("library");
        let write = |body: &str| {
            let bridge = bridge.clone();
            let body = body.to_string();
            async move {
                bridge
                    .cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), "notes.md".into(), body, false, false)
                    .await
                    .unwrap()
            }
        };
        write("first body, which initialises the library\n").await;
        let git = |args: &[&str]| {
            std::process::Command::new("git").arg("-C").arg(&lib).args(args).output().unwrap()
        };
        git(&["config", "commit.gpgsign", "true"]);
        git(&["config", "gpg.program", "/nonexistent-signer"]);
        let hook = lib.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let msg = write("second body, committed despite the config\n").await;
        assert!(msg.contains("snapshot ") && !msg.contains("NO SNAPSHOT"), "got: {msg}");
    }

    /// EYES b80187af: when snapshotting never-versioned content FAILS, the
    /// write is refused — the only copy of that content stays on disk.
    #[tokio::test]
    async fn a_failed_pre_write_snapshot_refuses_the_write() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let lib = tmp.path().join("library");
        let path = lib.join("projects/bot-hq/notes.md");
        bridge
            .cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), "notes.md".into(), "versioned first body\n".into(), false, false)
            .await
            .unwrap();
        std::fs::write(&path, "OUT-OF-BAND content, never committed\n").unwrap();
        // A stale index lock makes every `git add` fail.
        std::fs::write(lib.join(".git/index.lock"), "").unwrap();
        let err = bridge
            .cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), "notes.md".into(), "the replacement body text\n".into(), false, false)
            .await
            .expect_err("a failed pre-snapshot must refuse the write");
        assert!(err.to_string().contains("nothing was written"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "OUT-OF-BAND content, never committed\n",
            "the unversioned content is intact"
        );
    }

    /// Feedback #44(3): a write to a CL file another session wrote minutes
    /// ago says so; the same session writing again does not.
    #[tokio::test]
    async fn a_write_after_another_sessions_recent_write_warns() {
        let (bridge, _storage, _tmp) = bridge_with_data_dir().await;
        let write = |session: &str, body: &str| {
            let bridge = bridge.clone();
            let (session, body) = (session.to_string(), body.to_string());
            async move {
                bridge
                    .cl_write_file(session, "hands".into(), "bot-hq".into(), "shared-c21.md".into(), body, false, false)
                    .await
                    .unwrap()
            }
        };
        let first = write("s-a", "first version of the shared file\n").await;
        assert!(!first.contains("another session"), "{first}");
        let same = write("s-a", "second version, same session\n").await;
        assert!(!same.contains("another session"), "{same}");
        let other = write("s-b", "third version, another session\n").await;
        assert!(other.contains("another session (s-a)"), "{other}");
    }

    #[tokio::test]
    async fn cl_write_file_rejects_bad_shapes_and_traversal() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;

        for bad in ["/abs.md", "../escape.md", "a/../../b.md", "  "] {
            let err = bridge
                .cl_write_file(
                    "s1".to_string(),
                    "hands".to_string(),
                    "bot-hq".to_string(),
                    bad.to_string(),
                    "body".to_string(),
                    false,
                    false,
                )
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("relative CL path"),
                "path {bad:?} should be rejected, got: {err}"
            );
        }
        // Nothing escaped the root.
        assert!(!tmp.path().join("escape.md").exists());
        assert!(!tmp.path().join("b.md").exists());

        let err = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "big.md".to_string(),
                "x".repeat(MAX_WRITE_BYTES + 1),
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("1 MiB"), "got: {err}");
    }

    #[tokio::test]
    async fn cl_write_file_refuses_user_hidden_files() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        storage.upsert_project("bot-hq", "bot-hq", None, None, None).await.unwrap();
        std::fs::create_dir_all(tmp.path().join("library/projects/bot-hq")).unwrap();
        std::fs::write(tmp.path().join("library/projects/bot-hq/diary.md"), "mine").unwrap();
        storage.upsert_cl_index("bot-hq", "diary.md", "d", None).await.unwrap();
        storage.set_cl_agent_visibility("bot-hq", "diary.md", false).await.unwrap();

        let err = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "diary.md".to_string(),
                "overwrite attempt".to_string(),
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("user-only"), "got: {err}");
        // File untouched.
        let body = std::fs::read_to_string(tmp.path().join("library/projects/bot-hq/diary.md")).unwrap();
        assert_eq!(body, "mine");
    }

    /// The nested case the top-level test above could never catch.
    ///
    /// `diary.md` has no separator, so its key matched under every spelling and
    /// the guard always fired. A NESTED key does not: the guard is an exact SQL
    /// match (`get_cl_index`), so before `normalize_cl_path_input` an agent
    /// writing the other separator spelling got `Ok(None)`, the
    /// `if let Some(row)` never fired, the `agent_visible` check was SKIPPED —
    /// and Windows resolved both spellings to the SAME FILE, so the write
    /// landed on a user-hidden file. Silent, because `Ok(None)` is
    /// indistinguishable from the ordinary "new file" case.
    #[tokio::test]
    async fn cl_write_file_refuses_a_hidden_nested_file_under_either_separator() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        let dir = tmp.path().join("library/projects/bot-hq/agents/rain");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("diary.md"), "mine").unwrap();
        // Keys are stored `/`-form on every platform — see `util::rel_key`.
        storage
            .upsert_cl_index("bot-hq", "agents/rain/diary.md", "d", None)
            .await
            .unwrap();
        storage
            .set_cl_agent_visibility("bot-hq", "agents/rain/diary.md", false)
            .await
            .unwrap();

        // The canonical spelling must be refused on every platform.
        let mut spellings = vec!["agents/rain/diary.md"];
        // The `\` spelling is only an alias for the same file on WINDOWS. On
        // Unix a backslash is a legal filename character, so `agents\rain\…`
        // names a genuinely different file and must NOT be conflated — which is
        // exactly why `normalize_cl_path_input` is one-directional and
        // `#[cfg(windows)]`-gated.
        if cfg!(windows) {
            spellings.push("agents\\rain\\diary.md");
        }

        for spelling in spellings {
            let err = bridge
                .cl_write_file(
                    "s1".to_string(),
                    "hands".to_string(),
                    "bot-hq".to_string(),
                    spelling.to_string(),
                    "overwrite attempt".to_string(),
                    false,
                    false,
                )
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("user-only"),
                "spelling {spelling:?} must be refused, got: {err}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(dir.join("diary.md")).unwrap(),
            "mine",
            "the hidden file must be untouched"
        );
    }

    #[tokio::test]
    async fn cl_write_file_blocks_protected_globals_but_allows_loose_files() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        std::fs::write(tmp.path().join("library/custom-instructions.md"), "rules").unwrap();
        std::fs::create_dir_all(tmp.path().join("library/agents")).unwrap();

        // Existing protected file: refuse the rewrite.
        let err = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "_globals".to_string(),
                "custom-instructions.md".to_string(),
                "agent-authored rules".to_string(),
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("protected"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("library/custom-instructions.md")).unwrap(),
            "rules"
        );

        // New file under agents/: refused too (legacy subtree is bot-hq-owned).
        let err = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "_globals".to_string(),
                "agents/sneaky.md".to_string(),
                "x".to_string(),
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("protected"), "got: {err}");

        // Loose cross-project files stay writable (eod.md, tasks.md live here).
        let msg = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "_globals".to_string(),
                "eod.md".to_string(),
                "today: shipped cl_write_file".to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("created"), "got: {msg}");
    }

    #[tokio::test]
    async fn cl_write_file_marks_close_gate_so_no_nudge() {
        let (bridge, _storage, _tmp) = bridge_with_data_dir().await;

        // Control: an untouched session is nudged on first close.
        assert!(bridge.should_nudge_close("s2").await);

        bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "a learning".to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        assert!(
            !bridge.should_nudge_close("s1").await,
            "a cl_write_file should lift the close-out nudge"
        );
        // After a relaunch the in-memory flag is gone, but the write is on
        // disk and in the index: a new bridge over the same storage must not
        // nudge either — the recap would say "written this session" beside it.
        let relaunched = SignalingBridge::new_with(None, Some(_tmp.path().to_path_buf()));
        relaunched.set_storage(_storage.clone()).await;
        relaunched.register_session("s1".into(), Some("bot-hq".into())).await;
        assert!(
            !relaunched.should_nudge_close("s1").await,
            "the durable CL write lifts the nudge across a relaunch"
        );
        assert!(relaunched.should_nudge_close("s2").await, "an untouched session is still nudged");
    }

    #[tokio::test]
    async fn append_mode_adds_to_the_end_without_full_rewrite() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        std::fs::write(&path, "## Learnings\n- old fact\n").unwrap();

        let msg = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "- new delta".to_string(),
                true,
                false,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("appended to"), "got: {msg}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "## Learnings\n- old fact\n\n- new delta"
        );
    }

    #[tokio::test]
    async fn empty_and_majority_shrink_replaces_are_refused_without_confirm() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        let original = "x".repeat(1000);
        std::fs::write(&path, &original).unwrap();

        // Empty replace: refused (the temp.md truncation incident).
        let err = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                String::new(),
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("EMPTY"), "got: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        // >50% shrink: refused.
        let err = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "x".repeat(400),
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains(">50% loss"), "got: {err}");

        // Same shrink with confirm_shrink: allowed (intentional prune).
        let msg = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "x".repeat(400),
                false,
                true,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("replaced"), "got: {msg}");

        // Mild shrink (<50%) never needs the flag.
        let msg = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "x".repeat(300),
                false,
                false,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("replaced"), "got: {msg}");
    }

    /// The shorthand every edit test below uses: one occurrence expected,
    /// no shrink confirmation.
    async fn edit(
        bridge: &Arc<SignalingBridge>,
        file: &str,
        old: &str,
        new: &str,
    ) -> Result<String> {
        bridge
            .cl_edit_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                file.to_string(),
                old.to_string(),
                new.to_string(),
                1,
                false,
            )
            .await
    }

    /// Feedback #30's contract: the correction lands IN PLACE, the file is
    /// not re-emitted, and the reply carries the snapshot like a replace does.
    #[tokio::test]
    async fn cl_edit_file_corrects_a_passage_in_place_and_snapshots() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        std::fs::write(&path, "## Gotchas\n- the share is unreadable\n- other fact\n").unwrap();

        let msg = edit(&bridge, "notes.md", "the share is unreadable", "the share reads fine since 09-01")
            .await
            .unwrap();
        assert!(msg.starts_with("edited 'notes.md' in project 'bot-hq'"), "got: {msg}");
        assert!(msg.contains("1 occurrence(s) replaced"), "got: {msg}");
        assert!(msg.contains("snapshot "), "the reply names the git snapshot: {msg}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "## Gotchas\n- the share reads fine since 09-01\n- other fact\n"
        );
    }

    /// A count that differs from the expectation changes NOTHING and names
    /// the count, both ways: an anchor that is missing, and one that is not
    /// unique. `expect_occurrences` is the opt-in to replace every one.
    #[tokio::test]
    async fn cl_edit_file_refuses_a_mismatched_count_and_names_it() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        let body = "- staging is the word\n- staging again\n";
        std::fs::write(&path, body).unwrap();

        let err = edit(&bridge, "notes.md", "sandbox", "staging").await.unwrap_err();
        assert!(err.to_string().contains("found 0 occurrence(s)"), "got: {err}");
        assert!(err.to_string().contains("expected 1"), "got: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body, "nothing changed");

        let err = edit(&bridge, "notes.md", "staging", "prod").await.unwrap_err();
        assert!(err.to_string().contains("found 2 occurrence(s)"), "got: {err}");
        assert!(err.to_string().contains("expect_occurrences: 2"), "got: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body, "nothing changed");

        let msg = bridge
            .cl_edit_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "staging".to_string(),
                "prod".to_string(),
                2,
                false,
            )
            .await
            .unwrap();
        assert!(msg.contains("2 occurrence(s) replaced"), "got: {msg}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "- prod is the word\n- prod again\n"
        );
    }

    /// The same accident shape as a partial replace takes the same flag: an
    /// edit whose result loses more than half the file is refused without
    /// `confirm_shrink` and lands with it.
    #[tokio::test]
    async fn cl_edit_file_shrink_guard_matches_replace() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        let big = "x".repeat(600);
        let original = format!("keep\n{big}\nkeep\n");
        std::fs::write(&path, &original).unwrap();

        let err = edit(&bridge, "notes.md", &big, "").await.unwrap_err();
        assert!(err.to_string().contains(">50% loss"), "got: {err}");
        assert!(err.to_string().contains("cl_edit_file"), "the guard names the in-place tool: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        let msg = bridge
            .cl_edit_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                big.clone(),
                String::new(),
                1,
                true,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("edited"), "got: {msg}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep\n\nkeep\n");
    }

    /// Every refusal `cl_write_file` has reaches the edit path too, plus the
    /// two that are the edit's own: a file that does not exist, and an anchor
    /// that is empty or identical to its replacement.
    #[tokio::test]
    async fn cl_edit_file_refuses_missing_hidden_protected_and_degenerate_edits() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        let proj = tmp.path().join("library/projects/bot-hq");

        let err = edit(&bridge, "absent.md", "a", "b").await.unwrap_err();
        assert!(err.to_string().contains("no such file"), "got: {err}");
        assert!(err.to_string().contains("cl_write_file"), "points at the create path: {err}");
        assert!(!proj.join("absent.md").exists(), "an edit never creates");

        std::fs::write(proj.join("diary.md"), "private a\n").unwrap();
        storage.upsert_cl_index("bot-hq", "diary.md", "d", None).await.unwrap();
        storage.set_cl_agent_visibility("bot-hq", "diary.md", false).await.unwrap();
        let err = edit(&bridge, "diary.md", "private", "public").await.unwrap_err();
        assert!(err.to_string().contains("user-only"), "got: {err}");
        assert_eq!(std::fs::read_to_string(proj.join("diary.md")).unwrap(), "private a\n");

        std::fs::write(proj.join("notes.md"), "a body\n").unwrap();
        let err = edit(&bridge, "notes.md", "", "x").await.unwrap_err();
        assert!(err.to_string().contains("old_string is empty"), "got: {err}");
        let err = edit(&bridge, "notes.md", "a body", "a body").await.unwrap_err();
        assert!(err.to_string().contains("identical"), "got: {err}");
        let err = edit(&bridge, "../notes.md", "a", "b").await.unwrap_err();
        assert!(err.to_string().contains("relative CL path"), "got: {err}");

        // A protected `_globals` system file is refused for an edit exactly as
        // for a replace — an agent must not correct its own standing rules.
        let lib = tmp.path().join("library");
        std::fs::write(lib.join("custom-instructions.md"), "rule one\n").unwrap();
        let err = bridge
            .cl_edit_file(
                "s1".to_string(),
                "hands".to_string(),
                "_globals".to_string(),
                "custom-instructions.md".to_string(),
                "rule one".to_string(),
                "rule none".to_string(),
                1,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("protected"), "got: {err}");
        assert_eq!(std::fs::read_to_string(lib.join("custom-instructions.md")).unwrap(), "rule one\n");
    }

    /// A replace over an existing file whose body cannot be read as text
    /// still writes (advisories skipped, shrink guard on metadata), as it did
    /// before the shared path — while an append or an edit, which need the
    /// body, refuse. Keyed on `exists`, not on the read succeeding: a
    /// replace here must report "replaced", never "created".
    #[tokio::test]
    async fn replace_stays_fail_open_on_an_unreadable_body_and_edit_does_not() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        let mut bytes = vec![0xffu8, 0xfe];
        bytes.extend_from_slice(&[b'x'; 200]);
        std::fs::write(&path, &bytes).unwrap();

        let err = edit(&bridge, "notes.md", "x", "y").await.unwrap_err();
        assert!(err.to_string().contains("before editing"), "got: {err}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "nothing changed");

        // The shrink guard still stands between a tiny body and the file.
        let err = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "tiny".to_string(),
                false,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains(">50% loss"), "got: {err}");

        let msg = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "notes.md".to_string(),
                "z".repeat(150),
                false,
                false,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("replaced"), "an existing file is replaced, not created: {msg}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "z".repeat(150));
    }

    /// The rescan wire: an edit that changes the H1 changes the index
    /// description, because `write_cl` rescans after every write. Deleting
    /// the `cl_rescan` call turns this red.
    #[tokio::test]
    async fn cl_edit_file_rescans_so_the_index_follows_an_edited_heading() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        std::fs::write(&path, "# old heading\nbody\n").unwrap();
        bridge.cl_rescan("bot-hq").await.unwrap();
        assert_eq!(
            storage.get_cl_index("bot-hq", "notes.md").await.unwrap().unwrap().description,
            "old heading"
        );

        edit(&bridge, "notes.md", "# old heading", "# new heading").await.unwrap();
        assert_eq!(
            storage.get_cl_index("bot-hq", "notes.md").await.unwrap().unwrap().description,
            "new heading"
        );
    }

    /// The three guards a Replace-only test suite would let an edit skip
    /// (EYES R1, week 35): the 1 MiB cap on the RESULT, the status-flip lint,
    /// and the retired-term diff feeding the close-out sweep.
    #[tokio::test]
    async fn cl_edit_file_result_cap_lint_and_retired_terms_apply() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let proj = tmp.path().join("library/projects/bot-hq");

        // Cap on the result: a small anchor swapped for a body that pushes the
        // file over 1 MiB is refused, and nothing changes.
        let path = proj.join("big.md");
        let body = format!("# big\n{}\nANCHOR\n", "y".repeat(MAX_WRITE_BYTES - 100));
        std::fs::write(&path, &body).unwrap();
        let err = edit(&bridge, "big.md", "ANCHOR", &"z".repeat(200)).await.unwrap_err();
        assert!(err.to_string().contains("1 MiB"), "got: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        // Many places: refused by what it would build, though most of that would
        // be stored as a marker. A wrong count still gets its own answer.
        let path = proj.join("many.md");
        std::fs::write(&path, "HERE\nHERE\nHERE\n").unwrap();
        let line = "canary0001".repeat(6);
        let block = key_block(&vec![line.as_str(); 400 * 1024 / 61]);
        let many = |expect| bridge.cl_edit_file("s1".into(), "hands".into(), "bot-hq".into(), "many.md".into(), "HERE".into(), block.clone(), expect, true);
        let err = many(3).await.unwrap_err().to_string();
        let raw = 3 * block.len() + 3;
        assert!(raw > MAX_WRITE_BYTES && err.starts_with(&format!("the edit would grow 'many.md' to {raw} bytes — the CL write cap is 1 MiB")), "got: {err}");
        let err = many(2).await.unwrap_err().to_string();
        assert!(err.contains("found 3 occurrence(s)"), "got: {err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "HERE\nHERE\nHERE\n");
        assert_eq!(edited_len(10, 2, 3, 4), 14);
        assert_eq!(edited_len(MAX_WRITE_BYTES, 1, MAX_WRITE_BYTES, MAX_WRITE_BYTES), 1 << 40);

        // Status-flip lint: an evidence-free PENDING → RESOLVED edit lands,
        // and the reply carries the advisory.
        std::fs::write(
            proj.join("followups.md"),
            "## Items\n- **#94 rollout** — STILL OWED to the team\n",
        )
        .unwrap();
        let msg = edit(&bridge, "followups.md", "STILL OWED to the team", "DONE, everything landed")
            .await
            .unwrap();
        assert!(msg.starts_with("edited"), "advisory, not a block: {msg}");
        assert!(msg.contains("status-lint") && msg.contains("#94"), "got: {msg}");

        // An edit that explicitly declares a retirement records it, so the
        // close-out sweep reports the file still citing it.
        std::fs::write(proj.join("conventions.md"), "line one\nThe duo maintains this.\n").unwrap();
        std::fs::write(proj.join("vision.md"), "The `duo` (Brian + Rain) is the core.\n").unwrap();
        edit(&bridge, "vision.md", "The `duo` (Brian + Rain)", "Retired `duo`.\nThe harness").await.unwrap();
        let report = bridge.staleness_sweep("s1").await.expect("the edit retired `duo`");
        assert!(report.contains("conventions.md:2"), "got:\n{report}");
        assert!(report.contains("\"duo\""), "got:\n{report}");
    }

    #[test]
    fn status_flip_lint_flags_evidence_free_upgrades_only() {
        use super::status_flip_warning;
        // The 2026-07-24 shape: #435 flips PENDING→RESOLVED with no evidence.
        let old = "- **#435 delta loop** — PENDING the stakeholder's reply\n- other note\n";
        let new = "- **#435 delta loop** — RESOLVED (keep both)\n- other note\n";
        let warn = status_flip_warning(old, new).expect("evidence-free flip warns");
        assert!(warn.contains("#435"), "got: {warn}");
        assert!(warn.contains("status-lint"), "got: {warn}");

        // Same flip WITH a commit sha beside it: clean.
        let cited = "- **#435 delta loop** — RESOLVED via 43fa153a (register fixed)\n";
        assert!(status_flip_warning(old, cited).is_none());

        // Evidence on the FOLLOWING line also counts.
        let next_line = "- **#435 delta loop** — RESOLVED\n  per the stakeholder, 2026-07-23\n";
        assert!(status_flip_warning(old, next_line).is_none());

        // Anchor-by-prefix (no issue ref) flips are caught too.
        let old_p = "- Promote table refresh: BLOCKED on staging audit\n";
        let new_p = "- Promote table refresh: DONE\n";
        assert!(status_flip_warning(old_p, new_p).is_some());

        // Pending line untouched (the append shape): clean.
        let appended = format!("{old}- new unrelated learning\n");
        assert!(status_flip_warning(old, &appended).is_none());

        // Brand-new resolved line with no pending counterpart: clean (ordinary
        // note-taking must not trip the lint).
        assert!(status_flip_warning("- some note\n", "- some note\n- X SHIPPED 2x\n").is_none());

        // Lowercase prose is not status vocabulary.
        assert!(status_flip_warning("- work is pending review\n", "- work is done now\n").is_none());
    }

    #[tokio::test]
    async fn replace_with_status_flip_still_writes_but_warns_in_the_result() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/followups.md");
        std::fs::write(&path, "## Items\n- **#94 rollout** — STILL OWED to the team\n").unwrap();

        let msg = bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "followups.md".to_string(),
                "## Items\n- **#94 rollout** — DONE, everything landed\n".to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        assert!(msg.starts_with("replaced"), "write is advisory-linted, not blocked: {msg}");
        assert!(msg.contains("status-lint"), "got: {msg}");
        assert!(msg.contains("#94"), "got: {msg}");
        // The write itself landed.
        assert!(std::fs::read_to_string(&path).unwrap().contains("DONE"));
    }

    #[tokio::test]
    async fn library_writes_are_git_versioned_and_history_recovers_old_body() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let lib = tmp.path().join("library");

        bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "draft.md".to_string(),
                "the approved draft".to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "draft.md".to_string(),
                "a whole new direction".to_string(),
                false,
                true,
            )
            .await
            .unwrap();

        // The library became a repo lazily and each write committed.
        assert!(lib.join(".git").exists(), "library was git-initialized");
        let log = std::process::Command::new("git")
            .arg("-C")
            .arg(&lib)
            .args(["log", "--oneline"])
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&log.stdout).to_string();
        assert!(log.lines().count() >= 2, "one commit per write, got:\n{log}");
        // Feedback #65/#86: the subject names the session and the kind of
        // write, so `git log` says who wrote what from which session.
        assert!(log.contains("cl: bot-hq/draft.md (hands, s1, create)"), "got:\n{log}");
        assert!(log.contains("cl: bot-hq/draft.md (hands, s1, replace)"), "got:\n{log}");

        // The destroyed-draft scenario is now recoverable.
        let old = std::process::Command::new("git")
            .arg("-C")
            .arg(&lib)
            .args(["show", "HEAD~1:projects/bot-hq/draft.md"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&old.stdout), "the approved draft");
    }

    // --- issues.md #31: close-out staleness sweep -------------------------

    /// #119: changing yesterday's report never establishes a code deletion,
    /// even when its vocabulary is backticked or filename-shaped.
    #[tokio::test]
    async fn replacing_an_eod_does_not_retire_its_reported_code() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        bridge.register_session("s1".into(), Some("bot-hq".into())).await;
        let lib = tmp.path().join("library");
        let old = "# Yesterday\nRead `AGENTS.md`; refresh v_funnel_analysis_with_meta_data \
                   and v_funnel_analysis_monthly `CONCURRENTLY`, every 5min, with a \
                   30-second limit. At 1xz / 32z.\n";
        std::fs::write(lib.join("eod-tldr.md"), old).unwrap();
        std::fs::write(lib.join("tasks.md"), old).unwrap();
        std::fs::write(lib.join("projects/bot-hq/notes.md"), old).unwrap();
        std::fs::create_dir_all(lib.join("projects/bot-hq/archive")).unwrap();
        std::fs::write(lib.join("projects/bot-hq/archive/focus.md"), old).unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        storage.upsert_project("bot-hq", "bot-hq", repo.to_str(), None, None).await.unwrap();
        std::fs::write(repo.join("AGENTS.md"), "live instructions").unwrap();
        std::fs::write(repo.join("refresh.sql"), "REFRESH MATERIALIZED VIEW v_funnel_analysis_with_meta_data CONCURRENTLY;").unwrap();
        bridge.cl_write_file(
            "s1".into(), "hands".into(), "_globals".into(), "eod-tldr.md".into(),
            "# Today\nSent today's report.\n".into(), false, true,
        ).await.unwrap();
        assert!(bridge.staleness_sweep("s1").await.is_none(), "a report rewrite is not retirement evidence");
        assert!(repo.join("AGENTS.md").is_file());
        assert!(std::fs::read_to_string(repo.join("refresh.sql")).unwrap().contains("CONCURRENTLY"));
    }

    #[tokio::test]
    async fn appended_retirement_reports_current_claims_and_leaves_history_alone() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let proj = tmp.path().join("library/projects/bot-hq");
        std::fs::write(proj.join("notes.md"), "The `old_function` runs each day.\n").unwrap();
        std::fs::write(proj.join("issues.md"), "The old_function was broken last month.\n").unwrap();
        std::fs::write(proj.join("learnings-2026-01-01.md"), "The old_function once ran.\n").unwrap();
        std::fs::write(proj.join("conventions.md"), "old_function was removed; use its replacement.\n").unwrap();
        std::fs::write(proj.join("decisions.md"), "# Decisions\n").unwrap();
        bridge.cl_write_file(
            "s1".into(), "hands".into(), "bot-hq".into(), "decisions.md".into(),
            "Deleted `old_function`.\n".into(), true, false,
        ).await.unwrap();
        let report = bridge.staleness_sweep("s1").await.expect("an explicit deletion still reports");
        assert!(report.contains("notes.md:1") && report.contains("explicitly retired in decisions.md"), "{report}");
        for history in ["issues.md:1", "learnings-2026-01-01.md:1", "conventions.md:1"] {
            assert!(!report.contains(history), "history must remain intact: {report}");
        }
    }

    #[test]
    fn only_new_explicit_retirements_seed_the_sweep() {
        let old = "`duo` maintains this. Retired words occur in examples.\nRetired `already_gone`.\n";
        let new = "Retired `duo`.\n- Deleted `src/old.rs`.\n`old_function` was removed.\n\
                   Renamed `old-plan.md` to `plan.md`.\n`previous_name` has been renamed to `current_name`.\n\
                   Retired `already_gone`.\n";
        assert_eq!(retired_terms(old, new), vec!["duo", "old-plan.md", "old_function", "previous_name", "src/old.rs"]);
        assert!(retired_terms("Use `live_symbol`, 5min, 32z and AGENTS.md.", "Today's report.").is_empty());
        assert!(retired_terms(new, new).is_empty(), "copying historical declarations adds no retirement");
        assert!(declares_retirement(new, "duo"));
        assert!(!declares_retirement("The `duo` rules, restored.", "duo"));
    }

    #[test]
    fn plans_negations_quotes_and_examples_are_not_retirement_declarations() {
        for line in [
            "`live_symbol` was not deleted.", "`live_symbol` will be retired.",
            "We have not retired `live_symbol`.", "Please remove `live_symbol`.",
            "Retire `live_symbol` next week.", "Deleted `live_symbol`?",
            "Removed `live_symbol` from this report.", "`live_symbol` was removed from the list.",
            "> Retired `live_symbol`.", "Example: Retired `live_symbol`.",
            "```text\nRetired `live_symbol`.\n```", "~~~\nRetired `live_symbol`.\n~~~",
            "Renamed `live_symbol` eventually.", "Retired prose without a code span.",
            "`live_symbol` was retiredish.",
        ] {
            assert!(retired_terms("", line).is_empty(), "not an assertion: {line}");
        }
    }

    #[test]
    fn a_bulk_rewrite_reports_no_retirements_without_evidence() {
        let old = (0..40).map(|i| format!(
            "## Report {i}\nUse `meta_reconcile_runs`, tmp-prod-logs and eod.md.\n\
             The real pass looks empty; 30-second follow-up at 1xz.\n"
        )).collect::<String>();
        assert!(retired_terms(&old, "Today's report.").is_empty());
    }

    /// Physical file removals still use these shapes, independently of prose.
    #[test]
    fn filenames_are_artifacts_but_prose_and_versions_are_not() {
        for prose in ["and/or", "read/write", "i/p/a/v", "added/fixed/changed", "client/server", "github.com", "claude.ai", "e.g.", "1.2.3"] {
            assert!(!is_artifact(prose), "{prose} must not be a filename/path term");
        }
        for real in ["eod.md", "src/core/pump.rs", "~/.bot-hq/library", "projects/acme/audit", "/tmp/x-dir", "tool-gate.json"] {
            assert!(is_artifact(real), "{real} is a filename/path term");
        }
    }

    #[test]
    fn a_filename_term_is_cited_only_as_that_file() {
        assert!(line_cites("cp eod.md /tmp/x", "eod.md"));
        assert!(line_cites("see projects/x/eod.md.", "eod.md"));
        assert!(line_cites("(`eod.md`)", "eod.md"));
        assert!(!line_cites("the old-eod.md file", "eod.md"));
        assert!(!line_cites("eod.mdx", "eod.md"));
        assert!(!line_cites("the eod is done", "eod.md"));
        // Words still match whole tokens only.
        assert!(line_cites("The duo maintains it", "duo"));
        assert!(!line_cites("duotone", "duo"));
    }

    /// Feedback #38's real miss: a CL file RENAMED during the session (here
    /// with a bare `mv`, as the reporting session did) left other files citing
    /// its old name. The sweep reports them from the library's git diff since
    /// the session registered.
    #[tokio::test]
    async fn the_sweep_names_files_still_citing_a_renamed_cl_file() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let lib = tmp.path().join("library");
        let proj = lib.join("projects/bot-hq");
        std::fs::write(proj.join("runbook.md"), "Run `grep -n x eod.md` first.\n").unwrap();
        std::fs::write(lib.join("eod.md"), "# EOD\n").unwrap();
        // A first write initialises the library repo; the session registers
        // after it (its HEAD is the baseline).
        bridge
            .cl_write_file("s0".into(), "hands".into(), "bot-hq".into(), "seed.md".into(), "seed body\n".into(), false, false)
            .await
            .unwrap();
        bridge.register_session("s1".into(), Some("bot-hq".into())).await;
        std::fs::rename(lib.join("eod.md"), lib.join("eod-cc.md")).unwrap();
        let report = bridge.staleness_sweep("s1").await.expect("the rename is reported");
        assert!(report.contains("runbook.md:1") && report.contains("\"eod.md\""), "got:\n{report}");
    }

    /// A file this session wrote is skipped for WORD terms (it was just
    /// updated by hand) but never for a filename term (plan review M4); a
    /// declaration a later write retracts from its source file is dropped.
    #[tokio::test]
    async fn own_files_skip_words_but_not_filenames_and_restored_terms_drop() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let proj = tmp.path().join("library/projects/bot-hq");
        std::fs::write(proj.join("a.md"), "The `widget-x` is here; see old-plan.md.\n").unwrap();
        std::fs::write(proj.join("b.md"), "Mentions widget-x and old-plan.md.\n").unwrap();
        let write = |file: &str, body: &str| {
            let bridge = bridge.clone();
            let (file, body) = (file.to_string(), body.to_string());
            async move {
                bridge
                    .cl_write_file("s1".into(), "hands".into(), "bot-hq".into(), file, body, false, false)
                    .await
                    .unwrap();
            }
        };
        // a.md retires both terms; the session also rewrites b.md (still citing both).
        write("a.md", "Retired `widget-x`.\nRetired `old-plan.md`.\nThe replacement text.\n").await;
        write("b.md", "Mentions widget-x and old-plan.md, rewritten.\n").await;
        let report = bridge.staleness_sweep("s1").await.expect("the filename still reports");
        assert!(report.contains("\"old-plan.md\""), "a filename is never skipped:\n{report}");
        assert!(!report.contains("\"widget-x\""), "a word in an own-written file is:\n{report}");

        // A term put back into its own source file is no longer retired.
        let (bridge2, _s2, tmp2) = bridge_with_data_dir().await;
        let proj2 = tmp2.path().join("library/projects/bot-hq");
        std::fs::write(proj2.join("a.md"), "The `gizmo-9` rules.\n").unwrap();
        std::fs::write(proj2.join("c.md"), "gizmo-9 is cited here.\n").unwrap();
        for body in ["Retired `gizmo-9`. Other words here.\n", "The `gizmo-9` rules, restored.\n"] {
            bridge2
                .cl_write_file("s2".into(), "hands".into(), "bot-hq".into(), "a.md".into(), body.into(), false, false)
                .await
                .unwrap();
        }
        assert!(bridge2.staleness_sweep("s2").await.is_none(), "a restored term is not stale");
    }

    #[test]
    fn sweep_skips_history_files_only() {
        // Append-only + dated records legitimately keep old vocabulary.
        assert!(sweep_skips("decisions.md"));
        assert!(sweep_skips("issues.md"));
        assert!(sweep_skips("learnings-2026-08-05-thing.md"));
        assert!(sweep_skips("notes-2026-07-02-cl-measurement.md"));
        // Living docs are exactly what the sweep is for.
        assert!(!sweep_skips("conventions.md"));
        assert!(!sweep_skips("notes.md"));
        assert!(!sweep_skips("vision.md"));
    }

    #[tokio::test]
    async fn close_out_sweep_reports_files_still_citing_a_retired_term() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let proj = tmp.path().join("library/projects/bot-hq");
        // conventions.md keeps the old word; decisions.md keeps it too but is
        // history, so only conventions.md may be reported.
        std::fs::write(proj.join("conventions.md"), "line one\nThe duo maintains this.\n").unwrap();
        std::fs::write(proj.join("decisions.md"), "2026-08-05: retired the duo framing.\n").unwrap();
        // A marked name alone does not establish retirement. The write
        // below explicitly declares it; that assertion seeds the sweep.
        std::fs::write(proj.join("vision.md"), "The `duo` (Brian + Rain) is the core.\n").unwrap();

        // The session rewrites vision.md, retiring "duo".
        bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "vision.md".to_string(),
                "Retired `duo`.\nThe harness is the core, restated at length \
                 so the shrink guard stays out of this test's way."
                    .to_string(),
                false,
                false,
            )
            .await
            .unwrap();

        let report = bridge.staleness_sweep("s1").await.expect("sweep must report a hit");
        assert!(report.contains("conventions.md:2"), "got:\n{report}");
        // The hit names the write that retired the term (feedback #87 a-ii).
        assert!(report.contains("\"duo\" (explicitly retired in vision.md)"), "got:\n{report}");
        assert!(
            !report.contains("decisions.md"),
            "append-only history must not be flagged:\n{report}"
        );
        // Advisory: it fires at most once, so it can never hold a close shut.
        assert!(
            bridge.staleness_sweep("s1").await.is_none(),
            "the sweep must not repeat"
        );
    }

    /// Feedback #87 a-i: a `_globals` write's ordinary WORDS are looked for in
    /// the root's own files and the session's project only — never in another
    /// project's library — while a retired filename is still found anywhere.
    #[tokio::test]
    async fn a_globals_writes_words_are_swept_in_root_files_and_the_own_project_only() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        bridge.register_session("s1".to_string(), Some("bot-hq".to_string())).await;
        let lib = tmp.path().join("library");
        std::fs::create_dir_all(lib.join("projects/minecraft")).unwrap();
        std::fs::write(lib.join("scratch.md"), "The `lodestone` plan and the file old-plan.md.\n").unwrap();
        std::fs::write(lib.join("tasks.md"), "Still mentions the lodestone here.\n").unwrap();
        std::fs::write(lib.join("projects/bot-hq/notes.md"), "bot-hq also cites the lodestone.\n").unwrap();
        std::fs::write(lib.join("projects/minecraft/notes.md"), "minecraft's lodestone is a block; see old-plan.md.\n").unwrap();
        bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "_globals".to_string(),
                "scratch.md".to_string(),
                "Retired `lodestone`.\nRetired `old-plan.md`.\nA new plan, restated so that the shrink guard stays out of this \
                 test's way, with nothing of the old vocabulary left in it."
                    .to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        let report = bridge.staleness_sweep("s1").await.expect("a hit");
        assert!(report.contains("_globals/tasks.md:1 — \"lodestone\" (explicitly retired in scratch.md)"), "got:\n{report}");
        assert!(report.contains("_globals/projects/bot-hq/notes.md:1 — \"lodestone\""), "the own project: {report}");
        assert!(!report.contains("minecraft/notes.md:1 — \"lodestone\""), "another project's words are its own:\n{report}");
        assert!(report.contains("minecraft/notes.md:1 — \"old-plan.md\""), "a retired filename is found anywhere:\n{report}");
    }

    #[tokio::test]
    async fn close_out_sweep_is_silent_when_nothing_survives() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let proj = tmp.path().join("library/projects/bot-hq");
        std::fs::write(proj.join("notes.md"), "nothing related here at all.\n").unwrap();
        std::fs::write(proj.join("vision.md"), "The duo is the core.\n").unwrap();
        bridge
            .cl_write_file(
                "s1".to_string(),
                "hands".to_string(),
                "bot-hq".to_string(),
                "vision.md".to_string(),
                "The harness is the core, written out at a comparable length.".to_string(),
                false,
                false,
            )
            .await
            .unwrap();
        // "duo" was retired but no other file uses it → no report, no noise.
        assert!(bridge.staleness_sweep("s1").await.is_none());
    }

    // --- feedback #64 #65 #86: what a snapshot holds, and the replace guard --

    /// `git` in a test library, stdout as text.
    fn git_out(lib: &std::path::Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").arg("-C").arg(lib).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    async fn put(bridge: &Arc<SignalingBridge>, session: &str, file: &str, body: &str, append: bool) -> Result<String> {
        bridge
            .cl_write_file(session.into(), "hands".into(), "bot-hq".into(), file.into(), body.into(), append, true)
            .await
    }

    /// Feedback #65(a): a snapshot holds the write it names and nothing else.
    /// Another file's pending change — the user's edit, a bare Write — is
    /// committed first, apart, so it is versioned (and pushed) without riding
    /// this session's snapshot, and the write's own sha is HEAD.
    #[tokio::test]
    async fn each_write_is_committed_alone_and_other_changes_go_first() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let lib = tmp.path().join("library");
        put(&bridge, "s1", "notes.md", "first\n", false).await.unwrap();
        std::fs::write(lib.join("projects/bot-hq/other.md"), "the user's own edit\n").unwrap();
        std::fs::write(lib.join("loose.md"), "a root-level file\n").unwrap();

        let reply = put(&bridge, "s1", "notes.md", "second\n", false).await.unwrap();
        let subjects = git_out(&lib, &["log", "-2", "--format=%s"]);
        assert_eq!(
            subjects,
            "cl: bot-hq/notes.md (hands, s1, replace)\ncl: 2 file(s) changed outside an agent write",
            "the write is HEAD; the other changes are the commit before it"
        );
        assert_eq!(git_out(&lib, &["show", "--format=", "--name-only", "HEAD"]), "projects/bot-hq/notes.md");
        assert_eq!(
            git_out(&lib, &["show", "--format=", "--name-only", "HEAD~1"]),
            "loose.md\nprojects/bot-hq/other.md"
        );
        let head = git_out(&lib, &["rev-parse", "--short=7", "HEAD"]);
        assert!(reply.contains(&format!("snapshot {head}")), "the rollback point is the write's own commit: {reply}");
        assert!(reply.contains("committed them first, apart from this write"), "{reply}");
        assert_eq!(git_out(&lib, &["status", "--porcelain"]), "", "nothing left unversioned");
    }

    /// Feedback #92: a focus.md write's reply states what the file has become
    /// — size, `SUPERSEDES:` markers, appends since the last replace (read off
    /// the snapshot subjects) — and carries the spawn-time reorganize advice
    /// past the same thresholds; other files get no such line.
    #[tokio::test]
    async fn a_focus_write_reports_size_markers_and_appends_since_the_last_fold() {
        let (bridge, storage, _tmp) = bridge_with_data_dir().await;
        storage.create_session("s2", "another", None).await.unwrap();
        let reply = put(&bridge, "s1", "focus.md", "# FOCUS\n\n## Scope: a\n\nTruth one.\n", false).await.unwrap();
        assert!(reply.contains("focus.md is now 0.0 KB with 0 line-start `SUPERSEDES:` entries and 0 appends since its last replace."), "{reply}");
        assert!(!reply.contains("⚠ schedule"), "{reply}");
        for i in 0..3 {
            let reply = put(&bridge, "s1", "focus.md", &format!("SUPERSEDES: truth {i}\nTruth {i} corrected.\n"), true).await.unwrap();
            assert!(reply.contains(&format!("{} line-start `SUPERSEDES:` entr", i + 1)), "{reply}");
            assert!(reply.contains(&format!(" and {} append{} since its last replace", i + 1, if i == 0 { "" } else { "s" })), "{reply}");
        }
        // Past the marker threshold the advice rides the reply — the same
        // sentence the spawn warning prints.
        let reply = put(&bridge, "s1", "focus.md", "SUPERSEDES: truth 3\nSUPERSEDES: truth 4\nfolded later\n", true).await.unwrap();
        assert!(reply.contains("5 line-start `SUPERSEDES:` entries and 4 appends"), "{reply}");
        assert!(reply.contains(&format!("⚠ {}", crate::core::session::focus_reorganize_advice())), "{reply}");
        // Once per session: the next write there says the numbers alone.
        let status = |reply: &str| reply[reply.find("\nfocus.md is now").unwrap()..].len();
        let later = put(&bridge, "s1", "focus.md", "one more\n", true).await.unwrap();
        assert!(later.ends_with("5 line-start `SUPERSEDES:` entries and 5 appends since its last replace."), "{later}");
        assert!(status(&reply) > 260 && status(&later) < 110, "{} and {} bytes", status(&reply), status(&later));
        // A replace resets the append count; another file says nothing of this.
        let folded = "# FOCUS\n\n## Scope: a\n\nEvery truth folded, stated at enough length to clear the shrink guard: one, two, three, four, five, six, seven, eight, nine, ten, eleven, twelve.\n";
        let reply = put(&bridge, "s1", "focus.md", folded, false).await.unwrap();
        assert!(reply.contains("0 line-start `SUPERSEDES:` entries and 0 appends since its last replace."), "{reply}");
        let other = put(&bridge, "s1", "notes.md", "a note\n", false).await.unwrap();
        assert!(!other.contains("since its last replace"), "{other}");
        // Due again: this session had the advice, another has not.
        let due = "SUPERSEDES: again\n".repeat(5);
        assert!(!put(&bridge, "s1", "focus.md", &due, true).await.unwrap().contains("⚠ schedule"));
        assert!(put(&bridge, "s2", "focus.md", "one more\n", true).await.unwrap().contains("⚠ schedule"));
    }

    /// Feedback #86: the reply says which lines the write changed, from its
    /// own commit — and "no change" when there was none.
    #[tokio::test]
    async fn a_writes_reply_says_which_lines_it_changed() {
        let (bridge, _storage, _tmp) = bridge_with_data_dir().await;
        let created = put(&bridge, "s1", "notes.md", "a\nb\nc\nd\ne\n", false).await.unwrap();
        assert!(created.contains(" — lines 1–5 (+5 −0) — "), "{created}");
        let edited = bridge
            .cl_edit_file("s1".into(), "hands".into(), "bot-hq".into(), "notes.md".into(), "c\n".into(), "C\n".into(), 1, false)
            .await
            .unwrap();
        assert!(edited.contains(" — line 3 (+1 −1) — "), "{edited}");
        // An append joins after a blank line: lines 6 (blank), 7 and 8.
        let appended = put(&bridge, "s1", "notes.md", "f\ng\n", true).await.unwrap();
        assert!(appended.contains(" — lines 6–8 (+3 −0) — "), "{appended}");
        let same = put(&bridge, "s1", "notes.md", "a\nb\nC\nd\ne\n\nf\ng\n", false).await.unwrap();
        assert!(same.contains(" — no change — "), "{same}");
    }

    /// Feedback #64, the incident's shape: another session added its half;
    /// this session's replace drops it. Refused, nothing written, the lines
    /// and their writer named — and the same replace goes through when it
    /// keeps them, or when the caller confirms the drop.
    #[tokio::test]
    async fn a_replace_that_drops_another_sessions_lines_is_refused() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        storage.create_session("s-b", "exporter", None).await.unwrap();
        let path = tmp.path().join("library/projects/bot-hq/eod.md");
        put(&bridge, "s1", "eod.md", "# EOD\n\n## mine\n- shipped A\n", false).await.unwrap();
        put(&bridge, "s-b", "eod.md", "## theirs\n- exporter shipped X\n---\n", true).await.unwrap();

        let err = put(&bridge, "s1", "eod.md", "# EOD\n\n## mine\n- shipped A, and B\n", false)
            .await
            .expect_err("the replace drops the other session's half");
        let err = err.to_string();
        assert!(err.contains("drop 2 line(s)"), "the heading and the bullet; not the separator: {err}");
        assert!(err.contains("\"- exporter shipped X\" — hands, s-b"), "{err}");
        assert!(err.contains("confirm_overwrite: true"), "{err}");
        assert!(std::fs::read_to_string(&path).unwrap().contains("exporter shipped X"), "nothing was written");

        let kept = "# EOD\n\n## mine\n- shipped A, and B\n\n## theirs\n- exporter shipped X\n";
        put(&bridge, "s1", "eod.md", kept, false).await.expect("keeping their lines passes");
        bridge
            .cl_write_file_with("s1".into(), "hands".into(), "bot-hq".into(), "eod.md".into(), "# EOD, mine only\n".into(), false, true, true)
            .await
            .expect("a confirmed drop passes");
    }

    /// EYES (s-3158eb35): the base is this session's last FULL write. An
    /// append never showed the session the whole file, so another session's
    /// lines that landed before it still count.
    #[tokio::test]
    async fn the_guard_base_is_the_last_full_write_not_an_append() {
        let (bridge, storage, _tmp) = bridge_with_data_dir().await;
        storage.create_session("s-b", "exporter", None).await.unwrap();
        put(&bridge, "s1", "eod.md", "- mine\n", false).await.unwrap();
        put(&bridge, "s-b", "eod.md", "- theirs\n", true).await.unwrap();
        put(&bridge, "s1", "eod.md", "- mine, two\n", true).await.unwrap();
        let err = put(&bridge, "s1", "eod.md", "- mine\n- mine, two\n", false)
            .await
            .expect_err("their line came after the last full write");
        assert!(err.to_string().contains("\"- theirs\" — hands, s-b"), "{err}");
    }

    /// What does NOT count: this session's own lines (any kind of write), and
    /// lines that were already there at its last full write.
    #[tokio::test]
    async fn the_guard_passes_own_lines_and_lines_older_than_the_base() {
        let (bridge, storage, _tmp) = bridge_with_data_dir().await;
        storage.create_session("s-b", "exporter", None).await.unwrap();
        put(&bridge, "s-b", "shared.md", "- an old line of theirs\n", false).await.unwrap();
        // s1's full write keeps it, so it is older than s1's base from here on.
        put(&bridge, "s1", "shared.md", "- an old line of theirs\n- mine\n", false).await.unwrap();
        put(&bridge, "s1", "shared.md", "- mine, appended\n", true).await.unwrap();
        put(&bridge, "s1", "shared.md", "- all new\n", false)
            .await
            .expect("own lines, and a line older than the base, may go");
    }

    /// The session-start base, driven directly: a session that never wrote
    /// the whole file counts what other writers added after it started —
    /// except content that was only VERSIONED since (an "outside" commit's
    /// date is not when it was written).
    #[tokio::test]
    async fn the_guard_uses_the_session_start_when_there_is_no_full_write() {
        let (bridge, storage, tmp) = bridge_with_data_dir().await;
        storage.create_session("s-b", "exporter", None).await.unwrap();
        let lib = tmp.path().join("library");
        put(&bridge, "s-b", "shared.md", "- theirs\n", false).await.unwrap();
        let rel = "projects/bot-hq/shared.md";
        let count = |start: Option<&str>| dropped_lines(&lib, rel, "s1", start, "- mine\n").len();
        assert_eq!(count(Some("2000-01-01T00:00:00.000Z")), 1, "added after a start long ago");
        assert_eq!(count(Some("2999-01-01T00:00:00.000Z")), 0, "nothing after a start to come");
        assert_eq!(count(None), 0, "no base, no guard");
        assert_eq!(dropped_lines(&lib, rel, "s1", Some("2000-01-01T00:00:00Z"), "- theirs\n").len(), 0, "kept");
        assert_eq!(
            dropped_lines(&lib, rel, "s-b", Some("2000-01-01T00:00:00Z"), "- mine\n").len(),
            0,
            "a session's own lines never count"
        );

        // An edit made outside the CL tools, versioned at another write,
        // counts like any writer's (EYES, advisory d3082979: the user's own
        // edit of the shared EOD file was dropped unrefused).
        std::fs::write(lib.join("projects/bot-hq/shared.md"), "- theirs\n- edited outside\n").unwrap();
        put(&bridge, "s-b", "other.md", "x\n", false).await.unwrap(); // versions it as "outside"
        let outside = dropped_lines(&lib, rel, "s1", Some("2000-01-01T00:00:00Z"), "- theirs\n");
        assert_eq!(outside.len(), 1, "{outside:?}");
        assert_eq!(outside[0].text, "- edited outside");
        assert_eq!(outside[0].writer, "an edit outside the CL write tools");

        let no_git = tempfile::tempdir().unwrap();
        assert!(dropped_lines(no_git.path(), rel, "s1", Some("2000-01-01T00:00:00Z"), "").is_empty());
    }

    /// The one outside commit that never counts: the library's first, which
    /// versions whatever was on disk before the library was a repository —
    /// none of it was written during the session that happened to make it.
    #[tokio::test]
    async fn the_librarys_first_commit_never_counts() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let lib = tmp.path().join("library");
        std::fs::write(lib.join("projects/bot-hq/vision.md"), "- from before the repository\n").unwrap();
        put(&bridge, "s1", "notes.md", "x\n", false).await.unwrap();
        assert_eq!(
            git_out(&lib, &["log", "--reverse", "--format=%s"]).lines().next(),
            Some("cl: 1 file(s) changed outside an agent write"),
            "the first write initialised the library with what was on disk"
        );
        put(&bridge, "s1", "vision.md", "- the session's own version\n", false)
            .await
            .expect("pre-repository content is not another writer's");
    }

    /// Feedback #65(c), EYES (s-3158eb35): the app's own save is committed
    /// alone as `(user)`, under the library lock — and the replace guard
    /// protects it like any other writer's lines.
    #[tokio::test]
    async fn the_apps_own_save_is_committed_as_the_user_and_guarded() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let lib = tmp.path().join("library");
        put(&bridge, "s1", "notes.md", "- agent line\n", false).await.unwrap();
        let target = lib.join("projects/bot-hq/notes.md").canonicalize().unwrap();
        bridge
            .cl_save_user_edit_blocking(&target, "- agent line\n- the user's line\n")
            .unwrap();
        assert_eq!(git_out(&lib, &["log", "-1", "--format=%s"]), "cl: projects/bot-hq/notes.md (user)");
        assert_eq!(git_out(&lib, &["show", "--format=", "--name-only", "HEAD"]), "projects/bot-hq/notes.md");
        let err = put(&bridge, "s1", "notes.md", "- agent line, rewritten\n", false)
            .await
            .expect_err("the user's line would go");
        assert!(err.to_string().contains("\"- the user's line\" — the user, saved in the app"), "{err}");
    }

    #[test]
    fn a_snapshot_subject_says_who_wrote_it() {
        assert_eq!(
            Writer::parse("cl: _globals/eod-tldr.md (hands, s-43584072, replace)"),
            Writer::Session { agent: "hands".into(), session: "s-43584072".into(), full: true }
        );
        assert_eq!(
            Writer::parse("cl: bot-hq/notes (old).md (eyes, s-1, append)"),
            Writer::Session { agent: "eyes".into(), session: "s-1".into(), full: false }
        );
        assert_eq!(Writer::parse("cl: linear-lode/handoff.md (hands)"), Writer::Agent("hands".into()));
        assert_eq!(Writer::parse("cl: projects/bot-hq/notes.md (user)"), Writer::User);
        assert_eq!(Writer::parse("cl: x.md (unversioned content found before a write)"), Writer::Outside);
        assert_eq!(Writer::parse("cl: 3 file(s) changed outside an agent write"), Writer::Outside);
        assert_eq!(Writer::parse("seed"), Writer::Other("seed".into()));
    }

    /// A writer that edits a file it has read (the native area's task files,
    /// s-fcf14763 finding a67b0d9a): the write lands only over the very body
    /// that was read, or only where there was no file. The session-keyed
    /// replace guard cannot give that — it has no base for a writer that never
    /// wrote the file whole, and it skips the writer's own earlier lines.
    #[tokio::test]
    async fn a_conditional_replace_lands_only_over_what_was_read() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let file = tmp.path().join("library/projects/bot-hq/tasks/001-a.md");
        let write = |body: &'static str, expected: Option<&'static str>| {
            let bridge = bridge.clone();
            async move {
                bridge
                    .cl_write_file_if_unchanged(
                        "native-driver".into(),
                        "driver".into(),
                        "bot-hq".into(),
                        "tasks/001-a.md".into(),
                        body.into(),
                        expected.map(str::to_string),
                        false,
                    )
                    .await
            }
        };
        let conflict = |outcome: Result<String>| {
            let error = outcome.expect_err("the write went through");
            assert!(error.to_string().starts_with(SignalingBridge::CL_WRITE_CONFLICT), "{error}");
            error.to_string()
        };

        // No file expected, none there: created.
        assert!(write("one\n", None).await.unwrap().contains("created"));
        // No file expected, but one is there now: refused, untouched.
        assert!(conflict(write("other\n", None).await).contains("already exists"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");

        // The body that was read is the body on disk: replaced.
        assert!(write("one\ntwo\n", Some("one\n")).await.unwrap().contains("replaced"));
        // A stale copy, from a writer with no earlier whole-file write of its
        // own to serve as a base: refused, and the newer text stays.
        assert!(conflict(write("one\nmine\n", Some("one\n")).await).contains("changed since it was read"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\ntwo\n");
        // An edit made outside any write tool counts the same.
        std::fs::write(&file, "one\ntwo\nby hand\n").unwrap();
        conflict(write("one\nthree\n", Some("one\ntwo\n")).await);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\ntwo\nby hand\n");

        // Renamed or removed since it was read: refused, and not created anew.
        std::fs::remove_file(&file).unwrap();
        assert!(conflict(write("one\n", Some("one\ntwo\nby hand\n")).await).contains("no longer there"));
        assert!(!file.exists(), "a file that had gone was written back");

        // The other guards still apply: a replace that loses most of a file
        // needs the shrink confirmation it was not given.
        let long: &'static str = Box::leak("a long line of agreed text\n".repeat(40).into_boxed_str());
        write(long, None).await.unwrap();
        let shrunk = write("gone\n", Some(long)).await.expect_err("most of the file was dropped");
        assert!(!shrunk.to_string().starts_with(SignalingBridge::CL_WRITE_CONFLICT), "{shrunk}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), long);
    }

    // ---- #251: a secret on a line the file already holds is left ----

    use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_REDACTED};
    const TOKEN_MARK: &str = "[redacted: a GitHub access token]";
    const PUSH_REFUSED: &str = "the library's push is refused while a secret of a known format stands there";

    fn token() -> String {
        format!("{}{}", "ghp_", "1234567890abcdefghijABCDEF")
    }

    fn key_block(lines: &[&str]) -> String {
        format!("-----BEGIN {kind}-----\n{}\n-----END {kind}-----", lines.join("\n"), kind = "RSA PRIVATE KEY")
    }

    /// `stored` typed into notes.md by hand, then `op` by an agent: the file
    /// after it, and the reply.
    async fn over(stored: &str, op: WriteOp) -> (String, String) {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let path = tmp.path().join("library/projects/bot-hq/notes.md");
        std::fs::write(&path, stored).unwrap();
        let (s, a, p, f) = ("s1".to_string(), "hands".to_string(), "bot-hq".to_string(), "notes.md".to_string());
        let reply = match op {
            WriteOp::Replace(body) => bridge.cl_write_file_with(s, a, p, f, body, false, true, true).await,
            WriteOp::Append(body) => bridge.cl_write_file(s, a, p, f, body, true, true).await,
            WriteOp::Edit { old, new, expect } => bridge.cl_edit_file(s, a, p, f, old, new, expect, true).await,
            WriteOp::ReplaceIf { content, expected } => {
                bridge.cl_write_file_if_unchanged(s, a, p, f, content, expected, true).await
            }
        };
        (std::fs::read_to_string(&path).unwrap(), reply.unwrap())
    }

    /// The case #251 was filed for: a rewrite that keeps two lines the user
    /// typed keeps them as they are, and says which. What stands on them stops
    /// the library's push only where the scan before it can see it.
    #[tokio::test]
    async fn a_rewrite_leaves_the_secrets_on_lines_the_file_already_holds() {
        let token = token();
        let stored = format!("# a\n{CANARY_ASSIGNMENT}\nuser token: {token}\nold\n");
        let body = format!("# a\nnew\n{CANARY_ASSIGNMENT}\nuser token: {token}\n");
        for op in [
            WriteOp::Replace(body.clone()),
            WriteOp::ReplaceIf { content: body.clone(), expected: Some(stored.clone()) },
        ] {
            let (file, reply) = over(&stored, op).await;
            assert_eq!(file, body);
            assert!(!reply.contains("[redacted: "), "{reply}");
            assert!(reply.contains("2 secret-shaped string(s) in it were left as they are, on lines 3, 4 of the stored file"), "{reply}");
            assert!(reply.contains(PUSH_REFUSED) && !reply.contains(&token), "{reply}");
        }
        let (file, reply) = over(&stored, WriteOp::Replace(format!("# a\n{CANARY_ASSIGNMENT}\n"))).await;
        assert_eq!(file, format!("# a\n{CANARY_ASSIGNMENT}\n"));
        assert!(reply.contains("1 secret-shaped string(s) in it were left as they are, on line 2 of"), "{reply}");
        assert!(!reply.contains("push is refused"), "only its key marks it, the scan does not see it: {reply}");
    }

    /// Byte for byte: one changed character, a space added at the end or
    /// another line ending makes a line the agent wrote.
    #[tokio::test]
    async fn a_line_that_differs_in_one_byte_is_masked() {
        let token = token();
        let stored = format!("user token: {token}\nend\n");
        for (line, masked) in [
            (format!("User token: {token}"), format!("User token: {TOKEN_MARK}")),
            (format!("user token: {token} "), format!("user token: {TOKEN_MARK} ")),
            (format!("user token: {token}\r"), format!("user token: {TOKEN_MARK}\r")),
        ] {
            let (file, reply) = over(&stored, WriteOp::Replace(format!("{line}\nend\n"))).await;
            assert_eq!(file, format!("{masked}\nend\n"));
            assert!(reply.contains("on line 1 of the stored file") && !reply.contains("left as they are"), "{reply}");
        }
    }

    /// A secret of several lines is left only if they stand together, in that
    /// order, in the file; otherwise all of it is masked.
    #[tokio::test]
    async fn a_key_block_is_left_whole_or_masked_whole() {
        let (one, two, three) = ("MIIEowIBAAKCAQEA1", "bbbbbbbbbbbbbbbbb2", "ccccccccccccccccc3");
        let block = key_block(&[one, two]);
        let mark = "[redacted: a PEM private key block]";
        let (file, reply) = over(&format!("a\n{block}\nb\n"), WriteOp::Replace(format!("new\n{block}\nb\n"))).await;
        assert_eq!(file, format!("new\n{block}\nb\n"));
        assert!(reply.contains("left as they are, on line 2 of") && reply.contains(PUSH_REFUSED), "{reply}");

        let grown = key_block(&[one, two, three]);
        let (file, _) = over(&format!("a\n{block}\nb\n"), WriteOp::Replace(format!("a\n{grown}\nb\n"))).await;
        assert_eq!(file, format!("a\n{mark}\nb\n"));

        // Every line of it is in the file, but not next to each other.
        let apart = format!("a\n{}\nb\n", block.replace('\n', "\n-\n"));
        let (file, _) = over(&apart, WriteOp::Replace(format!("a\n{block}\nb\n"))).await;
        assert_eq!(file, format!("a\n{mark}\nb\n"));
    }

    /// An edit is judged by the whole lines it makes, place by place.
    #[tokio::test]
    async fn an_edit_is_judged_by_the_whole_line_it_makes() {
        let token = token();
        let edit = |old: &str, new: String, expect| WriteOp::Edit { old: old.into(), new, expect };

        // Half a line sent: the line it makes is in the file already.
        let stored = format!("user token: {token}\nuser HERE\n");
        let (file, reply) = over(&stored, edit("HERE", format!("token: {token}"), 1)).await;
        assert_eq!(file, format!("user token: {token}\nuser token: {token}\n"));
        assert!(reply.contains("left as they are, on line 2 of"), "{reply}");
        // …and here it is not.
        let stored = format!("user token: {token}\nour HERE\n");
        let (file, _) = over(&stored, edit("HERE", format!("token: {token}"), 1)).await;
        assert_eq!(file, format!("user token: {token}\nour token: {TOKEN_MARK}\n"));

        // Two places: one left, one masked, each named.
        let stored = format!("user token: {token}\nour HERE\nuser HERE\n");
        let (file, reply) = over(&stored, edit("HERE", format!("token: {token}"), 2)).await;
        assert_eq!(file, format!("user token: {token}\nour token: {TOKEN_MARK}\nuser token: {token}\n"));
        assert!(reply.contains("1 secret-shaped string(s) in it were stored as") && reply.contains("on line 2 of"), "{reply}");
        assert!(reply.contains("1 secret-shaped string(s) in it were left as they are, on line 3 of"), "{reply}");
        assert!(reply.contains(&format!("→ {} bytes", file.len())), "the size is the stored file's: {reply}");

        // The secret's line comes along unchanged; the change is beside it.
        let stored = format!("user token: {token}\nstate: open\n");
        let (file, _) = over(&stored, edit(&stored, format!("user token: {token}\nstate: done\n"), 1)).await;
        assert_eq!(file, format!("user token: {token}\nstate: done\n"));
    }

    #[tokio::test]
    async fn an_append_leaves_a_line_the_file_holds_and_masks_a_new_one() {
        let token = token();
        let stored = format!("user token: {token}\n");
        let (file, reply) = over(&stored, WriteOp::Append(format!("user token: {token}\nour token: {token}\n"))).await;
        assert_eq!(file, format!("user token: {token}\n\nuser token: {token}\nour token: {TOKEN_MARK}\n"));
        assert!(reply.contains("left as they are, on line 3 of") && reply.contains("markers, on line 4 of"), "{reply}");
    }

    /// Only the same file counts: a new file, and a line another file holds,
    /// are masked. So is everything where the file cannot be read as text.
    #[tokio::test]
    async fn a_line_from_another_file_or_an_unreadable_one_is_masked() {
        let (bridge, _storage, tmp) = bridge_with_data_dir().await;
        let root = tmp.path().join("library/projects/bot-hq");
        let line = format!("user token: {}\n", token());
        std::fs::write(root.join("other.md"), &line).unwrap();
        std::fs::write(root.join("bad.md"), [line.as_bytes(), &[0xff, b'\n']].concat()).unwrap();
        for file in ["new.md", "bad.md"] {
            put(&bridge, "s1", file, &line, false).await.unwrap();
            assert_eq!(std::fs::read_to_string(root.join(file)).unwrap(), format!("user token: {TOKEN_MARK}\n"), "{file}");
        }
    }

    /// The file a write is judged by is the one it finds once it holds the
    /// library lock, not the one that stood there when it was called.
    #[tokio::test]
    async fn a_write_that_waited_is_judged_by_the_file_it_finds() {
        let line = format!("user token: {}\n", token());
        let masked = format!("user token: {TOKEN_MARK}\n");
        for (before, meanwhile, after) in [("x\n", line.as_str(), &line), (line.as_str(), "x\n", &masked)] {
            let (bridge, _storage, tmp) = bridge_with_data_dir().await;
            let path = tmp.path().join("library/projects/bot-hq/notes.md");
            std::fs::write(&path, before).unwrap();
            let lock = LIBRARY_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let write = tokio::spawn({
                let (bridge, body) = (bridge.clone(), line.clone());
                async move { bridge.cl_write_file_with("s1".into(), "hands".into(), "bot-hq".into(), "notes.md".into(), body, false, true, true).await }
            });
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert!(!write.is_finished(), "it waits for the library lock");
            std::fs::write(&path, meanwhile).unwrap();
            drop(lock);
            write.await.unwrap().unwrap();
            assert_eq!(&std::fs::read_to_string(&path).unwrap(), after);
        }
    }

    /// Line numbers are those of the stored file, also when a block masked to
    /// one line stands above a string that is left.
    #[tokio::test]
    async fn the_reply_names_the_stored_files_lines_when_some_are_masked_and_some_left() {
        let block = key_block(&["MIIEowIBAAKCAQEA1", "bbbbbbbbbbbbbbbbb2"]);
        let stored = format!("é {CANARY_ASSIGNMENT}\nend\n");
        let line = stored.lines().next().unwrap();
        let (file, reply) = over(&stored, WriteOp::Replace(format!("top\n{block}\n{line}\nmid\nnew {CANARY_ASSIGNMENT}\n{line}\n"))).await;
        assert_eq!(file, format!("top\n[redacted: a PEM private key block]\n{line}\nmid\nnew {CANARY_REDACTED}\n{line}\n"));
        assert!(reply.contains("2 secret-shaped string(s) in it were stored as `[redacted: …]` markers, on lines 2, 5 of"), "{reply}");
        assert!(reply.contains("2 secret-shaped string(s) in it were left as they are, on lines 3, 6 of"), "{reply}");
    }
}
