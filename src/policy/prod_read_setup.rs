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

/// A `prod_read` block that still holds placeholders, and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotReady {
    /// Absolute path of the file the session's block comes from.
    pub path: PathBuf,
    /// The block's lines in that file, when the scan found them.
    pub lines: Option<(usize, usize)>,
    /// The fields still shaped `<…>`.
    pub fields: Vec<&'static str>,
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
        match project {
            Some(project) => format!(
                "`prod_read` is not ready for project {project}: {} {fill} {}. The user — the person \
                 at this Mac — fills them, or an agent proposes the values with `prod_read_configure` \
                 (one approval card).",
                self.location(),
                self.field_list()
            ),
            None => format!(
                "`prod_read` is not ready for this session, which has no project: {} {fill} {}. The \
                 user — the person at this Mac — fills them.",
                self.location(),
                self.field_list()
            ),
        }
    }
}

/// Who fills a block, and the one-card way to propose it — said by the
/// spawn notice, the `prod_read` refusal and the editor's marker alike.
pub const WHO_FILLS: &str = "the user — the person at this Mac, not a teammate —";

impl NotReady {
    /// The `prod_read` refusal for this block: where, what, who, what next.
    pub fn refusal(&self, project: Option<&str>) -> String {
        let next = match project {
            Some(_) => "fills them, or propose the values with `prod_read_configure` (one approval card)",
            None => "fills them (`prod_read_configure` writes a project's policy.yaml, and this session has no project)",
        };
        format!(
            "prod_read is not ready: {} still holds placeholders for {}. {} {next}.",
            self.location(),
            self.field_list(),
            capitalized(WHO_FILLS)
        )
    }
}

/// The refusal when no block is configured at all: the file a block would go
/// in, who adds it, and the one-card way to propose it.
pub fn not_configured(data_dir: &Path, project: Option<&str>, project_root: Option<&Path>) -> String {
    match project {
        Some(p) => format!(
            "prod_read is not configured for project {p}: its policy file `{}` has no `prod_read:` block. {} \
             adds one (engine: postgres, host, port, database, user, sslmode, env_file + password_var or \
             password_file, statement_timeout_ms), or propose the values with `prod_read_configure` (one \
             approval card).",
            absolute(&project_policy_path(data_dir, p, project_root)).display(),
            capitalized(WHO_FILLS)
        ),
        None => format!(
            "prod_read is not configured for this session, which has no project: {} adds a `prod_read:` block \
             to the general policy `{}`.",
            capitalized(WHO_FILLS),
            absolute(&super::general_policy_path(data_dir)).display()
        ),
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
/// and if so where it lives: the project's `policy.yaml` when its parsed
/// block is `cfg`, else the general policy when its block is, else the
/// session's own snapshot (a block edited for that session alone). `None`
/// when nothing is a placeholder.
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
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = project {
        candidates.push(project_policy_path(data_dir, p, project_root));
    }
    candidates.push(super::general_policy_path(data_dir));
    for path in candidates {
        if let Some((text, Some(block))) = file_block(&path) {
            if &block == cfg {
                let lines = match block_lines(&text) {
                    BlockLines::Found { start, end } => Some((start, end)),
                    _ => None,
                };
                return Some(NotReady { path: absolute(&path), lines, fields });
            }
        }
    }
    let path = match session_id {
        Some(sid) => super::session_policy::session_policy_path(data_dir, sid),
        None => match project {
            Some(p) => project_policy_path(data_dir, p, project_root),
            None => super::general_policy_path(data_dir),
        },
    };
    let lines = std::fs::read_to_string(&path).ok().and_then(|text| match block_lines(&text) {
        BlockLines::Found { start, end } => Some((start, end)),
        _ => None,
    });
    Some(NotReady { path: absolute(&path), lines, fields })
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
        assert_eq!(nr.lines, Some((5, 12)));
        assert_eq!(nr.fields, ["database", "user", "env_file"]);
        let notice = nr.spawn_notice(Some("demo"));
        let projectless = nr.spawn_notice(None);
        assert!(projectless.starts_with("`prod_read` is not ready for this session, which has no project: `"), "{projectless}");
        assert!(!projectless.contains("prod_read_configure") && !projectless.contains("(none)"), "{projectless}");
        assert!(notice.starts_with("`prod_read` is not ready for project demo: `"), "{notice}");
        assert!(notice.contains("policy.yaml` (lines 5–12) still holds placeholders for database, user, env_file."), "{notice}");
        assert!(notice.contains("the person at this Mac") && notice.contains("`prod_read_configure` (one approval card)"));

        // The general policy's block, when the project sets none.
        std::fs::write(root.join("policy.yaml"), "push_gate: ask\n").unwrap();
        let general = super::super::general_policy_path(data.path());
        std::fs::create_dir_all(general.parent().unwrap()).unwrap();
        std::fs::write(&general, format!("push_gate: auto\n{}", &DRAFTED[DRAFTED.find("prod_read:").unwrap()..DRAFTED.find("# trailing").unwrap()])).unwrap();
        let nr = not_ready(data.path(), Some("demo"), Some(&root), Some("s1"), &cfg).unwrap();
        assert_eq!(nr.path, general);
        assert_eq!(nr.lines, Some((2, 9)));

        // A block neither file holds is the session's own snapshot's.
        let mut own = cfg.clone();
        own.host = "<host>".into();
        let nr = not_ready(data.path(), Some("demo"), Some(&root), Some("s1"), &own).unwrap();
        assert_eq!(nr.path, super::super::session_policy::session_policy_path(data.path(), "s1"));
        assert_eq!(nr.fields, ["host", "database", "user", "env_file"]);

        // A ready block is not reported.
        let ready = ProdReadConfig { database: "d".into(), user: "u".into(), env_file: Some("/x".into()), ..cfg };
        assert_eq!(not_ready(data.path(), Some("demo"), Some(&root), Some("s1"), &ready), None);
    }
}
