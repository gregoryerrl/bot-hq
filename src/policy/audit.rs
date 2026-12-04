//! Policy-mutation detection.
//!
//! Closes the "agent edits policy.yaml to remove forbidden words, then commits"
//! attack vector. We hash every policy.yaml file each time it's read; a hash
//! mismatch against the previous read writes a `PolicyMutation` violation.
//!
//! v1 is audit-only — we don't block on mutation, we just log it. The user
//! reviews violations.jsonl periodically. v2 (later) can distinguish
//! authorized (via Settings UI) vs unauthorized mutations and block the
//! latter from taking effect on the next git operation.
//!
//! ## Hash cache location
//!
//! `<data_dir>/.policy-hashes.json` — single JSON file mapping the policy
//! file's absolute path → its last-known hex hash. Cheap to read/write; we
//! reload on every audit (no in-memory cache means the hook handler subprocess
//! sees the same state as the GUI process without IPC).

use crate::policy::violations::{ViolationKind, ViolationOutcome, ViolationsLog};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Serialize, Deserialize)]
struct HashCache {
    /// Map: absolute policy file path → hex hash of last-seen content.
    /// Sorted for stable serialization (helps reviewers eyeball changes).
    entries: BTreeMap<String, String>,
}

impl HashCache {
    fn load(data_dir: &Path) -> Result<Self> {
        let p = crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).policy_hashes_path;
        match std::fs::read_to_string(&p) {
            Ok(s) => match serde_json::from_str(&s) {
                Ok(cache) => Ok(cache),
                // Stay resilient (a corrupt cache shouldn't brick the audit), but
                // make the reset LOUD: with an empty cache every policy file
                // re-registers as `FirstSeen` instead of `Changed`, so this
                // cycle's policy-mutation tamper detection is disarmed. A silent
                // `unwrap_or_default()` hid exactly that.
                Err(e) => {
                    tracing::warn!(
                        ?e,
                        path = %p.display(),
                        "policy hash cache is corrupt — resetting to empty; \
                         policy-mutation detection is disarmed for this cycle"
                    );
                    Ok(Self::default())
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading hash cache at {}", p.display())),
        }
    }

    fn save(&self, data_dir: &Path) -> Result<()> {
        let p = crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).policy_hashes_path;
        let body = serde_json::to_string_pretty(self).context("serializing hash cache")?;
        // The shared temp + rename writer (round 11) — this was a third
        // hand-rolled copy, without the mode preservation the others have.
        crate::policy::write_config_atomically(&p, &body)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MutationOutcome {
    /// File doesn't exist (no policy.yaml for this project). Nothing to audit.
    FileAbsent,
    /// First time we've seen this file. Hash recorded; not a mutation.
    FirstSeen,
    /// Hash matches last-seen value. No mutation.
    Unchanged,
    /// Hash changed since last read. Mutation logged.
    Changed { from: String, to: String },
}

/// Audit every policy.yaml that could contribute to the resolved policy for
/// `project`. Logs `PolicyMutation` for any file whose content changed since
/// the previous audit.
///
/// We audit:
/// - `<data_dir>/config/general-policy.yaml`
/// - `<data_dir>/library/projects/<project>/policy.yaml` (if `project` is set)
///
/// Returns the per-file outcomes (mainly for tests + UI surfacing).
pub fn audit_policy_files(
    data_dir: &Path,
    project: Option<&str>,
    log: Option<&ViolationsLog>,
    caller_session: &str,
    caller_agent: &str,
) -> Result<Vec<(PathBuf, MutationOutcome)>> {
    audit_policy_files_at_root(
        data_dir,
        project,
        None,
        log,
        caller_session,
        caller_agent,
    )
}

/// Like [`audit_policy_files`] but accepts an explicit `project_root` so
/// in-process callers that have already resolved `cl_path` don't duplicate the
/// DB lookup. `None` falls back to the default convention.
pub fn audit_policy_files_at_root(
    data_dir: &Path,
    project: Option<&str>,
    project_root: Option<&Path>,
    log: Option<&ViolationsLog>,
    caller_session: &str,
    caller_agent: &str,
) -> Result<Vec<(PathBuf, MutationOutcome)>> {
    let mut targets: Vec<PathBuf> = vec![crate::policy::general_policy_path(data_dir)];
    if let Some(p) = project {
        let proj_dir = match project_root {
            Some(root) => root.to_path_buf(),
            None => crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).project_dir(p),
        };
        targets.push(proj_dir.join("policy.yaml"));
    }
    let mut cache = HashCache::load(data_dir)?;
    let mut cache_dirty = false;
    let mut outcomes = Vec::new();
    for path in targets {
        let outcome = audit_one(&path, &mut cache, &mut cache_dirty)?;
        if let MutationOutcome::Changed { from, to } = &outcome {
            if let Some(log) = log {
                log_sync(log, caller_session, caller_agent, &path, from, to)?;
            }
        }
        outcomes.push((path, outcome));
    }
    if cache_dirty {
        cache.save(data_dir)?;
    }
    Ok(outcomes)
}

fn audit_one(
    path: &Path,
    cache: &mut HashCache,
    dirty: &mut bool,
) -> Result<MutationOutcome> {
    let body = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(MutationOutcome::FileAbsent),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let hash = content_hash(&body);
    let key = path.display().to_string();
    let outcome = match cache.entries.get(&key).cloned() {
        None => {
            cache.entries.insert(key, hash);
            *dirty = true;
            MutationOutcome::FirstSeen
        }
        // Format migration (e.g. the v1 16-char DefaultHasher hash → the 64-char
        // SHA-256): a different hash LENGTH means the algorithm changed, not the
        // file's content. Re-baseline silently — record the new hash, log NO
        // mutation — so an upgrade doesn't fire a spurious PolicyMutation for
        // every policy file on its first post-upgrade audit.
        Some(prev) if prev.len() != hash.len() => {
            cache.entries.insert(key, hash);
            *dirty = true;
            MutationOutcome::FirstSeen
        }
        Some(prev) if prev == hash => MutationOutcome::Unchanged,
        Some(prev) => {
            cache.entries.insert(key, hash.clone());
            *dirty = true;
            MutationOutcome::Changed { from: prev, to: hash }
        }
    };
    Ok(outcome)
}

/// Record a policy file's current content hash in the cache WITHOUT logging a
/// mutation. Called by the user-only Tauri policy editors right after they
/// write `general-policy.yaml` / `projects/<p>/policy.yaml`, so the authorized
/// edit doesn't read back as an unauthorized `PolicyMutation` on the next
/// hook/audit pass (the v2 "authorized via Settings UI" distinction anticipated
/// in this module's header). Absent file → cache entry removed (a deleted
/// policy resets to FirstSeen on next read). Best-effort; errors propagate so
/// the command can surface them.
pub fn record_policy_write(data_dir: &Path, path: &Path) -> Result<()> {
    let mut cache = HashCache::load(data_dir)?;
    let key = path.display().to_string();
    match std::fs::read_to_string(path) {
        Ok(body) => {
            cache.entries.insert(key, content_hash(&body));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            cache.entries.remove(&key);
        }
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    }
    cache.save(data_dir)
}

/// [`record_policy_write`] for the exact bytes a writer put there, not
/// whatever the file holds when this runs: an edit that lands between the
/// write and this record is then still logged as a change, never as the
/// writer's own (an approved `prod_read_configure`).
pub fn record_policy_write_body(data_dir: &Path, path: &Path, body: &str) -> Result<()> {
    let mut cache = HashCache::load(data_dir)?;
    cache.entries.insert(path.display().to_string(), content_hash(body));
    cache.save(data_dir)
}

/// SHA-256 hex digest (64 lowercase hex chars). Replaces the old non-cryptographic
/// `DefaultHasher` (16 hex chars): the v1 hash was only 64-bit (weak collision
/// resistance for a tamper-detection mechanism) AND `DefaultHasher` is explicitly
/// NOT stable across Rust releases — a toolchain bump would have re-hashed every
/// policy file and logged a spurious `PolicyMutation`. The digest LENGTH (64 vs the
/// legacy 16) is also the format-migration discriminator in `audit_one`.
fn content_hash(content: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(content.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Synchronously append a PolicyMutation entry to the log. This runs from both
/// the in-process async call sites (`spawn_session_handle`, the signaling
/// bridge) AND the hookless `policy-check` subprocess, so it must NOT build a
/// tokio runtime — a nested `block_on` panics inside the app's live runtime.
/// `ViolationsLog::record_blocking` does a plain blocking append, valid in
/// every context.
fn log_sync(
    log: &ViolationsLog,
    session: &str,
    agent: &str,
    path: &Path,
    from: &str,
    to: &str,
) -> Result<()> {
    log.record_blocking(
        session.to_string(),
        agent.to_string(),
        ViolationKind::PolicyMutation,
        path.display().to_string(),
        ViolationOutcome::Detected,
        Some(format!(
            "hash {} → {} (audit-only; review and approve via Settings)",
            &from[..from.len().min(8)],
            &to[..to.len().min(8)]
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn first_read_records_baseline_no_mutation() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        std::fs::write(crate::policy::general_policy_path(data.path()), "forbidden_in_commits:\n  - Acme\n").unwrap();
        let log = ViolationsLog::new(data.path());
        let outcomes = audit_policy_files(data.path(), None, Some(&log), "s1", "test").unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].1, MutationOutcome::FirstSeen);
        // No mutation → no log entry.
        let recs = log.read_all().unwrap();
        assert!(recs.is_empty(), "first-seen should not produce a violation");
    }

    #[test]
    fn second_read_unchanged_no_mutation() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        std::fs::write(crate::policy::general_policy_path(data.path()), "forbidden_in_commits:\n  - Acme\n").unwrap();
        let log = ViolationsLog::new(data.path());
        audit_policy_files(data.path(), None, Some(&log), "s1", "test").unwrap();
        let outcomes = audit_policy_files(data.path(), None, Some(&log), "s1", "test").unwrap();
        assert_eq!(outcomes[0].1, MutationOutcome::Unchanged);
        assert!(log.read_all().unwrap().is_empty());
    }

    #[test]
    fn mutation_detected_and_logged() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        let pol = crate::policy::general_policy_path(data.path());
        std::fs::write(&pol, "forbidden_in_commits:\n  - Acme\n  - bot-hq\n").unwrap();
        let log = ViolationsLog::new(data.path());
        // Baseline
        audit_policy_files(data.path(), None, Some(&log), "s1", "test").unwrap();
        // Mutate: agent quietly removes "bot-hq"
        std::fs::write(&pol, "forbidden_in_commits:\n  - Acme\n").unwrap();
        let outcomes = audit_policy_files(data.path(), None, Some(&log), "s1", "agent").unwrap();
        assert!(matches!(outcomes[0].1, MutationOutcome::Changed { .. }));
        let recs = log.read_all().unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].kind, ViolationKind::PolicyMutation);
        assert_eq!(recs[0].outcome, ViolationOutcome::Detected);
        assert!(recs[0].detail.as_ref().unwrap().contains("hash"));
        assert!(recs[0].action.contains("general-policy.yaml"));
    }

    #[tokio::test]
    async fn change_detected_inside_runtime_does_not_panic() {
        // Regression: audit_policy_files runs from async call sites
        // (spawn_session_handle, the signaling bridge). The Changed branch must
        // record the mutation WITHOUT building a nested tokio runtime — doing so
        // inside the live runtime panics with "Cannot start a runtime from
        // within a runtime", which wedged session start after policy files
        // changed (stale hash cache → Changed → log).
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        let policy = crate::policy::general_policy_path(data.path());
        std::fs::write(&policy, "forbidden_in_commits:\n  - Acme\n").unwrap();
        let log = ViolationsLog::new(data.path());
        // Baseline read records the first hash.
        audit_policy_files(data.path(), None, Some(&log), "s1", "test").unwrap();
        // Mutate so the next audit takes the Changed branch → records a mutation.
        std::fs::write(&policy, "forbidden_in_commits:\n  - Acme\n  - Globex\n").unwrap();
        let outcomes = audit_policy_files(data.path(), None, Some(&log), "s1", "test").unwrap();
        assert!(matches!(outcomes[0].1, MutationOutcome::Changed { .. }));
        let recs = log.read_all().unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].kind, ViolationKind::PolicyMutation);
    }

    #[test]
    fn legacy_short_hash_rebaselines_without_logging_a_mutation() {
        // A pre-upgrade cache holds a v1 16-char DefaultHasher hash for the file.
        // After the SHA-256 upgrade the new hash is 64 chars → the length differs →
        // audit_one must RE-BASELINE (FirstSeen, no PolicyMutation), not report a
        // spurious Changed for every policy file on first post-upgrade audit.
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        let pol = crate::policy::general_policy_path(data.path());
        std::fs::write(&pol, "forbidden_in_commits:\n  - Acme\n").unwrap();
        // Seed the cache with a legacy 16-char entry for this file.
        let mut cache = HashCache::default();
        cache
            .entries
            .insert(pol.display().to_string(), "0123456789abcdef".to_string());
        cache.save(data.path()).unwrap();

        let log = ViolationsLog::new(data.path());
        let outcomes = audit_policy_files(data.path(), None, Some(&log), "s1", "agent").unwrap();
        assert_eq!(
            outcomes[0].1,
            MutationOutcome::FirstSeen,
            "legacy-length hash must re-baseline, not report Changed"
        );
        assert!(
            log.read_all().unwrap().is_empty(),
            "the format migration must not log a PolicyMutation"
        );
        // The cache now holds the 64-char SHA-256 → the next audit is Unchanged.
        let outcomes2 = audit_policy_files(data.path(), None, Some(&log), "s1", "agent").unwrap();
        assert_eq!(outcomes2[0].1, MutationOutcome::Unchanged);
    }

    #[test]
    fn missing_file_is_not_a_mutation() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        let log = ViolationsLog::new(data.path());
        let outcomes = audit_policy_files(data.path(), Some("nope"), Some(&log), "s1", "test").unwrap();
        // Both files absent → both FileAbsent.
        for (_, o) in &outcomes {
            assert_eq!(*o, MutationOutcome::FileAbsent);
        }
        assert!(log.read_all().unwrap().is_empty());
    }

    #[test]
    fn project_policy_audited_when_set() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/foo")).unwrap();
        std::fs::write(
            data.path().join("library/projects/foo/policy.yaml"),
            "forbidden_in_commits:\n  - bot-hq\n",
        )
        .unwrap();
        let log = ViolationsLog::new(data.path());
        let outcomes = audit_policy_files(data.path(), Some("foo"), Some(&log), "s1", "test").unwrap();
        assert_eq!(outcomes.len(), 2); // general (absent) + project
        let project_outcome = outcomes
            .iter()
            .find(|(p, _)| p.ends_with("projects/foo/policy.yaml"))
            .unwrap();
        assert_eq!(project_outcome.1, MutationOutcome::FirstSeen);
    }

    #[test]
    fn resolve_and_audit_agree_on_library_convention_path() {
        // Parity: the policy resolver and the policy-mutation audit must look for
        // a project's policy.yaml at the SAME convention path
        // (<data_dir>/library/projects/<p>/policy.yaml). A file placed there is
        // both picked up by resolve (overlay applied) and seen by audit.
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/bar")).unwrap();
        std::fs::write(
            data.path().join("library/projects/bar/policy.yaml"),
            "forbidden_in_commits:\n  - bar-only\n",
        )
        .unwrap();

        // resolve picks up the overlay → it looked under library/projects/bar/.
        let resolved = crate::policy::Policy::resolve(data.path(), Some("bar"), None).unwrap();
        assert_eq!(resolved.forbidden_in_commits, vec!["bar-only"]);

        // audit targets the same file → parity, no drift.
        let outcomes = audit_policy_files(data.path(), Some("bar"), None, "s", "t").unwrap();
        assert!(outcomes
            .iter()
            .any(|(p, _)| p.ends_with("library/projects/bar/policy.yaml")));
    }

    #[test]
    fn hash_cache_persists_across_calls() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        std::fs::write(crate::policy::general_policy_path(data.path()), "a: 1\n").unwrap();
        let log = ViolationsLog::new(data.path());
        audit_policy_files(data.path(), None, Some(&log), "s", "t").unwrap();
        // Cache file should exist (now under .local/).
        let cache_file =
            crate::paths::Paths::for_data_dir(data.path().to_path_buf()).policy_hashes_path;
        assert!(cache_file.exists());
        let body = std::fs::read_to_string(&cache_file).unwrap();
        assert!(body.contains("general-policy.yaml"));
    }

    #[test]
    fn record_policy_write_suppresses_spurious_mutation() {
        // Simulate the user editing policy via the Settings/CL editor: write the
        // file, then record_policy_write. The next audit must read Unchanged —
        // NOT Changed — so no spurious PolicyMutation violation is logged.
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        let pol = crate::policy::general_policy_path(data.path());
        std::fs::write(&pol, "forbidden_in_commits:\n  - Acme\n").unwrap();
        let log = ViolationsLog::new(data.path());
        // Baseline read records the first hash.
        audit_policy_files(data.path(), None, Some(&log), "s1", "test").unwrap();
        // User edits via the editor command → write + record.
        std::fs::write(&pol, "forbidden_in_commits:\n  - Acme\n  - bot-hq\n").unwrap();
        record_policy_write(data.path(), &pol).unwrap();
        // Next audit sees the recorded hash → Unchanged, no violation.
        let outcomes = audit_policy_files(data.path(), None, Some(&log), "s1", "agent").unwrap();
        assert_eq!(outcomes[0].1, MutationOutcome::Unchanged);
        assert!(
            log.read_all().unwrap().is_empty(),
            "authorized edit recorded via record_policy_write must not log a mutation"
        );
    }

    #[test]
    fn record_policy_write_on_absent_file_clears_entry() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        let pol = crate::policy::general_policy_path(data.path());
        std::fs::write(&pol, "a: 1\n").unwrap();
        audit_policy_files(data.path(), None, None, "s", "t").unwrap();
        // Delete the file, then record — entry should be dropped so a later
        // re-create reads FirstSeen (not Changed).
        std::fs::remove_file(&pol).unwrap();
        record_policy_write(data.path(), &pol).unwrap();
        std::fs::write(&pol, "a: 2\n").unwrap();
        let outcomes = audit_policy_files(data.path(), None, None, "s", "t").unwrap();
        assert_eq!(outcomes[0].1, MutationOutcome::FirstSeen);
    }

    #[test]
    fn audit_without_log_handle_still_updates_cache() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(crate::paths::config_dir_path(data.path())).unwrap();
        std::fs::write(crate::policy::general_policy_path(data.path()), "a: 1\n").unwrap();
        // No log handle → mutations not logged but cache still tracks.
        let outcomes = audit_policy_files(data.path(), None, None, "s", "t").unwrap();
        assert_eq!(outcomes[0].1, MutationOutcome::FirstSeen);
        std::fs::write(crate::policy::general_policy_path(data.path()), "a: 2\n").unwrap();
        let outcomes = audit_policy_files(data.path(), None, None, "s", "t").unwrap();
        assert!(matches!(outcomes[0].1, MutationOutcome::Changed { .. }));
    }
}
