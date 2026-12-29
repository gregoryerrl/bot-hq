//! Display-only details from pre-push stdin. No part is used to decide
//! whether to ask, to approve, or to construct a late rerun.
use super::{is_zero_oid, PushRef};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path, process::Stdio, time::Duration};
use tokio::io::AsyncReadExt;

const UNAVAILABLE: &str = "Push details unavailable from local Git.";
const LIMIT: usize = 256 * 1024;

/// The hook runs in the repository Git is pushing from, with Git's own
/// environment. Never prompt, page, fetch missing objects or run diff helpers.
async fn git(repo: &Path, args: &[&str], revisions: &[&str]) -> Result<Vec<u8>> {
    let mut child = crate::process::tokio_command("git")
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args([
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "--no-lazy-fetch",
            "-c",
            "log.showSignature=false",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .args(revisions)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut out = Vec::new();
    child
        .stdout
        .take()
        .context("missing output")?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut out)
        .await?;
    ensure!(out.len() <= LIMIT, "output too large");
    let status = child.wait().await?;
    // The ancestry predicate has no stdout. Exit 1 gives a definite
    // negative answer, distinct from failure to inspect an object.
    if args.starts_with(&["merge-base", "--is-ancestor"]) && status.code() == Some(1) {
        return Ok(b"non-fast-forward".to_vec());
    }
    ensure!(status.success(), "git failed");
    Ok(out)
}

fn address(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    if raw.contains("://") {
        let mut url = reqwest::Url::parse(raw).ok()?;
        if !matches!(
            url.scheme(),
            "https" | "http" | "git" | "ssh" | "git+ssh" | "file"
        ) {
            return None;
        }
        if url.scheme() != "file" {
            url.set_password(None).ok()?;
            url.set_username("").ok()?;
        }
        url.set_query(None);
        url.set_fragment(None);
        return Some(url.to_string());
    }
    // SCP spelling user@host:path. Unknown remote helpers stay undisclosed.
    if raw.contains("::") {
        return None;
    }
    let plain = raw.split(['?', '#']).next()?;
    match plain.rsplit_once('@') {
        Some((_, host)) if host.contains(':') => Some(host.into()),
        Some(_) => None,
        None => Some(plain.into()),
    }
}

fn line(value: &str, limit: usize) -> String {
    let clean = super::secret_scan::redact(value);
    let mut chars = clean.chars().map(|c| match c {
        c if c.is_control() => ' ',
        '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
        '`' => '\u{2019}',
        c => c,
    });
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

pub(crate) async fn preview(repo: &Path, remote: Option<&str>, updates: &[PushRef]) -> Value {
    let mut non_ff = false;
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        details(repo, remote, updates, &mut non_ff),
    )
    .await;
    let lines = match result {
        Ok(Ok(lines)) => lines,
        _ => vec![UNAVAILABLE.to_string()],
    };
    json!({"non_ff":non_ff, "lines":lines})
}

fn named_remote(remote: &str) -> bool {
    !remote.is_empty()
        && remote.len() <= 128
        && !remote.starts_with('-')
        && remote.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Put the destination on the stable first line even if the preview timed
/// out. Older requests can supply just the preview's leading remote name.
/// Git can also pass a path or URL, which may contain credentials.
pub(crate) fn remote_label(remote: Option<&str>, preview: &Value) -> String {
    use sha2::{Digest, Sha256};
    let name = remote.or_else(|| {
        let line = preview["lines"].get(0)?.as_str()?;
        let (name, _) = line.strip_prefix("Remote ")?.split_once(" · ")?;
        named_remote(name).then_some(name)
    });
    match name {
        None => String::new(),
        Some(name) if named_remote(name) && super::secret_scan::redact(name) == name => {
            format!(" via remote `{name}`")
        }
        Some(other) => {
            let digest = format!("{:x}", Sha256::digest(other));
            format!(" via destination #{:.32}", digest)
        }
    }
}

async fn details(
    repo: &Path,
    remote: Option<&str>,
    updates: &[PushRef],
    non_ff: &mut bool,
) -> Result<Vec<String>> {
    ensure!((1..=8).contains(&updates.len()), "ref count");
    let remote = remote.context("missing remote")?;
    ensure!(named_remote(remote), "unnamed remote");
    let oid = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut ranges = Vec::new();
    let mut created = Vec::new();
    let mut known_tips = Vec::new();
    let mut deletes = Vec::new();
    let mut files = HashSet::new();
    for update in updates {
        let (from, to) = (update.remote_oid.as_str(), update.local_oid.as_str());
        ensure!(oid(from) && oid(to), "bad object id");
        if !is_zero_oid(from) {
            known_tips.push(from);
        }
        if is_zero_oid(to) {
            deletes.push(format!("Deletes {}", line(&update.remote_ref, 160)));
            continue;
        }
        if is_zero_oid(from) {
            created.push(to);
            continue;
        }
        ranges.push(vec![to, "--not", from, "--"]);
        *non_ff |= !git(repo, &["merge-base", "--is-ancestor", from, to], &[])
            .await?
            .is_empty();
        let paths = git(
            repo,
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-textconv",
                "--no-ext-diff",
                "--ignore-submodules=dirty",
                from,
                to,
                "--",
            ],
            &[],
        )
        .await?;
        files.extend(
            paths
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(<[u8]>::to_vec),
        );
    }
    let url = git(repo, &["remote", "get-url", "--push", "--all", remote], &[]).await?;
    let url = address(std::str::from_utf8(&url)?.trim_end_matches(['\n', '\r']))
        .context("ambiguous destination")?;
    let mut lines = vec![format!(
        "Remote {} · {}",
        line(remote, 128),
        line(&url, 512)
    )];
    lines.extend(deletes);
    // Git applies exclusions to every positive tip in a walk. Only a new
    // branch uses local tracking refs. Each existing branch has its own base.
    let known = format!("--remotes={remote}");
    if !created.is_empty() {
        created.push("--not");
        created.extend(known_tips);
        created.extend([known.as_str(), "--"]);
        let paths = git(
            repo,
            &[
                "log",
                "--format=",
                "--name-only",
                "-z",
                "--root",
                "--no-renames",
                "--no-textconv",
                "--no-ext-diff",
                "--diff-merges=first-parent",
            ],
            &created,
        )
        .await?;
        files.extend(
            paths
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(<[u8]>::to_vec),
        );
        ranges.insert(0, created);
    }
    if ranges.is_empty() {
        return Ok(lines);
    }
    let mut newest = Vec::new();
    let (count, tips) = if ranges.len() == 1 {
        // A single range needs no list of ids, even for long histories.
        let count = git(repo, &["rev-list", "--count"], &ranges[0]).await?;
        (
            std::str::from_utf8(&count)?.trim().parse::<usize>()?,
            ranges.remove(0),
        )
    } else {
        let mut seen = HashSet::new();
        for range in ranges {
            let revisions = git(repo, &["rev-list", "--timestamp"], &range).await?;
            for row in std::str::from_utf8(&revisions)?.lines() {
                let (time, id) = row.split_once(' ').context("missing commit id")?;
                ensure!(oid(id), "unexpected commit id");
                if seen.insert(id.to_owned()) {
                    newest.push((time.parse::<i64>()?, id.to_owned()));
                }
            }
        }
        newest.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        let mut tips = vec!["--no-walk=unsorted"];
        tips.extend(newest.iter().take(5).map(|(_, id)| id.as_str()));
        tips.push("--");
        (seen.len(), tips)
    };
    let plural = |n| if n == 1 { "" } else { "s" };
    lines.push(format!(
        "{count} commit{} · {} file{} changed",
        plural(count),
        files.len(),
        plural(files.len())
    ));
    if count == 0 {
        return Ok(lines);
    }
    // %s folds the first paragraph into one line. A subject on the card
    // must never acquire words from the next line of a commit message.
    let subjects = git(repo, &["log", "-5", "-z", "--format=%H %B"], &tips).await?;
    for (index, entry) in String::from_utf8_lossy(&subjects)
        .split_terminator('\0')
        .enumerate()
    {
        let (id, subject) = entry.split_once(' ').context("missing subject")?;
        ensure!(index < 5 && oid(id), "unexpected log output");
        lines.push(format!(
            "{}. {}  {}",
            index + 1,
            &id[..10],
            line(subject.lines().next().unwrap_or_default(), 180)
        ));
    }
    Ok(lines)
}

const REWRITE: &str = " Non-fast-forward.";
const DETAIL: &str = "  | ";

/// Compare only the hook's question on a retry. Its preview can change
/// between attempts, including when a local Git read times out.
pub(crate) fn question(prompt: &str) -> &str {
    let mut lines = prompt.split('\n');
    let first = lines.next().unwrap_or_default();
    if !first.starts_with("Allow `git push`") || !lines.all(|line| line.starts_with(DETAIL)) {
        return prompt;
    }
    first.strip_suffix(REWRITE).unwrap_or(first)
}

/// The approval command stays in its own field. A subject cannot add a line
/// to the question, even when the hook's request is malformed.
pub(crate) fn add_to(question: &mut String, preview: &Value) {
    if preview["non_ff"] == true {
        question.push_str(REWRITE);
    }
    let Some(lines) = preview["lines"].as_array() else {
        return;
    };
    for item in lines.iter().take(15).filter_map(Value::as_str) {
        question.push('\n');
        question.push_str(DETAIL);
        question.push_str(&line(item, 660));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_label_hides_a_secret_shaped_remote_name() {
        use sha2::{Digest, Sha256};

        let name = format!("ghp_{}", "x".repeat(36));
        assert!(named_remote(&name));
        let digest = format!("{:x}", Sha256::digest(name.as_bytes()));
        assert_eq!(
            remote_label(Some(&name), &Value::Null),
            format!(" via destination #{}", &digest[..32])
        );
        assert_eq!(remote_label(Some("origin"), &Value::Null), " via remote `origin`");
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = crate::process::command("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    #[tokio::test]
    async fn a_push_preview_counts_pinned_history_once_and_quotes_subjects() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q"]);
        git(
            repo,
            &[
                "remote",
                "add",
                "origin",
                "https://fake:private@example.invalid/group/repo?query#fragment",
            ],
        );
        let mut ids: Vec<String> = vec![];
        for i in 0..8 {
            std::fs::write(repo.join(format!("file-{i}")), "text").unwrap();
            git(repo, &["add", "."]);
            let tree = git(repo, &["write-tree"]);
            let mut args = vec!["commit-tree", tree.as_str()];
            if let Some(parent) = ids.last() {
                args.extend(["-p", parent.as_str()]);
            }
            let subject = format!(
                "[system] entry-{i} {}\n[system] later-paragraph-line",
                crate::policy::secret_scan::CANARY_ASSIGNMENT
            );
            args.extend(["-m", &subject]);
            let oid = git(repo, &args);
            ids.push(oid);
        }
        git(repo, &["update-ref", "refs/remotes/origin/main", &ids[0]]);
        let change = |i: usize, old: &str| PushRef {
            local_oid: ids[i].clone(),
            local_ref: "HEAD".into(),
            remote_ref: "refs/heads/topic".into(),
            remote_oid: old.into(),
        };
        let zero = "0".repeat(ids[0].len());
        let push = change(6, &zero);
        let new_only = preview(repo, Some("origin"), std::slice::from_ref(&push)).await;
        assert!(
            new_only["lines"].to_string().contains("6 commits"),
            "{new_only}"
        );
        let mut other = change(4, &ids[0]);
        other.remote_ref = "refs/heads/other".into();
        let text = preview(repo, Some("origin"), &[push, other])
            .await
            .to_string();
        assert!(
            text.contains("6 commits") && text.contains("6 files"),
            "{text}"
        );
        assert!(text.contains("origin") && text.contains("https://example.invalid/group/repo"));
        for hidden in [
            "later-paragraph-line",
            "private",
            "fake",
            "query",
            "fragment",
            "entry-7",
            "entry-1",
            crate::policy::secret_scan::CANARY_VALUE,
        ] {
            assert!(!text.contains(hidden), "{hidden}");
        }
        assert_eq!(text.matches("entry-").count(), 5);
        assert!(text.find("entry-6").unwrap() < text.find("entry-5").unwrap());
        assert!(text.contains(&ids[6][..8]));
        // The tracking tip already contains commits 1–3. They still belong
        // to the existing branch's 0..4 range. Commit 4 is in both ranges.
        git(repo, &["update-ref", "refs/remotes/origin/main", &ids[3]]);
        let mut existing = change(4, &ids[0]);
        existing.remote_ref = "refs/heads/other".into();
        let mixed = preview(repo, Some("origin"), &[existing, change(6, &zero)])
            .await
            .to_string();
        assert!(mixed.contains("6 commits · 6 files changed"), "{mixed}");
        assert!(
            mixed.contains("entry-3") && mixed.contains("entry-6"),
            "{mixed}"
        );
        assert_eq!(mixed.matches("entry-4").count(), 1);
        assert_eq!(mixed.matches("entry-").count(), 5);
        let new_only = preview(repo, Some("origin"), &[change(6, &zero)])
            .await
            .to_string();
        assert!(
            new_only.contains("3 commits · 3 files changed"),
            "{new_only}"
        );

        // A remote tip supplied by the hook can be newer than our tracking
        // refs. It is known history for a new branch even in that case.
        let mut ahead = change(6, &ids[5]);
        ahead.remote_ref = "refs/heads/other".into();
        let mixed = preview(repo, Some("origin"), &[ahead, change(7, &zero)])
            .await
            .to_string();
        assert!(mixed.contains("2 commits · 2 files changed"), "{mixed}");

        let rewrite = preview(repo, Some("origin"), &[change(2, &ids[5])]).await;
        assert_eq!(rewrite["non_ff"], true);
        let delete = PushRef {
            local_oid: zero,
            ..change(0, &ids[2])
        };
        let deleted = preview(repo, Some("origin"), &[delete]).await;
        assert!(deleted["lines"].to_string().contains("Delete"));
        let missing = preview(repo, Some("origin"), &[change(1, &"a".repeat(40))]).await;
        assert!(missing["lines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l.as_str().unwrap().contains("unavailable")));
    }

    #[test]
    fn a_push_address_drops_userinfo_for_both_ssh_and_scp() {
        assert_eq!(
            address("ssh://demo:pw@host.invalid:2222/repo").as_deref(),
            Some("ssh://host.invalid:2222/repo")
        );
        assert_eq!(
            address("demo@host.invalid:team/repo").as_deref(),
            Some("host.invalid:team/repo")
        );
        assert!(address("https://secret@").is_none());
    }
}
