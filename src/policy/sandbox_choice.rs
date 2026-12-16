//! Whether a Claude Code participant is spawned inside Claude Code's sandbox
//! (#217 C2b-3), including when the session's policy cannot be resolved.
//!
//! A resolved policy decides (`Policy::sandbox`). When it cannot be resolved
//! (a tier fails its parse or cannot be read), the `sandbox` key alone is read
//! from each tier involved, tolerantly: a project that never opted in keeps
//! spawning with a broken unrelated key, and a project that did, or whose
//! choice cannot be read, is not given an unprotected worker. The session
//! snapshot is read the same way, whatever `resolve` made of it: absent, the
//! tiers decide; saying `on`, it holds even where `resolve` fell back past
//! it; existing and unreadable (or not valid YAML), it refuses, because it
//! may be the only tier that turned the sandbox on.
use super::{general_policy_path, session_policy::session_policy_path, Policy, SandboxMode};
use std::path::{Path, PathBuf};

/// What the spawn does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxDecision {
    Off,
    On,
    /// The participant is not spawned; the reason names the file.
    Refuse(String),
}

/// One tier's `sandbox` key, read alone.
#[derive(Debug, PartialEq, Eq)]
enum TierKey {
    /// No file, an empty file, or no `sandbox` key.
    Absent,
    Set(SandboxMode),
    /// Valid YAML whose `sandbox` value is neither `on` nor `off`, or whose
    /// top level is not a mapping.
    Unknown(String),
    /// The file exists and cannot be read, or is not valid YAML.
    Unreadable(String),
}

fn tier_key(path: &Path) -> TierKey {
    let body = match std::fs::read_to_string(path) {
        Ok(body) => body,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return TierKey::Absent,
        Err(e) => return TierKey::Unreadable(format!("{} cannot be read ({e})", path.display())),
    };
    let value: serde_yaml::Value = match serde_yaml::from_str(&body) {
        Ok(value) => value,
        Err(e) => return TierKey::Unreadable(format!("{} is not valid YAML ({e})", path.display())),
    };
    let map = match value {
        serde_yaml::Value::Null => return TierKey::Absent,
        serde_yaml::Value::Mapping(map) => map,
        _ => return TierKey::Unknown(format!("{} is not a policy mapping", path.display())),
    };
    match map.get("sandbox") {
        None => TierKey::Absent,
        Some(serde_yaml::Value::String(s)) if s == "on" => TierKey::Set(SandboxMode::On),
        Some(serde_yaml::Value::String(s)) if s == "off" => TierKey::Set(SandboxMode::Off),
        Some(other) => TierKey::Unknown(format!(
            "{} says `sandbox: {}`, which is neither on nor off",
            path.display(),
            serde_yaml::to_string(other).unwrap_or_default().trim()
        )),
    }
}

/// The project tier's file, as [`Policy::resolve_at_root`] finds it.
fn project_policy_path(data_dir: &Path, project: &str, project_root: Option<&Path>) -> PathBuf {
    match project_root {
        Some(root) => root.join("policy.yaml"),
        None => crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).project_dir(project).join("policy.yaml"),
    }
}

/// The spawn's sandbox decision for a session whose policy resolved to
/// `resolved`.
pub fn sandbox_decision(
    resolved: &anyhow::Result<Policy>,
    data_dir: &Path,
    project: Option<&str>,
    project_root: Option<&Path>,
    session_id: Option<&str>,
) -> SandboxDecision {
    let not_started = "a participant of a project that turned Claude Code's sandbox on is not started without it";
    // The snapshot: absent is normal (the tiers decide); `on` holds; an
    // unknown value refuses, and so does a snapshot that exists and cannot be
    // read — it may be the only tier that turned the sandbox on, even where
    // `resolve` returned a policy after passing over it.
    let snapshot = session_id.map(|sid| tier_key(&session_policy_path(data_dir, sid)));
    match &snapshot {
        Some(TierKey::Unknown(why)) => return SandboxDecision::Refuse(format!("{why}; {not_started}")),
        Some(TierKey::Unreadable(why)) => {
            return SandboxDecision::Refuse(format!(
                "this session's policy snapshot cannot be used: {why}, so bot-hq cannot tell whether \
                 it turned Claude Code's sandbox on; {not_started}"
            ))
        }
        Some(TierKey::Set(SandboxMode::On)) => return SandboxDecision::On,
        _ => {}
    }
    let error = match resolved {
        Ok(policy) => {
            return if policy.sandbox == SandboxMode::On { SandboxDecision::On } else { SandboxDecision::Off };
        }
        Err(e) => format!("{e:#}"),
    };
    let mut tiers = vec![general_policy_path(data_dir)];
    if let Some(project) = project {
        tiers.push(project_policy_path(data_dir, project, project_root));
    }
    for path in tiers {
        match tier_key(&path) {
            TierKey::Absent | TierKey::Set(SandboxMode::Off) => {}
            TierKey::Set(SandboxMode::On) => {
                return SandboxDecision::Refuse(format!(
                    "the session's policy cannot be read ({error}), and {} says `sandbox: on`; {not_started}",
                    path.display()
                ))
            }
            TierKey::Unknown(why) | TierKey::Unreadable(why) => {
                return SandboxDecision::Refuse(format!(
                    "the session's policy cannot be read ({error}), and {why}, so bot-hq cannot tell whether \
                     this project turned Claude Code's sandbox on; {not_started}"
                ))
            }
        }
    }
    SandboxDecision::Off
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn decide(dir: &Path) -> SandboxDecision {
        let resolved = Policy::resolve(dir, Some("foo"), Some("s1"));
        sandbox_decision(&resolved, dir, Some("foo"), None, Some("s1"))
    }

    fn project(dir: &Path) -> PathBuf {
        project_policy_path(dir, "foo", None)
    }

    fn refused(d: &SandboxDecision, part: &str) -> bool {
        matches!(d, SandboxDecision::Refuse(why) if why.contains(part))
    }

    /// A resolved policy decides; nothing written is off.
    #[test]
    fn a_resolved_policy_decides() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(decide(dir.path()), SandboxDecision::Off);
        write(&project(dir.path()), "sandbox: on\n");
        assert_eq!(decide(dir.path()), SandboxDecision::On);
        write(&project(dir.path()), "sandbox: off\npush_gate: ask\n");
        assert_eq!(decide(dir.path()), SandboxDecision::Off);
    }

    /// A policy that fails its parse: with `sandbox: on` in it the
    /// participant is refused; without the key it spawns as today.
    #[test]
    fn a_malformed_policy_refuses_only_where_the_sandbox_is_on() {
        let dir = tempfile::tempdir().unwrap();
        write(&project(dir.path()), "sandbox: on\npush_gate: sometimes\n");
        assert!(Policy::resolve(dir.path(), Some("foo"), Some("s1")).is_err());
        let d = decide(dir.path());
        assert!(refused(&d, "says `sandbox: on`") && refused(&d, "policy.yaml"), "{d:?}");

        write(&project(dir.path()), "push_gate: sometimes\n");
        assert_eq!(decide(dir.path()), SandboxDecision::Off, "no key: as today");
        write(&project(dir.path()), "sandbox: off\npush_gate: sometimes\n");
        assert_eq!(decide(dir.path()), SandboxDecision::Off);
        // The general tier counts the same way.
        write(&general_policy_path(dir.path()), "sandbox: on\nforce_push: maybe\n");
        assert!(refused(&decide(dir.path()), "general-policy.yaml"));
    }

    /// A tier that is not valid YAML, or holds an unknown value, refuses:
    /// whether the project opted in cannot be told.
    #[test]
    fn a_tier_that_cannot_be_read_refuses() {
        let dir = tempfile::tempdir().unwrap();
        write(&project(dir.path()), "sandbox: [\n");
        assert!(refused(&decide(dir.path()), "is not valid YAML"));
        write(&project(dir.path()), "sandbox: yes\n");
        assert!(refused(&decide(dir.path()), "neither on nor off"));
        write(&project(dir.path()), "- a list\n");
        assert!(refused(&decide(dir.path()), "not a policy mapping"));
    }

    /// The snapshot: absent, the tiers decide; existing and not valid YAML or
    /// unreadable, it refuses even though `resolve` returns the blueprints'
    /// policy past it (the blueprints say nothing of the sandbox here);
    /// readable with `on`, it holds even where `resolve` fell back past it.
    #[test]
    fn the_snapshot_refuses_when_unreadable_and_holds_when_on() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(decide(dir.path()), SandboxDecision::Off, "no snapshot: the tiers decide");
        let snapshot = session_policy_path(dir.path(), "s1");
        write(&snapshot, "sandbox: [\n");
        assert!(Policy::resolve(dir.path(), Some("foo"), Some("s1")).is_ok(), "resolve passes over it");
        let d = decide(dir.path());
        assert!(refused(&d, "policy snapshot cannot be used") && refused(&d, "is not valid YAML"), "{d:?}");
        // A snapshot that exists but cannot be read (a folder in its place).
        std::fs::remove_file(&snapshot).unwrap();
        std::fs::create_dir_all(&snapshot).unwrap();
        assert!(Policy::resolve(dir.path(), Some("foo"), Some("s1")).is_ok(), "resolve passes over it");
        assert!(refused(&decide(dir.path()), "cannot be read"));

        let dir = tempfile::tempdir().unwrap();
        let snapshot = session_policy_path(dir.path(), "s1");
        // Valid YAML that fails the policy's parse: `resolve` falls back to
        // the blueprints, which say nothing; the snapshot's `on` holds.
        write(&snapshot, "sandbox: on\npush_gate: sometimes\n");
        assert!(Policy::resolve(dir.path(), Some("foo"), Some("s1")).is_ok());
        assert_eq!(decide(dir.path()), SandboxDecision::On);
        write(&snapshot, "sandbox: maybe\n");
        assert!(refused(&decide(dir.path()), "neither on nor off"));
    }
}
