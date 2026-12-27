//! Per-project policy: machine-readable subset of CL rules that the enforcement
//! layer (signaling bridge + UI dialogs) reads to decide which agent actions
//! need user approval, which words to grep out of commits, etc.
//!
//! Layout under `<data_dir>/`:
//!
//! ```text
//! config/general-policy.yaml                (defaults — overlay base)
//! library/projects/<project>/policy.yaml    (per-project overrides)
//! .local/session-policies/<sid>.yaml        (per-session canonical snapshot)
//! ```
//!
//! Missing files are not errors. A project with no `policy.yaml` resolves to
//! [`Policy::default()`] (auto push, no forbidden words, no gates).
//!
//! Resolution: a session's policy is CANONICAL — once seeded at spawn from
//! general+project it is the sole source for that session (wired in
//! [`session_policy`]). Outside a session, project overlays general; lists are
//! *replaced* not merged (explicit per-project lists win).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub mod assigned_secrets;
pub mod audit;
pub mod boundary;
#[cfg(unix)]
pub(crate) mod command_run;
pub mod data_reads;
pub mod gh_commands;
pub mod push_check;
pub(crate) mod push_preview;
pub mod hook_phases;
pub mod hook_strict;
pub mod hook_trust;
pub mod hooks;
pub mod presets;
pub mod private_path;
pub mod prod_read_setup;
pub mod read_only_rules;
pub mod sandbox_choice;
pub mod sandbox_settings;
pub mod secret_scan;
pub mod session_policy;
pub mod shell_lint;
pub mod tool_gate;
pub mod violations;

pub use audit::{audit_policy_files, audit_policy_files_at_root, MutationOutcome};
pub use hooks::{install_hooks, HookInstallReport};
pub use session_policy::SessionPolicy;
pub use tool_gate::{GateMode, GatedKeyword};
pub use violations::{ViolationKind, ViolationOutcome, ViolationsLog};

/// Resolved policy for a (general + per-project) overlay, or a session snapshot.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct Policy {
    /// Words/phrases that must not appear in commit messages. The commit-msg
    /// hook blocks the commit if any match — and, unless
    /// [`Policy::forbidden_in_content`] says otherwise, so does the pre-commit
    /// hook for the lines a commit ADDS to its files.
    #[serde(default)]
    pub forbidden_in_commits: Vec<String>,

    /// Words/phrases the lines a commit ADDS to its files must not carry
    /// (feedback #103). Empty = the message list applies to content too, as
    /// it always did. Set it narrower than the message list when the message
    /// list names things source legitimately mentions: the general policy
    /// forbids `Claude` in a message, and that blocked a comment citing
    /// `CLAUDE.md` and a path under `~/.claude-acct-2` in STRYKA; with a
    /// content list holding only the attribution trailer, the trailer stays
    /// out of source while the filename passes. Resolved PER LAYER (see
    /// `merge`): a project's own content list replaces the general one, and
    /// a project that sets its own message list but no content list screens
    /// content with that message list — a general content list never narrows
    /// a project's own words. A project that sets neither inherits general's.
    #[serde(default)]
    pub forbidden_in_content: Vec<String>,

    /// `git push` gate. `auto` = pushes go through; `ask` = the pre-push hook
    /// surfaces a per-push Approve/Reject prompt to the user and blocks on their
    /// pick (the user may also flip the Session Settings toggle to `auto`).
    #[serde(default)]
    pub push_gate: PushGateMode,

    /// Force-push gate. `blocked` = `git push --force`/`--force-with-lease`
    /// denied; `allowed` = permitted (still subject to `push_gate`).
    #[serde(default)]
    pub force_push: ForcePushMode,

    /// Claude Code's OS sandbox for this project's participants (#217 C2b).
    /// `off` (the default) leaves every spawn as it was. `on` is a choice the
    /// user makes per project after the measured breakage; like the gates
    /// above, a tier can turn it on but never back off for the tiers below.
    /// An unknown value fails the policy's parse, as `push_gate` does.
    #[serde(default)]
    pub sandbox: SandboxMode,

    /// The hosts a sandboxed participant's commands may reach (#217, the
    /// slice "make the sandbox usable"): Claude Code's
    /// `sandbox.network.allowedDomains`, written only when `sandbox` is `on`.
    /// Empty (the default) leaves the sandbox's network as it was. Each entry
    /// is a host, optionally `*.`-prefixed, with an optional `:port`; any
    /// other entry (a bare `*`, a scheme, a path) fails the policy's parse.
    /// Like the lists above, a tier's non-empty list replaces the one below.
    #[serde(default, deserialize_with = "sandbox_hosts")]
    pub sandbox_network: Vec<String>,

    /// Bash commands that always require approval — `request_approval`
    /// kind="per_action", every invocation.
    #[serde(default)]
    pub per_action_approval: Vec<String>,

    /// Commands that read PRODUCTION data (feedback #51 #62; the user's pick,
    /// tray `5660fc1e`). A command that RUNS one of these parks for the user's
    /// approval for every participant, after the reviewer reads it — matched
    /// at command positions by [`data_reads`], never inside quoted text. An
    /// entry's first word is the tool; flag words are spelling only; the last
    /// word may appear anywhere inside a word (a host in `--host=…`, a URL, a
    /// `PGHOST=…` before the command). Empty = none.
    #[serde(default)]
    pub production_reads: Vec<String>,

    /// The same for STAGING data (#94; tray `d9555879`): parked, and read by
    /// the reviewer first, like a production read.
    #[serde(default)]
    pub staging_reads: Vec<String>,

    /// The project's production database for `prod_read` (feedback #84; the
    /// user's pick, tray `afef06f0`): a read-only SQL query, parked with its
    /// SQL on the card. `None` = the tool refuses, saying how to configure it.
    #[serde(default)]
    pub prod_read: Option<ProdReadConfig>,

    /// Regex pattern branch names must match. Empty = no constraint.
    #[serde(default)]
    pub branch_pattern: String,

    /// Free-form commit style note.
    /// Surfaced to the agent in its system prompt.
    #[serde(default)]
    pub commit_style: String,

    /// Turn-cycle round cap, in LAPS of the ring
    /// ([`crate::core::sequencer::DEFAULT_ROUND_CAP_LAPS`] documents the unit
    /// and the number). A backstop the sequencer enforces, NOT an enforcement
    /// rule the agents are told about — it is deliberately absent from
    /// [`Policy::render_system_prompt_block`] and from
    /// [`Policy::is_effectively_empty`], both of which are about what the
    /// agents must obey.
    ///
    /// **Three-valued on purpose, which is why it is an `Option` and the other
    /// scalars are not.** `None` = not set at this tier, so the next tier down
    /// (and finally the built-in default) decides; `Some(0)` = the backstop is
    /// OFF, for a deliberate unattended run; `Some(n)` = halt after `n` laps.
    /// A plain `u32` would collapse the first two — a missing key deserializes
    /// as `0`, which is the one value that means "never halt", so every policy
    /// file that had never heard of this key would silently disarm the cap.
    #[serde(default)]
    pub round_cap: Option<u32>,
}

/// Where `prod_read` connects (group K). Postgres only for now. The password
/// is never in the policy: it is read at approval time from `password_file`,
/// or from `password_var` in the dotenv file `env_file` — parsed, never
/// sourced — and handed to `psql` in its environment.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, specta::Type)]
pub struct ProdReadConfig {
    /// `postgres`.
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub database: String,
    #[serde(default)]
    pub user: String,
    /// `PGSSLMODE` (`require`, `verify-full`, …).
    #[serde(default)]
    pub sslmode: Option<String>,
    #[serde(default)]
    pub env_file: Option<String>,
    #[serde(default)]
    pub password_var: Option<String>,
    #[serde(default)]
    pub password_file: Option<String>,
    /// Default 30000.
    #[serde(default)]
    pub statement_timeout_ms: Option<u32>,
    /// The `psql` to run, when it is not on the gate shell's PATH (Homebrew's
    /// `libpq` is not linked by default).
    #[serde(default)]
    pub psql: Option<String>,
}

/// One policy write at a time, process-wide, from its read to its write: the
/// settings forms (general, project, session), the controller's `set_policy`
/// and an approved `prod_read_configure` (read, splice, write, session
/// refresh). Without it two overlapping saves could each read the file before
/// the other wrote it, restoring an old block or losing an edit.
pub static POLICY_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A config value still shaped `<…>` — a placeholder the user has yet to
/// fill (the drafted `prod_read:` blocks ship them). It parses as a real
/// string, so without this a call parked, went through review and approval,
/// and only then failed on the unreadable env file (an earlier review). The
/// one rule: `prod_read`, the spawn notice, the policy editor's marker and
/// `prod_read_configure` all ask it through [`ProdReadConfig::placeholders`].
pub(crate) fn is_placeholder(value: &str) -> bool {
    let value = value.trim();
    value.len() >= 2 && value.starts_with('<') && value.ends_with('>')
}

impl ProdReadConfig {
    /// A short digest of the WHOLE block — host, login, password source and
    /// all — that a parked `prod_read` command carries (its first SQL line),
    /// so an Approve after the block changed refuses instead of pairing the
    /// old card with the new credential.
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        format!("{:x}", Sha256::digest(&bytes))[..16].to_string()
    }

    /// The fields whose value is still a placeholder, in the block's order.
    pub fn placeholders(&self) -> Vec<&'static str> {
        [
            ("host", Some(self.host.as_str())),
            ("database", Some(self.database.as_str())),
            ("user", Some(self.user.as_str())),
            ("sslmode", self.sslmode.as_deref()),
            ("env_file", self.env_file.as_deref()),
            ("password_var", self.password_var.as_deref()),
            ("password_file", self.password_file.as_deref()),
            ("psql", self.psql.as_deref()),
        ]
        .into_iter()
        .filter(|(_, value)| value.is_some_and(is_placeholder))
        .map(|(key, _)| key)
        .collect()
    }

    /// Why this block cannot be handed to psql as it stands, without echoing
    /// the offending value: a `database` that psql would read as a connection
    /// string (`-d` expands a value holding `=` or opening with a
    /// `postgres(ql)://` URI), which can carry a password and override the
    /// host and login the card shows (EYES `45d28105`).
    pub fn connection_problem(&self) -> Option<&'static str> {
        let db = self.database.trim().to_ascii_lowercase();
        (db.contains('=') || db.starts_with("postgresql://") || db.starts_with("postgres://")).then_some(
            "the `database` field is a connection string — psql would read a host, a login or a password \
             from it, overriding what the card shows. Give the plain database name",
        )
    }
}

/// `git push` gate. Set per tier (global/project/session); a session inherits
/// the resolved value at spawn then can flip it in the gear tab. No per-branch
/// memory — the user toggles `auto` to enable pushes for the session.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum PushGateMode {
    /// No prompt — pushes go through.
    #[default]
    Auto,
    /// Pushes are gated — the pre-push hook surfaces a per-push Approve/Reject
    /// prompt and blocks on the user's pick (fail-closed if the app is
    /// unreachable). The user may also flip the session toggle to `auto`.
    Ask,
}

/// Force-push gate.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum ForcePushMode {
    /// `git push --force` / `--force-with-lease` denied.
    Blocked,
    /// Permissive default — no policy file = no enforcement. The user opts into
    /// blocking by writing `force_push: blocked` in policy.yaml.
    #[default]
    Allowed,
}

/// Claude Code's OS sandbox (#217 C2b).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// No sandbox: spawns are as they were before C2b.
    #[default]
    Off,
    /// Participants run inside Claude Code's sandbox.
    On,
}

/// Whether `entry` is a host as `sandbox.network.allowedDomains` takes one:
/// dot-separated labels of letters, digits and `-` (none starting or ending
/// with `-`), the first of which may be `*` when more follow, then an
/// optional `:port` (1–65535).
pub fn is_sandbox_host(entry: &str) -> bool {
    let (host, port) = match entry.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (entry, None),
    };
    if port.is_some_and(|p| !p.parse::<u16>().is_ok_and(|n| n > 0) || p.starts_with('+') || p.starts_with('0')) {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let label_ok = |l: &str| {
        (1..=63).contains(&l.len())
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    match labels.split_first() {
        Some((&"*", rest)) => !rest.is_empty() && rest.iter().all(|l| label_ok(l)),
        Some(_) => labels.iter().all(|l| label_ok(l)),
        None => false,
    }
}

/// `sandbox_network`'s reader: a list of hosts ([`is_sandbox_host`]), or the
/// parse fails naming the first entry that is not one.
fn sandbox_hosts<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Vec<String>, D::Error> {
    let hosts: Vec<String> = Vec::deserialize(deserializer)?;
    if let Some(bad) = hosts.iter().find(|h| !is_sandbox_host(h)) {
        return Err(serde::de::Error::custom(format!(
            "sandbox_network: {bad:?} is not a host (a host, optionally `*.`-prefixed, with an optional `:port`)"
        )));
    }
    Ok(hosts)
}

/// The marker a co-author trailer opens with, as the claude CLI writes it.
///
/// Spelled in parts on purpose. A policy can forbid this marker in commits —
/// this repository's own does — and the pre-commit scan reads the staged diff
/// line by line: it cannot tell a constant in source from an attribution
/// line, so the source never spells the marker out.
pub(crate) fn co_author_marker() -> String {
    ["Co", "Authored", "By"].join("-")
}

/// The trailer the claude CLI asks an agent to end commit messages with (the
/// model name varies; the rest is fixed — probed on CLI 2.1.284, s-d43b3630).
/// Codex's own commit trailer (0.163.0 base instructions, measured): built
/// at run time so the trailer never appears as a literal in this source —
/// the pre-commit hook screens added lines for it.
fn codex_commit_trailer() -> String {
    format!("{}: Codex <noreply@openai.com>", co_author_marker())
}

/// Codex's own pull-request footer line.
const CODEX_PR_FOOTER: &str = "Generated with [Codex](https://openai.com/codex/).";

pub fn cli_commit_trailer() -> String {
    format!("{}: Claude <noreply@anthropic.com>", co_author_marker())
}

/// The line the claude CLI asks an agent to end pull-request descriptions with.
pub const CLI_PR_FOOTER: &str = "Generated with [Claude Code](https://claude.com/claude-code)";

impl Policy {
    /// Load + resolve policy for `project` against `data_dir`.
    /// - Reads `<data_dir>/config/general-policy.yaml` as the base.
    /// - If `project` is `Some(p)`, overlays `<data_dir>/library/projects/<p>/policy.yaml`.
    /// - Either missing → contribute nothing (no error).
    /// - Parse errors return Err (loud — the user needs to know their YAML is broken).
    pub fn resolve(
        data_dir: &Path,
        project: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<Self> {
        Self::resolve_at_root(data_dir, project, None, session_id)
    }

    /// Like [`resolve`] but accepts an explicit `project_root` override so
    /// callers that have already resolved a project's `cl_path` don't pay a
    /// second DB lookup. `None` for `project_root` reverts to the default
    /// convention (`<data_dir>/projects/<name>/`), which is what the CLI hook
    /// context uses (no storage handle available).
    ///
    /// When `session_id` is `Some` AND a canonical session-policy snapshot
    /// exists for it (seeded at spawn under
    /// `<data_dir>/.local/session-policies/<sid>.yaml`), that snapshot's
    /// [`Policy`] is returned VERBATIM — the general+project blueprints are NOT
    /// re-merged, because the snapshot (incl. any gear-tab user edits) is the
    /// sole source of truth for a live session. Fail-open: an unreadable /
    /// malformed snapshot is logged and we fall back to the general+project
    /// overlay so a glitchy file can't brick a session's policy resolution.
    pub fn resolve_at_root(
        data_dir: &Path,
        project: Option<&str>,
        project_root: Option<&Path>,
        session_id: Option<&str>,
    ) -> Result<Self> {
        if let Some(sid) = session_id {
            match session_policy::read_session_policy(data_dir, sid) {
                Ok(Some(sp)) => return Ok(sp.policy),
                Ok(None) => {}
                Err(e) => tracing::warn!(
                    session_id = sid,
                    error = %e,
                    "session-policy unreadable; falling back to general+project"
                ),
            }
        }

        let general_path = general_policy_path(data_dir);
        let base = load_one(&general_path)?.unwrap_or_default();

        let overlay = match project {
            Some(p) => {
                let proj_path = match project_root {
                    Some(root) => root.join("policy.yaml"),
                    None => crate::paths::Paths::for_data_dir(data_dir.to_path_buf())
                        .project_dir(p)
                        .join("policy.yaml"),
                };
                load_one(&proj_path)?
            }
            None => None,
        };

        Ok(merge(base, overlay))
    }

    /// Returns the first forbidden word found in `text`, if any.
    ///
    /// Case-INsensitive — a forbidden-word check must not be evadable by re-casing
    /// (a forbidden term written in another case must still be caught, since
    /// downstream systems may treat differing cases as equivalent). A forbidden
    /// word may therefore also match lowercase occurrences in diffs — curate the
    /// list to avoid legitimate-substring false-positives. Matches on WORD
    /// BOUNDARIES (regex `\b` semantics, word char = `[A-Za-z0-9_]`), so a
    /// forbidden word only trips when it stands alone: `Acme` matches "Acme" /
    /// "Acme:" but NOT "AcmeWidget"; a forbidden `art` no longer matches inside
    /// "start". Non-word chars *inside* a forbidden word are fine — a
    /// hyphenated marker (e.g. `Foo-Bar-Baz`) is matched literally; boundaries
    /// are only checked at the match edges, so it still trips even when written
    /// inline among surrounding text.
    pub fn first_forbidden_word(&self, text: &str) -> Option<&str> {
        self.forbidden_in_commits
            .iter()
            .find(|w| contains_word(text, w.as_str()))
            .map(String::as_str)
    }

    /// The list the staged-CONTENT scan uses: [`Policy::forbidden_in_content`]
    /// when set, else the message list (feedback #103).
    pub fn content_forbidden_words(&self) -> &[String] {
        if self.forbidden_in_content.is_empty() {
            &self.forbidden_in_commits
        } else {
            &self.forbidden_in_content
        }
    }

    /// [`Policy::first_forbidden_word`] over the content list — for the lines
    /// a commit adds to its files, never for its message.
    pub fn first_forbidden_word_in_content(&self, text: &str) -> Option<&str> {
        self.content_forbidden_words()
            .iter()
            .find(|w| contains_word(text, w.as_str()))
            .map(String::as_str)
    }

    /// Does this policy forbid what the claude CLI tells an agent to append to
    /// its commits and pull requests? True when a forbidden word occurs in
    /// either text ([`cli_commit_trailer`], [`CLI_PR_FOOTER`]) — the common
    /// case is a list holding the co-author marker, but a list that refuses the
    /// tool's or the vendor's name is contradicted by the same instruction.
    ///
    /// The spawn path reads this to blank the CLI's attribution (feedback
    /// #90): otherwise an agent's context holds "end git commit messages with"
    /// that trailer beside a policy whose hook refuses the commit.
    pub fn forbids_cli_attribution(&self) -> bool {
        [cli_commit_trailer().as_str(), CLI_PR_FOOTER, codex_commit_trailer().as_str(), CODEX_PR_FOOTER]
            .iter()
            .any(|text| self.first_forbidden_word(text).is_some())
    }

    /// Render the system-prompt directive block. Agents see this prepended
    /// to their per-project context. Empty if the policy has no enforceable
    /// content (i.e., default policy).
    pub fn render_system_prompt_block(&self) -> String {
        if self.is_effectively_empty() {
            return String::new();
        }

        let mut out = String::from("## Enforcement policy (load-bearing)\n\n");
        out.push_str(
            "bot-hq enforces these rules at the tool-call boundary. The MCP \
             tools below are NOT optional: skipping them will trigger a denied \
             violation logged in `violations.jsonl`. Call them BEFORE the \
             corresponding bash command runs.\n\n",
        );

        if !self.forbidden_in_commits.is_empty() {
            out.push_str("### Forbidden words in commits (pre-commit grep)\n\n");
            out.push_str(
                "Before every `git commit`, call \
                 `mcp__bot-hq-signaling__check_commit_message` with the proposed \
                 message. The tool returns either `ok` or `forbidden_word:<word>`. \
                 If a forbidden word is found, REWRITE the message — do not bypass.\n\n",
            );
            out.push_str("Forbidden words:\n");
            for w in &self.forbidden_in_commits {
                out.push_str(&format!("- `{w}`\n"));
            }
            out.push('\n');
            if self.forbidden_in_content.is_empty() {
                out.push_str(
                    "The same words are refused in the lines a commit ADDS to its files \
                     (the pre-commit hook scans the staged diff).\n\n",
                );
            } else {
                out.push_str(
                    "In the lines a commit ADDS to its files (the pre-commit hook scans \
                     the staged diff) only these are refused:\n",
                );
                for w in &self.forbidden_in_content {
                    out.push_str(&format!("- `{w}`\n"));
                }
                out.push('\n');
            }
        } else if !self.forbidden_in_content.is_empty() {
            // A content list with no message list still refuses commits at the
            // pre-commit hook, so the agent is told about it (EYES dc2288b4).
            out.push_str("### Forbidden words in file content (pre-commit grep)\n\n");
            out.push_str(
                "The pre-commit hook refuses a commit whose ADDED lines (the staged \
                 diff) carry any of these words — remove them from the content \
                 before committing; do not bypass:\n",
            );
            for w in &self.forbidden_in_content {
                out.push_str(&format!("- `{w}`\n"));
            }
            out.push('\n');
        }

        if matches!(self.push_gate, PushGateMode::Ask) {
            out.push_str("### Push gate\n\n");
            out.push_str(
                "Pushes are GATED this session. Just run `git push` normally — the \
                 pre-push hook surfaces an Approve/Reject prompt to the user for each \
                 push and blocks until they pick. On approve the push proceeds; on \
                 reject it's blocked. You do NOT call any grant tool and you do NOT \
                 flip a toggle — the prompt is automatic. (The user can set the push \
                 toggle to `auto` in Session Settings to make pushes frictionless.)\n\n",
            );
        }

        if matches!(self.force_push, ForcePushMode::Blocked) {
            out.push_str("### Force-push\n\n");
            out.push_str(
                "Force-push is BLOCKED. Do not run `git push --force` / \
                 `--force-with-lease` under any circumstances.\n\n",
            );
        }

        if !self.per_action_approval.is_empty() {
            out.push_str("### Per-action approval (every time)\n\n");
            out.push_str(
                "Each of the following requires `request_approval` with \
                 kind=\"per_action\" — every single invocation, no remembered \
                 approval:\n\n",
            );
            for cmd in &self.per_action_approval {
                out.push_str(&format!("- `{cmd}`\n"));
            }
            out.push('\n');
        }

        if !self.production_reads.is_empty() || !self.staging_reads.is_empty() {
            out.push_str("### Data reads (the user's approval, every time)\n\n");
            out.push_str(
                "A command that RUNS one of these reads production or staging data. It parks \
                 for the user's approval, and the reviewer reads it first — from your Bash, \
                 `action_gate` and the terminal alike. A reviewer parks its own with \
                 `read_gate`.\n\n",
            );
            for (label, list) in [("production", &self.production_reads), ("staging", &self.staging_reads)] {
                for cmd in list {
                    out.push_str(&format!("- {label}: `{cmd}`\n"));
                }
            }
            out.push('\n');
        }

        if let Some(db) = &self.prod_read {
            out.push_str(&format!(
                "### Production SQL\n\nFor a read-only SQL query on {}/{}, use `prod_read` (SELECT, \
                 WITH, EXPLAIN, SHOW, TABLE, VALUES only): it parks with the SQL on the user's \
                 card and runs as one read-only transaction.\n\n",
                db.host, db.database
            ));
        }

        if !self.branch_pattern.is_empty() {
            out.push_str(&format!(
                "### Branch naming\n\nBranches must match: `{}`\n\n",
                self.branch_pattern
            ));
        }

        if !self.commit_style.is_empty() {
            out.push_str(&format!("### Commit style\n\n{}\n\n", self.commit_style));
        }

        out
    }

    fn is_effectively_empty(&self) -> bool {
        self.forbidden_in_commits.is_empty()
            && self.forbidden_in_content.is_empty()
            && matches!(self.push_gate, PushGateMode::Auto)
            && matches!(self.force_push, ForcePushMode::Allowed)
            && self.per_action_approval.is_empty()
            && self.production_reads.is_empty()
            && self.staging_reads.is_empty()
            && self.prod_read.is_none()
            && self.branch_pattern.is_empty()
            && self.commit_style.is_empty()
    }
}

/// Top-level keys a standalone policy file may carry. serde silently ignores
/// anything else (every field is `#[serde(default)]`), so a typo like
/// `push-gate:` would resolve to the permissive default with no signal — we warn
/// instead (see [`check_unknown_policy_keys`]). `tool_blocklist` is the retired
/// 3-tier key (gating moved to the global Tool Gate); it's tolerated so old
/// on-disk files don't warn.
pub(crate) const POLICY_KNOWN_KEYS: &[&str] = &[
    "forbidden_in_commits",
    "forbidden_in_content",
    "push_gate",
    "force_push",
    "sandbox",
    "sandbox_network",
    "per_action_approval",
    "production_reads",
    "staging_reads",
    "prod_read",
    "branch_pattern",
    "commit_style",
    "round_cap",
    "tool_blocklist",
];

/// As [`POLICY_KNOWN_KEYS`] but for a session snapshot (flattened `Policy` plus
/// the `tool_gate` block).
pub(crate) const SESSION_POLICY_KNOWN_KEYS: &[&str] = &[
    "forbidden_in_commits",
    "forbidden_in_content",
    "push_gate",
    "force_push",
    "sandbox",
    "sandbox_network",
    "per_action_approval",
    "production_reads",
    "staging_reads",
    "prod_read",
    "branch_pattern",
    "commit_style",
    "round_cap",
    "tool_blocklist",
    "tool_gate",
];

/// Warn (do NOT fail) on top-level YAML keys outside `known`, returning the
/// offenders. Non-breaking by design: parse still succeeds and unknown keys fall
/// back to defaults — but the operator gets a log line instead of a silent
/// disarm (a mistyped `tool_gate:` / `push_gate:` otherwise vanishes with no
/// signal). Deliberately NOT `#[serde(deny_unknown_fields)]`: that would (a)
/// break older on-disk files carrying the retired `tool_blocklist`, silently
/// failing policy parse → disarming the git-hook enforcement, and (b) is
/// unsupported alongside `SessionPolicy`'s `#[serde(flatten)]`.
pub(crate) fn check_unknown_policy_keys(path: &Path, body: &str, known: &[&str]) -> Vec<String> {
    let Ok(serde_yaml::Value::Mapping(map)) = serde_yaml::from_str::<serde_yaml::Value>(body)
    else {
        return Vec::new();
    };
    let mut unknown: Vec<String> = map
        .keys()
        .filter_map(|k| k.as_str())
        .filter(|k| !known.contains(k))
        .map(|k| k.to_string())
        .collect();
    unknown.sort();
    for key in &unknown {
        tracing::warn!(
            file = %path.display(),
            key = %key,
            "policy file has an unrecognized top-level key — it is SILENTLY \
             IGNORED (typo?); that setting falls back to the permissive default"
        );
    }
    unknown
}

/// The canonical `action` string for a push-gate violation/approval. The
/// git-hook denial path (`policy::hooks`) and the live approval prompt
/// (`signaling::server`) both record this, so they must agree on its shape —
/// build it in one place.
pub fn push_gate_action(branch: Option<&str>) -> String {
    match branch {
        Some(b) => format!("git push ({b})"),
        None => "git push".to_string(),
    }
}

/// One ref update of a push as git hands it to the pre-push hook on stdin
/// (`<local ref> <local oid> <remote ref> <remote oid>`), in the shape the hook
/// POSTs to `/hooks/pre-push` and the app re-runs from (round 12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRef {
    pub local_ref: String,
    pub local_oid: String,
    pub remote_ref: String,
    pub remote_oid: String,
}

/// git's all-zero object id — the remote side of a ref create, the local side
/// of a delete.
pub fn is_zero_oid(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

/// The refspecs a late re-run pushes: `<local_oid>:<remote_ref>` per update —
/// **sha-pinned** (EYES F2), so the commit the user approved is the commit
/// that ships even if the branch moved on after the park. `None` when nothing
/// can be re-run faithfully: no updates, a delete (`:ref` — not re-issued on
/// the user's behalf), or a component that is not a plain ref/oid token.
pub fn push_refspecs(updates: &[PushRef]) -> Option<Vec<String>> {
    if updates.is_empty() {
        return None;
    }
    updates
        .iter()
        .map(|u| {
            if is_zero_oid(&u.local_oid) || !is_plain_ref(&u.local_oid) || !is_plain_ref(&u.remote_ref) {
                None
            } else {
                Some(format!("{}:{}", u.local_oid, u.remote_ref))
            }
        })
        .collect()
}

/// An oid or a ref that a shell takes as it is written.
fn is_plain_ref(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+' | '@'))
}

/// A remote that a shell takes as it is written, and git as no option.
fn is_plain_remote(remote: &str) -> bool {
    !remote.is_empty()
        && !remote.starts_with('-')
        && remote.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '@'))
}

/// The command a late approve re-runs on the agent's behalf: `git push
/// <remote> <local_oid>:<remote_ref> …` — plain, never `--force` (a
/// non-fast-forward original re-runs as a rejected push, loudly), over the
/// remote NAME git handed the hook. `None` when the push cannot be rebuilt
/// faithfully (see [`push_refspecs`]) or the remote name is not a plain token.
pub fn push_rerun_command(remote: &str, updates: &[PushRef]) -> Option<String> {
    if !is_plain_remote(remote) {
        return None;
    }
    let refspecs = push_refspecs(updates)?;
    Some(format!("git push {remote} {}", refspecs.join(" ")))
}

/// [`push_rerun_command`] in the folder the push was made in, as
/// [`push_check::rerun_folder`] gives it: `git -C "<folder>" push …`.
pub fn push_rerun_in(folder: &str, remote: &str, updates: &[PushRef]) -> Option<String> {
    let push = push_rerun_command(remote, updates)?;
    Some(format!("git -C \"{folder}\" {}", push.strip_prefix("git ")?))
}

/// The folder and the remote of a command [`push_rerun_in`] built.
pub fn push_rerun_place(command: &str) -> Option<(&str, &str)> {
    let (folder, rest) = command.strip_prefix("git -C \"")?.split_once("\" push ")?;
    Some((folder, rest.split_whitespace().next()?))
}

/// The folder and the remote of a command that reads, to the letter, as
/// [`push_rerun_in`] writes one: a shell hands git each of its words as it
/// stands there. `None` for any other, a quoted remote included.
pub fn push_written_as_a_rerun(command: &str) -> Option<(&str, &str)> {
    let (folder, remote) = push_rerun_place(command)?;
    let refspecs = push_rerun_refspecs(command)?;
    let plain = push_check::is_plain_folder(folder)
        && is_plain_remote(remote)
        && refspecs.iter().all(|r| !r.starts_with('-') && r.split_once(':').is_some_and(|(oid, to)| is_plain_ref(oid) && is_plain_ref(to)));
    (plain && command == format!("git -C \"{folder}\" push {remote} {}", refspecs.join(" "))).then_some((folder, remote))
}

/// The refspecs a re-run command pushes, read back off the command
/// [`push_rerun_in`] built (the tray row carries only the command), or
/// [`push_rerun_command`] on a card from before the folder was kept.
/// Tokens after the remote that carry a `:`; `None` for any other command.
pub fn push_rerun_refspecs(command: &str) -> Option<Vec<String>> {
    let rest = match push_rerun_place(command) {
        Some(_) => command.split_once("\" push ")?.1,
        None => command.strip_prefix("git push ")?,
    };
    let mut parts = rest.split_whitespace();
    let _remote = parts.next()?;
    let refspecs: Vec<String> = parts.map(str::to_string).collect();
    if refspecs.is_empty() || refspecs.iter().any(|r| !r.contains(':')) {
        return None;
    }
    Some(refspecs)
}

/// The options with which a push may be run again: none of them keeps it from
/// sending anything, and none takes a value that the second run would lose.
const RERUN_OPTIONS: &[&str] = &[
    "-u",
    "--set-upstream",
    "-f",
    "--force",
    "--force-with-lease",
    "--force-if-includes",
    "-v",
    "--verbose",
    "-q",
    "--quiet",
    "--progress",
    "--no-progress",
    "--porcelain",
    "--thin",
    "--tags",
    "--follow-tags",
    "--all",
    "--branches",
    "-4",
    "--ipv4",
    "-6",
    "--ipv6",
];

/// Whether `command` is one `git push` and nothing else, a leading
/// `cd <folder> &&` and a trailing `2>&1` aside (feedback #166). Only then may
/// a late approve re-run the push: of `git push … && gh pr create …` it would
/// run the first half and leave the rest undone. Read narrowly: a line with
/// any other shell syntax, a wrapper before `git`, or an option that is not in
/// [`RERUN_OPTIONS`] as it is written there is `false`, which only means that
/// nothing is re-run. git takes an option by any beginning that is its own,
/// and several letters in one word, so a push that sends nothing cannot be
/// told by the words for it.
pub fn push_is_whole_line(command: &str) -> bool {
    let line = command.trim();
    let line = line.strip_suffix("2>&1").map_or(line, str::trim_end);
    let (folder, push) = match line.strip_prefix("cd ").and_then(|rest| rest.split_once("&&")) {
        Some((folder, push)) => (folder, push.trim_start()),
        None => ("", line),
    };
    let plain = |s: &str| !s.contains(['|', '>', '<', '&', ';', '$', '`', '(', ')', '\\', '#', '\n']);
    if !plain(folder) || !plain(push) {
        return false;
    }
    let runs = crate::signaling::commands_run(push);
    let Some(run) = runs.first().filter(|run| run.program == "git" && run.prefix.is_empty() && run.behind.is_empty()) else {
        return false;
    };
    let words = match run.words.as_slice() {
        [option, _, rest @ ..] if option.text == "-C" => rest,
        words => words,
    };
    let Some((verb, words)) = words.split_first() else { return false };
    if verb.text != "push" || !verb.is_literal() {
        return false;
    }
    let mut only_operands = false;
    words.iter().all(|word| {
        // A pattern can become an option.
        if word.dynamic || (!word.is_literal() && word.text.contains(['*', '?', '[', '{'])) {
            return false;
        }
        let text = word.text.as_str();
        if only_operands || !text.starts_with('-') {
            return true;
        }
        only_operands = text == "--";
        only_operands || text.starts_with("--force-with-lease=") || RERUN_OPTIONS.contains(&text)
    })
}

fn load_one(path: &Path) -> Result<Option<Policy>> {
    let body = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    check_unknown_policy_keys(path, &body, POLICY_KNOWN_KEYS);
    let parsed: Policy = serde_yaml::from_str(&body)
        .with_context(|| format!("parsing {} as YAML", path.display()))?;
    Ok(Some(parsed))
}

/// Path to the global blueprint policy file (`<data_dir>/config/general-policy.yaml`).
pub fn general_policy_path(data_dir: &Path) -> PathBuf {
    crate::paths::config_dir_path(data_dir).join("general-policy.yaml")
}

/// Read a single blueprint policy file (global or project) as a [`Policy`].
/// Returns [`Policy::default`] when the file is absent — an unwritten blueprint
/// resolves to the permissive default, matching [`Policy::resolve`]. Parse
/// errors surface loud (the user needs to know their YAML is broken).
pub fn read_policy_file(path: &Path) -> Result<Policy> {
    Ok(load_one(path)?.unwrap_or_default())
}

/// Write a [`Policy`] to `path` as YAML, creating parent dirs. Overwrites any
/// existing file. Used by the user-only Tauri policy editors (global +
/// project); callers should follow with [`audit::record_policy_write`] so the
/// write doesn't read back as an unauthorized mutation on the next audit.
pub fn write_policy_file(path: &Path, policy: &Policy) -> Result<()> {
    let body = serde_yaml::to_string(policy).with_context(|| "serializing policy")?;
    write_config_atomically(path, &body)
}

/// Write `body` to `path` — creating parent dirs — through a same-directory
/// temp + rename, keeping an existing file's mode (round 10). The two policy
/// writers (this file's and `session_policy.rs`'s) used a bare
/// `std::fs::write`, which truncates the file before it fills it; a crash or a
/// concurrent reader in that window sees an empty or torn YAML, and
/// `Policy::resolve` fails OPEN on a malformed file — so a torn write of
/// `policy.yaml` silently dropped the forbidden-word list, the push gate and
/// the force-push block until the next save. `claude_config` already had the
/// atomic primitive; both writers now share it — and so do the JSON config
/// files (`tool-gate.json`, the policy hash cache) since round 11, which had
/// the same torn-write shape: `tool_gate::load` fails OPEN on a malformed file
/// (an empty keyword list = no gating at all).
pub(crate) fn write_config_atomically(path: &Path, body: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating parent dir for {}", path.display()))?;
    }
    let mode = crate::claude_config::existing_mode_or(path, 0o644);
    crate::claude_config::replace_file_atomically(path, body.as_bytes(), mode)
        .with_context(|| format!("writing {}", path.display()))
}

/// True iff `needle` occurs in `haystack` bounded by non-word chars on both
/// edges — regex `\b{needle}\b` semantics, where a word char is `[A-Za-z0-9_]`
/// (so `_` IS a word char: `rain` does not match "eyes_check"). Case-INsensitive.
/// An empty needle never matches.
///
/// `match_indices` yields the byte offset where `needle` starts; that offset and
/// `idx + needle.len()` are both on char boundaries (the start and end of a
/// matched substring), so the slices below are always valid even when the
/// surrounding chars are multi-byte.
pub fn contains_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    // Lowercase both sides so a forbidden term is caught in any casing (a
    // forbidden-word check must not be evadable by re-casing). Match AND boundary-check
    // against the SAME lowercased string so byte offsets stay aligned even when a
    // case fold changes byte length.
    let hay_lc = haystack.to_lowercase();
    let needle_lc = needle.to_lowercase();
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    hay_lc.match_indices(needle_lc.as_str()).any(|(idx, _)| {
        let before_ok = hay_lc[..idx].chars().next_back().is_none_or(|c| !is_word(c));
        let after_ok = hay_lc[idx + needle_lc.len()..]
            .chars()
            .next()
            .is_none_or(|c| !is_word(c));
        before_ok && after_ok
    })
}

/// Overlay `overlay` onto `base`. Lists are replaced not merged when the
/// overlay sets them non-empty (so projects can carry their own exact list).
/// Scalar gates are replaced when the overlay sets a non-default value (so a
/// project that omits a gate inherits general's; a project can tighten to
/// `ask`/`blocked` but a default `auto`/`allowed` reads as "not set").
fn merge(base: Policy, overlay: Option<Policy>) -> Policy {
    let Some(o) = overlay else { return base };
    // The content list defaults to the message list OF ITS OWN LAYER: a
    // project that carries its own message list (one real project's
    // load-bearing forbidden-word list) keeps screening its content with it, even
    // when the general policy narrows content to the attribution trailer. An
    // empty merged content list is what says "this policy's message list".
    // Read before the literal below moves `o.forbidden_in_commits`.
    let overlay_sets_messages = !o.forbidden_in_commits.is_empty();
    Policy {
        forbidden_in_commits: if o.forbidden_in_commits.is_empty() {
            base.forbidden_in_commits
        } else {
            o.forbidden_in_commits
        },
        forbidden_in_content: if !o.forbidden_in_content.is_empty() {
            o.forbidden_in_content
        } else if overlay_sets_messages {
            Vec::new()
        } else {
            base.forbidden_in_content
        },
        push_gate: if matches!(o.push_gate, PushGateMode::Auto) {
            base.push_gate
        } else {
            o.push_gate
        },
        force_push: if matches!(o.force_push, ForcePushMode::Allowed) {
            base.force_push
        } else {
            o.force_push
        },
        sandbox: if matches!(o.sandbox, SandboxMode::Off) {
            base.sandbox
        } else {
            o.sandbox
        },
        sandbox_network: if o.sandbox_network.is_empty() {
            base.sandbox_network
        } else {
            o.sandbox_network
        },
        per_action_approval: if o.per_action_approval.is_empty() {
            base.per_action_approval
        } else {
            o.per_action_approval
        },
        production_reads: if o.production_reads.is_empty() {
            base.production_reads
        } else {
            o.production_reads
        },
        staging_reads: if o.staging_reads.is_empty() {
            base.staging_reads
        } else {
            o.staging_reads
        },
        prod_read: o.prod_read.or(base.prod_read),
        branch_pattern: if o.branch_pattern.is_empty() {
            base.branch_pattern
        } else {
            o.branch_pattern
        },
        commit_style: if o.commit_style.is_empty() {
            base.commit_style
        } else {
            o.commit_style
        },
        // `or`, not a "non-default wins" test like the scalars above. The
        // three-valued encoding is exactly what buys that: `None` is
        // unambiguously "this tier said nothing", so a project setting `0`
        // (cap off) overrides a general `500` rather than reading as unset —
        // which is the case the `matches!(.., Auto)` shape below cannot
        // express for a gate whose permissive value is also a real choice.
        round_cap: o.round_cap.or(base.round_cap),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write(p: &Path, body: &str) {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, body).unwrap();
    }

    /// **Policy files are written atomically** (round 10): the write lands as a
    /// rename (no truncate-then-fill window), keeps an existing file's mode,
    /// creates missing parents, and leaves no temp behind. Round-tripped
    /// through the real writer + loader.
    /// Feedback #90: "does this policy forbid the CLI's attribution" is asked
    /// of the matcher the commit hook itself uses, against the CLI's own text
    /// — so the answer is exactly "would the hook refuse the commit the CLI
    /// tells the agent to write".
    #[test]
    fn a_policy_forbids_the_clis_attribution_when_its_trailer_would_be_refused() {
        let with = |words: &[&str]| Policy {
            forbidden_in_commits: words.iter().map(|w| w.to_string()).collect(),
            ..Policy::default()
        };
        assert!(!Policy::default().forbids_cli_attribution(), "no list, nothing forbidden");
        let marker = co_author_marker();
        assert!(with(&[&marker]).forbids_cli_attribution());
        assert!(with(&[&marker.to_lowercase()]).forbids_cli_attribution(), "the matcher ignores case");
        assert!(with(&["Claude"]).forbids_cli_attribution(), "a tool-name rule is contradicted too");
        assert!(with(&["Claude Code"]).forbids_cli_attribution(), "the PR footer counts");
        // Words the CLI's text does not carry leave its default alone.
        assert!(!with(&["bot-hq", "Acme"]).forbids_cli_attribution());
        assert!(!with(&["Author"]).forbids_cli_attribution(), "`Author` is not the word `Authored`");
        // …and it is the hook's matcher that decides: `-` bounds a word, so a
        // rule on `Authored` alone already refuses the trailer.
        assert!(with(&["Authored"]).forbids_cli_attribution());
    }

    #[test]
    fn write_policy_file_is_atomic_and_keeps_the_mode() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested").join("policy.yaml");
        let policy = Policy {
            forbidden_in_commits: vec!["Foo-Bar-Baz".into()],
            ..Policy::default()
        };
        write_policy_file(&path, &policy).unwrap();
        assert_eq!(read_policy_file(&path).unwrap().forbidden_in_commits, vec!["Foo-Bar-Baz".to_string()]);
        assert!(
            !path.with_file_name("policy.yaml.tmp").exists(),
            "the temp is renamed away, not left beside the file"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            write_policy_file(&path, &Policy::default()).unwrap();
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600,
                "a rewrite keeps the file's existing mode (rename replaces the inode)"
            );
        }
        // And the session snapshot writer shares the same path.
        let src = include_str!("session_policy.rs");
        assert!(
            src.contains("write_config_atomically(&path, &body)"),
            "write_session_policy must go through the shared atomic writer"
        );
        assert!(
            !src.split("pub fn write_session_policy").nth(1).unwrap().split("\n}\n").next().unwrap().contains("std::fs::write("),
            "no bare std::fs::write left in write_session_policy"
        );
    }

    #[test]
    fn missing_files_resolve_to_default() {
        let dir = tempdir().unwrap();
        let p = Policy::resolve(dir.path(), Some("nope"), None).unwrap();
        assert_eq!(p, Policy::default());
        assert!(p.is_effectively_empty());
    }

    #[test]
    fn default_gates_are_auto_and_allowed() {
        let p = Policy::default();
        assert!(matches!(p.push_gate, PushGateMode::Auto));
        assert!(matches!(p.force_push, ForcePushMode::Allowed));
    }

    #[test]
    fn unknown_policy_keys_are_reported() {
        let path = Path::new("policy.yaml");
        // Typo'd `push_gate` (hyphen) + a bogus key are flagged; valid keys and
        // the retired-but-tolerated `tool_blocklist` are not.
        let body =
            "push-gate: ask\nforbidden_in_commits: [foo]\ntool_blocklist: [x]\nbogus: 1\n";
        let unknown = check_unknown_policy_keys(path, body, POLICY_KNOWN_KEYS);
        assert_eq!(unknown, vec!["bogus".to_string(), "push-gate".to_string()]);
    }

    #[test]
    fn known_policy_keys_are_silent() {
        let path = Path::new("policy.yaml");
        // `round_cap` is here rather than in its own test because the failure
        // mode is this function's: a key serde parses but this list omits warns
        // "SILENTLY IGNORED — that setting falls back to the permissive
        // default", which for the round cap would be advice to disarm it.
        let body =
            "push_gate: ask\nforce_push: blocked\ncommit_style: house-style\nround_cap: 500\n";
        assert!(check_unknown_policy_keys(path, body, POLICY_KNOWN_KEYS).is_empty());
        assert!(check_unknown_policy_keys(path, body, SESSION_POLICY_KNOWN_KEYS).is_empty());
        // tool_gate is allowed only for the session-snapshot key set.
        let with_gate = "tool_gate: []\npush_gate: auto\n";
        assert!(check_unknown_policy_keys(path, with_gate, POLICY_KNOWN_KEYS)
            == vec!["tool_gate".to_string()]);
        assert!(
            check_unknown_policy_keys(path, with_gate, SESSION_POLICY_KNOWN_KEYS).is_empty()
        );
    }

    #[test]
    fn project_overlays_general() {
        let dir = tempdir().unwrap();
        write(
            &general_policy_path(dir.path()),
            "forbidden_in_commits:\n  - Acme\n  - Zeta\n",
        );
        write(
            &dir.path().join("library/projects/foo/policy.yaml"),
            "forbidden_in_commits:\n  - bot-hq\n  - hands\n",
        );
        let p = Policy::resolve(dir.path(), Some("foo"), None).unwrap();
        // overlay replaces (not merges): only project list wins
        assert_eq!(p.forbidden_in_commits, vec!["bot-hq", "hands"]);
    }

    /// `sandbox_network`: hosts only, empty by default, a project's own list
    /// replacing the general one; a malformed entry fails the parse.
    #[test]
    fn the_sandbox_network_list_takes_hosts_only() {
        let dir = tempdir().unwrap();
        assert!(Policy::resolve(dir.path(), Some("foo"), None).unwrap().sandbox_network.is_empty());
        write(&general_policy_path(dir.path()), "sandbox_network: [example.org]\n");
        write(&dir.path().join("library/projects/foo/policy.yaml"), "sandbox_network:\n  - github.com\n  - '*.github.com'\n  - db.example.com:5432\n");
        assert_eq!(Policy::resolve(dir.path(), Some("foo"), None).unwrap().sandbox_network, vec!["github.com", "*.github.com", "db.example.com:5432"]);
        assert_eq!(Policy::resolve(dir.path(), Some("bar"), None).unwrap().sandbox_network, vec!["example.org"]);
        for bad in ["'*'", "https://github.com", "github.com/x", "'a b'", "github.com:0", "github.com:70000", "-a.com", "'*.'", "a..b"] {
            write(&dir.path().join("library/projects/foo/policy.yaml"), &format!("sandbox_network: [{bad}]\n"));
            assert!(Policy::resolve(dir.path(), Some("foo"), None).is_err(), "{bad} parsed");
        }
        for good in ["localhost", "127.0.0.1:3000", "*.example.com", "API.Example.com"] {
            assert!(is_sandbox_host(good), "{good}");
        }
        assert!(check_unknown_policy_keys(Path::new("policy.yaml"), "sandbox_network: [github.com]\n", POLICY_KNOWN_KEYS).is_empty());
    }

    #[test]
    fn the_sandbox_is_off_unless_a_tier_turns_it_on() {
        let dir = tempdir().unwrap();
        assert_eq!(Policy::resolve(dir.path(), Some("foo"), None).unwrap().sandbox, SandboxMode::Off);
        // A project turns it on; a general `off` does not undo that.
        write(&general_policy_path(dir.path()), "sandbox: off\n");
        write(&dir.path().join("library/projects/foo/policy.yaml"), "sandbox: on\n");
        assert_eq!(Policy::resolve(dir.path(), Some("foo"), None).unwrap().sandbox, SandboxMode::On);
        assert_eq!(Policy::resolve(dir.path(), Some("bar"), None).unwrap().sandbox, SandboxMode::Off);
        // General on reaches every project; a project's `off` cannot loosen it.
        write(&general_policy_path(dir.path()), "sandbox: on\n");
        write(&dir.path().join("library/projects/foo/policy.yaml"), "sandbox: off\n");
        assert_eq!(Policy::resolve(dir.path(), Some("foo"), None).unwrap().sandbox, SandboxMode::On);
        // An unknown value is refused, never read as off.
        write(&dir.path().join("library/projects/foo/policy.yaml"), "sandbox: yes\n");
        assert!(Policy::resolve(dir.path(), Some("foo"), None).is_err());
        assert!(check_unknown_policy_keys(Path::new("policy.yaml"), "sandbox: on\n", POLICY_KNOWN_KEYS).is_empty());
    }

    #[test]
    fn project_tightens_push_gate_over_general() {
        let dir = tempdir().unwrap();
        // general omits push_gate (defaults auto); project tightens to ask.
        write(
            &dir.path().join("library/projects/foo/policy.yaml"),
            "push_gate: ask\n",
        );
        let p = Policy::resolve(dir.path(), Some("foo"), None).unwrap();
        assert!(matches!(p.push_gate, PushGateMode::Ask));
    }

    #[test]
    fn a_project_round_cap_overrides_general_including_turning_it_off() {
        // The round cap rides the same general -> project -> session chain as
        // `push_gate`, but with a three-valued field, and the difference shows
        // exactly here. `0` means OFF, so a project has to be able to override
        // a general 500 DOWN to it — which the "non-default value wins" test
        // the scalar gates use cannot express, because `0` is `u32::default()`.
        let dir = tempdir().unwrap();
        write(&general_policy_path(dir.path()), "round_cap: 500\n");
        write(
            &dir.path().join("library/projects/off/policy.yaml"),
            "round_cap: 0\n",
        );
        write(
            &dir.path().join("library/projects/tight/policy.yaml"),
            "round_cap: 40\n",
        );
        // A project that says nothing about it inherits general's.
        write(
            &dir.path().join("library/projects/quiet/policy.yaml"),
            "push_gate: ask\n",
        );

        assert_eq!(
            Policy::resolve(dir.path(), Some("off"), None)
                .unwrap()
                .round_cap,
            Some(0),
            "a project can turn the backstop off over an inherited 500"
        );
        assert_eq!(
            Policy::resolve(dir.path(), Some("tight"), None)
                .unwrap()
                .round_cap,
            Some(40)
        );
        assert_eq!(
            Policy::resolve(dir.path(), Some("quiet"), None)
                .unwrap()
                .round_cap,
            Some(500),
            "and a project that omits it inherits, rather than reading as 0"
        );
        assert_eq!(
            Policy::default().round_cap,
            None,
            "unset at every tier is None — the sequencer, not this file, owns \
             the number that means"
        );
    }

    #[test]
    fn session_snapshot_wins_verbatim_over_blueprints() {
        // With a session-policy snapshot present, resolve returns it VERBATIM —
        // the general+project blueprints (which DIFFER here) are ignored.
        let dir = tempdir().unwrap();
        write(
            &general_policy_path(dir.path()),
            "forbidden_in_commits:\n  - Acme\n",
        );
        write(
            &dir.path().join("library/projects/foo/policy.yaml"),
            "forbidden_in_commits:\n  - bot-hq\n",
        );
        let snapshot = session_policy::SessionPolicy {
            policy: Policy {
                forbidden_in_commits: vec!["SNAPSHOT-ONLY".into()],
                push_gate: PushGateMode::Ask,
                ..Policy::default()
            },
            tool_gate: Vec::new(),
        };
        session_policy::write_session_policy(dir.path(), "sess-1", &snapshot).unwrap();

        let p = Policy::resolve(dir.path(), Some("foo"), Some("sess-1")).unwrap();
        assert_eq!(p.forbidden_in_commits, vec!["SNAPSHOT-ONLY"]);
        assert!(matches!(p.push_gate, PushGateMode::Ask));
    }

    #[test]
    fn no_snapshot_falls_back_to_blueprint_merge() {
        // Absent snapshot → the general+project overlay is unchanged, even when
        // a session_id is threaded through.
        let dir = tempdir().unwrap();
        write(
            &general_policy_path(dir.path()),
            "forbidden_in_commits:\n  - Acme\n",
        );
        write(
            &dir.path().join("library/projects/foo/policy.yaml"),
            "forbidden_in_commits:\n  - bot-hq\n",
        );
        let p = Policy::resolve(dir.path(), Some("foo"), Some("no-snapshot")).unwrap();
        assert_eq!(p.forbidden_in_commits, vec!["bot-hq"]);
    }

    #[test]
    fn general_only_when_no_project_overlay() {
        let dir = tempdir().unwrap();
        write(
            &general_policy_path(dir.path()),
            "forbidden_in_commits:\n  - Acme\n",
        );
        let p = Policy::resolve(dir.path(), Some("nope"), None).unwrap();
        assert_eq!(p.forbidden_in_commits, vec!["Acme"]);
    }

    #[test]
    fn parse_error_is_loud() {
        let dir = tempdir().unwrap();
        write(
            &general_policy_path(dir.path()),
            "this: is\n  :: not valid yaml\n  - mixed\n",
        );
        let err = Policy::resolve(dir.path(), None, None).unwrap_err();
        assert!(err.to_string().contains("parsing"));
    }

    /// Feedback #103: the content list defaults to the message list OF ITS
    /// LAYER, a set list replaces it for content only, and a general content
    /// list never narrows a project's own message list (EYES 0b239dad: the
    /// some projects' forbidden-word lists screen the lines their commits add).
    /// `Vendor` stands in for a vendor name, `Acme-Trailer` for the
    /// attribution trailer this repo's own policy refuses in content.
    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn the_content_list_defaults_to_its_own_layers_message_list() {
        let mut general = Policy::default();
        general.forbidden_in_commits = vec!["Acme-Trailer".into(), "Vendor".into()];
        assert_eq!(general.content_forbidden_words(), ["Acme-Trailer", "Vendor"]);
        assert_eq!(general.first_forbidden_word_in_content("see Vendor.md"), Some("Vendor"));
        general.forbidden_in_content = vec!["Acme-Trailer".into()];
        assert_eq!(general.first_forbidden_word_in_content("see Vendor.md"), None);
        assert_eq!(
            general.first_forbidden_word("docs: Vendor.md"),
            Some("Vendor"),
            "the message scan is unchanged"
        );

        // A project with its own message list screens content with THAT
        // list — general's narrower content list does not reach it.
        let mut project = Policy::default();
        project.forbidden_in_commits = vec!["bot-hq".into(), "Vendor".into()];
        let resolved = merge(general.clone(), Some(project.clone()));
        assert_eq!(resolved.forbidden_in_commits, ["bot-hq", "Vendor"]);
        assert!(resolved.forbidden_in_content.is_empty());
        assert_eq!(resolved.content_forbidden_words(), ["bot-hq", "Vendor"]);
        assert_eq!(resolved.first_forbidden_word_in_content("see Vendor.md"), Some("Vendor"));
        // A project that sets neither list inherits general's content list.
        let mut push_only = Policy::default();
        push_only.push_gate = PushGateMode::Ask;
        let resolved = merge(general.clone(), Some(push_only));
        assert_eq!(resolved.content_forbidden_words(), ["Acme-Trailer"]);
        // A project content list replaces general's, with or without a
        // message list of its own.
        project.forbidden_in_content = vec!["Initech".into()];
        assert_eq!(merge(general.clone(), Some(project)).content_forbidden_words(), ["Initech"]);
        let mut content_only = Policy::default();
        content_only.forbidden_in_content = vec!["Initech".into()];
        let resolved = merge(general, Some(content_only));
        assert_eq!(resolved.forbidden_in_commits, ["Acme-Trailer", "Vendor"]);
        assert_eq!(resolved.content_forbidden_words(), ["Initech"]);
        // Unset everywhere: the message list screens content, as it always did.
        let mut plain = Policy::default();
        plain.forbidden_in_commits = vec!["Vendor".into()];
        assert_eq!(merge(plain, None).content_forbidden_words(), ["Vendor"]);
        assert!(POLICY_KNOWN_KEYS.contains(&"forbidden_in_content"));
        assert!(SESSION_POLICY_KNOWN_KEYS.contains(&"forbidden_in_content"));
    }

    /// The prompt block says what the content scan refuses: the same words
    /// when no content list is set, only the content list when one is, and
    /// the content list alone when there is no message list (EYES dc2288b4 —
    /// such a policy told its agents nothing while the hook still refused).
    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn the_prompt_block_names_what_the_content_scan_refuses() {
        let mut p = Policy::default();
        p.forbidden_in_commits = vec!["Vendor".into()];
        let block = p.render_system_prompt_block();
        assert!(block.contains("The same words are refused in the lines a commit ADDS"), "{block}");

        p.forbidden_in_content = vec!["Acme-Trailer".into()];
        let block = p.render_system_prompt_block();
        assert!(block.contains("only these are refused:\n- `Acme-Trailer`"), "{block}");

        let mut content_only = Policy::default();
        content_only.forbidden_in_content = vec!["Acme-Trailer".into()];
        let block = content_only.render_system_prompt_block();
        assert!(block.contains("### Forbidden words in file content"), "{block}");
        assert!(block.contains("- `Acme-Trailer`"), "{block}");
        assert!(!block.contains("check_commit_message"), "no message list, no message check: {block}");
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn first_forbidden_word_finds_match() {
        let mut p = Policy::default();
        p.forbidden_in_commits = vec!["bot-hq".into(), "Acme".into()];
        assert_eq!(p.first_forbidden_word("released by Acme"), Some("Acme"));
        assert_eq!(p.first_forbidden_word("clean commit"), None);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn first_forbidden_word_matches_on_word_boundaries() {
        let mut p = Policy::default();
        // "Hyphen-Joined-Tag" stands in for the real hyphenated footer marker
        // bot-hq forbids — written synthetically so this test file doesn't itself
        // trip the (now word-boundary) pre-commit scan it's testing.
        p.forbidden_in_commits =
            vec!["eyes".into(), "Acme".into(), "Hyphen-Joined-Tag".into(), "Zeta".into()];

        // The reported false positives no longer trip (substring, not whole word).
        for ok in [
            "add a constraint to the schema",
            "drain the queue",
            "brain dump",
            "it was raining earlier",
            "wire up AcmeConfig.tsx",
            "the AcmeOverrides store",
            "eyes_check is a word char boundary", // `_` is a word char
        ] {
            assert_eq!(p.first_forbidden_word(ok), None, "should NOT trip: {ok:?}");
        }

        // Genuine whole-word brand/footer mentions still caught.
        assert_eq!(p.first_forbidden_word("let it eyes"), Some("eyes"));
        assert_eq!(p.first_forbidden_word("(eyes)"), Some("eyes"));
        assert_eq!(p.first_forbidden_word("ship Acme Opus"), Some("Acme"));
        assert_eq!(p.first_forbidden_word("the Acme: model"), Some("Acme"));
        assert_eq!(
            p.first_forbidden_word("Add Hyphen-Joined-Tag footer"),
            Some("Hyphen-Joined-Tag")
        );
        assert_eq!(p.first_forbidden_word("uses Zeta-4 here"), Some("Zeta"));
    }

    #[test]
    fn contains_word_boundary_semantics() {
        assert!(contains_word("let it eyes", "eyes"));
        assert!(contains_word("eyes.", "eyes"));
        assert!(!contains_word("constraint", "eyes"));
        assert!(!contains_word("AcmeConfig", "Acme"));
        assert!(!contains_word("eyes_check", "eyes")); // `_` is a word char
        assert!(contains_word("bot-hq is here", "bot-hq")); // hyphen edges are boundaries
        assert!(!contains_word("anything", "")); // empty needle never matches
    }

    #[test]
    fn contains_word_is_case_insensitive() {
        // A forbidden-word check must catch ALL casings, else re-casing evades it (the
        // load-bearing real case is a git trailer whose lowercase form is honored
        // identically). "Hyphen-Joined-Tag" stands in for the real hyphenated
        // footer marker so this file doesn't itself trip the scan it tests.
        assert!(contains_word("add hyphen-joined-tag footer", "Hyphen-Joined-Tag"));
        assert!(contains_word("HYPHEN-JOINED-TAG", "Hyphen-Joined-Tag"));
        assert!(contains_word("a Hyphen-Joined-By line", "hyphen-joined-by"));
        assert!(contains_word("ship acme opus", "Acme"));
        assert!(contains_word("uses zeta-4 here", "Zeta"));
        // Word boundaries STILL apply case-insensitively — an embedded
        // identifier does not trip.
        assert!(!contains_word("fooacmeconfig", "Acme"));
        assert!(!contains_word("acme_config", "Acme")); // `_` is a word char
        assert!(!contains_word("constraint", "eyes"));
    }

    #[test]
    fn render_system_prompt_block_empty_for_default() {
        let p = Policy::default();
        assert_eq!(p.render_system_prompt_block(), "");
    }

    #[test]
    fn render_system_prompt_block_includes_forbidden_words() {
        let p = Policy {
            forbidden_in_commits: vec!["bot-hq".into()],
            ..Policy::default()
        };
        let block = p.render_system_prompt_block();
        assert!(block.contains("check_commit_message"));
        assert!(block.contains("bot-hq"));
    }

    #[test]
    fn render_system_prompt_block_includes_push_gate() {
        let p = Policy {
            push_gate: PushGateMode::Ask,
            ..Policy::default()
        };
        let block = p.render_system_prompt_block();
        assert!(block.contains("Push gate"));
        assert!(block.contains("Session Settings"));
    }

    #[test]
    fn render_system_prompt_block_force_push_blocked() {
        let p = Policy {
            force_push: ForcePushMode::Blocked,
            ..Policy::default()
        };
        let block = p.render_system_prompt_block();
        assert!(block.contains("Force-push"));
        assert!(block.contains("BLOCKED"));
    }

    /// Feedback #166: only a push that is the whole line may be run again.
    #[test]
    fn a_push_is_the_whole_line_only_when_nothing_else_is_on_it() {
        for command in [
            "git push",
            "  git push -u origin feature/x 2>&1 ",
            "git -C /srv/app push origin main",
            "cd /srv/app && git push origin main",
            "cd '/srv/my app' &&\n git push",
        ] {
            assert!(push_is_whole_line(command), "{command}");
        }
        for command in [
            "git push origin x && gh pr create --fill",
            "git push origin x; echo done",
            "git push origin x\necho done",
            "git push origin x | tail -3",
            "git push origin x &",
            "git commit -m x && git push",
            "cd /srv/app; git push",
            "cd /srv/app && git fetch && git push",
            "cd $(cat where) && git push",
            "git push origin \"$BRANCH\"",
            "git push --dry-run origin x",
            "git push -n origin x",
            "GIT_TRACE=1 git push",
            "./release.sh",
            "echo git push",
            "git stash push",
            "",
        ] {
            assert!(!push_is_whole_line(command), "{command}");
        }
    }

    /// A push that sends nothing, however it says so, is never run again: the
    /// second run would be a real one.
    #[test]
    fn a_push_is_run_again_only_with_options_that_are_known() {
        for command in [
            "git push --dry-run origin x",
            "git push origin x --dry-run",
            "git push --dry-ru origin x",
            "git push --dry origin x",
            "git push --dr origin x",
            "git push --d origin x",
            "git push -n origin x",
            "git push -nu origin x",
            "git push -un origin x",
            "git push -vqn origin x",
            "git push origin x -fn",
            "git push '--dry-run' origin x",
            "git push \"-n\" origin x",
            "git push --dry''-run origin x",
            "git push -''n origin x",
            "git push {--dry-run,origin} x",
            "git push -[n] origin x",
            "git push --no-dry-run --dry-run origin x",
            "git -C /srv/app push --dry origin x",
            "cd /srv/app && git push -un",
            // What the second run would lose or cannot know.
            "git push -o ci.skip origin x",
            "git push --push-option=ci.skip origin x",
            "git push --atomic origin x y",
            "git push --receive-pack=other origin x",
            "git push --repo=other",
            "git push --no-verify origin x",
            "git push --some-later-option origin x",
            "git push origin x*",
            "git -c push.default=current push",
            "git --git-dir=/srv/app/.git push",
        ] {
            assert!(!push_is_whole_line(command), "{command}");
        }
        for command in [
            "git push -u origin feature/dry-run",
            "git push -- origin x",
            "git push --force-with-lease=x:1111aaaa origin x",
            "git push --force-with-lease origin +x",
            "git push -q --follow-tags origin 'refs/tags/*'",
            "git push origin HEAD~1:refs/heads/x HEAD^:refs/heads/y",
            "git push origin n",
        ] {
            assert!(push_is_whole_line(command), "{command}");
        }
        // A remote's name that git would read as an option.
        let refs = [PushRef {
            local_ref: "refs/heads/x".into(),
            local_oid: "1111aaaa".into(),
            remote_ref: "refs/heads/x".into(),
            remote_oid: "0000".into(),
        }];
        assert_eq!(push_rerun_command("-n", &refs), None);
    }

    #[test]
    fn push_rerun_command_is_sha_pinned_and_refuses_what_it_cannot_rebuild() {
        let up = |l: &str, lo: &str, r: &str, ro: &str| PushRef {
            local_ref: l.into(),
            local_oid: lo.into(),
            remote_ref: r.into(),
            remote_oid: ro.into(),
        };
        let a = up("refs/heads/a", "1111aaaa", "refs/heads/a", "0000");
        let b = up("refs/heads/b", "2222bbbb", "refs/heads/b", "3333cccc");
        // Two refs: each pinned to the oid git reported, never the ref name.
        assert_eq!(
            push_rerun_command("origin", &[a.clone(), b.clone()]).as_deref(),
            Some("git push origin 1111aaaa:refs/heads/a 2222bbbb:refs/heads/b")
        );
        assert_eq!(
            push_refspecs(std::slice::from_ref(&a)),
            Some(vec!["1111aaaa:refs/heads/a".to_string()])
        );
        // Nothing to push, a delete, or a remote/ref that is not a plain token.
        assert_eq!(push_rerun_command("origin", &[]), None);
        let del = up("(delete)", "0000000000000000000000000000000000000000", "refs/heads/x", "4444");
        assert_eq!(push_rerun_command("origin", &[a.clone(), del]), None);
        assert_eq!(push_rerun_command("origin; rm -rf /", std::slice::from_ref(&a)), None);
        let bad = up("refs/heads/a", "1111aaaa", "refs/heads/a b", "0000");
        assert_eq!(push_rerun_command("origin", &[bad]), None);
        // The refspecs read back off the command round-trip.
        assert_eq!(
            push_rerun_refspecs("git push origin 1111aaaa:refs/heads/a 2222bbbb:refs/heads/b"),
            Some(vec!["1111aaaa:refs/heads/a".to_string(), "2222bbbb:refs/heads/b".to_string()])
        );
        assert_eq!(push_rerun_refspecs("gh pr create"), None);
        assert_eq!(push_rerun_refspecs("git push origin main"), None);
        assert!(is_zero_oid("0000000000000000000000000000000000000000"));
        assert!(!is_zero_oid("0000a"));
        assert!(!is_zero_oid(""));
    }
}
