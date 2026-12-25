use super::life::{DoneSeen, Request, Reviews, Tell};
use super::*;
use crate::native::codex::fake::FakeDaemons;
use crate::native::db::NativeDb;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) fn git_in(repo: &Path, args: &[&str]) -> String {
    let out = crate::process::command("git").current_dir(repo).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository with a base commit and a head commit: `a.txt` changed,
/// `b.txt` deleted, `c.txt` added, a symlink kept as it was.
pub(super) fn repo() -> (tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git_in(repo, &["init", "-q", "-b", "main"]);
    git_in(repo, &["config", "user.email", "t@example.com"]);
    git_in(repo, &["config", "user.name", "t"]);
    std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n").unwrap();
    std::fs::write(repo.join("b.txt"), "gone\n").unwrap();
    std::fs::create_dir(repo.join("d")).unwrap();
    std::fs::write(repo.join("d/e.txt"), "e\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("a.txt", repo.join("link")).unwrap();
    git_in(repo, &["add", "-A"]);
    git_in(repo, &["commit", "-qm", "base"]);
    let base = git_in(repo, &["rev-parse", "HEAD"]);
    std::fs::write(repo.join("a.txt"), "one\ntwo\nthree\nfour\nFIVE\nsix\nseven\neight\nnine\nten\n").unwrap();
    std::fs::remove_file(repo.join("b.txt")).unwrap();
    std::fs::write(repo.join("c.txt"), "new\nfile").unwrap();
    git_in(repo, &["add", "-A"]);
    git_in(repo, &["commit", "-qm", "head"]);
    let head = git_in(repo, &["rev-parse", "HEAD"]);
    (dir, base, head)
}

fn range(dir: &Path, base: &str, head: &str) -> Pinned {
    pinned(dir, Target::Range { base: base.into(), head: head.into() }, Some(base.into()), head.into(), None).unwrap()
}

#[test]
fn a_snapshot_holds_the_head_tree_the_changed_base_files_and_the_patch_and_nothing_it_cannot_check() {
    let (dir, base, head) = repo();
    let out = tempfile::tempdir().unwrap();
    let snap = out.path().join("1");
    let manifest = snapshot(dir.path(), &range(dir.path(), &base, &head), &snap).unwrap();
    assert_eq!(manifest.head_files.keys().collect::<Vec<_>>(), ["a.txt", "c.txt", "d/e.txt"]);
    assert_eq!(manifest.base_files.keys().collect::<Vec<_>>(), ["a.txt", "b.txt"]);
    assert_eq!(manifest.head_files["c.txt"].lines, 2, "a last line with no newline is a line");
    assert_eq!(manifest.head_files["a.txt"].lines, 10);
    #[cfg(unix)]
    assert_eq!(manifest.omitted, [("link".to_string(), "symlink".to_string())]);
    assert_eq!(std::fs::read_to_string(snap.join("src/a.txt")).unwrap().lines().nth(4), Some("FIVE"));
    assert_eq!(std::fs::read_to_string(snap.join("base/b.txt")).unwrap(), "gone\n");
    assert!(!snap.join("src/link").exists() && !snap.join("src/b.txt").exists());
    let a = &manifest.changed["a.txt"];
    assert_eq!((a.status.as_str(), a.head_hunks.as_slice(), a.base_hunks.as_slice()), ("M", &[(2, 8)][..], &[(2, 8)][..]));
    assert_eq!(manifest.changed["b.txt"].status, "D");
    assert_eq!(manifest.changed["c.txt"].head_hunks, [(1, 2)]);
    assert!(std::fs::read_to_string(snap.join("input/patch.diff")).unwrap().contains("+FIVE"));
    let listed: Manifest = serde_json::from_slice(&std::fs::read(snap.join("input/manifest.json")).unwrap()).unwrap();
    assert_eq!(listed, manifest);
    // A folder that is there already is not written into.
    assert_eq!(snapshot(dir.path(), &range(dir.path(), &base, &head), &snap).unwrap_err().0, "review_snapshot_failed");
}

#[cfg(unix)]
#[test]
fn a_sealed_snapshot_changes_its_fingerprint_when_anything_in_it_changes() {
    let (dir, base, head) = repo();
    let out = tempfile::tempdir().unwrap();
    let snap = out.path().join("1");
    snapshot(dir.path(), &range(dir.path(), &base, &head), &snap).unwrap();
    seal(&snap).unwrap();
    let print = fingerprint(&snap).unwrap();
    assert!(std::fs::write(snap.join("src/a.txt"), "x").is_err(), "a sealed file was written");
    assert_eq!(fingerprint(&snap).unwrap(), print);
    unseal(&snap).unwrap();
    std::fs::write(snap.join("src/new"), "x").unwrap();
    assert_ne!(fingerprint(&snap).unwrap(), print, "a file added");
    std::fs::remove_file(snap.join("src/new")).unwrap();
    assert_eq!(fingerprint(&snap).unwrap(), print);
    std::os::unix::fs::symlink("/etc", snap.join("src/l")).unwrap();
    assert_ne!(fingerprint(&snap).unwrap(), print, "a link made");
    std::fs::remove_file(snap.join("src/l")).unwrap();
    std::fs::set_permissions(snap.join("src/a.txt"), std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
    std::fs::write(snap.join("src/a.txt"), "x").unwrap();
    assert_ne!(fingerprint(&snap).unwrap(), print, "a file changed");
    std::fs::remove_dir_all(&snap).unwrap();
}

#[test]
fn a_tree_path_that_could_climb_out_is_refused() {
    for bad in ["", "/etc/x", "a/../b", "./a", "a//b", ".git/config", "x/.GIT/hooks", "a\\b"] {
        assert!(!path_ok(bad), "{bad:?}");
    }
    for good in ["a", "a/b.c", ".github/x", "..a", "a..b/c"] {
        assert!(path_ok(good), "{good:?}");
    }
}

#[test]
fn a_patch_past_its_bound_and_an_unknown_rev_are_refused() {
    let (dir, base, _) = repo();
    std::fs::write(dir.path().join("big.txt"), "x\n".repeat(MAX_PATCH_BYTES)).unwrap();
    git_in(dir.path(), &["add", "-A"]);
    git_in(dir.path(), &["commit", "-qm", "big"]);
    let head = git_in(dir.path(), &["rev-parse", "HEAD"]);
    // Refused when it is pinned, before anything is accepted or written.
    let asked = Target::Range { base: base.clone(), head: head.clone() };
    assert_eq!(pinned(dir.path(), asked, Some(base.clone()), head.clone(), None).unwrap_err().0, "review_too_large");
    assert_eq!(commit_of(dir.path(), "nope").unwrap_err().0, "review_unknown_rev");
    assert_eq!(commit_of(dir.path(), "--all").unwrap_err().0, "review_bad_rev");
    assert_eq!(commit_of(dir.path(), "HEAD~2").unwrap(), base);
}

fn manifest_of(dir: &Path, base: &str, head: &str) -> Manifest {
    let out = tempfile::tempdir().unwrap();
    snapshot(dir, &range(dir, base, head), &out.path().join("1")).unwrap()
}

fn finding(path: &str, side: &str, start: i64, end: i64) -> Value {
    json!({"priority": "P1", "title": "t", "impact": "i", "evidence": "e", "path": path, "side": side, "line_start": start, "line_end": end})
}

fn answer(findings: Vec<Value>, prior: Vec<Value>) -> String {
    json!({"summary": "s", "coverage": "c", "findings": findings, "prior_findings": prior}).to_string()
}

#[test]
fn an_answer_is_valid_only_where_every_finding_is_inside_the_snapshot() {
    let (dir, base, head) = repo();
    let manifest = manifest_of(dir.path(), &base, &head);
    let valid = validate(7, &answer(vec![finding("a.txt", "head", 5, 5), finding("a.txt", "head", 10, 10), finding("b.txt", "base", 1, 1), finding("d/e.txt", "head", 1, 1)], vec![]), &manifest, &[]).unwrap();
    assert_eq!(valid.findings.iter().map(|f| (f.id.as_str(), f.anchored)).collect::<Vec<_>>(), [("R7-F1", true), ("R7-F2", false), ("R7-F3", true), ("R7-F4", false)]);
    for (bad, why) in [
        (answer(vec![finding("nope.txt", "head", 1, 1)], vec![]), "no head version"),
        (answer(vec![finding("b.txt", "head", 1, 1)], vec![]), "no head version"),
        (answer(vec![finding("c.txt", "base", 1, 1)], vec![]), "no base version"),
        (answer(vec![finding("a.txt", "head", 0, 1)], vec![]), "not inside"),
        (answer(vec![finding("a.txt", "head", 3, 2)], vec![]), "not inside"),
        (answer(vec![finding("a.txt", "head", 10, 11)], vec![]), "not inside"),
        (answer(vec![finding("a.txt", "middle", 1, 1)], vec![]), "side"),
        ("not json".to_string(), "not the object"),
        (json!({"summary": "s", "coverage": "c", "findings": [], "prior_findings": [], "extra": 1}).to_string(), "not the object"),
        (answer(vec![], vec![json!({"id": "R1-F1", "status": "fixed", "note": ""})]), "not one of"),
    ] {
        let refused = validate(7, &bad, &manifest, &[]).unwrap_err();
        assert!(refused.contains(why), "{why}: {refused}");
    }
    let many: Vec<Value> = (0..MAX_FINDINGS + 3).map(|_| finding("a.txt", "head", 5, 5)).collect();
    let cut = validate(7, &answer(many, vec![]), &manifest, &[]).unwrap();
    assert_eq!((cut.findings.len(), cut.cut), (MAX_FINDINGS, true));
}

/// #217 Part B: a reply is decoded, then redacted by key and as text, before
/// anything of it is validated, kept or quoted in an error.
#[test]
fn a_reply_is_decoded_and_redacted_before_it_is_kept_or_quoted() {
    let (dir, base, head) = repo();
    let manifest = manifest_of(dir.path(), &base, &head);
    let mut f = finding("a.txt", "head", 5, 5);
    f["evidence"] = json!("the log shows DB_PASSWORD=canary-value-0001 and {\"api_key\": \"canary-value-0002\"}");
    let raw = answer(vec![f], vec![]);
    let valid = validate(7, &raw, &manifest, &[]).unwrap();
    let kept = serde_json::to_string(&valid.findings).unwrap();
    assert!(!kept.contains("canary-value-000"), "{kept}");
    assert!(kept.contains("DB_PASSWORD=[redacted: assigned secret]"), "{kept}");
    // The raw reply kept beside it, decoded and redacted; an escaped key too.
    let escaped = r#"{"summary":"s","password":"canary-value-0003"}"#;
    for raw in [raw.as_str(), escaped] {
        let stored = bounded(raw);
        assert!(!stored.contains("canary-value-000"), "{stored}");
        assert!(stored.contains("[redacted: assigned secret]"), "{stored}");
    }
    // A clean reply is kept byte for byte.
    let clean = answer(vec![], vec![]);
    assert_eq!(bounded(&clean), clean);
    // Errors never quote what was taken out: a malformed reply takes the text
    // path, and a shape error sees only the redacted value.
    let malformed = "{\"summary\": \"s\", DB_PASSWORD=canary-value-0004";
    let refused = validate(7, malformed, &manifest, &[]).unwrap_err();
    assert!(!refused.contains("canary-value"), "{refused}");
    assert!(!bounded(malformed).contains("canary-value"));
    // A malformed or clipped reply whose credential member holds a container
    // or a bare number: the text path takes the container to the end and
    // quotes the number's marker (EYES 59d12b88).
    for clipped in [
        "{\"summary\": \"s\", \"client_secret\": {\"current\": \"canary-value-0006\", \"old\": [\"canary-value-0007\"",
        "{\"summary\": \"s\", \"pin_token\": 987654, \"findings\": [",
        "{\"summary\": \"s\", \"api_keys\": [\"x\"], \"secret_key\": [\"canary-value-0008\"], ",
    ] {
        assert!(validate(7, clipped, &manifest, &[]).is_err());
        let kept = bounded(clipped);
        assert!(!kept.contains("canary-value") && !kept.contains("987654"), "{kept}");
    }
    let mut wrong = finding("a.txt", "head", 5, 5);
    wrong["line_start"] = json!({"token": "canary-value-0005"});
    let refused = validate(7, &answer(vec![wrong], vec![]), &manifest, &[]).unwrap_err();
    assert!(!refused.contains("canary-value"), "{refused}");
}

#[test]
fn a_prior_finding_the_reviewer_did_not_answer_is_marked_and_one_answered_twice_is_refused() {
    let (dir, base, head) = repo();
    let manifest = manifest_of(dir.path(), &base, &head);
    let prior: Vec<Prior> = ["R1-F1", "R1-F2"]
        .iter()
        .map(|id| Prior { id: id.to_string(), priority: "P1".into(), title: "t".into(), path: "a.txt".into(), side: "head".into(), line_start: 5, line_end: 5 })
        .collect();
    let valid = validate(2, &answer(vec![], vec![json!({"id": "R1-F1", "status": "fixed", "note": "gone"})]), &manifest, &prior).unwrap();
    assert_eq!(valid.prior_findings.iter().map(|p| (p.id.as_str(), p.status.as_str())).collect::<Vec<_>>(), [("R1-F1", "fixed"), ("R1-F2", "cannot_verify")]);
    let twice = answer(vec![], vec![json!({"id": "R1-F1", "status": "fixed", "note": ""}), json!({"id": "R1-F1", "status": "still_open", "note": ""})]);
    assert!(validate(2, &twice, &manifest, &prior).unwrap_err().contains("twice"));
    let text = prompt(&range(dir.path(), &base, &head), &manifest, &prior);
    assert!(text.contains("R1-F2 [P1] t — a.txt head lines 5–5") && text.contains("read only"), "{text}");
}

// The life of a review, on the fake daemon.

struct Bench {
    _repo: tempfile::TempDir,
    _root: tempfile::TempDir,
    repo: PathBuf,
    base: String,
    head: String,
    db: NativeDb,
    fake: Arc<FakeDaemons>,
    reviews: Arc<Reviews>,
    told: Arc<Mutex<Vec<DoneSeen>>>,
    refuse_tell: Arc<std::sync::atomic::AtomicBool>,
}

impl Bench {
    async fn new() -> Self {
        let (repo, base, head) = self::repo();
        let root = tempfile::tempdir().unwrap();
        let db = NativeDb::memory().await.unwrap();
        let fake = Arc::new(FakeDaemons::new());
        let told: Arc<Mutex<Vec<DoneSeen>>> = Default::default();
        let refuse_tell = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tell: Tell = {
            let (told, refuse) = (told.clone(), refuse_tell.clone());
            Arc::new(move |seen| {
                let (told, refuse) = (told.clone(), refuse.clone());
                Box::pin(async move {
                    anyhow::ensure!(!refuse.load(std::sync::atomic::Ordering::SeqCst), "the journal is down");
                    let mut told = told.lock().unwrap();
                    told.push(seen);
                    Ok(100 + told.len() as i64)
                })
            })
        };
        let root_path = root.path().canonicalize().unwrap().join("reviews");
        let reviews = Arc::new(Reviews { db: db.clone(), daemons: fake.clone(), root: root_path, every: Duration::from_millis(20), tell: Some(tell) });
        let repo_path = repo.path().to_path_buf();
        Self { _repo: repo, _root: root, repo: repo_path, base, head, db, fake, reviews, told, refuse_tell }
    }

    fn request(&self, id: &str) -> Request {
        Request {
            project: "pilot".into(),
            request_id: id.into(),
            requested_by: "driver",
            target: Target::Range { base: self.base.clone(), head: self.head.clone() },
            model_row: "row".into(),
            model: "gpt-6.2-sol".into(),
            home: PathBuf::from("/h"),
            effort: Some("low".into()),
            prior_review_id: None,
            deadline_secs: 600,
        }
    }

    /// Accept and dispatch a review; its id and its thread.
    async fn start(&self, id: &str, prior: Option<i64>) -> (i64, String) {
        let mut request = self.request(id);
        request.prior_review_id = prior;
        let pinned = pin(&self.db, &self.repo, "pilot", &request.target).await.unwrap();
        let sha = request_sha256("pilot", &request.target, "row", Some("low"), prior, 600);
        let prior = self.reviews.prior("pilot", prior).await.unwrap();
        let accepted = self.reviews.accept(&request, &pinned, &sha).await.unwrap();
        let review = accepted.review;
        self.reviews.dispatch(accepted, &self.repo, &prior).await.unwrap();
        let thread = self.field(review, "thread_id").await.unwrap_or_default();
        (review, thread)
    }

    async fn field(&self, review: i64, column: &str) -> Option<String> {
        sqlx::query_scalar(&format!("SELECT CAST({column} AS TEXT) FROM reviews WHERE id = ?")).bind(review).fetch_one(self.db.pool()).await.unwrap()
    }

    async fn ended(&self, review: i64) -> String {
        self.reviews.wait(review, 5_000).await.unwrap();
        self.field(review, "state").await.unwrap()
    }
}

#[tokio::test]
async fn a_review_is_sent_in_the_workers_posture_and_its_checked_answer_is_kept_and_said_once() {
    let b = Bench::new().await;
    let (review, thread) = b.start("q1", None).await;
    assert_eq!(b.field(review, "state").await.as_deref(), Some("running"));
    let dir = PathBuf::from(b.field(review, "snapshot_path").await.unwrap());
    assert_eq!(b.fake.attested.lock().unwrap().as_slice(), [dir.clone()], "attested for the snapshot");
    let sent = b.fake.daemon.with(|s| s.calls.iter().find(|(m, _)| m == "turn/start").unwrap().1.clone());
    assert_eq!(sent["outputSchema"], output_schema());
    assert_eq!((sent["clientUserMessageId"].as_str(), sent["effort"].as_str()), (Some(format!("review:{review}").as_str()), Some("low")));
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![finding("a.txt", "head", 5, 5)], vec![]));
    assert_eq!(b.ended(review).await, "completed");
    let findings: Vec<Finding> = serde_json::from_str(&b.field(review, "findings").await.unwrap()).unwrap();
    assert_eq!((findings.len(), findings[0].id.as_str(), findings[0].anchored), (1, format!("R{review}-F1").as_str(), true));
    assert!(!dir.exists(), "the snapshot of a read answer stays");
    assert_eq!(b.fake.daemon.with(|s| s.archived.clone()), [thread.clone()]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let told = b.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "said once: {told:?}");
    assert_eq!((told[0].state.as_str(), told[0].findings), ("completed", Some(1)));
    assert_eq!(b.field(review, "(SELECT journal_id FROM review_outbox WHERE review_id = reviews.id)").await.as_deref(), Some("101"));
}

#[tokio::test]
async fn an_answer_out_of_shape_is_kept_raw_and_a_failed_turn_is_failed() {
    let b = Bench::new().await;
    let (review, thread) = b.start("q1", None).await;
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![finding("a.txt", "head", 50, 50)], vec![]));
    assert_eq!(b.ended(review).await, "invalid_output");
    assert!(b.field(review, "error").await.unwrap().contains("not inside"));
    assert!(b.field(review, "raw").await.unwrap().contains("\"line_start\":50"));
    assert_eq!(b.field(review, "findings").await, None);
    let (failed, thread) = b.start("q2", None).await;
    b.fake.daemon.end_turn(&thread, "failed");
    assert_eq!(b.ended(failed).await, "failed");
    assert!(b.field(failed, "snapshot_path").await.is_some(), "a failed review's snapshot is kept to look at");
}

#[cfg(unix)]
#[tokio::test]
async fn a_review_whose_folder_changed_is_kept_and_marked_altered() {
    let b = Bench::new().await;
    let (review, thread) = b.start("q1", None).await;
    let dir = PathBuf::from(b.field(review, "snapshot_path").await.unwrap());
    unseal(&dir).unwrap();
    std::fs::write(dir.join("src/planted"), "x").unwrap();
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![], vec![]));
    assert_eq!(b.ended(review).await, "snapshot_altered");
    assert!(b.field(review, "raw").await.is_some() && dir.exists());
}

#[tokio::test]
async fn a_late_review_is_stopped_and_one_whose_daemon_went_is_interrupted() {
    let b = Bench::new().await;
    let (review, _) = b.start("q1", None).await;
    sqlx::query("UPDATE reviews SET deadline_at = '2000-01-01T00:00:00.000Z' WHERE id = ?").bind(review).execute(b.db.pool()).await.unwrap();
    assert_eq!(b.ended(review).await, "timed_out");
    assert_eq!((b.fake.daemon.calls_of("turn/interrupt"), b.field(review, "because").await.as_deref()), (1, Some("deadline")));
    let (gone, _) = b.start("q2", None).await;
    *b.fake.generation.lock().unwrap() = "200@boot/1.0".into();
    assert_eq!(b.ended(gone).await, "interrupted");
    assert_eq!(b.field(gone, "because").await.as_deref(), Some("daemon_lost"));
    *b.fake.generation.lock().unwrap() = "100@boot/1.0".into();
    let (down, _) = b.start("q3", None).await;
    b.fake.down.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(b.ended(down).await, "interrupted");
    assert_eq!(b.fake.starts.load(std::sync::atomic::Ordering::SeqCst), 0, "an observation started a daemon");
}

#[tokio::test]
async fn the_same_request_is_one_review_and_its_id_with_another_request_is_refused() {
    let b = Bench::new().await;
    let request = b.request("q1");
    let pinned = pin(&b.db, &b.repo, "pilot", &request.target).await.unwrap();
    let sha = request_sha256("pilot", &request.target, "row", Some("low"), None, 600);
    let first = b.reviews.accept(&request, &pinned, &sha).await.unwrap().accepted();
    assert_eq!(b.reviews.accept(&request, &pinned, &sha).await.unwrap().accepted(), life::Accepted { review: first.review, again: true });
    let other = request_sha256("pilot", &request.target, "row", Some("high"), None, 600);
    assert_eq!(b.reviews.accept(&request, &pinned, &other).await.unwrap_err().0, "request_id_reused");
}

#[tokio::test]
async fn a_second_review_answers_for_the_first_ones_findings() {
    let b = Bench::new().await;
    let (first, thread) = b.start("q1", None).await;
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![finding("a.txt", "head", 5, 5)], vec![]));
    assert_eq!(b.ended(first).await, "completed");
    let (second, thread) = b.start("q2", Some(first)).await;
    let sent = b.fake.daemon.with(|s| s.calls.iter().rev().find(|(m, _)| m == "turn/start").unwrap().1.clone());
    assert!(sent["input"][0]["text"].as_str().unwrap().contains(&format!("R{first}-F1 [P1]")));
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![], vec![json!({"id": format!("R{first}-F1"), "status": "fixed", "note": "n"})]));
    assert_eq!(b.ended(second).await, "completed");
    assert!(b.field(second, "prior_findings").await.unwrap().contains("\"fixed\""));
    assert_eq!(b.reviews.prior("other", Some(first)).await.unwrap_err().0, "review_no_prior");
}

#[tokio::test]
async fn after_a_restart_what_was_not_sent_ends_and_what_runs_is_watched_and_an_unsaid_end_is_said() {
    let b = Bench::new().await;
    let (running, thread) = b.start("q1", None).await;
    let queued = {
        let request = b.request("q2");
        let pinned = pin(&b.db, &b.repo, "pilot", &request.target).await.unwrap();
        // Accepted, and bot-hq stopped before anything settled it: its guard never ran.
        let taken = b.reviews.accept(&request, &pinned, "h").await.unwrap();
        let review = taken.review;
        std::mem::forget(taken);
        review
    };
    b.refuse_tell.store(true, std::sync::atomic::Ordering::SeqCst);
    // A second bring-up of the area: its own watch over the same records.
    let again = Arc::new(Reviews { db: b.db.clone(), daemons: b.fake.clone(), root: b.reviews.root.clone(), every: Duration::from_millis(20), tell: b.reviews.tell.clone() });
    again.recover().await.unwrap();
    assert_eq!(b.field(queued, "state").await.as_deref(), Some("interrupted"));
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![], vec![]));
    assert_eq!(b.ended(running).await, "completed");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(b.told.lock().unwrap().is_empty());
    b.refuse_tell.store(false, std::sync::atomic::Ordering::SeqCst);
    again.say().await;
    again.say().await;
    let told: Vec<i64> = b.told.lock().unwrap().iter().map(|t| t.review).collect();
    assert_eq!(told, [running, queued], "each said once, oldest first");
}

#[tokio::test]
async fn a_turn_whose_answer_was_lost_is_found_by_its_tag() {
    let b = Bench::new().await;
    b.fake.daemon.with(|s| s.lose.insert("turn/start"));
    let (review, thread) = b.start("q1", None).await;
    assert_eq!(b.field(review, "turn_id").await, None);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b.field(review, "state").await.as_deref(), Some("running"));
    assert!(b.field(review, "turn_id").await.is_some());
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![], vec![]));
    assert_eq!(b.ended(review).await, "completed");
}

#[tokio::test]
async fn a_review_of_a_run_reads_its_branch_against_where_it_branched_from() {
    let b = Bench::new().await;
    git_in(&b.repo, &["branch", "bhq/run-1", &b.head]);
    let task = sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('pilot', 1, 'tasks/001-x.md', 'x', 'running', 'n', 'n')")
        .execute(b.db.pool())
        .await
        .unwrap()
        .last_insert_rowid();
    let run = sqlx::query("INSERT INTO runs (task_id, name_tag, base_commit, branch) VALUES (?, 'run-1', ?, 'bhq/run-1')").bind(task).bind(&b.base).execute(b.db.pool()).await.unwrap().last_insert_rowid();
    let pinned = pin(&b.db, &b.repo, "pilot", &Target::Run { task, run }).await.unwrap();
    assert_eq!((pinned.base.as_deref(), pinned.head.as_str()), (Some(b.base.as_str()), b.head.as_str()));
    assert_eq!(pin(&b.db, &b.repo, "other", &Target::Run { task, run }).await.unwrap_err().0, "review_no_run");
    let file = pin(&b.db, &b.repo, "pilot", &Target::File { path: "c.txt".into(), rev: None }).await.unwrap();
    assert_eq!((file.base, file.focus.as_deref()), (None, Some("c.txt")));
}

/// A native folder holding a project's clone, made as bot-hq makes one.
/// Unix only, as the clone proof's tests are link tests (and a reviewer
/// runs on macOS only): on Windows the canonical temporary path is a
/// `\\?\` one, which Git for Windows refuses as a clone's destination.
#[cfg(unix)]
fn native_with_clone() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (source, _, _) = repo();
    let native = tempfile::tempdir().unwrap();
    let root = native.path().canonicalize().unwrap();
    let clone = root.join("pilot");
    let out = crate::process::command("git").args(["clone", "-q", "--no-local"]).arg(source.path()).arg(&clone).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    (native, root, clone)
}

#[cfg(unix)]
#[test]
fn only_the_projects_own_clone_is_read() {
    let (_native, root, clone) = native_with_clone();
    own_clone(&root, &clone).unwrap();
    // A clone reached through a link: the link's target is another repository.
    std::os::unix::fs::symlink(&clone, root.join("linked")).unwrap();
    assert_eq!(own_clone(&root, &root.join("linked")).unwrap_err().0, "review_no_clone");
    // A `.git` that is a file leading elsewhere.
    let other = root.join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join(".git"), format!("gitdir: {}\n", clone.join(".git").display())).unwrap();
    assert_eq!(own_clone(&root, &other).unwrap_err().0, "review_no_clone");
    // A folder inside the clone: git would take the clone above it.
    std::fs::create_dir(clone.join("sub")).unwrap();
    std::fs::create_dir(clone.join("sub/.git")).unwrap();
    assert_eq!(own_clone(&root, &clone.join("sub")).unwrap_err().0, "review_no_clone");
    // Objects borrowed from another store.
    std::fs::write(clone.join(".git/objects/info/alternates"), "/elsewhere/objects\n").unwrap();
    let refused = own_clone(&root, &clone).unwrap_err();
    assert!(refused.0 == "review_no_clone" && refused.1.contains("alternates"), "{refused:?}");
}

#[test]
fn git_runs_with_nothing_of_the_environment_that_selects_a_repository() {
    let (dir, _, head) = repo();
    let command = git_command(dir.path());
    let set: BTreeMap<String, Option<String>> =
        command.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
    for (name, value) in [("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_NO_REPLACE_OBJECTS", "1"), ("GIT_NO_LAZY_FETCH", "1")] {
        assert_eq!(set.get(name).cloned().flatten().as_deref(), Some(value), "{name}");
    }
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if name.starts_with("GIT_") && !set.contains_key(&name) {
            panic!("{name} is passed on to git");
        }
    }
    // A replace object is not honoured: the head reads as it was committed.
    let base = git_in(dir.path(), &["rev-parse", "HEAD~1"]);
    git_in(dir.path(), &["replace", &head, &base]);
    assert_eq!(tree_of(dir.path(), &head).unwrap(), git_in(dir.path(), &["--no-replace-objects", "rev-parse", &format!("{head}^{{tree}}")]));
}

#[test]
fn the_pins_hold_the_trees_and_the_patchs_digest_and_the_copy_must_match_them() {
    let (dir, base, head) = repo();
    let pinned = range(dir.path(), &base, &head);
    assert_eq!(pinned.head_tree, git_in(dir.path(), &["rev-parse", &format!("{head}^{{tree}}")]));
    assert_eq!(pinned.base_tree.as_deref(), Some(git_in(dir.path(), &["rev-parse", &format!("{base}^{{tree}}")]).as_str()));
    let digest = pinned.patch_sha256.clone().unwrap();
    assert_eq!(digest.len(), 64);
    let out = tempfile::tempdir().unwrap();
    let patch = {
        snapshot(dir.path(), &pinned, &out.path().join("1")).unwrap();
        std::fs::read(out.path().join("1/input/patch.diff")).unwrap()
    };
    assert_eq!(format!("{:x}", Sha256::digest(&patch)), digest, "the copy's patch is the pinned one");
    let mut other = pinned.clone();
    other.patch_sha256 = Some("0".repeat(64));
    assert_eq!(snapshot(dir.path(), &other, &out.path().join("2")).unwrap_err().0, "review_pin_changed");
    assert!(!out.path().join("2").exists());
    let file = pinned_file(dir.path());
    assert_eq!((file.base_tree, file.patch_sha256), (None, None));
}

fn pinned_file(dir: &Path) -> Pinned {
    let head = git_in(dir, &["rev-parse", "HEAD"]);
    pinned(dir, Target::File { path: "c.txt".into(), rev: None }, None, head, Some("c.txt".into())).unwrap()
}

#[tokio::test]
async fn a_claude_codes_run_is_read_on_the_branch_its_worktree_is_on() {
    let b = Bench::new().await;
    let task = sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('pilot', 1, 'tasks/001-x.md', 'x', 'running', 'n', 'n')")
        .execute(b.db.pool())
        .await
        .unwrap()
        .last_insert_rowid();
    let run_of = |name: &'static str, runtime: &'static str, own: Option<String>| {
        let (db, base) = (b.db.clone(), b.base.clone());
        async move {
            sqlx::query("INSERT INTO runs (task_id, name_tag, base_commit, runtime, own_worktree) VALUES (?, ?, ?, ?, ?)")
                .bind(task)
                .bind(name)
                .bind(base)
                .bind(runtime)
                .bind(own)
                .execute(db.pool())
                .await
                .unwrap()
                .last_insert_rowid()
        }
    };
    // Claude Code's `-w <name>` branch, with no worktree recorded.
    git_in(&b.repo, &["branch", "worktree-run-2", &b.head]);
    let run = run_of("run-2", "claude_code", None).await;
    let pinned = pin(&b.db, &b.repo, "pilot", &Target::Run { task, run }).await.unwrap();
    assert_eq!((pinned.base.as_deref(), pinned.head.as_str()), (Some(b.base.as_str()), b.head.as_str()));
    // A Claude Code run whose own worktree is on another branch: that branch.
    let worktree = b.repo.join(".claude/worktrees/run-3");
    git_in(&b.repo, &["worktree", "add", "-q", "-b", "moved-on", worktree.to_str().unwrap(), &b.base]);
    std::fs::write(worktree.join("z.txt"), "z\n").unwrap();
    git_in(&worktree, &["add", "z.txt"]);
    git_in(&worktree, &["commit", "-qm", "z"]);
    let moved = git_in(&worktree, &["rev-parse", "HEAD"]);
    let run = run_of("run-3", "claude_code", Some(worktree.to_string_lossy().into_owned())).await;
    assert_eq!(pin(&b.db, &b.repo, "pilot", &Target::Run { task, run }).await.unwrap().head, moved);
    // A Codex run's branch is bot-hq's own; one that is not there is refused.
    let run = run_of("run-4", "codex", None).await;
    assert_eq!(pin(&b.db, &b.repo, "pilot", &Target::Run { task, run }).await.unwrap_err().0, "review_unknown_rev");
    git_in(&b.repo, &["branch", "bhq/run-4", &b.head]);
    assert_eq!(pin(&b.db, &b.repo, "pilot", &Target::Run { task, run }).await.unwrap().head, b.head);
}

/// Add a background command to the review's thread, as the reviewer's own shell would leave one.
fn leave_command(b: &Bench, thread: &str) {
    b.fake.daemon.with(|s| s.threads.get_mut(thread).unwrap().terminals.push("p-1".into()));
}

#[tokio::test]
async fn a_completed_turn_is_judged_only_once_every_command_of_it_has_ended() {
    let b = Bench::new().await;
    let (review, thread) = b.start("q1", None).await;
    let dir = PathBuf::from(b.field(review, "snapshot_path").await.unwrap());
    leave_command(&b, &thread);
    b.fake.daemon.with(|s| s.stubborn = true);
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![finding("a.txt", "head", 5, 5)], vec![]));
    assert!(!b.reviews.look(review).await.unwrap(), "judged with a command still listed");
    assert_eq!(b.field(review, "state").await.as_deref(), Some("stopping"));
    assert!(dir.exists() && b.fake.daemon.with(|s| s.archived.is_empty()), "the folder or the thread went before the rest was seen");
    assert!(b.fake.daemon.calls_of("thread/backgroundTerminals/terminate") >= 1);
    // A minute on, the stop is said to be unconfirmed, and the review stays open.
    sqlx::query("UPDATE reviews SET stop_asked_at = '2000-01-01T00:00:00.000Z' WHERE id = ?").bind(review).execute(b.db.pool()).await.unwrap();
    assert!(!b.reviews.look(review).await.unwrap());
    assert_eq!((b.field(review, "state").await.as_deref(), b.field(review, "because").await.as_deref()), (Some("stopping"), Some("stop_unconfirmed")));
    assert!(b.field(review, "ended_at").await.is_none() && b.fake.daemon.with(|s| s.archived.is_empty()));
    // The command ends: the answer is judged.
    b.fake.daemon.with(|s| s.stubborn = false);
    assert_eq!(b.ended(review).await, "completed");
    assert!(!dir.exists());
    assert_eq!(b.fake.daemon.with(|s| s.archived.clone()), [thread]);
}

#[tokio::test]
async fn a_stop_written_before_a_restart_is_asked_again_by_the_exact_turn() {
    let b = Bench::new().await;
    // The first bring-up looks once, and is gone before it looks again.
    let first = Arc::new(Reviews { db: b.db.clone(), daemons: b.fake.clone(), root: b.reviews.root.clone(), every: Duration::from_secs(3600), tell: b.reviews.tell.clone() });
    let request = b.request("q1");
    let pinned = pin(&b.db, &b.repo, "pilot", &request.target).await.unwrap();
    let taken = first.accept(&request, &pinned, "h1").await.unwrap();
    let review = taken.review;
    first.dispatch(taken, &b.repo, &[]).await.unwrap();
    let thread = b.field(review, "thread_id").await.unwrap();
    let turn = b.fake.daemon.thread(&thread).turns[0].id.clone();
    // bot-hq stopped between writing the stop and sending it.
    sqlx::query("UPDATE reviews SET state = 'stopping', stop_asked_at = ?, deadline_at = '2000-01-01T00:00:00.000Z' WHERE id = ?").bind(now_text()).bind(review).execute(b.db.pool()).await.unwrap();
    leave_command(&b, &thread);
    let again = Arc::new(Reviews { db: b.db.clone(), daemons: b.fake.clone(), root: b.reviews.root.clone(), every: Duration::from_millis(20), tell: b.reviews.tell.clone() });
    again.recover().await.unwrap();
    assert_eq!(b.ended(review).await, "timed_out");
    let asked = b.fake.daemon.with(|s| s.calls.iter().filter(|(m, _)| m == "turn/interrupt").map(|(_, p)| p["turnId"].as_str().unwrap().to_string()).collect::<Vec<_>>());
    assert!(!asked.is_empty() && asked.iter().all(|t| *t == turn), "{asked:?}");
    assert!(b.fake.daemon.thread(&thread).terminals.is_empty(), "a command outlived the review");
}

fn now_text() -> String {
    crate::native::db::now()
}

#[tokio::test]
async fn a_dispatch_dropped_part_way_is_settled_without_a_restart_and_never_sent_twice() {
    let b = Bench::new().await;
    // Dropped while the daemon is being made ready: nothing was sent, the review ends.
    let (reached, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    *b.fake.ready_pause.lock().unwrap() = Some((reached.clone(), release.clone()));
    let request = b.request("q1");
    let pinned = pin(&b.db, &b.repo, "pilot", &request.target).await.unwrap();
    let accepted = b.reviews.accept(&request, &pinned, "h1").await.unwrap();
    let reviews = b.reviews.clone();
    let (repo, review) = (b.repo.clone(), accepted.review);
    let call = tokio::spawn(async move { reviews.dispatch(accepted, &repo, &[]).await });
    reached.notified().await;
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    assert_eq!(b.ended(review).await, "interrupted");
    assert_eq!(b.field(review, "because").await.as_deref(), Some("dispatch_lost"));
    *b.fake.ready_pause.lock().unwrap() = None;

    // Dropped while the turn is being asked: the turn is found by its tag, never asked again.
    let (reached, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    b.fake.daemon.with(|s| s.pause = Some(("turn/start", reached.clone(), release.clone())));
    let request = b.request("q2");
    let accepted = b.reviews.accept(&request, &pinned, "h2").await.unwrap();
    let reviews = b.reviews.clone();
    let (repo, review) = (b.repo.clone(), accepted.review);
    let call = tokio::spawn(async move { reviews.dispatch(accepted, &repo, &[]).await });
    reached.notified().await;
    call.abort();
    let _ = call.await;
    assert_eq!(b.field(review, "state").await.as_deref(), Some("dispatching"));
    // The turn never reached the daemon: after a minute it is not coming.
    sqlx::query("UPDATE reviews SET created_at = '2000-01-01T00:00:00.000Z' WHERE id = ?").bind(review).execute(b.db.pool()).await.unwrap();
    assert_eq!(b.ended(review).await, "interrupted");
    assert_eq!(b.field(review, "because").await.as_deref(), Some("not_admitted"));
    // The one ask was held before the fake took it (it records what it answers): none came after.
    assert_eq!(b.fake.daemon.calls_of("turn/start"), 0, "the turn was asked again");
}

#[tokio::test]
async fn a_turn_started_by_an_answer_without_its_id_is_found_by_its_tag() {
    let b = Bench::new().await;
    b.fake.daemon.with(|s| s.garble.insert("turn/start"));
    let (review, thread) = b.start("q1", None).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b.field(review, "state").await.as_deref(), Some("running"));
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![], vec![]));
    assert_eq!(b.ended(review).await, "completed");
    assert_eq!(b.fake.daemon.calls_of("turn/start"), 1);
}

#[cfg(unix)]
#[test]
fn a_clone_whose_object_store_is_linked_elsewhere_is_refused() {
    let (_native, root, clone) = native_with_clone();
    let (elsewhere, _, _) = repo();
    let objects = clone.join(".git/objects");
    // The whole store a link to another repository's.
    std::fs::rename(&objects, clone.join(".git/objects-own")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join(".git/objects"), &objects).unwrap();
    let refused = own_clone(&root, &clone).unwrap_err();
    assert!(refused.0 == "review_no_clone" && refused.1.contains("object store"), "{refused:?}");
    std::fs::remove_file(&objects).unwrap();
    std::fs::rename(clone.join(".git/objects-own"), &objects).unwrap();
    own_clone(&root, &clone).unwrap();
    // Its pack folder, or one object, a link.
    let pack = objects.join("pack");
    std::fs::rename(&pack, objects.join("pack-own")).unwrap();
    std::os::unix::fs::symlink(objects.join("pack-own"), &pack).unwrap();
    assert_eq!(own_clone(&root, &clone).unwrap_err().0, "review_no_clone");
    std::fs::remove_file(&pack).unwrap();
    std::fs::rename(objects.join("pack-own"), &pack).unwrap();
    std::fs::create_dir_all(objects.join("ab")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join(".git/HEAD"), objects.join("ab/cdef")).unwrap();
    assert_eq!(own_clone(&root, &clone).unwrap_err().0, "review_no_clone");
}

#[tokio::test]
async fn a_review_accepted_by_a_call_cancelled_at_any_point_is_never_left_queued() {
    let b = Bench::new().await;
    // A database on disk: an in-memory one lives in its one connection, which a cancelled query may close.
    let dir = tempfile::tempdir().unwrap();
    let db = NativeDb::open(&dir.path().join("native/native.db")).await.unwrap();
    let reviews = Arc::new(Reviews { db: db.clone(), daemons: b.fake.clone(), root: b.reviews.root.clone(), every: Duration::from_millis(20), tell: None });
    let pinned = pin(&b.db, &b.repo, "pilot", &b.request("x").target).await.unwrap();
    // The second round's writes are held back until every call is cancelled, as a starved
    // machine holds them back: each lands after its caller is gone.
    for (round, writes_held) in [("c", false), ("late", true)] {
        let requests: Vec<Request> = (0..24).map(|n| b.request(&format!("{round}{n}"))).collect();
        let (reviews, pinned, their_db) = (reviews.clone(), pinned.clone(), db.clone());
        let calls = std::thread::spawn(move || cancelled_calls(reviews, pinned, requests, their_db, writes_held));
        if let Err(failed) = tokio::task::spawn_blocking(move || calls.join()).await.unwrap() {
            std::panic::resume_unwind(failed);
        }
        let count = |sql: &str| {
            let sql = sql.replace("{round}", round);
            let db = db.clone();
            async move { sqlx::query_scalar::<_, i64>(&sql).fetch_one(db.pool()).await.unwrap() }
        };
        // Nothing the calls set going is left, so nothing can settle a review from now on.
        assert_eq!(count("SELECT COUNT(*) FROM reviews WHERE ended_at IS NULL").await, 0, "an accepted review was left open with nothing to settle it ({round})");
        let written = count("SELECT COUNT(*) FROM reviews WHERE request_id LIKE '{round}%'").await;
        let settled = count("SELECT COUNT(*) FROM reviews WHERE request_id LIKE '{round}%' AND because = 'dispatch_lost'").await;
        assert_eq!(written, settled, "every review written was settled ({round})");
        assert!(written > 0, "no cancellation came after the write: the case was not reached ({round})");
    }
}

/// Make each request with a call to [`Reviews::accept`] that is cancelled
/// at a moment of its own, on a runtime of their own, and return once
/// nothing they set going is left on it: no write, no guard's settling, no
/// connection on its way back to the pool. A count of open reviews taken
/// any sooner can read zero before a write that is still to come (feedback
/// #209).
fn cancelled_calls(reviews: Arc<Reviews>, pinned: Pinned, requests: Vec<Request>, db: NativeDb, writes_held: bool) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let held = match writes_held {
            true => {
                let mut held = db.begin_writing().await.unwrap();
                sqlx::query("UPDATE reviews SET state = state WHERE 0").execute(&mut *held).await.unwrap();
                Some(held)
            }
            false => None,
        };
        for (n, request) in (0u64..).zip(requests) {
            let (reviews, pinned) = (reviews.clone(), pinned.clone());
            let call = tokio::spawn(async move {
                let taken = reviews.accept(&request, &pinned, "h").await;
                // Cancelled before the answer is used: the guard it carries goes with it.
                std::future::pending::<()>().await;
                drop(taken);
            });
            // Cancelled at a moment of its own each time: before the lookup, during it, during the
            // write, after the write and before its answer is read, after that.
            tokio::time::sleep(Duration::from_micros(500 * n)).await;
            call.abort();
            let _ = call.await;
        }
        if let Some(held) = held {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                held.commit().await.unwrap();
            });
        }
        let limit = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let alive = tokio::runtime::Handle::current().metrics().num_alive_tasks();
            if alive == 0 {
                break;
            }
            assert!(std::time::Instant::now() < limit, "{alive} task(s) the cancelled calls set going still ran after 60 s");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
}

#[tokio::test]
async fn a_recorded_turn_the_listing_does_not_show_is_stopped_by_its_id_and_ended_unobserved() {
    let b = Bench::new().await;
    let (review, _) = b.start("q1", None).await;
    let past = (chrono::Utc::now() - chrono::Duration::seconds(10)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    sqlx::query("UPDATE reviews SET turn_id = 'tu-gone', deadline_at = ? WHERE id = ?").bind(&past).bind(review).execute(b.db.pool()).await.unwrap();
    assert!(!b.reviews.look(review).await.unwrap());
    assert_eq!((b.field(review, "state").await.as_deref(), b.field(review, "because").await.as_deref()), (Some("stopping"), Some("deadline")));
    let asked = b.fake.daemon.with(|s| s.calls.iter().any(|(m, p)| m == "turn/interrupt" && p["turnId"] == "tu-gone"));
    assert!(asked, "the recorded turn was not asked to stop");
    sqlx::query("UPDATE reviews SET deadline_at = '2000-01-01T00:00:00.000Z' WHERE id = ?").bind(review).execute(b.db.pool()).await.unwrap();
    assert_eq!(b.ended(review).await, "interrupted");
    assert_eq!(b.field(review, "because").await.as_deref(), Some("unobservable"));
    assert!(b.fake.daemon.with(|s| s.archived.is_empty()), "archived on the assumption that it stopped");
}

#[tokio::test]
async fn a_turn_stopped_at_its_deadline_that_completes_after_is_timed_out_and_never_judged() {
    let b = Bench::new().await;
    let (review, thread) = b.start("q1", None).await;
    b.fake.daemon.with(|s| s.stubborn = true);
    sqlx::query("UPDATE reviews SET deadline_at = '2000-01-01T00:00:00.000Z' WHERE id = ?").bind(review).execute(b.db.pool()).await.unwrap();
    assert!(!b.reviews.look(review).await.unwrap());
    assert_eq!(b.field(review, "because").await.as_deref(), Some("deadline"));
    b.fake.daemon.with(|s| s.stubborn = false);
    b.fake.daemon.answer_turn(&thread, "completed", &answer(vec![finding("a.txt", "head", 5, 5)], vec![]));
    assert_eq!(b.ended(review).await, "timed_out");
    assert_eq!((b.field(review, "because").await.as_deref(), b.field(review, "findings").await), (Some("deadline"), None));
    assert!(b.field(review, "raw").await.unwrap().contains("a.txt"), "the late answer is kept to read");
    assert!(b.field(review, "snapshot_path").await.is_some());
}
