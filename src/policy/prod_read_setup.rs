//! Where a `prod_read:` block lives and whether it is ready — the setup
//! surface of `prod_read` (Stage B; the refusal of 2026-12-03 that named
//! neither the file nor who fills it).
//!
//! A drafted block ships `<…>` placeholders ([`super::is_placeholder`]). The
//! session's effective block is its policy snapshot's; this module finds the
//! file that block came from — the project's `policy.yaml`, else the general
//! policy, else the session's own snapshot — and the lines it spans, so the
//! spawn notice, the policy editor's marker and the `prod_read` refusal can
//! name an absolute path and a line range instead of "its policy.yaml".

use super::{Policy, ProdReadConfig};
use std::path::{Path, PathBuf};

/// Where the top-level `prod_read:` key sits in a policy file's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockLines {
    /// No `prod_read` key at all.
    Absent,
    /// A block-style `prod_read:` key: its first and last line, 1-based and
    /// inclusive. Trailing blank and comment lines are not part of it.
    Found { start: usize, end: usize },
    /// A `prod_read` key this scan does not splice: quoted, inline or flow
    /// (`prod_read: {…}`), or written twice. Readers may still parse it; a
    /// writer must refuse rather than append a second key.
    Unrecognized,
}

/// Find the `prod_read:` block in `text` (a policy file's body).
pub fn block_lines(text: &str) -> BlockLines {
    let lines: Vec<&str> = text.lines().collect();
    let mut found: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let at_column_zero = !line.starts_with([' ', '\t']);
        if at_column_zero {
            let quoted = ["\"prod_read\"", "'prod_read'"].iter().any(|q| line.starts_with(q));
            if quoted || line.starts_with("? prod_read") || line.starts_with("{") && line.contains("prod_read") {
                return BlockLines::Unrecognized;
            }
            if let Some(rest) = line.strip_prefix("prod_read") {
                let rest = rest.trim_start();
                if let Some(after) = rest.strip_prefix(':') {
                    let after = after.trim();
                    if found.is_some() || !(after.is_empty() || after.starts_with('#')) {
                        return BlockLines::Unrecognized;
                    }
                    let mut end = i;
                    let mut j = i + 1;
                    while j < lines.len() {
                        let next = lines[j];
                        let blank_or_comment = next.trim().is_empty() || next.trim_start().starts_with('#');
                        if next.starts_with([' ', '\t']) && !blank_or_comment {
                            end = j;
                        } else if !blank_or_comment {
                            break;
                        }
                        j += 1;
                    }
                    found = Some((i + 1, end + 1));
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
    match found {
        Some((start, end)) => BlockLines::Found { start, end },
        None => BlockLines::Absent,
    }
}

/// Where a session's effective `prod_read` block comes from — which decides
/// what fixes it (EYES `902292cb`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The project's `policy.yaml`: `prod_read_configure` writes it, and the
    /// sessions on its old block move to the new one.
    Project,
    /// The general policy, which a project without a block inherits. A
    /// project block proposed with `prod_read_configure` replaces it whole.
    General,
    /// This session's own snapshot, which differs from the blueprint (edited
    /// for this session, or taken before the blueprint changed). Nothing the
    /// project's card writes changes it.
    Session,
}

/// A `prod_read` block that still holds placeholders, and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotReady {
    /// Absolute path of the file the session's block comes from.
    pub path: PathBuf,
    /// The block's lines in that file, when the scan found them.
    pub lines: Option<(usize, usize)>,
    /// The fields still shaped `<…>`.
    pub fields: Vec<&'static str>,
    /// Which file that is.
    pub source: Source,
}

/// Who fills a block — said by the spawn notice, the `prod_read` refusal and
/// the editor's marker alike.
pub const WHO_FILLS: &str = "the user — the person at this Mac, not a teammate —";

/// What a session that keeps its own policy is told to do: its snapshot is
/// its own, so only an edit of that file or a new session changes it.
fn session_own_next() -> String {
    format!(
        "{} edits the `prod_read:` block of that file by hand, or starts a new session, which takes the \
         project's policy; `prod_read_configure` would not change this session",
        capitalized(WHO_FILLS)
    )
}

impl NotReady {
    /// "`/abs/policy.yaml` (lines 12–19)" — where the block is.
    pub fn location(&self) -> String {
        match self.lines {
            Some((start, end)) if start == end => format!("`{}` (line {start})", self.path.display()),
            Some((start, end)) => format!("`{}` (lines {start}–{end})", self.path.display()),
            None => format!("`{}`", self.path.display()),
        }
    }

    /// The fields, comma-separated.
    pub fn field_list(&self) -> String {
        self.fields.join(", ")
    }

    /// The system notice a session gets once, at spawn. `prod_read_configure`
    /// writes a project's `policy.yaml`, so a session with no project (its
    /// block is the general policy's or its own) is told only who fills it.
    pub fn spawn_notice(&self, project: Option<&str>) -> String {
        let fill = "still holds placeholders for";
        match (project, self.source) {
            (Some(project), Source::Project) => format!(
                "⚠ `prod_read` is not ready for project {project}: {} {fill} {}. The user — the person \
                 at this Mac — fills them (a hand edit reaches sessions started after it), or an agent \
                 proposes the values with `prod_read_configure` (one approval card, which also moves this \
                 session to the new block).",
                self.location(),
                self.field_list()
            ),
            (Some(project), Source::General) => format!(
                "⚠ `prod_read` is not ready for project {project}: it inherits the general policy's block, and \
                 {} {fill} {}. The user — the person at this Mac — fills them there (a hand edit reaches \
                 sessions started after it), or an agent proposes a whole block for this project with \
                 `prod_read_configure` (one approval card, which also moves this session to the new block).",
                self.location(),
                self.field_list()
            ),
            _ => format!(
                "⚠ `prod_read` is not ready for this session{}: {} {fill} {}. The user — the person at this \
                 Mac — fills them (a hand edit reaches sessions started after it).",
                if project.is_none() { ", which has no project" } else { "" },
                self.location(),
                self.field_list()
            ),
        }
    }

    /// The `prod_read` refusal for this block: where, what, who, what next —
    /// a next step that changes THIS session's effective policy.
    pub fn refusal(&self, project: Option<&str>) -> String {
        let who = capitalized(WHO_FILLS);
        match (project, self.source) {
            (_, Source::Session) => format!(
                "prod_read is not ready for this session: its own policy {} still holds placeholders for {} \
                 (this session's snapshot, which differs from the project's policy). {}.",
                self.location(),
                self.field_list(),
                session_own_next()
            ),
            (Some(project), Source::General) => format!(
                "prod_read is not ready: project {project} has no block of its own and inherits the general \
                 policy's, and {} still holds placeholders for {}. {who} fills them there (a hand edit reaches \
                 sessions started after it), or propose a whole block for this project with \
                 `prod_read_configure` (one approval card, which also moves this session to the new block) — \
                 host, database, user and a password source, because a project block does not take the general \
                 one's values.",
                self.location(),
                self.field_list()
            ),
            (Some(_), _) => format!(
                "prod_read is not ready: {} still holds placeholders for {}. {who} fills them (a hand edit \
                 reaches sessions started after it), or propose the values with `prod_read_configure` (one \
                 approval card, which also moves this session to the new block).",
                self.location(),
                self.field_list()
            ),
            (None, _) => format!(
                "prod_read is not ready: {} still holds placeholders for {}. {who} fills them; a hand edit \
                 reaches sessions started after it (`prod_read_configure` writes a project's policy.yaml, and \
                 this session has no project).",
                self.location(),
                self.field_list()
            ),
        }
    }
}

/// The refusal when the session's effective policy has no block at all: the
/// file that lacks it, who adds it, and a next step that reaches THIS
/// session — its own snapshot when the project's policy has a block it lacks.
pub fn not_configured(
    data_dir: &Path,
    project: Option<&str>,
    project_root: Option<&Path>,
    session_id: Option<&str>,
) -> String {
    if source_of(data_dir, project, project_root, session_id, None) == Source::Session {
        let path = absolute(&super::session_policy::session_policy_path(data_dir, session_id.unwrap_or_default()));
        return format!(
            "prod_read is not configured for this session: its own policy `{}` (this session's snapshot) has no \
             `prod_read:` block, while the project's policy now has one. {}.",
            path.display(),
            session_own_next()
        );
    }
    match project {
        Some(p) => format!(
            "prod_read is not configured for project {p}: its policy file `{}` has no `prod_read:` block. {} \
             adds one (engine: postgres, host, port, database, user, sslmode, env_file + password_var or \
             password_file, statement_timeout_ms; a hand edit reaches sessions started after it), or propose \
             the values with `prod_read_configure` (one approval card, which also moves this session to the \
             new block).",
            absolute(&project_policy_path(data_dir, p, project_root)).display(),
            capitalized(WHO_FILLS)
        ),
        None => format!(
            "prod_read is not configured for this session, which has no project: {} adds a `prod_read:` block \
             to the general policy `{}` (a hand edit reaches sessions started after it).",
            capitalized(WHO_FILLS),
            absolute(&super::general_policy_path(data_dir)).display()
        ),
    }
}

/// Where `effective` (a session's effective block, or its absence) comes
/// from: the session's own snapshot when it has one that differs from the
/// blueprint, else the project's file when that has a block, else the
/// general policy.
pub fn source_of(
    data_dir: &Path,
    project: Option<&str>,
    project_root: Option<&Path>,
    session_id: Option<&str>,
    effective: Option<&ProdReadConfig>,
) -> Source {
    let project_block = project
        .and_then(|p| file_block(&project_policy_path(data_dir, p, project_root)))
        .and_then(|(_, b)| b);
    let blueprint = project_block
        .clone()
        .or_else(|| file_block(&super::general_policy_path(data_dir)).and_then(|(_, b)| b));
    let has_snapshot = session_id
        .is_some_and(|sid| matches!(super::session_policy::read_session_policy(data_dir, sid), Ok(Some(_))));
    if has_snapshot && effective != blueprint.as_ref() {
        Source::Session
    } else if project_block.is_some() {
        Source::Project
    } else {
        Source::General
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The project's blueprint path, as `Policy::resolve_at_root` reads it.
pub fn project_policy_path(data_dir: &Path, project: &str, project_root: Option<&Path>) -> PathBuf {
    match project_root {
        Some(root) => root.join("policy.yaml"),
        None => crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).project_dir(project).join("policy.yaml"),
    }
}

/// A file's text and its parsed `prod_read`, when it reads and parses.
fn file_block(path: &Path) -> Option<(String, Option<ProdReadConfig>)> {
    let text = std::fs::read_to_string(path).ok()?;
    let parsed: Policy = serde_yaml::from_str(&text).ok()?;
    Some((text, parsed.prod_read))
}

/// Whether `cfg` — a session's effective block — still holds placeholders,
/// and if so where it lives ([`source_of`]): the session's own snapshot when
/// it differs from the blueprint, else the project's `policy.yaml` when that
/// has a block, else the general policy. `None` when nothing is a placeholder.
pub fn not_ready(
    data_dir: &Path,
    project: Option<&str>,
    project_root: Option<&Path>,
    session_id: Option<&str>,
    cfg: &ProdReadConfig,
) -> Option<NotReady> {
    let fields = cfg.placeholders();
    if fields.is_empty() {
        return None;
    }
    let source = source_of(data_dir, project, project_root, session_id, Some(cfg));
    let path = match (source, session_id, project) {
        (Source::Session, Some(sid), _) => super::session_policy::session_policy_path(data_dir, sid),
        (Source::Project, _, Some(p)) => project_policy_path(data_dir, p, project_root),
        _ => super::general_policy_path(data_dir),
    };
    let lines = std::fs::read_to_string(&path).ok().and_then(|text| match block_lines(&text) {
        BlockLines::Found { start, end } => Some((start, end)),
        _ => None,
    });
    Some(NotReady { path: absolute(&path), lines, fields, source })
}

/// The path made absolute without resolving links (the data dir is absolute
/// in the app; a relative one in a test is joined to the working directory).
fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAFTED: &str = "# project policy\nforbidden_in_commits:\n  - Secret\n\nprod_read:\n  engine: postgres\n  host: db.example\n  # the login\n  database: <database>\n  user: <database login>\n  env_file: <absolute path of the env file>\n  password_var: DB_PASSWORD\n\n# trailing note\npush_gate: ask\n";

    #[test]
    fn the_block_is_found_with_its_lines_and_neighbours_left_out() {
        assert_eq!(block_lines(DRAFTED), BlockLines::Found { start: 5, end: 12 });
        assert_eq!(block_lines("push_gate: ask\n"), BlockLines::Absent);
        assert_eq!(block_lines("prod_read:\n  host: h\n"), BlockLines::Found { start: 1, end: 2 });
        assert_eq!(block_lines("prod_read: # filled below\n  host: h\n# end\n"), BlockLines::Found { start: 1, end: 2 });
        assert_eq!(block_lines("prod_read:\n"), BlockLines::Found { start: 1, end: 1 });
    }

    #[test]
    fn a_key_the_scan_cannot_splice_is_unrecognized() {
        for text in [
            "\"prod_read\":\n  host: h\n",
            "'prod_read':\n  host: h\n",
            "prod_read: {host: h, database: d}\n",
            "prod_read:\n  host: a\nprod_read:\n  host: b\n",
            "{prod_read: {host: h}}\n",
        ] {
            assert_eq!(block_lines(text), BlockLines::Unrecognized, "{text:?}");
        }
        // Another key that merely starts with the name is not the block.
        assert_eq!(block_lines("prod_read_note: x\n"), BlockLines::Absent);
    }

    #[test]
    fn placeholders_follow_the_one_rule() {
        let cfg = ProdReadConfig {
            engine: "postgres".into(),
            host: "db.example".into(),
            database: "<database>".into(),
            user: " <database login> ".into(),
            env_file: Some("<env file>".into()),
            password_var: Some("DB_PASSWORD".into()),
            psql: Some("<>".into()),
            ..ProdReadConfig::default()
        };
        assert_eq!(cfg.placeholders(), ["database", "user", "env_file", "psql"]);
        assert!(super::super::is_placeholder("<x>"));
        assert!(!super::super::is_placeholder("<"));
        assert!(!super::super::is_placeholder("a<b>"));
    }

    fn parsed(text: &str) -> ProdReadConfig {
        serde_yaml::from_str::<Policy>(text).unwrap().prod_read.unwrap()
    }

    #[test]
    fn not_ready_names_the_file_the_effective_block_came_from() {
        let data = tempfile::tempdir().unwrap();
        let root = data.path().join("library/projects/demo");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("policy.yaml"), DRAFTED).unwrap();
        let cfg = parsed(DRAFTED);
        let nr = not_ready(data.path(), Some("demo"), Some(&root), Some("s1"), &cfg).unwrap();
        assert_eq!(nr.path, root.join("policy.yaml"));
        assert_eq!(nr.source, Source::Project);
        assert_eq!(nr.lines, Some((5, 12)));
        assert_eq!(nr.fields, ["database", "user", "env_file"]);
        let notice = nr.spawn_notice(Some("demo"));
        let projectless = nr.spawn_notice(None);
        assert!(projectless.starts_with("⚠ `prod_read` is not ready for this session, which has no project: `"), "{projectless}");
        assert!(!projectless.contains("prod_read_configure") && !projectless.contains("(none)"), "{projectless}");
        assert!(notice.starts_with("⚠ `prod_read` is not ready for project demo: `"), "{notice}");
        assert!(notice.contains("policy.yaml` (lines 5–12) still holds placeholders for database, user, env_file."), "{notice}");
        assert!(notice.contains("the person at this Mac") && notice.contains("`prod_read_configure` (one approval card, which also moves this session to the new block)") && notice.contains("a hand edit reaches sessions started after it"));

        // The general policy's block, when the project sets none.
        std::fs::write(root.join("policy.yaml"), "push_gate: ask\n").unwrap();
        let general = super::super::general_policy_path(data.path());
        std::fs::create_dir_all(general.parent().unwrap()).unwrap();
        std::fs::write(&general, format!("push_gate: auto\n{}", &DRAFTED[DRAFTED.find("prod_read:").unwrap()..DRAFTED.find("# trailing").unwrap()])).unwrap();
        let nr = not_ready(data.path(), Some("demo"), Some(&root), Some("s1"), &cfg).unwrap();
        assert_eq!(nr.path, general);
        assert_eq!(nr.lines, Some((2, 9)));

        assert_eq!(nr.source, Source::General);

        // A session snapshot whose block differs from the blueprint is the
        // source (EYES `902292cb`); one equal to it is not.
        let mut own = cfg.clone();
        own.host = "<host>".into();
        let mut policy = Policy::default();
        policy.prod_read = Some(own.clone());
        let sp = crate::policy::SessionPolicy { policy, tool_gate: Vec::new() };
        crate::policy::session_policy::write_session_policy(data.path(), "s1", &sp).unwrap();
        let nr = not_ready(data.path(), Some("demo"), Some(&root), Some("s1"), &own).unwrap();
        assert_eq!(nr.path, super::super::session_policy::session_policy_path(data.path(), "s1"));
        assert_eq!(nr.source, Source::Session);
        assert_eq!(not_ready(data.path(), Some("demo"), Some(&root), Some("s1"), &cfg).unwrap().source, Source::General);
        assert_eq!(nr.fields, ["host", "database", "user", "env_file"]);

        // A ready block is not reported.
        let ready = ProdReadConfig { database: "d".into(), user: "u".into(), env_file: Some("/x".into()), ..cfg };
        assert_eq!(not_ready(data.path(), Some("demo"), Some(&root), Some("s1"), &ready), None);
    }
}
