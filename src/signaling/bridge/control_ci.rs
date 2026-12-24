//! What a `ci_run` condition reads of GitHub, and when it holds: a whole run,
//! or one job of it (`job`, `until`), of any attempt or of one after
//! `after_attempt`. Pure: `control_conditions` does the reading and the
//! ending. Nothing here runs, re-runs or cancels anything on GitHub.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What `gh run view --json` is asked for. A `gh` before 2.50 refuses the
/// whole read over `attempt`, and is then asked for the rest without it.
pub(super) const FIELDS: &str = "status,conclusion,attempt,jobs";
pub(super) const OLD_FIELDS: &str = "status,conclusion,jobs";
/// Did `gh` refuse a read because it does not know `attempt`?
pub(super) fn knows_no_attempt(stderr: &str) -> bool {
    stderr.contains("Unknown JSON field: \"attempt\"")
}

/// The longest `job` a watch takes.
pub(super) const MAX_JOB_CHARS: usize = 100;
/// GitHub's reason is read for at most this many jobs of an ending…
pub(super) const REASONS: usize = 3;
/// …and shown up to this many characters.
const REASON_CHARS: usize = 200;
/// How many job names an answer lists when none matches.
const LISTED: usize = 20;

/// When a job watch is met.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiUntil {
    /// The job has a runner, or it ended without ever getting one.
    Started,
    #[default]
    Ended,
}

/// A CI run as `gh run view` answers it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiRun {
    pub status: String,
    pub conclusion: Option<String>,
    /// `None` from a `gh` that does not know the field ([`FIELDS`]).
    pub attempt: Option<u64>,
    pub jobs: Vec<CiJob>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiJob {
    /// The id of the job's check run, whose annotations say why GitHub ended it.
    pub id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    /// While a job is queued GitHub gives the time it was queued as its
    /// start, so only `status` says that it runs.
    pub since: Option<String>,
    pub ended: Option<String>,
    /// How many steps it has: none when no runner ever took it.
    pub steps: usize,
    /// The step that ended it, for a job that did not succeed.
    pub at_step: Option<String>,
}

impl CiJob {
    fn over(&self) -> bool {
        self.status == "completed"
    }

    fn started(&self) -> bool {
        self.over() || self.status == "in_progress"
    }

    /// Ended without a runner; a job its workflow skips is not one.
    pub(super) fn never_started(&self) -> bool {
        self.over() && self.steps == 0 && !matches!(self.conclusion.as_deref(), Some("success" | "skipped" | "neutral"))
    }

    fn well(&self) -> bool {
        !self.over() || matches!(self.conclusion.as_deref(), Some("success" | "skipped" | "neutral"))
    }

    /// The job in a few words; `reason` is GitHub's own for one that never started.
    fn words(&self, reason: Option<&str>) -> String {
        let name = &self.name;
        if !self.over() {
            return match self.status.as_str() {
                "in_progress" => format!("{name} running"),
                "queued" | "waiting" | "pending" | "requested" => format!("{name} still queued"),
                other => format!("{name} {other}"),
            };
        }
        let conclusion = self.conclusion.as_deref().unwrap_or("none");
        if self.never_started() {
            let why = reason.map(str::to_string);
            return if conclusion == "cancelled" {
                let after = self.minutes().map(|m| format!(" after {m} min")).unwrap_or_default();
                let why = why.unwrap_or_else(|| "who cancelled it is not known".into());
                format!("{name} cancelled in the queue{after}, no step run: {why}")
            } else {
                format!("{name} {conclusion}, no step run{}", why.map(|w| format!(": {w}")).unwrap_or_default())
            };
        }
        match &self.at_step {
            Some(step) if !self.well() => format!("{name} {conclusion} at step {step}"),
            _ => format!("{name} {conclusion}"),
        }
    }

    fn minutes(&self) -> Option<i64> {
        let at = |t: &Option<String>| chrono::DateTime::parse_from_rfc3339(t.as_deref()?).ok();
        Some((at(&self.ended)? - at(&self.since)?).num_minutes().max(0))
    }
}

/// What a watch asks of the run.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Ask<'a> {
    pub job: Option<&'a str>,
    pub until: CiUntil,
    /// Attempts up to this one never meet it.
    pub after_attempt: Option<u64>,
}

/// The run's job names as a registration saw them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobNames {
    /// The names that match; each of them has to be there for the watch to be
    /// met, so a list GitHub gives in part (right after a re-run) meets nothing.
    pub matching: Vec<String>,
    /// The names there are, when none matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listed: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Look {
    NotMet,
    /// The jobs the ending is about.
    Met(Vec<CiJob>),
    /// The run ended and a job the watch waits for is not in it.
    NoJob(String),
}

fn matches(name: &str, job: &str) -> bool {
    name.to_lowercase().contains(&job.to_lowercase())
}

fn listed(run: &CiRun) -> String {
    let mut names: Vec<&str> = run.jobs.iter().take(LISTED).map(|j| j.name.as_str()).collect();
    if run.jobs.len() > LISTED {
        names.push("…");
    }
    if names.is_empty() { "none".into() } else { names.join(", ") }
}

impl CiRun {
    /// From `gh run view --json` with [`FIELDS`] or [`OLD_FIELDS`].
    pub(super) fn parse(value: &Value) -> Result<Self> {
        let text = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
        // GitHub writes the year 1 for a time that has not come.
        let time = |v: &Value| text(v).filter(|t| !t.starts_with("0001-"));
        let job = |j: &Value| {
            let none = Vec::new();
            let steps = j["steps"].as_array().unwrap_or(&none);
            let ended_by = |wanted: &[&str]| steps.iter().find(|s| s["conclusion"].as_str().is_some_and(|c| wanted.contains(&c)));
            CiJob {
                id: j["databaseId"].as_u64().unwrap_or(0),
                name: text(&j["name"]).unwrap_or_default(),
                status: text(&j["status"]).unwrap_or_default(),
                conclusion: text(&j["conclusion"]),
                since: time(&j["startedAt"]),
                ended: time(&j["completedAt"]),
                steps: steps.len(),
                at_step: ended_by(&["failure", "timed_out"]).or_else(|| ended_by(&["cancelled"])).and_then(|s| text(&s["name"])),
            }
        };
        Ok(Self {
            status: text(&value["status"]).context("gh run view answered no status")?,
            conclusion: text(&value["conclusion"]),
            attempt: value["attempt"].as_u64(),
            jobs: value["jobs"].as_array().map(|jobs| jobs.iter().map(job).collect()).unwrap_or_default(),
        })
    }

    pub(super) fn over(&self) -> bool {
        self.status == "completed"
    }

    /// The names a registration answers with.
    pub(super) fn names(&self, job: &str) -> JobNames {
        let mut matching: Vec<String> = self.jobs.iter().filter(|j| matches(&j.name, job)).map(|j| j.name.clone()).collect();
        matching.sort_unstable();
        matching.dedup();
        let listed = if matching.is_empty() { self.jobs.iter().take(LISTED).map(|j| j.name.clone()).collect() } else { Vec::new() };
        JobNames { matching, listed }
    }

    /// Is this still an attempt the watch does not count?
    pub(super) fn too_early(&self, after_attempt: Option<u64>) -> bool {
        after_attempt.is_some_and(|after| self.attempt.is_none_or(|attempt| attempt <= after))
    }

    /// ", attempt 3", where `gh` says it.
    pub(super) fn numbered(&self) -> String {
        self.attempt.map(|n| format!(", attempt {n}")).unwrap_or_default()
    }

    pub(super) fn look(&self, ask: Ask<'_>, required: &[String]) -> Look {
        if self.too_early(ask.after_attempt) {
            return Look::NotMet;
        }
        let Some(job) = ask.job else {
            return if self.over() { Look::Met(self.jobs.clone()) } else { Look::NotMet };
        };
        let found: Vec<&CiJob> = self.jobs.iter().filter(|j| matches(&j.name, job)).collect();
        let missing: Vec<&str> = required.iter().map(String::as_str).filter(|name| !found.iter().any(|j| j.name == *name)).collect();
        if found.is_empty() || !missing.is_empty() {
            return match (self.over(), missing.is_empty()) {
                (false, _) => Look::NotMet,
                (true, true) => Look::NoJob(format!("no job matches \"{job}\"; its jobs: {}", listed(self))),
                (true, false) => Look::NoJob(format!("it no longer has {}; its jobs: {}", missing.join(", "), listed(self))),
            };
        }
        let holds = |j: &&CiJob| match ask.until {
            CiUntil::Started => j.started(),
            CiUntil::Ended => j.over(),
        };
        if found.iter().all(holds) { Look::Met(found.into_iter().cloned().collect()) } else { Look::NotMet }
    }

    /// Where the run or its job stood at a look that ended nothing.
    pub(super) fn standing(&self, ask: Ask<'_>) -> String {
        let mut said = match ask.job {
            None => format!("the run is {}", self.status),
            Some(job) => {
                let jobs: Vec<String> = self.jobs.iter().filter(|j| matches(&j.name, job)).take(LISTED).map(|j| j.words(None)).collect();
                if jobs.is_empty() { format!("no job matches \"{job}\" yet") } else { jobs.join(", ") }
            }
        };
        said.push_str(&self.numbered());
        if let Some(after) = ask.after_attempt.filter(|after| self.too_early(Some(*after))) {
            said.push_str(&format!(" (waiting for one after {after})"));
        }
        said
    }

    /// The ending's words, what went wrong first: the journal cuts the end.
    pub(super) fn told(&self, title: &str, ask: Ask<'_>, mut jobs: Vec<CiJob>, reasons: &[(u64, String)]) -> String {
        jobs.sort_by_key(CiJob::well);
        let jobs: Vec<String> = jobs
            .iter()
            .map(|j| j.words(reasons.iter().find(|(id, _)| *id == j.id).map(|(_, why)| why.as_str())))
            .collect();
        let jobs = if jobs.is_empty() { "none".to_string() } else { jobs.join(", ") };
        match ask.job {
            Some(_) => format!("{title}{}: {jobs}", self.numbered()),
            None => format!("{title}{}, completed: {}; jobs: {jobs}", self.numbered(), self.conclusion.as_deref().unwrap_or("none")),
        }
    }
}

/// GitHub's own reason among a check run's annotations: its first failure,
/// else its first word of any kind. One line, redacted before the cut.
pub(super) fn reason(annotations: &Value) -> Option<String> {
    let all = annotations.as_array()?;
    let message = |a: &&Value| a["message"].as_str().is_some_and(|m| !m.trim().is_empty());
    let first = all.iter().filter(message).find(|a| a["annotation_level"] == "failure").or_else(|| all.iter().find(message))?;
    let line = first["message"].as_str()?.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(crate::policy::secret_scan::redact(&line).chars().take(REASON_CHARS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn job(name: &str, status: &str, conclusion: &str, steps: usize) -> CiJob {
        CiJob {
            name: name.into(),
            status: status.into(),
            conclusion: (!conclusion.is_empty()).then(|| conclusion.into()),
            steps,
            ..CiJob::default()
        }
    }

    fn run(status: &str, attempt: u64, jobs: Vec<CiJob>) -> CiRun {
        CiRun { status: status.into(), conclusion: None, attempt: Some(attempt), jobs }
    }

    const ENDED: Ask = Ask { job: Some("MAC"), until: CiUntil::Ended, after_attempt: None };
    const STARTED: Ask = Ask { job: Some("mac"), until: CiUntil::Started, after_attempt: None };

    /// A `gh` that does not know `attempt`: a run is judged and told without
    /// it, as before the field was asked for.
    #[test]
    fn a_run_without_an_attempt_is_judged_and_told_without_one() {
        let r = CiRun::parse(&json!({"status": "completed", "conclusion": "success", "jobs": [{"name": "macos", "status": "completed", "conclusion": "success"}]})).unwrap();
        assert_eq!(r.attempt, None);
        let Look::Met(jobs) = r.look(Ask::default(), &[]) else { panic!() };
        assert_eq!(r.told("CI run 47 of o/r", Ask::default(), jobs, &[]), "CI run 47 of o/r, completed: success; jobs: macos success");
        assert_eq!(r.standing(STARTED), "macos success");
        assert_eq!(r.look(Ask { after_attempt: Some(1), ..ENDED }, &[]), Look::NotMet, "an unknown attempt is not a later one");
        assert!(knows_no_attempt("Unknown JSON field: \"attempt\"\nAvailable fields:\n  conclusion"));
        assert!(!knows_no_attempt("HTTP 404: Not Found (attempt 1)"));
        assert_eq!(FIELDS.replace("attempt,", ""), OLD_FIELDS);
    }

    /// GitHub's answer for a job no runner took: `startedAt` is the time it
    /// was queued, `steps` is empty, and only the annotation says why.
    #[test]
    fn a_job_cancelled_in_the_queue_is_told_from_one_that_failed() {
        let run = CiRun::parse(&json!({"status": "in_progress", "conclusion": "", "attempt": 2, "jobs": [
            {"databaseId": 7, "name": "test (macos-latest)", "status": "completed", "conclusion": "cancelled", "steps": [],
             "startedAt": "2026-12-24T12:51:10Z", "completedAt": "2026-12-24T13:06:12Z"},
            {"databaseId": 8, "name": "test (ubuntu-latest)", "status": "completed", "conclusion": "failure",
             "startedAt": "2026-12-24T12:51:10Z", "completedAt": "2026-12-24T13:06:12Z",
             "steps": [{"name": "Set up job", "conclusion": "success"}, {"name": "Run cargo test", "conclusion": "failure"}]},
            {"databaseId": 9, "name": "test (windows-latest)", "status": "queued", "conclusion": "", "steps": [],
             "startedAt": "2026-12-24T12:51:10Z", "completedAt": "0001-01-01T00:00:00Z"},
        ]}))
        .unwrap();
        assert_eq!(run.jobs[2].ended, None);
        let words = |i: usize, why: Option<&str>| run.jobs[i].words(why);
        assert_eq!(
            words(0, Some("The job was not acquired")),
            "test (macos-latest) cancelled in the queue after 15 min, no step run: The job was not acquired"
        );
        assert_eq!(words(0, None), "test (macos-latest) cancelled in the queue after 15 min, no step run: who cancelled it is not known");
        assert_eq!(words(1, None), "test (ubuntu-latest) failure at step Run cargo test");
        assert_eq!(words(2, None), "test (windows-latest) still queued");
        assert!(run.jobs[0].never_started() && !run.jobs[1].never_started() && !run.jobs[2].never_started());
        // A skipped job has no steps either, and nothing went wrong with it.
        assert_eq!(job("docs", "completed", "skipped", 0).words(None), "docs skipped");
        assert_eq!(job("mac", "completed", "cancelled", 4).words(None), "mac cancelled");
        assert!(CiRun::parse(&json!({"attempt": 1, "jobs": []})).is_err(), "a status is needed");
    }

    #[test]
    fn a_job_watch_looks_at_its_job_alone() {
        let others = || vec![job("ubuntu", "in_progress", "", 3), job("macos", "queued", "", 0)];
        assert_eq!(run("in_progress", 1, others()).look(STARTED, &[]), Look::NotMet);
        for (status, conclusion, steps, started, ended) in [
            ("in_progress", "", 1, true, false),
            ("completed", "success", 9, true, true),
            ("completed", "cancelled", 0, true, true),
            ("waiting", "", 0, false, false),
        ] {
            let mut jobs = others();
            jobs[1] = job("macos", status, conclusion, steps);
            let r = run("in_progress", 1, jobs.clone());
            let met = |ask| matches!(r.look(ask, &["macos".into()]), Look::Met(found) if found == jobs[1..]);
            assert_eq!((met(STARTED), met(ENDED)), (started, ended), "{status} {conclusion}");
        }
        // The whole run still needs the whole run.
        assert_eq!(run("in_progress", 1, others()).look(Ask::default(), &[]), Look::NotMet);
        assert_eq!(run("completed", 1, others()).look(Ask::default(), &[]), Look::Met(others()));
    }

    /// Right after a re-run GitHub can list a part of the jobs, with those
    /// carried over already completed.
    #[test]
    fn a_partial_list_meets_nothing_and_a_missing_job_is_no_success() {
        let ask = Ask { job: Some("unix"), ..Ask::default() };
        let part = vec![job("unix (ubuntu)", "completed", "success", 9)];
        let both = run("in_progress", 1, vec![part[0].clone(), job("unix (macos)", "queued", "", 0)]).names("UNIX");
        assert_eq!(both.matching, ["unix (macos)", "unix (ubuntu)"]);
        assert_eq!(run("in_progress", 2, part.clone()).look(ask, &both.matching), Look::NotMet);
        let Look::NoJob(why) = run("completed", 2, part.clone()).look(ask, &both.matching) else { panic!() };
        assert!(why.contains("no longer has unix (macos)"), "{why}");

        // A name that matches nothing: not met while more can come, and
        // never met once the run is over.
        let none = run("in_progress", 1, part.clone()).names("solaris");
        assert_eq!((none.matching.len(), none.listed.as_slice()), (0, &["unix (ubuntu)".to_string()][..]));
        let ask = Ask { job: Some("solaris"), ..Ask::default() };
        assert_eq!(run("in_progress", 1, part.clone()).look(ask, &[]), Look::NotMet);
        let Look::NoJob(why) = run("completed", 1, part).look(ask, &[]) else { panic!() };
        assert_eq!(why, "no job matches \"solaris\"; its jobs: unix (ubuntu)");
    }

    #[test]
    fn an_attempt_up_to_after_attempt_meets_nothing() {
        let done = vec![job("macos", "completed", "cancelled", 0)];
        for ask in [ENDED, STARTED, Ask::default()] {
            let ask = Ask { after_attempt: Some(3), ..ask };
            assert_eq!(run("completed", 3, done.clone()).look(ask, &[]), Look::NotMet);
            assert_eq!(run("completed", 4, done.clone()).look(ask, &[]), Look::Met(done.clone()));
        }
        // Not even a job that is not there ends it: the next attempt may have it.
        let ask = Ask { job: Some("solaris"), after_attempt: Some(3), ..Ask::default() };
        assert_eq!(run("completed", 3, done.clone()).look(ask, &[]), Look::NotMet);
        let r = run("in_progress", 3, vec![job("macos", "queued", "", 0)]);
        assert_eq!(r.standing(STARTED), "macos still queued, attempt 3");
        assert_eq!(r.standing(Ask { after_attempt: Some(3), ..STARTED }), "macos still queued, attempt 3 (waiting for one after 3)");
        assert_eq!(r.standing(ask), "no job matches \"solaris\" yet, attempt 3 (waiting for one after 3)");
        assert_eq!(r.standing(Ask::default()), "the run is in_progress, attempt 3");
    }

    #[test]
    fn an_ending_names_the_attempt_and_what_went_wrong_first() {
        let jobs = vec![job("ubuntu", "completed", "success", 9), CiJob { id: 5, ..job("macos", "completed", "cancelled", 0) }];
        let mut r = run("completed", 2, jobs.clone());
        r.conclusion = Some("cancelled".into());
        let why = [(5, "no runner".to_string())];
        assert_eq!(
            r.told("CI run 47 of o/r", Ask::default(), jobs.clone(), &why),
            "CI run 47 of o/r, attempt 2, completed: cancelled; jobs: macos cancelled in the queue, no step run: no runner, ubuntu success"
        );
        assert_eq!(r.told("CI run 47 of o/r", ENDED, vec![jobs[0].clone()], &[]), "CI run 47 of o/r, attempt 2: ubuntu success");
    }

    #[test]
    fn githubs_reason_is_its_failure_in_one_bounded_line() {
        use crate::policy::secret_scan::{CANARY_ASSIGNMENT, CANARY_VALUE};
        let said = |v| reason(&v);
        let notice = json!({"annotation_level": "notice", "message": "Longer queue times."});
        let failure = json!({"annotation_level": "failure", "message": "The job was\n not acquired"});
        assert_eq!(said(json!([notice, failure])).as_deref(), Some("The job was not acquired"));
        assert_eq!(said(json!([{"message": " "}, notice])).as_deref(), Some("Longer queue times."));
        assert_eq!(said(json!([])), None);
        assert_eq!(said(json!({"message": "Not Found"})), None);
        let long = format!("{} {CANARY_ASSIGNMENT} {}", "a".repeat(170), "é".repeat(300));
        let cut = said(json!([{"annotation_level": "failure", "message": long}])).unwrap();
        assert!(cut.chars().count() == REASON_CHARS && !cut.contains(&CANARY_VALUE[..6]), "{cut}");
    }
}
