//! A unified diff with protected files left out (slice 1b H, EYES-2): the
//! credential rule that refuses `repo_read` of `.env` must not be undone by
//! reading the same bytes through `git show` or a pull request's diff.
//!
//! Each file section is judged by EVERY path it names — both sides of the
//! `diff --git` header (every possible split, quoted or not), the
//! `rename`/`copy from`/`to` lines and the `---`/`+++` lines before its first
//! hunk — and is dropped whole when any of them is protected. Judging by more
//! readings than git meant can only hide more, never less. What is kept is
//! redacted afterwards (the second, weaker layer).

/// What a filtered patch keeps.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Filtered {
    /// The kept sections (and whatever came before the first), redacted, with
    /// one marker line where each protected section was.
    pub text: String,
    /// The kept files: a path and its added and removed line counts.
    pub files: Vec<(String, u32, u32)>,
    /// How many file sections were left out as protected.
    pub protected: usize,
    /// How many sections `only` excluded (not protected; just not asked for).
    pub skipped: usize,
}

/// The marker where a protected file's section was.
pub const PROTECTED_MARKER: &str = "[changes to a protected file (credentials) are not shown]";

/// One C-quoted git path (`"a/x\ty"`), unquoted; `None` if malformed.
fn unquote(s: &str) -> Option<(String, &str)> {
    let rest = s.strip_prefix('"')?;
    let mut bytes = Vec::new();
    let mut chars = rest.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((String::from_utf8_lossy(&bytes).into_owned(), &rest[i + 1..])),
            '\\' => {
                let (_, e) = chars.next()?;
                match e {
                    'n' => bytes.push(b'\n'),
                    't' => bytes.push(b'\t'),
                    'r' => bytes.push(b'\r'),
                    'a' => bytes.push(7),
                    'b' => bytes.push(8),
                    'f' => bytes.push(12),
                    'v' => bytes.push(11),
                    '0'..='7' => {
                        let mut value = e.to_digit(8)?;
                        for _ in 0..2 {
                            let (_, d) = chars.next()?;
                            value = value * 8 + d.to_digit(8)?;
                        }
                        bytes.push(value as u8);
                    }
                    other => {
                        let mut b = [0u8; 4];
                        bytes.extend_from_slice(other.encode_utf8(&mut b).as_bytes());
                    }
                }
            }
            other => {
                let mut b = [0u8; 4];
                bytes.extend_from_slice(other.encode_utf8(&mut b).as_bytes());
            }
        }
    }
    None
}

/// A path as a `---`/`+++`/rename line writes it: quoted or not, with its
/// `a/`/`b/` prefix (when it has one) removed.
fn named_path(raw: &str) -> Option<String> {
    let raw = raw.trim_end_matches(['\r', '\t']);
    let path = match unquote(raw) {
        Some((p, _)) => p,
        None => raw.to_string(),
    };
    if path == "/dev/null" || path.is_empty() {
        return None;
    }
    Some(path)
}

fn strip_side(p: &str) -> &str {
    p.strip_prefix("a/").or_else(|| p.strip_prefix("b/")).unwrap_or(p)
}

/// Every path a `diff --git` / `diff --cc` header line could name.
fn header_paths(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let rest = if let Some(r) = line.strip_prefix("diff --git ") {
        r
    } else if let Some(r) = line.strip_prefix("diff --cc ").or_else(|| line.strip_prefix("diff --combined ")) {
        out.push(named_path(r).unwrap_or_else(|| r.to_string()));
        return out;
    } else {
        return out;
    };
    // Quoted sides, each parsed on its own.
    if let Some((a, tail)) = unquote(rest) {
        out.push(strip_side(&a).to_string());
        let tail = tail.trim_start();
        match unquote(tail) {
            Some((b, _)) => out.push(strip_side(&b).to_string()),
            None => out.push(strip_side(tail).to_string()),
        }
        return out;
    }
    if let Some(at) = rest.rfind(" \"") {
        if let Some((b, _)) = unquote(&rest[at + 1..]) {
            out.push(strip_side(&rest[..at]).to_string());
            out.push(strip_side(&b).to_string());
        }
    }
    // Unquoted: every split at " b/" is a reading; keep them all.
    for (at, _) in rest.match_indices(" b/") {
        out.push(strip_side(&rest[..at]).to_string());
        out.push(strip_side(&rest[at + 1..]).to_string());
    }
    // And every word, as a last, conservative reading.
    out.extend(rest.split_whitespace().map(|w| strip_side(w.trim_matches('"')).to_string()));
    out.retain(|p| !p.is_empty());
    out
}

/// One file section's lines and the paths it names.
struct Section<'a> {
    lines: Vec<&'a str>,
    paths: Vec<String>,
    /// The path to show for it: the `+++` side, else the header's last side.
    shown: Option<String>,
    added: u32,
    removed: u32,
}

/// Filter `patch`: drop each section `protected` matches by any path it
/// names; keep only sections a path of which equals `only` or lies under it,
/// when `only` is given. The kept text is redacted.
pub fn filter_patch(patch: &str, protected: impl Fn(&str) -> bool, only: Option<&str>) -> Filtered {
    let mut preamble: Vec<&str> = Vec::new();
    let mut sections: Vec<Section> = Vec::new();
    let mut in_hunks = false;
    for line in patch.lines() {
        let starts = line.starts_with("diff --git ") || line.starts_with("diff --cc ") || line.starts_with("diff --combined ");
        if starts {
            let paths = header_paths(line);
            let shown = paths.get(1).or(paths.first()).cloned();
            sections.push(Section { lines: vec![line], paths, shown, added: 0, removed: 0 });
            in_hunks = false;
            continue;
        }
        let Some(section) = sections.last_mut() else {
            preamble.push(line);
            continue;
        };
        section.lines.push(line);
        if line.starts_with("@@") {
            in_hunks = true;
            continue;
        }
        if in_hunks {
            match line.as_bytes().first() {
                Some(b'+') => section.added += 1,
                Some(b'-') => section.removed += 1,
                _ => {}
            }
            continue;
        }
        // The extended header, before the first hunk.
        for prefix in ["--- ", "+++ ", "rename from ", "rename to ", "copy from ", "copy to ", "Binary files "] {
            if let Some(rest) = line.strip_prefix(prefix) {
                if prefix == "Binary files " {
                    section.paths.extend(rest.split_whitespace().map(|w| strip_side(w.trim_matches('"')).to_string()));
                } else if let Some(p) = named_path(rest) {
                    let p = if prefix.starts_with("---") || prefix.starts_with("+++") { strip_side(&p).to_string() } else { p };
                    if prefix == "+++ " {
                        section.shown = Some(p.clone());
                    }
                    section.paths.push(p);
                }
            }
        }
    }
    let mut kept: Vec<String> = preamble.iter().map(|l| l.to_string()).collect();
    let mut out = Filtered::default();
    for section in sections {
        if section.paths.iter().any(|p| protected(p)) {
            out.protected += 1;
            kept.push(PROTECTED_MARKER.to_string());
            continue;
        }
        if let Some(only) = only {
            let only = only.trim_end_matches('/');
            let under = |p: &String| p == only || p.starts_with(&format!("{only}/"));
            if !section.paths.iter().any(under) {
                out.skipped += 1;
                continue;
            }
        }
        if let Some(path) = section.shown.clone() {
            out.files.push((path, section.added, section.removed));
        }
        kept.extend(section.lines.iter().map(|l| l.to_string()));
    }
    out.text = crate::policy::secret_scan::redact(&kept.join("\n")).into_owned();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn protected(p: &str) -> bool {
        crate::meeting::tools::credential_path(Path::new(p))
    }

    const PATCH: &str = "commit header line
diff --git a/src/main.rs b/src/main.rs
index 1..2 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,2 +1,2 @@
-fn old() {}
+fn new() {}
--- this removed line looked like a header
diff --git a/.env b/.env
new file mode 100644
--- /dev/null
+++ b/.env
@@ -0,0 +1 @@
+DB_PASSWORD=hunter2
diff --git a/config/app.txt b/config/app.txt
similarity index 100%
rename from config/prod.env
rename to config/app.txt
diff --git a/docs/a b.md b/docs/a b.md
--- a/docs/a b.md
+++ b/docs/a b.md
@@ -1 +1 @@
-x
+y
";

    #[test]
    fn protected_sections_are_dropped_by_any_path_they_name() {
        let f = filter_patch(PATCH, protected, None);
        assert_eq!(f.protected, 2, "the new .env and the rename away from prod.env");
        assert!(!f.text.contains("hunter2") && !f.text.contains("prod.env") && !f.text.contains(".env\n"), "{}", f.text);
        assert_eq!(f.text.matches(PROTECTED_MARKER).count(), 2);
        assert!(f.text.starts_with("commit header line\ndiff --git a/src/main.rs"));
        assert!(f.text.contains("+fn new() {}") && f.text.contains("--- this removed line looked like a header"));
        assert_eq!(f.files, vec![("src/main.rs".to_string(), 1, 2), ("docs/a b.md".to_string(), 1, 1)]);
    }

    #[test]
    fn quoted_paths_and_a_path_filter() {
        let quoted = "diff --git \"a/keys/id_rsa\\tx\" \"b/keys/id_rsa\\tx\"\n--- \"a/keys/id_rsa\\tx\"\n+++ \"b/keys/id_rsa\\tx\"\n@@ -1 +1 @@\n-k\n+K\n";
        let f = filter_patch(quoted, protected, None);
        assert_eq!(f.protected, 1, "{}", f.text);
        let octal = "diff --git \"a/.env\\303\\251\" \"b/.env\\303\\251\"\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(filter_patch(octal, protected, None).protected, 1);
        let f = filter_patch(PATCH, protected, Some("docs"));
        assert_eq!(f.files, vec![("docs/a b.md".to_string(), 1, 1)]);
        assert_eq!(f.skipped, 1);
        assert!(!f.text.contains("src/main.rs"));
    }

    #[test]
    fn a_header_split_any_way_is_judged() {
        // `a/x b/.env b/y`: one reading puts `.env` on a side.
        let odd = "diff --git a/x b/.env b/y\n@@ -1 +1 @@\n-1\n+2\n";
        assert_eq!(filter_patch(odd, protected, None).protected, 1);
    }
}
