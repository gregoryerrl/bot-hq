//! One sender per restart: the detached watch, or the supervisor standing in
//! for a watch that is gone. A locked claim file decides which; a claim
//! nobody locks is taken over unless its sender may have posted. Credentials
//! stay in memory and the production destination is fixed; neither is taken
//! from a task brief.
use super::record::{exclusive, open_regular, Milestone, Record};
use anyhow::{bail, ensure, Context, Result};
use futures::StreamExt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const ENDPOINT: &str = "https://api.pushover.net/1/messages.json";

struct Keys {
    token: String,
    user: String,
}

fn keys(path: &Path) -> Result<Keys> {
    let mut text = String::new();
    open_regular(path)
        .context("could not open restart alarm settings")?
        .take(16385)
        .read_to_string(&mut text)
        .context("could not read restart alarm settings")?;
    ensure!(text.len() <= 16384, "restart alarm settings exceed 16 KiB");
    let mut token = None;
    let mut user = None;
    for line in text.lines().map(str::trim) {
        let Some((name, raw)) = line.strip_prefix("export ").unwrap_or(line).split_once('=') else {
            continue;
        };
        let slot = match name.trim() {
            "PUSHOVER_TOKEN" => &mut token,
            "PUSHOVER_USER" => &mut user,
            _ => continue,
        };
        let value = raw.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        ensure!(
            slot.is_none() && !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric()),
            "invalid or duplicate restart alarm credential"
        );
        *slot = Some(value.to_owned());
    }
    Ok(Keys {
        token: token.context("restart alarm application key is missing")?,
        user: user.context("restart alarm recipient key is missing")?,
    })
}

pub(super) fn configured(
    setting: Option<&str>,
    requested: Option<bool>,
) -> Result<Option<PathBuf>> {
    if requested == Some(false) {
        return Ok(None);
    }
    let Some(value) = setting.filter(|s| !s.is_empty()) else {
        ensure!(
            requested != Some(true),
            "configure restart_alarm_env before requesting an alarm"
        );
        return Ok(None);
    };
    let path = crate::paths::expand_tilde(value)?;
    ensure!(
        path.is_absolute(),
        "restart alarm settings need an absolute path"
    );
    keys(&path)?;
    Ok(Some(path))
}

pub(super) fn recovery(record: &Record, attempt: &super::handover::Attempt) -> String {
    // The fallback expression works for the normal data home and for a user
    // running with their custom BOT_HQ_DATA_DIR, without embedding a username.
    format!(
        r#""${{BOT_HQ_DATA_DIR:-$HOME/.bot-hq}}/.local/restarts/{}/bot-hq" restart-recover {} {}"#,
        record.id, attempt.id, attempt.sha256
    )
}

pub(super) fn message(
    record: &Record,
    attempt: &super::handover::Attempt,
    steps: &[Milestone],
) -> String {
    compose(
        format!("bot-hq is down after restart {}.", record.id),
        recovery(record, attempt),
        steps,
    )
}

/// The kept build runs and serves sessions, but its planner did not open.
/// No recovery command: it would refuse beside the running app.
pub(super) fn degraded_message(record: &Record, steps: &[Milestone]) -> String {
    compose(
        format!(
            "bot-hq is up without its planner after restart {}: sessions work, native tasks do not.",
            record.id
        ),
        "Read restart_status in bot-hq for the reason.".into(),
        steps,
    )
}

fn compose(first: String, command: String, steps: &[Milestone]) -> String {
    let mut lines = vec![first];
    // Only host milestone names and times go to the provider. Review text,
    // paths, git output, error detail and credentials never enter this message.
    let allowed = [
        "build-finished",
        "main-moved",
        "go",
        "app-gone-without-go",
        "planner-backed-up",
        "classic-backed-up",
        "rehearsed",
        "rehearsal-failed",
        "swapped",
        "candidate-launched",
        "candidate-gone",
        "candidate-unready",
        "candidate-replaced",
        "restored",
        "launched-old",
        "old-gone",
        "old-unready",
        "old-replaced",
        "db-kept-for-decision",
        "db-restored-by-choice",
        "restore-failed",
        "window-passed",
        "schemas-unexpected",
        "old-ready-late",
        "old-degraded",
        "candidate-serving-unsupervised",
        "crashed-after-window",
        "supervisor-failed",
    ];
    let mut used = lines[0].len() + command.len() + 2;
    let mut reached = Vec::new();
    for s in steps
        .iter()
        .rev()
        .filter(|s| allowed.contains(&s.step.as_str()))
    {
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(&s.at) else {
            continue;
        };
        let entry = format!("{} {}", at.to_utc().format("%H:%M:%S UTC"), s.step);
        if used + entry.len() + 1 > 1024 {
            break;
        }
        used += entry.len() + 1;
        reached.push(entry);
    }
    lines.extend(reached.into_iter().rev());
    lines.push(command);
    lines.join("\n")
}

enum Reply {
    Accepted,
    Retry(String),
    Rejected(String),
    Unknown,
}

pub(super) struct Pushover {
    client: reqwest::Client,
    url: String,
}
impl Pushover {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .build()?,
            url: ENDPOINT.into(),
        })
    }

    async fn post(&self, keys: &Keys, body: &str) -> Reply {
        let result = self
            .client
            .post(&self.url)
            .form(&[
                ("token", keys.token.as_str()),
                ("user", keys.user.as_str()),
                ("title", "bot-hq did not come back"),
                ("message", body),
                ("priority", "2"),
                ("retry", "30"),
                ("expire", "3600"),
                ("sound", "persistent"),
            ])
            .send()
            .await;
        let response = match result {
            Ok(r) => r,
            Err(e) if e.is_connect() => return Reply::Retry("connection failed".into()),
            // The provider may already have accepted a request whose response was lost.
            Err(_) => return Reply::Unknown,
        };
        let code = response.status().as_u16();
        if code == 429 || code >= 500 {
            return Reply::Retry(format!("HTTP {code}"));
        }
        if !(200..300).contains(&code) {
            return Reply::Rejected(format!("HTTP {code}"));
        }
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else {
                return Reply::Unknown;
            };
            if bytes.len() + chunk.len() > 8192 {
                return Reply::Unknown;
            }
            bytes.extend_from_slice(&chunk);
        }
        match serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|v| v["status"].as_i64())
        {
            Some(1) => Reply::Accepted,
            Some(0) => Reply::Rejected("provider refused the request".into()),
            _ => Reply::Unknown,
        }
    }
}

#[derive(Default)]
pub(super) struct Sender {
    /// The claim, locked for as long as this sender lives: a claim nobody
    /// locks was left by a sender that died.
    claim: Option<File>,
    tries: u8,
    done: bool,
}

/// Take the single-sender claim. `None`: another sender holds it, or a
/// sender died after it may have posted, so nothing is sent again.
fn claim(record: &Record) -> Result<Option<File>> {
    let path = record.dir.join("alarm.claim");
    let mut file = match OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&path)?;
            ensure!(file.metadata()?.is_file(), "invalid restart alarm claim");
            file
        }
        Err(e) => return Err(e.into()),
    };
    if !exclusive(&file, false)? {
        return Ok(None); // its sender is alive
    }
    let mut held = String::new();
    file.read_to_string(&mut held)?;
    if held.lines().any(|line| line.starts_with("try ")) {
        return Ok(None); // the provider may already have it
    }
    file.set_len(0)?;
    file.seek(io::SeekFrom::Start(0))?;
    writeln!(file, "{}", std::process::id())?;
    file.sync_all()?;
    File::open(&record.dir)?.sync_all()?;
    Ok(Some(file))
}

// The durable claim prevents a second sender. Once it exists, loss of
// ordinary history must not disable the independent emergency observer.
fn report(record: &Record, step: &str, detail: &str) {
    if let Err(error) = record.try_mark(step, detail) {
        eprintln!("restart watch could not persist {step}: {error:#}");
    }
}

impl Sender {
    /// True means this watch is finished. False means the app came up or
    /// observation became inconclusive; the same watch can keep monitoring.
    pub(super) async fn send(
        &mut self,
        record: &Record,
        path: &Path,
        transport: &Pushover,
        body: &str,
        retry_after: Duration,
        eligible: impl Fn() -> Result<bool>,
    ) -> Result<bool> {
        if self.done {
            return Ok(true);
        }
        if !eligible()? {
            return Ok(false);
        }
        if self.claim.is_none() {
            match claim(record)? {
                Some(file) => self.claim = Some(file),
                None => {
                    self.done = true;
                    return Ok(true);
                }
            }
        }
        let credentials = match keys(path) {
            Ok(keys) => keys,
            Err(_) => {
                report(record, "alarm-failed", "credentials unavailable");
                self.done = true;
                return Ok(true);
            }
        };
        while self.tries < 3 {
            if !eligible()? {
                return Ok(false);
            }
            report(record, "alarm-try", &(self.tries + 1).to_string());
            if !eligible()? {
                report(record, "alarm-deferred", "application state changed");
                return Ok(false);
            }
            // Recorded in the claim before the post: a sender taking over a
            // dead one's claim must not post what the provider may hold.
            if let Some(file) = self.claim.as_mut() {
                writeln!(file, "try {}", self.tries + 1)?;
                file.sync_all()?;
            }
            self.tries += 1;
            match transport.post(&credentials, body).await {
                Reply::Accepted => report(record, "alarm-sent", "provider accepted the emergency"),
                Reply::Rejected(reason) => report(record, "alarm-failed", &reason),
                Reply::Unknown => report(
                    record,
                    "alarm-unknown",
                    "provider acceptance could not be confirmed",
                ),
                Reply::Retry(reason) if self.tries < 3 => {
                    report(record, "alarm-retrying", &reason);
                    tokio::time::sleep(retry_after).await;
                    continue;
                }
                Reply::Retry(reason) => report(record, "alarm-failed", &reason),
            }
            self.done = true;
            return Ok(true);
        }
        bail!("restart alarm retry count is exhausted")
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::restart::{
        handover::Attempt,
        procs::Process,
        record::{Owner, Recipient, Request},
        repository::Revision,
    };
    use http_body_util::{BodyExt, Full};
    use hyper::{body::Bytes, service::service_fn, Response};
    use hyper_util::rt::TokioIo;
    use std::sync::{Arc, Mutex};

    pub(in crate::restart) struct Bench {
        _home: tempfile::TempDir,
        pub(in crate::restart) record: Record,
        pub(in crate::restart) attempt: Attempt,
        path: PathBuf,
    }
    impl Bench {
        pub(in crate::restart) fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let path = home.path().join("fixture.env");
            std::fs::write(
                &path,
                "export PUSHOVER_USER='fixtureuser'\nPUSHOVER_TOKEN=\"fixtureapp\"\n",
            )
            .unwrap();
            let owner = Owner::take(home.path()).unwrap();
            let record = owner
                .schedule(&Request {
                    revision: Revision {
                        commit: "a".repeat(40),
                        branch: "fixture".into(),
                        review: "private review note".into(),
                    },
                    main_repo: home.path().join("repo"),
                    main_from: "b".repeat(40),
                    running_build: "bbbbbbb".into(),
                    requested_by: Recipient {
                        session: "s-test".into(),
                        participant: 1,
                        slug: "driver".into(),
                    },
                    also_wake: vec![],
                    request_id: None,
                    max_wait_secs: 60,
                    alarm_env: Some(path.clone()),
                    schema_change: None,
                })
                .unwrap();
            let attempt = Attempt::seal(
                &owner,
                &record,
                Process::current().unwrap(),
                vec![],
                "b".repeat(64),
                "a".repeat(64),
            )
            .unwrap();
            Self {
                _home: home,
                record,
                attempt,
                path,
            }
        }
    }

    pub(in crate::restart) async fn receiver(
        replies: Vec<(u16, &'static str)>,
    ) -> (Pushover, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let worker = tokio::spawn(async move {
            let bodies = Arc::new(Mutex::new(Vec::new()));
            for (status, reply) in replies {
                let (stream, _) = listener.accept().await.unwrap();
                let saved = bodies.clone();
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
                            let saved = saved.clone();
                            async move {
                                assert_eq!(req.uri().path(), "/messages");
                                let bytes = req.into_body().collect().await.unwrap().to_bytes();
                                saved
                                    .lock()
                                    .unwrap()
                                    .push(String::from_utf8(bytes.to_vec()).unwrap());
                                Ok::<_, std::convert::Infallible>(
                                    Response::builder()
                                        .status(status)
                                        .body(Full::new(Bytes::from_static(reply.as_bytes())))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await
                    .unwrap();
            }
            Arc::try_unwrap(bodies).unwrap().into_inner().unwrap()
        });
        (
            Pushover {
                client: reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(2))
                    .build()
                    .unwrap(),
                url: format!("http://{addr}/messages"),
            },
            worker,
        )
    }

    #[test]
    fn settings_default_to_configured_only_and_message_has_a_complete_recovery_command() {
        let b = Bench::new();
        assert_eq!(
            configured(b.path.to_str(), None).unwrap(),
            Some(b.path.clone())
        );
        assert!(configured(None, Some(true)).is_err());
        assert!(configured(b.path.to_str(), Some(false)).unwrap().is_none());
        let steps: Vec<_> = (0..100)
            .map(|_| Milestone {
                step: "candidate-gone".into(),
                at: "2026-12-02T03:00:00Z".into(),
                detail: "private diagnostic".into(),
            })
            .collect();
        let body = message(&b.record, &b.attempt, &steps);
        assert!(
            body.len() <= 1024
                && body.ends_with(&b.attempt.sha256)
                && body.contains("restart-recover")
        );
        assert!(!body.contains("private") && !body.contains("fixtureapp"));
        std::fs::write(
            &b.path,
            "PUSHOVER_TOKEN=first\nPUSHOVER_TOKEN=second\nPUSHOVER_USER=third",
        )
        .unwrap();
        assert!(configured(b.path.to_str(), None).is_err());
    }

    #[test]
    fn a_schema_change_s_steps_are_named_without_their_details() {
        let b = Bench::new();
        let steps: Vec<_> = [
            "classic-backed-up",
            "rehearsed",
            "rehearsal-failed",
            "schemas-unexpected",
            "db-kept-for-decision",
            "restore-failed",
            "db-restored-by-choice",
        ]
        .iter()
        .map(|step| Milestone {
            step: (*step).into(),
            at: "2026-12-03T03:00:00Z".into(),
            detail: "private detail".into(),
        })
        .collect();
        let body = message(&b.record, &b.attempt, &steps);
        for step in &steps {
            assert!(body.contains(&format!("03:00:00 UTC {}\n", step.step)), "{body}");
        }
        assert!(!body.contains("private"), "{body}");
    }

    #[test]
    fn a_degraded_alarm_says_bot_hq_is_up_and_carries_no_reason_or_command() {
        let b = Bench::new();
        let steps = vec![Milestone {
            step: "old-degraded".into(),
            at: "2026-12-03T03:00:00Z".into(),
            detail: "private planner reason".into(),
        }];
        let body = degraded_message(&b.record, &steps);
        assert!(
            body.starts_with("bot-hq is up without its planner"),
            "{body}"
        );
        assert!(body.contains("03:00:00 UTC old-degraded"), "{body}");
        assert!(!body.contains("private") && !body.contains("restart-recover"));
        assert!(body.len() <= 1024);
    }

    #[tokio::test]
    async fn concurrent_watches_post_one_emergency_and_record_acceptance() {
        let b = Bench::new();
        let (transport, server) = receiver(vec![(200, r#"{"status":1}"#)]).await;
        let body = message(&b.record, &b.attempt, &b.record.milestones().unwrap());
        let (mut one, mut two) = (Sender::default(), Sender::default());
        let (a, c) = tokio::join!(
            one.send(
                &b.record,
                &b.path,
                &transport,
                &body,
                Duration::ZERO,
                || Ok(true)
            ),
            two.send(
                &b.record,
                &b.path,
                &transport,
                &body,
                Duration::ZERO,
                || Ok(true)
            )
        );
        assert!(a.unwrap() && c.unwrap());
        let posts = tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(posts.len(), 1);
        for field in [
            "token=fixtureapp",
            "user=fixtureuser",
            "priority=2",
            "retry=30",
            "expire=3600",
            "sound=persistent",
        ] {
            assert!(posts[0].contains(field));
        }
        let steps = b.record.milestones().unwrap();
        assert_eq!(steps.iter().filter(|s| s.step == "alarm-sent").count(), 1);
        assert!(steps
            .iter()
            .all(|s| !s.detail.contains("fixtureapp") && !s.detail.contains("fixtureuser")));
    }

    #[tokio::test]
    async fn retries_transient_statuses_and_rechecks_presence_before_retrying() {
        let b = Bench::new();
        let (transport, server) =
            receiver(vec![(429, ""), (503, ""), (200, r#"{"status":1}"#)]).await;
        let mut sender = Sender::default();
        let eligible = || {
            Ok(!b
                .record
                .milestones()?
                .iter()
                .any(|s| s.step == "alarm-retrying"))
        };
        assert!(!sender
            .send(
                &b.record,
                &b.path,
                &transport,
                "test",
                Duration::ZERO,
                eligible
            )
            .await
            .unwrap());
        assert_eq!(sender.tries, 1);
        assert!(sender
            .send(
                &b.record,
                &b.path,
                &transport,
                "test",
                Duration::ZERO,
                || Ok(true)
            )
            .await
            .unwrap());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), server)
                .await
                .unwrap()
                .unwrap()
                .len(),
            3
        );
    }

    #[tokio::test]
    async fn an_unconfirmed_reply_is_not_sent_again() {
        let b = Bench::new();
        let (transport, server) = receiver(vec![(200, "unrecognized response")]).await;
        let mut sender = Sender::default();
        assert!(sender
            .send(
                &b.record,
                &b.path,
                &transport,
                "test",
                Duration::ZERO,
                || Ok(true)
            )
            .await
            .unwrap());
        server.await.unwrap();
        assert!(b
            .record
            .milestones()
            .unwrap()
            .iter()
            .any(|s| s.step == "alarm-unknown"));
        assert!(Sender::default()
            .send(
                &b.record,
                &b.path,
                &transport,
                "test",
                Duration::ZERO,
                || Ok(true)
            )
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn a_claim_left_by_a_sender_that_died_before_posting_is_taken_over() {
        let b = Bench::new();
        // Its claimant is gone: the claim is on disk and nobody locks it.
        std::fs::write(b.record.dir.join("alarm.claim"), "4194303\n").unwrap();
        let (transport, server) = receiver(vec![(200, r#"{"status":1}"#)]).await;
        assert!(Sender::default()
            .send(
                &b.record,
                &b.path,
                &transport,
                "test",
                Duration::ZERO,
                || Ok(true)
            )
            .await
            .unwrap());
        let posts = tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(posts.len(), 1);
        assert!(b
            .record
            .milestones()
            .unwrap()
            .iter()
            .any(|s| s.step == "alarm-sent"));
    }

    #[tokio::test]
    async fn a_claim_whose_sender_died_while_posting_is_not_sent_again() {
        let b = Bench::new();
        std::fs::write(b.record.dir.join("alarm.claim"), "4194303\ntry 1\n").unwrap();
        let (transport, server) = receiver(vec![(200, r#"{"status":1}"#)]).await;
        assert!(Sender::default()
            .send(
                &b.record,
                &b.path,
                &transport,
                "test",
                Duration::ZERO,
                || Ok(true)
            )
            .await
            .unwrap());
        server.abort();
        assert!(server.await.is_err(), "nothing was posted");
    }

    #[tokio::test]
    async fn ordinary_history_damage_does_not_disable_a_claimed_emergency() {
        let b = Bench::new();
        let body = message(&b.record, &b.attempt, &b.record.milestones().unwrap());
        std::fs::write(b.record.dir.join("state"), "incomplete fixture state").unwrap();
        let (transport, server) = receiver(vec![(200, r#"{"status":1}"#)]).await;
        let mut sender = Sender::default();
        assert!(sender
            .send(
                &b.record,
                &b.path,
                &transport,
                &body,
                Duration::ZERO,
                || Ok(true)
            )
            .await
            .unwrap());
        assert_eq!(server.await.unwrap().len(), 1);
        assert!(b.record.dir.join("alarm.claim").is_file());
    }
}
