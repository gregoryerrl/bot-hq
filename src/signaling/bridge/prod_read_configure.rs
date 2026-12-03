//! `prod_read_configure` — an agent proposes the values of a project's
//! `prod_read:` block, and bot-hq parks ONE approval card showing the whole
//! block and its diff against the project's `policy.yaml` (Stage B; the user's
//! card `40103b52`). Approve writes the block (see `apply_prod_read_configure`).
//!
//! Values only: no password ever passes through it. An argument named like a
//! secret, or a value shaped like one, is refused before anything parks; the
//! password file / env file is checked for existence, readability and place
//! (never inside the Context Library or a git worktree of the project, where
//! it would be committed), and the env variable for presence only — its value
//! is dropped the moment it is found.
//!
//! The card's command is inert shell (`: … <<'BOTHQ_PROD_READ'`): it carries
//! the project, the target file's absolute path, the hash of the file the
//! diff was made from, and the block. Its row is typed `prod_read_configure`
//! from its INSERT (`action_gate::typed_park`), and only that type — under the
//! user's own Approve — makes approval write anything.

use super::*;
use crate::policy::prod_read_setup::{block_lines, BlockLines};
use crate::policy::{Policy, ProdReadConfig};
use std::path::{Path, PathBuf};

/// The gate kind of a configure card.
pub(crate) const EXEC_KIND: &str = "prod_read_configure";
/// The heredoc delimiter the block rides in.
const DELIMITER: &str = "BOTHQ_PROD_READ";
/// How the card's command starts.
pub(crate) const COMMAND_HEAD: &str = ": prod_read_configure ";
/// The sentence every card carries.
const GUARD_SENTENCE: &str = "bot-hq runs each query in one read-only transaction; a dedicated read-only role is the stronger boundary and the user's choice.";

/// The arguments the tool takes; any other key is refused.
const FIELDS: &[&str] = &[
    "database", "user", "env_file", "password_var", "password_file", "host", "port", "sslmode",
    "statement_timeout_ms", "psql",
];

/// What an agent proposes (values only).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Proposal {
    pub database: Option<String>,
    pub user: Option<String>,
    pub env_file: Option<String>,
    pub password_var: Option<String>,
    pub password_file: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub sslmode: Option<String>,
    pub statement_timeout_ms: Option<u32>,
    pub psql: Option<String>,
}

/// An argument key that names a secret — refused whatever it carries.
fn secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    !matches!(k.as_str(), "password_var" | "password_file")
        && ["pass", "pwd", "secret", "token", "credential", "key"].iter().any(|w| k.contains(w))
}

/// Read the tool's arguments into a [`Proposal`], refusing a secret-named key,
/// an unknown key, a value with a line break or a control character, and a
/// value the secret scanner would redact.
pub(crate) fn parse_args(args: &serde_json::Value) -> Result<Proposal, String> {
    let Some(map) = args.as_object() else { return Err("the arguments must be an object".into()) };
    for key in map.keys() {
        if secret_key(key) {
            return Err(format!(
                "`{key}` looks like a password field — prod_read_configure never takes a password. \
                 Name where it is read from: `password_file`, or `env_file` + `password_var`"
            ));
        }
        if !FIELDS.contains(&key.as_str()) {
            return Err(format!("unknown field `{key}` — the fields are {}", FIELDS.join(", ")));
        }
    }
    let text = |key: &str| -> Result<Option<String>, String> {
        let Some(v) = map.get(key) else { return Ok(None) };
        if v.is_null() {
            return Ok(None);
        }
        let Some(s) = v.as_str() else { return Err(format!("`{key}` must be a string")) };
        if s.chars().any(|c| c.is_control()) {
            return Err(format!("`{key}` holds a line break or a control character"));
        }
        if crate::policy::secret_scan::redact_counting(s.to_string()).1 > 0 {
            return Err(format!(
                "`{key}` looks like a secret — prod_read_configure takes values only, never a password or token"
            ));
        }
        let s = s.trim();
        Ok((!s.is_empty()).then(|| s.to_string()))
    };
    let number = |key: &str, max: u64| -> Result<Option<u64>, String> {
        match map.get(key) {
            None => Ok(None),
            Some(v) if v.is_null() => Ok(None),
            Some(v) => match v.as_u64() {
                Some(n) if n >= 1 && n <= max => Ok(Some(n)),
                _ => Err(format!("`{key}` must be a whole number from 1 to {max}")),
            },
        }
    };
    Ok(Proposal {
        database: text("database")?,
        user: text("user")?,
        env_file: text("env_file")?,
        password_var: text("password_var")?,
        password_file: text("password_file")?,
        host: text("host")?,
        port: number("port", 65_535)?.map(|n| n as u16),
        sslmode: text("sslmode")?,
        statement_timeout_ms: number("statement_timeout_ms", 300_000)?.map(|n| n as u32),
        psql: text("psql")?,
    })
}

/// The block the card proposes: the current block (if any) with the given
/// fields over it. A password source given replaces the other one.
pub(crate) fn proposed_block(current: Option<&ProdReadConfig>, p: &Proposal) -> Result<ProdReadConfig, String> {
    let env_source = p.env_file.is_some() || p.password_var.is_some();
    if env_source && p.password_file.is_some() {
        return Err("give ONE password source: `password_file`, or `env_file` + `password_var`".into());
    }
    let mut cfg = current.cloned().unwrap_or_default();
    cfg.engine = "postgres".into();
    if let Some(v) = &p.host {
        cfg.host = v.clone();
    }
    if let Some(v) = p.port {
        cfg.port = Some(v);
    }
    if let Some(v) = &p.database {
        cfg.database = v.clone();
    }
    if let Some(v) = &p.user {
        cfg.user = v.clone();
    }
    if let Some(v) = &p.sslmode {
        cfg.sslmode = Some(v.clone());
    }
    if let Some(v) = p.statement_timeout_ms {
        cfg.statement_timeout_ms = Some(v);
    }
    if let Some(v) = &p.psql {
        cfg.psql = Some(v.clone());
    }
    if env_source {
        cfg.password_file = None;
        if let Some(v) = &p.env_file {
            cfg.env_file = Some(v.clone());
        }
        if let Some(v) = &p.password_var {
            cfg.password_var = Some(v.clone());
        }
    } else if let Some(v) = &p.password_file {
        cfg.password_file = Some(v.clone());
        cfg.env_file = None;
        cfg.password_var = None;
    }
    let left = cfg.placeholders();
    if !left.is_empty() {
        return Err(format!(
            "the block would still hold placeholders for {} — give those values",
            left.join(", ")
        ));
    }
    for (name, value) in [("host", &cfg.host), ("database", &cfg.database), ("user", &cfg.user)] {
        if value.trim().is_empty() {
            return Err(format!("the block needs a `{name}` (none given, and the current block has none)"));
        }
    }
    match (&cfg.password_file, &cfg.env_file, &cfg.password_var) {
        (Some(_), None, None) | (None, Some(_), Some(_)) => {}
        (None, Some(_), None) => return Err("`env_file` needs `password_var`".into()),
        (None, None, Some(_)) => return Err("`password_var` needs `env_file`".into()),
        _ => return Err("the block needs a password source: `password_file`, or `env_file` + `password_var`".into()),
    }
    Ok(cfg)
}

/// A YAML scalar for one value, as serde_yaml writes it (quoted when needed).
fn scalar<T: serde::Serialize>(v: &T) -> String {
    serde_yaml::to_string(v).unwrap_or_default().trim_end().to_string()
}

/// The block as it is written into `policy.yaml`: `prod_read:` and one
/// indented line per set field, in a fixed order.
pub(crate) fn render_block(cfg: &ProdReadConfig) -> String {
    let mut out = String::from("prod_read:\n");
    let mut line = |key: &str, value: String| out.push_str(&format!("  {key}: {value}\n"));
    line("engine", scalar(&cfg.engine));
    line("host", scalar(&cfg.host));
    if let Some(port) = cfg.port {
        line("port", port.to_string());
    }
    line("database", scalar(&cfg.database));
    line("user", scalar(&cfg.user));
    if let Some(v) = &cfg.sslmode {
        line("sslmode", scalar(v));
    }
    if let Some(v) = &cfg.env_file {
        line("env_file", scalar(v));
    }
    if let Some(v) = &cfg.password_var {
        line("password_var", scalar(v));
    }
    if let Some(v) = &cfg.password_file {
        line("password_file", scalar(v));
    }
    if let Some(v) = cfg.statement_timeout_ms {
        line("statement_timeout_ms", v.to_string());
    }
    if let Some(v) = &cfg.psql {
        line("psql", scalar(v));
    }
    out
}

/// The block a rendered text parses to (the round trip every card is checked by).
pub(crate) fn parse_block(text: &str) -> Option<ProdReadConfig> {
    serde_yaml::from_str::<Policy>(text).ok()?.prod_read
}

/// The hash a card binds its diff to: the target file's bytes, or `absent`.
pub(crate) fn baseline_of(text: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    match text {
        Some(t) => format!("sha256:{:x}", Sha256::digest(t.as_bytes())),
        None => "absent".to_string(),
    }
}

/// What a configure card's command carries.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Parked {
    pub project: String,
    pub path: PathBuf,
    pub baseline: String,
    pub block: String,
}

/// The card's command: inert shell carrying what Approve writes.
pub(crate) fn build_command(project: &str, path: &Path, baseline: &str, block: &str) -> String {
    let q = super::readback::sh_quote;
    format!(
        "{COMMAND_HEAD}{} {} {} <<'{DELIMITER}'\n{}{DELIMITER}",
        q(project),
        q(&path.display().to_string()),
        q(baseline),
        block
    )
}

/// Read a configure command back. `None` for anything [`build_command`] did
/// not write.
pub(crate) fn parse_command(command: &str) -> Option<Parked> {
    let rest = command.strip_prefix(COMMAND_HEAD)?;
    let (head, body) = rest.split_once('\n')?;
    let head = head.strip_suffix(&format!(" <<'{DELIMITER}'"))?;
    let words = shell_words(head)?;
    let [project, path, baseline] = <[String; 3]>::try_from(words).ok()?;
    let block = body.strip_suffix(DELIMITER)?.to_string();
    (block.ends_with('\n') && !block.lines().any(|l| l == DELIMITER)).then_some(())?;
    Some(Parked { project, path: PathBuf::from(path), baseline, block })
}

/// Split the single-quoted words `sh_quote` writes (`'a'\''b'` included).
fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.peek() == Some(&' ') {
            chars.next();
        }
        if chars.peek().is_none() {
            return Some(words);
        }
        let mut word = String::new();
        loop {
            match chars.peek() {
                None | Some(' ') => break,
                Some('\'') => {
                    chars.next();
                    loop {
                        match chars.next()? {
                            '\'' => break,
                            c => word.push(c),
                        }
                    }
                }
                Some('\\') => {
                    chars.next();
                    word.push(chars.next()?);
                }
                Some(_) => word.push(chars.next()?),
            }
        }
        words.push(word);
    }
}

/// Where a secret file may live: an absolute, existing, readable regular file
/// outside the Context Library and outside every git worktree of the project
/// (it would be committed there). Returns the canonical path.
pub(crate) fn check_secret_file(field: &str, file: &str, forbidden_roots: &[PathBuf]) -> Result<PathBuf, String> {
    let path = Path::new(file);
    if !path.is_absolute() {
        return Err(format!("`{field}` must be an absolute path (got `{file}`)"));
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("`{field}` `{file}`: {e}"))?;
    if !meta.is_file() {
        return Err(format!("`{field}` `{file}` is not a regular file"));
    }
    std::fs::File::open(path).map_err(|e| format!("`{field}` `{file}` cannot be read: {e}"))?;
    let real = path.canonicalize().map_err(|e| format!("`{field}` `{file}`: {e}"))?;
    for root in forbidden_roots {
        if let Ok(root_real) = root.canonicalize() {
            if real.starts_with(&root_real) {
                return Err(format!(
                    "`{field}` `{file}` lies inside `{}` — a secret must not live where it is \
                     versioned or committed; keep it outside the Context Library and the project's checkouts",
                    root_real.display()
                ));
            }
        }
    }
    Ok(real)
}

/// The password source is there: `password_file`'s first line is not empty,
/// or `password_var` is set in `env_file` (parsed as `prod_read` parses it).
/// The value is dropped at once; nothing of it is returned.
pub(crate) fn check_password_present(cfg: &ProdReadConfig) -> Result<(), String> {
    if let Some(file) = &cfg.password_file {
        let text = std::fs::read_to_string(file).map_err(|e| format!("reading password_file `{file}`: {e}"))?;
        let empty = text.lines().next().map(|l| l.trim_end_matches('\r').is_empty()).unwrap_or(true);
        drop(text);
        return if empty { Err(format!("password_file `{file}` has an empty first line")) } else { Ok(()) };
    }
    let (Some(file), Some(var)) = (&cfg.env_file, &cfg.password_var) else {
        return Err("no password source".into());
    };
    let text = std::fs::read_to_string(file).map_err(|e| format!("reading env_file `{file}`: {e}"))?;
    let present = super::prod_read::env_value(&text, var).is_some();
    drop(text);
    if present { Ok(()) } else { Err(format!("`{var}` is not set in env_file `{file}`")) }
}

/// The git worktrees of `repo` (the checkout itself included), from
/// `git worktree list --porcelain`; an unreadable repo contributes itself.
pub(crate) fn worktrees_of(repo: &Path) -> Vec<PathBuf> {
    let mut out = vec![repo.to_path_buf()];
    if let Ok(o) = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "list", "--porcelain"])
        .output()
    {
        if o.status.success() {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if let Some(p) = line.strip_prefix("worktree ") {
                    out.push(PathBuf::from(p));
                }
            }
        }
    }
    out
}

/// The `-`/`+` lines between the block the file holds and the proposal.
fn diff(old: Option<&str>, new: &str) -> String {
    let mut out = String::new();
    match old {
        Some(old) => {
            for l in old.lines() {
                out.push_str(&format!("- {l}\n"));
            }
        }
        None => out.push_str("(no prod_read block yet — the block is appended)\n"),
    }
    for l in new.lines() {
        out.push_str(&format!("+ {l}\n"));
    }
    out
}

/// Everything a configure card needs, read from the project's files now.
pub(crate) struct Prepared {
    pub path: PathBuf,
    pub text: Option<String>,
    pub old_lines: Option<(usize, usize)>,
    pub cfg: ProdReadConfig,
    pub block: String,
}

/// Read the target file, build and check the proposed block. Shared by the
/// park and (re-run against the parked values) by the approval.
pub(crate) fn prepare(path: &Path, proposal: &Proposal, forbidden_roots: &[PathBuf]) -> Result<Prepared, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("reading `{}`: {e}", path.display())),
    };
    let current_policy: Policy = match &text {
        Some(t) => serde_yaml::from_str(t).map_err(|e| format!("`{}` does not parse as a policy: {e}", path.display()))?,
        None => Policy::default(),
    };
    let old_lines = match text.as_deref().map(block_lines) {
        Some(BlockLines::Unrecognized) => {
            return Err(format!(
                "the `prod_read` key in `{}` is written in a shape bot-hq does not rewrite (quoted, inline, \
                 flow or repeated) — the user puts it as a plain `prod_read:` block first",
                path.display()
            ))
        }
        Some(BlockLines::Found { start, end }) => Some((start, end)),
        _ => None,
    };
    if old_lines.is_none() && current_policy.prod_read.is_some() {
        return Err(format!("`{}` holds a `prod_read` this scan cannot place — nothing is proposed", path.display()));
    }
    let cfg = proposed_block(current_policy.prod_read.as_ref(), proposal)?;
    for (field, file) in [("password_file", &cfg.password_file), ("env_file", &cfg.env_file)] {
        if let Some(file) = file {
            check_secret_file(field, file, forbidden_roots)?;
        }
    }
    check_password_present(&cfg)?;
    let block = render_block(&cfg);
    if parse_block(&block).as_ref() != Some(&cfg) {
        return Err("the rendered block does not read back as the proposal".into());
    }
    if block.lines().any(|l| l == DELIMITER) || crate::policy::secret_scan::redact_counting(block.clone()).1 > 0 {
        return Err("the rendered block holds text bot-hq would not write".into());
    }
    Ok(Prepared { path: path.to_path_buf(), text, old_lines, cfg, block })
}

impl Prepared {
    /// The approval card's own text.
    pub(crate) fn card(&self, project: &str) -> String {
        let old_block = match (self.text.as_deref(), self.old_lines) {
            (Some(text), Some((start, end))) => Some(
                text.lines().skip(start - 1).take(end + 1 - start).collect::<Vec<_>>().join("\n"),
            ),
            _ => None,
        };
        let place = match self.old_lines {
            Some((start, end)) => format!("replaces lines {start}–{end} of"),
            None if self.text.is_some() => "is appended to".to_string(),
            None => "creates".to_string(),
        };
        format!(
            "Set up prod_read for project {project} (prod_read_configure) — a LOCAL policy write: on Approve \
             bot-hq writes this block into `{}` (it {place} that file) and the project's open sessions that use \
             the old block read the new one. Nothing connects to the database.\n```yaml\n{}```\nDiff:\n```diff\n{}```\n{GUARD_SENTENCE}",
            self.path.display(),
            self.block,
            diff(old_block.as_deref(), &self.block),
        )
    }
}

impl SignalingBridge {
    /// The roots a secret file must lie outside: the library, the project's
    /// CL folder, and every git worktree of the project's checkout and of the
    /// session's repository.
    pub(crate) async fn secret_forbidden_roots(&self, session_id: &str, project: &str) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if let Some(lib) = self.cl_library_root() {
            roots.push(lib);
        }
        if let Some(root) = self.cl_project_root(project).await {
            roots.push(root);
        }
        let storage = self.storage.lock().await.clone();
        if let Some(storage) = storage {
            let mut repos: Vec<String> = Vec::new();
            if let Ok(Some(p)) = storage.get_project(project).await {
                repos.extend(p.working_repo_path);
            }
            if let Ok(Some(s)) = storage.get_session(session_id).await {
                repos.extend(s.working_repo_path);
                repos.extend(s.base_repo_path);
            }
            for repo in repos {
                let repo = PathBuf::from(repo);
                let found = tokio::task::spawn_blocking(move || worktrees_of(&repo)).await.unwrap_or_default();
                roots.extend(found);
            }
        }
        roots
    }

    /// The `prod_read_configure` tool: check the proposal, then park one card
    /// — reviewed first from the executor, straight to the user from the
    /// reviewer, as `prod_read` — typed `prod_read_configure` from its INSERT.
    pub async fn prod_read_configure(&self, session_id: String, agent: String, proposal: Proposal) -> Result<String> {
        let Some(data_dir) = self.data_dir.clone() else {
            anyhow::bail!("prod_read_configure needs bot-hq's data directory");
        };
        let Some(project) = self.project_for_session(&session_id).await else {
            anyhow::bail!(
                "this session has no project, and prod_read_configure writes a project's policy.yaml — \
                 the user edits the general policy by hand"
            );
        };
        let root = self.cl_project_root(&project).await;
        let path = crate::policy::prod_read_setup::project_policy_path(&data_dir, &project, root.as_deref());
        let roots = self.secret_forbidden_roots(&session_id, &project).await;
        let prepared = {
            let path = path.clone();
            tokio::task::spawn_blocking(move || prepare(&path, &proposal, &roots))
                .await
                .map_err(|e| anyhow::anyhow!("prod_read_configure: {e}"))?
                .map_err(|why| anyhow::anyhow!("prod_read_configure refused: {why}"))?
        };
        let command = build_command(&project, &prepared.path, &baseline_of(prepared.text.as_deref()), &prepared.block);
        let card = prepared.card(&project);
        let reviewer = self.session_reviewers(&session_id).iter().any(|slug| slug == &agent);
        let outcome = super::action_gate::typed_park(
            EXEC_KIND,
            self.park_gated_command_as(
                &session_id,
                &agent,
                &command,
                None,
                reviewer,
                Some(&card),
                None,
                super::action_gate::ReviewIntent::Routine,
            ),
        )
        .await?;
        Ok(super::action_gate::park_outcome_text(&outcome, &command))
    }
}

/// `text` with lines `start..=end` (1-based) replaced by `block`, or the
/// block appended after a blank line when there is none; a missing file is
/// the block alone. Every other byte is kept.
pub(crate) fn splice(text: Option<&str>, lines: Option<(usize, usize)>, block: &str) -> String {
    let Some(text) = text else { return block.to_string() };
    match lines {
        Some((start, end)) => {
            let mut out = String::new();
            for (i, line) in text.split_inclusive('\n').enumerate() {
                let n = i + 1;
                if n == start {
                    out.push_str(block);
                } else if n < start || n > end {
                    out.push_str(line);
                }
            }
            if start > text.split_inclusive('\n').count() {
                out.push_str(block);
            }
            out
        }
        None => {
            let body = text.trim_end_matches('\n');
            if body.is_empty() {
                block.to_string()
            } else {
                format!("{body}\n\n{block}")
            }
        }
    }
}

/// The policy with its `prod_read` set aside, for the "nothing else changed"
/// comparison of a splice.
fn without_prod_read(p: &Policy) -> serde_json::Value {
    let mut p = p.clone();
    p.prod_read = None;
    serde_json::to_value(p).unwrap_or_default()
}

/// What an approved configure card did to the project's open sessions.
#[derive(Debug, Default)]
struct Refreshed {
    updated: Vec<String>,
    differing: Vec<String>,
    failed: Vec<String>,
}

impl SignalingBridge {
    /// Run an APPROVED `prod_read_configure` card: re-check everything against
    /// what the card showed, splice the block into the project's policy.yaml
    /// through the library's guarded write, and refresh the open sessions of
    /// the project whose snapshot still holds the previous effective block.
    /// `Err((refusal, short))` = nothing written.
    pub(crate) async fn apply_prod_read_configure(
        &self,
        session_id: &str,
        agent: &str,
        command: &str,
    ) -> std::result::Result<String, (String, String)> {
        let refuse = |why: String| (format!("NOT RUN: {why} Nothing was written; re-issue prod_read_configure."), why);
        let Some(parked) = parse_command(command) else {
            return Err(refuse("the card's command is not one prod_read_configure wrote.".into()));
        };
        let (Some(data_dir), Some(bridge)) = (self.data_dir.clone(), self.me.upgrade()) else {
            return Err(refuse("bot-hq's data directory is not available.".into()));
        };
        if self.project_for_session(session_id).await.as_deref() != Some(parked.project.as_str()) {
            return Err(refuse(format!("this session's project is no longer `{}`.", parked.project)));
        }
        let root = self.cl_project_root(&parked.project).await;
        let path = crate::policy::prod_read_setup::project_policy_path(&data_dir, &parked.project, root.as_deref());
        if path != parked.path {
            return Err(refuse(format!(
                "the project's policy file is now `{}`, not the `{}` the card named.",
                path.display(),
                parked.path.display()
            )));
        }
        let Some(cfg) = parse_block(&parked.block) else {
            return Err(refuse("the card's block does not parse.".into()));
        };
        let roots = self.secret_forbidden_roots(session_id, &parked.project).await;
        let _policy_write = crate::policy::POLICY_WRITE_LOCK.lock().await;
        // The file as the card's diff saw it, else nothing.
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(refuse(format!("`{}` cannot be read: {e}.", path.display()))),
        };
        if baseline_of(text.as_deref()) != parked.baseline {
            return Err(refuse(format!(
                "`{}` changed since the card was parked, so its diff is no longer what would be written.",
                path.display()
            )));
        }
        let proposal = Proposal {
            database: Some(cfg.database.clone()),
            user: Some(cfg.user.clone()),
            env_file: cfg.env_file.clone(),
            password_var: cfg.password_var.clone(),
            password_file: cfg.password_file.clone(),
            host: Some(cfg.host.clone()),
            port: cfg.port,
            sslmode: cfg.sslmode.clone(),
            statement_timeout_ms: cfg.statement_timeout_ms,
            psql: cfg.psql.clone(),
        };
        let prepared = match prepare(&path, &proposal, &roots) {
            Ok(p) => p,
            Err(why) => return Err(refuse(format!("{why}."))),
        };
        if prepared.block != parked.block || prepared.cfg != cfg {
            return Err(refuse("the block bot-hq would write now differs from the card's.".into()));
        }
        let old_policy: Policy = match &text {
            Some(t) => serde_yaml::from_str(t).unwrap_or_default(),
            None => Policy::default(),
        };
        let new_text = splice(text.as_deref(), prepared.old_lines, &prepared.block);
        let BlockLines::Found { start: new_start, end: new_end } = block_lines(&new_text) else {
            return Err(refuse("the spliced file's block cannot be placed.".into()));
        };
        let Ok(new_policy) = serde_yaml::from_str::<Policy>(&new_text) else {
            return Err(refuse("the spliced file does not parse.".into()));
        };
        if new_policy.prod_read.as_ref() != Some(&cfg) || without_prod_read(&new_policy) != without_prod_read(&old_policy) {
            return Err(refuse("the splice would change more than the prod_read block.".into()));
        }
        if crate::policy::secret_scan::redact_counting(new_text.clone()).1 > 0 {
            return Err(refuse(format!(
                "`{}` holds text the library's write would redact, so writing it would change more than the block.",
                path.display()
            )));
        }
        let old_effective =
            crate::policy::Policy::resolve_at_root(&data_dir, Some(&parked.project), root.as_deref(), None)
                .ok()
                .and_then(|p| p.prod_read);
        let written = bridge
            .cl_write_file_if_unchanged(
                session_id.to_string(),
                agent.to_string(),
                parked.project.clone(),
                "policy.yaml".to_string(),
                new_text,
                text.clone(),
                false,
            )
            .await;
        let mut out = String::new();
        let lines = match prepared.old_lines {
            Some((a, b)) => format!("lines {a}–{b} replaced; the block is now lines {new_start}–{new_end}"),
            None => format!("the block was added as lines {new_start}–{new_end}"),
        };
        out.push_str(&format!("`{}`: {lines}.\n", path.display()));
        match written {
            Ok(reply) => out.push_str(&format!("prod_read configured for project {}: {reply}\n", parked.project)),
            Err(e) if e.to_string().contains(SignalingBridge::CL_WRITTEN_NOT_INDEXED) => out.push_str(&format!(
                "prod_read configured for project {}: the file was WRITTEN; only its index rescan failed ({e:#}).\n",
                parked.project
            )),
            Err(e) => return Err(refuse(format!("the library's write refused: {e:#}."))),
        }
        if let Err(e) = crate::policy::audit::record_policy_write(&data_dir, &path) {
            out.push_str(&format!("Note: the policy audit could not record this write ({e:#}); the next audit logs it as a change.\n"));
        }
        let new_effective =
            crate::policy::Policy::resolve_at_root(&data_dir, Some(&parked.project), root.as_deref(), None)
                .ok()
                .and_then(|p| p.prod_read);
        let refreshed = self.refresh_session_blocks(&data_dir, &parked.project, &old_effective, &new_effective).await;
        out.push_str(&format!(
            "Open sessions of the project now reading the new block: {}.",
            if refreshed.updated.is_empty() { "none".to_string() } else { refreshed.updated.join(", ") }
        ));
        if !refreshed.differing.is_empty() {
            out.push_str(&format!(
                " Left as they were (their own block differs from the old one): {}.",
                refreshed.differing.join(", ")
            ));
        }
        if !refreshed.failed.is_empty() {
            out.push_str(&format!(" Could not be updated (they keep the old block): {}.", refreshed.failed.join("; ")));
        }
        Ok(out)
    }

    /// Every open session of `project` whose snapshot's block is `old`
    /// (the previous effective block) gets `new`; one whose block differs —
    /// a per-session edit, or an older blueprint — is left and named.
    async fn refresh_session_blocks(
        &self,
        data_dir: &Path,
        project: &str,
        old: &Option<ProdReadConfig>,
        new: &Option<ProdReadConfig>,
    ) -> Refreshed {
        let mut done = Refreshed::default();
        let Some(storage) = self.storage.lock().await.clone() else { return done };
        let dir = data_dir.join(".local").join("session-policies");
        let Ok(entries) = std::fs::read_dir(&dir) else { return done };
        let mut ids: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".yaml")).map(str::to_string))
            .collect();
        ids.sort();
        for sid in ids {
            let Ok(Some(session)) = storage.get_session(&sid).await else { continue };
            if session.closed_at.is_some() {
                continue;
            }
            let (session_project, _) = crate::core::session::resolve_session_project(
                &storage,
                session.base_repo_path.as_deref(),
                session.working_repo_path.as_deref().map(Path::new),
            )
            .await;
            if session_project.as_deref() != Some(project) {
                continue;
            }
            match crate::policy::session_policy::read_session_policy(data_dir, &sid) {
                Ok(Some(mut sp)) => {
                    if &sp.policy.prod_read != old {
                        if &sp.policy.prod_read != new {
                            done.differing.push(sid);
                        }
                        continue;
                    }
                    sp.policy.prod_read = new.clone();
                    match crate::policy::session_policy::write_session_policy(data_dir, &sid, &sp) {
                        Ok(()) => done.updated.push(sid),
                        Err(e) => done.failed.push(format!("{sid} ({e:#})")),
                    }
                }
                Ok(None) => {}
                Err(e) => done.failed.push(format!("{sid} (unreadable: {e:#})")),
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn passwords_and_unknown_fields_are_refused_before_anything_else() {
        for (args, why) in [
            (json!({"database": "d", "password": "x"}), "never takes a password"),
            (json!({"database": "d", "PGPASSWORD": "x"}), "never takes a password"),
            (json!({"database": "d", "db_secret": "x"}), "never takes a password"),
            (json!({"database": "d", "api_token": "x"}), "never takes a password"),
            (json!({"database": "d", "colour": "x"}), "unknown field"),
            (json!({"database": "d\nprod_read: x"}), "line break"),
            (json!({"user": format!("ghp_{}", "a".repeat(36))}), "looks like a secret"),
            (json!({"port": 0}), "whole number"),
            (json!({"port": "5432"}), "whole number"),
        ] {
            let err = parse_args(&args).unwrap_err();
            assert!(err.contains(why), "{args}: {err}");
        }
        let ok = parse_args(&json!({"database": " main ", "user": "app", "password_file": "/x", "port": 5433})).unwrap();
        assert_eq!(ok.database.as_deref(), Some("main"));
        assert_eq!(ok.port, Some(5433));
    }

    fn drafted() -> ProdReadConfig {
        parse_block(
            "prod_read:\n  engine: postgres\n  host: db.example\n  database: <database>\n  user: <database login>\n  env_file: <env file>\n  password_var: DB_PASSWORD\n",
        )
        .unwrap()
    }

    #[test]
    fn the_proposal_fills_the_current_block_and_one_password_source_wins() {
        let p = Proposal {
            database: Some("main".into()),
            user: Some("app".into()),
            password_file: Some("/run/pw".into()),
            ..Proposal::default()
        };
        let cfg = proposed_block(Some(&drafted()), &p).unwrap();
        assert_eq!((cfg.host.as_str(), cfg.database.as_str(), cfg.user.as_str()), ("db.example", "main", "app"));
        assert_eq!((cfg.password_file.as_deref(), cfg.env_file.as_deref(), cfg.password_var.as_deref()), (Some("/run/pw"), None, None));
        // A placeholder left over is refused, and so is a missing host.
        let partial = Proposal { database: Some("main".into()), ..Proposal::default() };
        assert!(proposed_block(Some(&drafted()), &partial).unwrap_err().contains("placeholders for user, env_file"));
        let no_host = Proposal { database: Some("d".into()), user: Some("u".into()), password_file: Some("/p".into()), ..Proposal::default() };
        assert!(proposed_block(None, &no_host).unwrap_err().contains("`host`"));
        let both = Proposal { env_file: Some("/e".into()), password_file: Some("/p".into()), ..Proposal::default() };
        assert!(proposed_block(None, &both).unwrap_err().contains("ONE password source"));
    }

    #[test]
    fn the_rendered_block_reads_back_and_the_command_round_trips() {
        let cfg = ProdReadConfig {
            engine: "postgres".into(),
            host: "db.example".into(),
            port: Some(5433),
            database: "main".into(),
            user: "it's me: #1".into(),
            sslmode: Some("require".into()),
            password_file: Some("/run/my pw".into()),
            ..ProdReadConfig::default()
        };
        let block = render_block(&cfg);
        assert_eq!(parse_block(&block), Some(cfg.clone()), "{block}");
        let path = PathBuf::from("/data/library/projects/o'brien/policy.yaml");
        let command = build_command("o'brien", &path, "sha256:abc", &block);
        assert!(command.starts_with(": prod_read_configure 'o'\\''brien' "), "{command}");
        let parked = parse_command(&command).unwrap();
        assert_eq!(parked, Parked { project: "o'brien".into(), path, baseline: "sha256:abc".into(), block });
        assert_eq!(parse_command("echo hi"), None);
        assert_eq!(parse_command(&command.replace("BOTHQ_PROD_READ", "OTHER")), None);
    }

    #[test]
    fn a_secret_file_must_exist_be_readable_and_live_outside_versioned_trees() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library");
        std::fs::create_dir_all(&library).unwrap();
        let inside = library.join("pw");
        std::fs::write(&inside, "x\n").unwrap();
        let outside = dir.path().join("secrets/pw");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&outside, "x\n").unwrap();
        let roots = vec![library.clone()];
        assert!(check_secret_file("password_file", "relative/pw", &roots).unwrap_err().contains("absolute"));
        assert!(check_secret_file("password_file", &dir.path().join("nope").display().to_string(), &roots).is_err());
        assert!(check_secret_file("password_file", &dir.path().display().to_string(), &roots).unwrap_err().contains("not a regular file"));
        assert!(check_secret_file("password_file", &inside.display().to_string(), &roots).unwrap_err().contains("inside"));
        assert!(check_secret_file("password_file", &outside.display().to_string(), &roots).is_ok());
        // A git worktree of the project's checkout counts.
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
        git(&["init", "-q"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "i"]);
        let wt = dir.path().join("wt");
        git(&["worktree", "add", "-q", &wt.display().to_string()]);
        let in_wt = wt.join(".env");
        std::fs::write(&in_wt, "DB_PASSWORD=x\n").unwrap();
        let roots = worktrees_of(&repo);
        assert!(check_secret_file("env_file", &in_wt.display().to_string(), &roots).unwrap_err().contains("inside"));
    }

    #[test]
    fn the_password_is_checked_for_presence_only() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join("env");
        std::fs::write(&env, "export DB_PASSWORD='s3cret'\nOTHER=1\n").unwrap();
        let with = |var: &str| ProdReadConfig {
            env_file: Some(env.display().to_string()),
            password_var: Some(var.into()),
            ..ProdReadConfig::default()
        };
        assert_eq!(check_password_present(&with("DB_PASSWORD")), Ok(()));
        let err = check_password_present(&with("MISSING")).unwrap_err();
        assert!(err.contains("not set") && !err.contains("s3cret"), "{err}");
        let empty = dir.path().join("empty");
        std::fs::write(&empty, "\nx\n").unwrap();
        let cfg = ProdReadConfig { password_file: Some(empty.display().to_string()), ..ProdReadConfig::default() };
        assert!(check_password_present(&cfg).unwrap_err().contains("empty first line"));
    }

    #[test]
    fn the_card_shows_the_block_its_diff_and_the_guard_sentence() {
        let dir = tempfile::tempdir().unwrap();
        let pw = dir.path().join("pw");
        std::fs::write(&pw, "s3cret\n").unwrap();
        let path = dir.path().join("policy.yaml");
        std::fs::write(&path, "push_gate: ask\nprod_read:\n  engine: postgres\n  host: db.example\n  database: <database>\n  user: <database login>\n  env_file: <env file>\n  password_var: DB_PASSWORD\n# end\n").unwrap();
        let p = Proposal {
            database: Some("main".into()),
            user: Some("app".into()),
            password_file: Some(pw.display().to_string()),
            ..Proposal::default()
        };
        let prepared = prepare(&path, &p, &[]).unwrap();
        assert_eq!(prepared.old_lines, Some((2, 8)));
        let card = prepared.card("demo");
        assert!(card.contains("a LOCAL policy write"), "{card}");
        assert!(card.contains("replaces lines 2–8 of"), "{card}");
        assert!(card.contains("-   database: <database>\n") && card.contains("+   database: main\n"), "{card}");
        assert!(card.contains(GUARD_SENTENCE));
        assert!(!card.contains("s3cret"));
        // A quoted key is not rewritten.
        std::fs::write(&path, "\"prod_read\":\n  host: h\n").unwrap();
        assert!(prepare(&path, &p, &[]).err().unwrap().contains("does not rewrite"));
    }
}
