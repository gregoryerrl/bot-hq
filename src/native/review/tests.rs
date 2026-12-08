use super::life::{DoneSeen, Request, Reviews, Tell};
use super::*;
use crate::native::codex::fake::FakeDaemons;
use crate::native::db::NativeDb;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn git_in(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git").current_dir(repo).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository with a base commit and a head commit: `a.txt` changed,
/// `b.txt` deleted, `c.txt` added, a symlink kept as it was.
fn repo() -> (tempfile::TempDir, String, String) {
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

fn range(base: &str, head: &str) -> Pinned {
    Pinned { target: Target::Range { base: base.into(), head: head.into() }, base: Some(base.into()), head: head.into(), focus: None }
}

#[test]
fn a_snapshot_holds_the_head_tree_the_changed_base_files_and_the_patch_and_nothing_it_cannot_check() {
    let (dir, base, head) = repo();
    let out = tempfile::tempdir().unwrap();
    let snap = out.path().join("1");
    let manifest = snapshot(dir.path(), &range(&base, &head), &snap).unwrap();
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
    assert_eq!(snapshot(dir.path(), &range(&base, &head), &snap).unwrap_err().0, "review_snapshot_failed");
}

#[cfg(unix)]
#[test]
fn a_sealed_snapshot_changes_its_fingerprint_when_anything_in_it_changes() {
    let (dir, base, head) = repo();
    let out = tempfile::tempdir().unwrap();
    let snap = out.path().join("1");
    snapshot(dir.path(), &range(&base, &head), &snap).unwrap();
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
    let out = tempfile::tempdir().unwrap();
    assert_eq!(snapshot(dir.path(), &range(&base, &head), &out.path().join("1")).unwrap_err().0, "review_too_large");
    assert!(!out.path().join("1").exists(), "a refused snapshot wrote something");
    assert_eq!(commit_of(dir.path(), "nope").unwrap_err().0, "review_unknown_rev");
    assert_eq!(commit_of(dir.path(), "--all").unwrap_err().0, "review_bad_rev");
    assert_eq!(commit_of(dir.path(), "HEAD~2").unwrap(), base);
}

fn manifest_of(dir: &Path, base: &str, head: &str) -> Manifest {
    let out = tempfile::tempdir().unwrap();
    snapshot(dir, &range(base, head), &out.path().join("1")).unwrap()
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
    let text = prompt(&range(&base, &head), &manifest, &prior);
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
        let accepted = self.reviews.accept(&request, &pinned, &sha).await.unwrap();
        let prior = self.reviews.prior("pilot", prior).await.unwrap();
        self.reviews.dispatch(accepted.review, &self.repo, &prior).await.unwrap();
        let thread = self.field(accepted.review, "thread_id").await.unwrap_or_default();
        (accepted.review, thread)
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
    let first = b.reviews.accept(&request, &pinned, &sha).await.unwrap();
    assert_eq!(b.reviews.accept(&request, &pinned, &sha).await.unwrap(), life::Accepted { review: first.review, again: true });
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
        b.reviews.accept(&request, &pinned, "h").await.unwrap().review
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
