//! Canonical per-session policy snapshot.
//!
//! At session spawn, the resolved general+project [`Policy`] PLUS the global
//! Tool-Gate keyword list is frozen into
//! `<data_dir>/.local/session-policies/<sid>.yaml`. From then on THAT file is
//! the SOLE policy for the session — read verbatim, never re-merged against
//! the blueprints. The user edits it through the gear-tab UI; the blueprints
//! (`general-policy.yaml`, `projects/<p>/policy.yaml`) only seed the snapshot.
//!
//! Lifecycle (mirrors the deleted `session_permissions` disk helpers):
//! - Seeded WRITE-IF-ABSENT by the session spawn path (so re-opens keep edits).
//! - Read verbatim by [`crate::policy::Policy::resolve_at_root`] (short-circuit)
//!   and by the Tool Gate hook (`run_tool_gate`) for its keyword source.
//! - Deleted by `close_session`.
//! - Purged on bot-hq startup (a leftover file would leak one session's
//!   resolved policy into a fresh session that should re-seed from blueprints).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The canonical session snapshot: a resolved [`Policy`] plus the Tool-Gate
/// keyword list, both frozen at spawn. `#[serde(flatten)]` keeps the YAML flat
/// — the policy fields sit at the top level alongside `tool_gate`, so a
/// hand-edited file reads like a `policy.yaml` with an extra `tool_gate:` block.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionPolicy {
    #[serde(flatten)]
    pub policy: crate::policy::Policy,
    #[serde(default)]
    pub tool_gate: Vec<crate::policy::GatedKeyword>,
}

/// Path for one session's policy snapshot. Lives under `.local/` alongside
/// other runtime state (the SQLite db), NOT in a working repo.
pub fn session_policy_path(data_dir: &Path, session_id: &str) -> PathBuf {
    session_policies_dir(data_dir).join(format!("{session_id}.yaml"))
}

/// The snapshot directory itself: `<data_dir>/.local/session-policies/`.
fn session_policies_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(".local").join("session-policies")
}

/// Write the session's policy snapshot to disk (YAML). Overwrites any prior
/// snapshot. A blank `session_id` is a no-op (returns Ok).
pub fn write_session_policy(
    data_dir: &Path,
    session_id: &str,
    policy: &SessionPolicy,
) -> Result<()> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Ok(());
    }
    let path = session_policy_path(data_dir, session_id);
    let body = serde_yaml::to_string(policy).with_context(|| "serializing session policy")?;
    // Atomic (temp + rename, mode kept) — see `policy::write_config_atomically`
    // for why a bare `std::fs::write` here was a fail-open gate.
    crate::policy::write_config_atomically(&path, &body)
}

/// Read the session's policy snapshot if one exists. Returns `Ok(None)` when
/// the file is absent (no snapshot seeded yet). Read + parse errors surface as
/// Err so callers can log them (and fail open where appropriate).
pub fn read_session_policy(
    data_dir: &Path,
    session_id: &str,
) -> Result<Option<SessionPolicy>> {
    let path = session_policy_path(data_dir, session_id);
    let body = match std::fs::read_to_string(&path) {
        Ok(b) => b,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    // Warn on a mistyped key (e.g. `tool_gate:` -> `toolgate:`) before parsing —
    // serde would silently drop it and the gate would resolve empty (disarmed).
    super::check_unknown_policy_keys(&path, &body, super::SESSION_POLICY_KNOWN_KEYS);
    let policy: SessionPolicy = serde_yaml::from_str(&body)
        .with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(policy))
}

/// Delete the session's policy snapshot. Idempotent — absent file is fine.
pub fn delete_session_policy(data_dir: &Path, session_id: &str) -> Result<()> {
    let path = session_policy_path(data_dir, session_id);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("removing {}", path.display())),
    }
}

/// Wipe the session policy snapshots of every session that is NOT in `keep`.
/// Called at bot-hq startup with the open sessions: a closed session's
/// leftover goes (its id never comes back), while an open session's file —
/// the sole policy of that session, gear-tab edits included — survives the
/// relaunch. Until 2026-10-21 this wiped EVERY file, so each relaunch reset
/// the user's Tool-Gate and push toggles on every open session (the user:
/// "session settings doesn't survive relaunches"). Returns how many went.
pub fn purge_session_policies_except(data_dir: &Path, keep: &std::collections::HashSet<String>) -> Result<usize> {
    let dir = session_policies_dir(data_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else { return Ok(0) };
    let mut purged = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if path.extension().and_then(|e| e.to_str()) != Some("yaml") || keep.contains(stem) {
            continue;
        }
        std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        purged += 1;
    }
    Ok(purged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::tool_gate::{GateMode, GatedKeyword};
    use crate::policy::{ForcePushMode, Policy, PushGateMode, SandboxMode};
    use tempfile::tempdir;

    fn sample() -> SessionPolicy {
        SessionPolicy {
            policy: Policy {
                forbidden_in_commits: vec!["bot-hq".into(), "Acme".into()],
                // Non-empty: an empty list is what a dropped key reads back as.
                forbidden_in_content: vec!["Acme-Trailer".into()],
                push_gate: PushGateMode::Ask,
                force_push: ForcePushMode::Blocked,
                // Non-default, so the round-trip below carries it.
                sandbox: SandboxMode::On,
                sandbox_network: vec!["github.com".into(), "*.example.com:8443".into()],
                per_action_approval: vec!["terraform apply".into()],
                production_reads: vec!["gcloud logging read".into()],
                staging_reads: vec!["psql -h staging-".into()],
                prod_read: None,
                branch_pattern: "feature/.*".into(),
                commit_style: "house-style".into(),
                // Non-default and non-`None` so the round-trip below actually
                // carries the field: `None` is what a dropped key deserializes
                // to, so a snapshot that lost `round_cap` on write would still
                // compare equal.
                round_cap: Some(120),
            },
            tool_gate: vec![
                GatedKeyword {
                    keyword: "gh".into(),
                    mode: GateMode::Gate,
                },
                GatedKeyword {
                    keyword: "git push".into(),
                    mode: GateMode::AutoAllow,
                },
            ],
        }
    }

    #[test]
    fn write_read_delete_roundtrip() {
        let dir = tempdir().unwrap();
        let sp = sample();
        write_session_policy(dir.path(), "sess-A", &sp).unwrap();

        let loaded = read_session_policy(dir.path(), "sess-A").unwrap().unwrap();
        assert_eq!(loaded, sp);

        delete_session_policy(dir.path(), "sess-A").unwrap();
        assert!(read_session_policy(dir.path(), "sess-A").unwrap().is_none());
    }

    #[test]
    fn missing_file_returns_none() {
        let dir = tempdir().unwrap();
        assert!(read_session_policy(dir.path(), "ghost").unwrap().is_none());
    }

    #[test]
    fn delete_missing_is_ok() {
        let dir = tempdir().unwrap();
        delete_session_policy(dir.path(), "ghost").unwrap();
    }

    #[test]
    fn blank_session_id_is_noop() {
        let dir = tempdir().unwrap();
        write_session_policy(dir.path(), "   ", &sample()).unwrap();
        // Nothing was written under a real session id.
        assert!(read_session_policy(dir.path(), "   ").unwrap().is_none());
    }

    /// A relaunch keeps the open sessions' snapshots (the gear-tab edits are
    /// in them) and clears the rest.
    #[test]
    fn the_startup_purge_keeps_the_open_sessions_files() {
        let dir = tempdir().unwrap();
        for sid in ["open-1", "open-2", "closed"] {
            write_session_policy(dir.path(), sid, &sample()).unwrap();
        }
        let keep = ["open-1", "open-2"].into_iter().map(String::from).collect();
        assert_eq!(purge_session_policies_except(dir.path(), &keep).unwrap(), 1);
        assert!(read_session_policy(dir.path(), "open-1").unwrap().is_some());
        assert!(read_session_policy(dir.path(), "open-2").unwrap().is_some());
        assert!(read_session_policy(dir.path(), "closed").unwrap().is_none());
        // No directory at all: nothing to do, no error.
        let empty = tempdir().unwrap();
        assert_eq!(purge_session_policies_except(empty.path(), &keep).unwrap(), 0);
    }

    #[test]
    fn yaml_is_flat_policy_plus_tool_gate() {
        // The flatten attr keeps policy fields at the top level, with tool_gate
        // as a sibling block — a hand-editable shape for the gear tab.
        let dir = tempdir().unwrap();
        write_session_policy(dir.path(), "flat", &sample()).unwrap();
        let body =
            std::fs::read_to_string(session_policy_path(dir.path(), "flat")).unwrap();
        assert!(body.contains("forbidden_in_commits"), "body: {body}");
        assert!(body.contains("tool_gate"), "body: {body}");
        // tool_gate is NOT nested under a `policy:` key.
        assert!(!body.contains("policy:"), "should be flat, got: {body}");
    }
}
