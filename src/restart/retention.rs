//! Retire only settled, host-owned restart records. An interrupted deletion
//! resumes from a private ticket tied to the original directory's identity.
use super::{
    handover,
    record::{exclusive, private_file, read_json, write_json, Owner, Record},
    status,
    wake::Debt,
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File};
use std::io::ErrorKind;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

const KEEP: usize = 5;
const PREFIX: &str = ".retiring-";

fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// A startup's readiness receipt, `ready-<candidate|old>-<nanoseconds>.json`.
fn ready_receipt(name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("ready-")
        .and_then(|n| n.strip_suffix(".json"))
    else {
        return false;
    };
    let nonce = rest
        .strip_prefix("candidate-")
        .or_else(|| rest.strip_prefix("old-"));
    nonce.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn minted(id: &str) -> bool {
    let mut parts = id.split('-');
    let (Some(date), Some(commit), Some(uuid)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let date = date.as_bytes();
    date.len() == 20
        && date[0] == b'r'
        && date[9] == b'T'
        && date[19] == b'Z'
        && date[1..9]
            .iter()
            .chain(&date[10..19])
            .all(u8::is_ascii_digit)
        && hex(commit, 7)
        && hex(uuid, 32)
        && parts.next().is_none()
}

fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[derive(Serialize)]
pub(crate) struct BuildAssets {
    retained_checkout: Option<std::path::PathBuf>,
    cargo_cache: Option<Cache>,
    checkout_removed: bool,
}

#[derive(Serialize)]
struct Cache {
    path: std::path::PathBuf,
    returned: bool,
    /// Removed after its build was abandoned: the path no longer exists.
    reclaimed: bool,
}

pub(crate) fn assets(record: &Record, steps: &[super::record::Milestone]) -> Result<BuildAssets> {
    let tree = record.dir.join("tree");
    let receipt = record.dir.join("cargo-cache.json");
    // On older records the worker could only enter its quiet wait after
    // build_with returned the cache. A failed Git removal had to be recorded
    // before that return, even on those versions.
    let completed = steps.iter().any(|s| s.step == "build-finished")
        && steps.iter().any(|s| s.step == "waiting-for-quiet");
    let checkout_removed = steps.iter().any(|s| s.step == "checkout-removed")
        || (completed && !steps.iter().any(|s| s.step == "build-tree-kept"));
    let cargo_cache = if present(&receipt)? {
        let name: String = read_json(&receipt)?;
        ensure!(
            name.strip_prefix("target-").is_some_and(minted),
            "invalid Cargo cache receipt"
        );
        let returned = completed
            || steps
                .iter()
                .any(|s| s.step == "cache-returned" && s.detail == name);
        let reclaimed = steps
            .iter()
            .any(|s| s.step == "cache-reclaimed" && s.detail == name);
        let path = record
            .dir
            .ancestors()
            .nth(2)
            .context("missing local root")?
            .join("restart-build")
            .join(name);
        Some(Cache {
            path,
            returned,
            reclaimed,
        })
    } else {
        None
    };
    Ok(BuildAssets {
        retained_checkout: present(&tree)?.then_some(tree),
        cargo_cache,
        checkout_removed,
    })
}

#[derive(Clone, Copy)]
enum Area {
    Root,
    Wake,
    Attempt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    dev: u64,
    ino: u64,
    // Directories change as their approved children are unlinked. For a
    // regular file also bind timestamps and size across process restarts.
    file: Option<(u64, i64, i64, i64, i64)>,
}

impl Identity {
    fn of(md: &fs::Metadata) -> Self {
        Self {
            dev: md.dev(),
            ino: md.ino(),
            file: md.is_file().then(|| {
                (
                    md.len(),
                    md.mtime(),
                    md.mtime_nsec(),
                    md.ctime(),
                    md.ctime_nsec(),
                )
            }),
        }
    }
}

type Manifest = BTreeMap<std::path::PathBuf, Identity>;

struct Entry {
    name: std::ffi::CString,
    identity: Identity,
    child: Option<Inventory>,
}

struct Inventory {
    dir: File,
    entries: Vec<Entry>,
}

impl Inventory {
    fn read(path: &Path, area: Area, device: u64) -> Result<Option<Self>> {
        let dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        let md = dir.metadata()?;
        if md.dev() != device {
            return Ok(None);
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let file = entry.file_name();
            let Some(name) = file.to_str() else {
                return Ok(None);
            };
            let md = entry.path().symlink_metadata()?;
            if md.dev() != device {
                return Ok(None);
            }
            let nested = match area {
                Area::Root if name == "wake" => Some(Area::Wake),
                Area::Root if name.strip_prefix("attempt-").is_some_and(|s| hex(s, 32)) => {
                    Some(Area::Attempt)
                }
                _ => None,
            };
            let child = if let Some(nested) = nested {
                if !md.is_dir() {
                    return Ok(None);
                }
                let Some(child) = Self::read(&entry.path(), nested, device)? else {
                    return Ok(None);
                };
                let opened = child.dir.metadata()?;
                ensure!(
                    opened.dev() == md.dev() && opened.ino() == md.ino(),
                    "retirement subdirectory changed"
                );
                Some(child)
            } else {
                let known = match area {
                    Area::Root => matches!(
                        name,
                        "request.json"
                            | "state"
                            | "state.lock"
                            | "build.log"
                            | "cargo-cache.json"
                            | "build-group.json"
                            | "candidate"
                            | "bot-hq"
                            | "planner-before.db"
                            | "classic-before.db"
                            | "bot-hq.log.before"
                            | "supervisor.log"
                            | "watch.log"
                            | "alarm.claim"
                            | "disarm"
                    ),
                    Area::Wake => name.split_once('.').is_some_and(|(p, ext)| {
                        p.parse::<i64>().is_ok_and(|i| i > 0 && i.to_string() == p)
                            && matches!(ext, "json" | "lock")
                    }),
                    Area::Attempt => {
                        matches!(
                            name,
                            "handover.json" | "decision.json" | "supervisor.ready" | "watch.ready"
                        ) || ready_receipt(name)
                    }
                };
                if !known || !md.is_file() {
                    return Ok(None);
                }
                None
            };
            entries.push(Entry {
                name: std::ffi::CString::new(name)?,
                identity: Identity::of(&md),
                child,
            });
        }
        let named = path.symlink_metadata()?;
        ensure!(
            named.dev() == md.dev() && named.ino() == md.ino(),
            "retirement directory changed"
        );
        Ok(Some(Self { dir, entries }))
    }

    fn manifest(&self, prefix: &Path, out: &mut Manifest) -> Result<()> {
        for entry in &self.entries {
            let relative = prefix.join(entry.name.to_str()?);
            out.insert(relative.clone(), entry.identity.clone());
            if let Some(child) = &entry.child {
                child.manifest(&relative, out)?;
            }
        }
        Ok(())
    }

    fn identities(&self) -> Result<Manifest> {
        let mut out = Manifest::new();
        self.manifest(Path::new(""), &mut out)?;
        Ok(out)
    }

    /// Unlink only entries in the checked snapshot, relative to open parent
    /// directories. A late file makes rmdir fail; a link never redirects us.
    fn remove_contents(self) -> Result<()> {
        for Entry {
            name,
            identity,
            child,
        } in self.entries
        {
            let flags = if child.is_some() {
                libc::AT_REMOVEDIR
            } else {
                0
            };
            let open_flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
            // SAFETY: the open directory and single terminated basename live
            // through openat. The returned descriptor is owned exactly once.
            let fd = unsafe { libc::openat(self.dir.as_raw_fd(), name.as_ptr(), open_flags) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let held = unsafe { File::from_raw_fd(fd) };
            ensure!(
                Identity::of(&held.metadata()?) == identity,
                "retired entry changed"
            );
            if let Some(child) = child {
                child.remove_contents()?;
            }
            // SAFETY: one basename in our pinned directory, never recursively.
            if unsafe { libc::unlinkat(self.dir.as_raw_fd(), name.as_ptr(), flags) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
        Ok(())
    }
}

struct Settled {
    directory: File,
    entries: Manifest,
    _locks: Vec<File>,
}

fn settled(record: &Record) -> Result<Option<Settled>> {
    if !minted(&record.id) {
        return Ok(None);
    }
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&record.dir)?;
    let state = private_file(&record.dir.join("state.lock"), false)?;
    if !exclusive(&state, false)? {
        return Ok(None);
    }
    let mut locks = vec![state];
    let steps = record.milestones()?;
    let Some(outcome) = status::outcome(&steps) else {
        return Ok(None);
    };
    if !matches!(
        outcome.step.as_str(),
        "window-passed"
            | "old-window-passed"
            | "old-ready-late"
            | "old-degraded"
            | "candidate-serving-unsupervised"
            | "cancelled"
            | "gave-up"
            | "build-failed"
            | "candidate-refused"
            | "handover-failed"
            | "stop-failed"
    ) {
        return Ok(None);
    }
    if steps.iter().any(|s| s.step == "main-moving")
        && !steps.iter().any(|s| s.step == "main-moved")
    {
        return Ok(None);
    }
    if steps.iter().any(|s| s.step == "handover-unconfirmed") {
        return Ok(None);
    }
    // Databases a person decided about, or must: their copies and the files
    // a restore displaced stay until a person removes the record.
    if steps.iter().any(|s| {
        matches!(
            s.step.as_str(),
            "db-kept-for-decision" | "db-restored-by-choice" | "restore-failed" | "schemas-unexpected"
        )
    }) {
        return Ok(None);
    }
    let md = record.dir.symlink_metadata()?;
    let Some(inventory) = Inventory::read(&record.dir, Area::Root, md.dev())? else {
        return Ok(None);
    };
    let build = assets(record, &steps)?;
    if (!build.checkout_removed
        && steps
            .iter()
            .any(|s| matches!(s.step.as_str(), "build-begun" | "build-tree-kept")))
        || build.retained_checkout.is_some()
        || build
            .cargo_cache
            .as_ref()
            .is_some_and(|c| !c.returned || !build.checkout_removed)
    {
        return Ok(None);
    }
    let request = record.request()?;
    request.revision.validate()?;
    if !record
        .id
        .split('-')
        .nth(1)
        .is_some_and(|short| request.revision.commit.starts_with(short))
    {
        return Ok(None);
    }
    let recipients: std::collections::HashSet<_> = std::iter::once(&request.requested_by)
        .chain(&request.also_wake)
        .map(|to| to.participant.to_string())
        .collect();
    for entry in fs::read_dir(record.dir.join("wake"))? {
        let name = entry?.file_name();
        if !name
            .to_str()
            .and_then(|s| s.split_once('.'))
            .is_some_and(|(p, _)| recipients.contains(p))
        {
            return Ok(None);
        }
    }
    for entry in fs::read_dir(&record.dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name.to_str().and_then(|n| n.strip_prefix("attempt-")) {
            let hash = super::record::file_hash(&entry.path().join("handover.json"))?;
            let attempt = handover::Attempt::open(record, id, &hash)?;
            if attempt.decision()?.is_none() {
                return Ok(None);
            }
        }
    }
    for to in std::iter::once(&request.requested_by).chain(&request.also_wake) {
        let dir = record.dir.join("wake");
        let lock = private_file(&dir.join(format!("{}.lock", to.participant)), false)?;
        if !exclusive(&lock, false)? {
            return Ok(None);
        }
        locks.push(lock);
        let d: Debt = read_json(&dir.join(format!("{}.json", to.participant)))?;
        if d.paused_after.is_some()
            || d.session != to.session
            || d.slug != to.slug
            || d.participant != to.participant
            || !(d.state == "dropped"
                || (d.state == "delivered"
                    && d.effective_participant > 0
                    && d.notice_message_id.is_some_and(|id| id > 0)
                    && d.delivered_at
                        .as_deref()
                        .is_some_and(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok())))
        {
            return Ok(None);
        }
    }
    if (present(&record.dir.join("bot-hq"))? || steps.iter().any(|s| s.step == "handover-prepared"))
        && handover::helpers_running(record)?
    {
        return Ok(None);
    }
    let md = directory.metadata()?;
    let current = record.dir.symlink_metadata()?;
    ensure!(
        md.dev() == current.dev() && md.ino() == current.ino(),
        "restart directory changed during review"
    );
    Ok(Some(Settled {
        directory,
        entries: inventory.identities()?,
        _locks: locks,
    }))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    id: String,
    entries: Manifest,
    dev: u64,
    ino: u64,
}

fn finish_retirement(root: &Path, id: &str) -> Result<()> {
    let bin = root.join(format!("{PREFIX}{id}"));
    ensure!(
        minted(id) && bin.symlink_metadata()?.is_dir(),
        "invalid retirement directory"
    );
    let claim = bin.join("claim.json");
    let payload = bin.join("record");
    if present(&claim)? {
        let ticket: Ticket = read_json(&claim)?;
        ensure!(ticket.id == id, "retirement ticket mismatch");
        if present(&payload)? {
            let md = payload.symlink_metadata()?;
            ensure!(
                md.is_dir() && md.dev() == ticket.dev && md.ino() == ticket.ino,
                "retired contents changed; preserving them"
            );
            let inventory = Inventory::read(&payload, Area::Root, ticket.dev)?
                .context("unrecognized retired contents")?;
            ensure!(
                inventory.dir.metadata()?.ino() == ticket.ino,
                "retirement payload replaced"
            );
            // A resume may see fewer entries after an interrupted unlink.
            // It cannot authorize an added name, a replacement or an edit.
            ensure!(
                inventory
                    .identities()?
                    .iter()
                    .all(|(path, id)| ticket.entries.get(path) == Some(id)),
                "retired files differ from the approved manifest"
            );
            inventory.remove_contents()?;
            fs::remove_dir(payload)?;
            File::open(&bin)?.sync_all()?;
        }
        fs::remove_file(claim)?;
    }
    // An unknown file, even in an interrupted retirement, stays in place.
    fs::remove_dir(bin)?;
    File::open(root)?.sync_all()?;
    Ok(())
}

pub(crate) fn sweep(local: &Path) -> Result<Vec<String>> {
    let mut removed = Vec::new();
    let root = local.join("restarts");
    if !present(&root)? {
        return Ok(removed);
    }
    let pending = || -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&root)? {
            let name = entry?.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|s| s.strip_prefix(PREFIX))
                .filter(|s| minted(s))
            {
                ids.push(id.to_owned());
            }
        }
        Ok(ids)
    };
    if status::records(local)?.len() <= KEEP && pending()?.is_empty() {
        return Ok(removed);
    }
    if Owner::is_held(local)? || present(&local.join("restart38.owner"))? {
        return Ok(removed);
    }
    let owner = Owner::take(local)?;
    let pinned = owner.named_record()?;
    for id in pending()? {
        if let Err(e) = finish_retirement(&root, &id) {
            tracing::warn!(restart=%id,error=%e,"retirement retained");
        }
    }
    let mut count = 0;
    for record in status::records(local)? {
        let settled = match settled(&record) {
            Ok(Some(locks)) => locks,
            Ok(None) => continue,
            Err(e) => {
                tracing::debug!(restart=%record.id,error=%e,"retaining unverified restart");
                continue;
            }
        };
        count += 1;
        if count <= KEEP || pinned == record.id {
            continue;
        }
        let bin = root.join(format!("{PREFIX}{}", record.id));
        let md = settled.directory.metadata()?;
        let current = record.dir.symlink_metadata()?;
        if current.dev() != md.dev() || current.ino() != md.ino() {
            continue;
        }
        DirBuilder::new().mode(0o700).create(&bin)?;
        write_json(
            &bin.join("claim.json"),
            &Ticket {
                id: record.id.clone(),
                entries: settled.entries,
                dev: md.dev(),
                ino: md.ino(),
            },
            true,
        )?;
        File::open(&root)?.sync_all()?;
        fs::rename(&record.dir, bin.join("record"))?;
        File::open(&bin)?.sync_all()?;
        File::open(&root)?.sync_all()?;
        finish_retirement(&root, &record.id)?;
        tracing::info!(restart=%record.id, "retired settled restart record");
        removed.push(record.id);
        if removed.len() >= 4 {
            break;
        }
    }
    owner.release()?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::record::{tests::request, Owner};
    use std::os::unix::fs::symlink;

    fn sample(local: &Path, outcome: &str, wake: &str) -> Record {
        let owner = Owner::take(local).unwrap();
        let req = request();
        let r = owner.schedule(&req).unwrap();
        let to = req.requested_by;
        let dir = r.dir.join("wake");
        fs::create_dir(&dir).unwrap();
        private_file(&dir.join(format!("{}.lock", to.participant)), true).unwrap();
        write_json(
            &dir.join(format!("{}.json", to.participant)),
            &Debt {
                session: to.session,
                participant: to.participant,
                slug: to.slug,
                effective_participant: to.participant,
                state: wake.into(),
                notice_message_id: Some(42),
                delivered_at: Some(crate::storage::now_utc()),
                associated_halt: None,
                decided: false,
                no_turn: None,
                on_authority: None,
                paused_after: None,
            },
            true,
        )
        .unwrap();
        r.mark(outcome, "").unwrap();
        owner.release().unwrap();
        // IDs sort by milliseconds, with UUID only as a tie breaker.
        std::thread::sleep(std::time::Duration::from_millis(2));
        r
    }

    #[test]
    fn keeps_five_settled_records_plus_every_unfinished_or_uncertain_one() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path();
        let pending = sample(local, "waiting-for-quiet", "delivered");
        let debt = sample(local, "gave-up", "posted");
        let decision = sample(local, "db-kept-for-decision", "delivered");
        let tree = sample(local, "build-failed", "delivered");
        fs::create_dir(tree.dir.join("tree")).unwrap();
        fs::write(tree.dir.join("tree/notes"), "uncommitted work").unwrap();
        let cache = sample(local, "cancelled", "dropped");
        let name = format!("target-{}", cache.id);
        write_json(&cache.dir.join("cargo-cache.json"), &name, true).unwrap();
        let external = local.join("restart-build").join(&name);
        fs::create_dir_all(&external).unwrap();
        fs::write(external.join("cache-proof"), "still owned").unwrap();
        let link = sample(local, "gave-up", "delivered");
        symlink(
            &external,
            link.dir.join("attempt-deadbeefdeadbeefdeadbeefdeadbeef"),
        )
        .unwrap();
        let registered = sample(local, "gave-up", "delivered");
        registered
            .mark("build-tree-kept", "Git registration not confirmed removed")
            .unwrap();
        let live = sample(local, "waiting-for-quiet", "delivered");
        let owner = Owner::take(local).unwrap();
        let attempt = handover::Attempt::seal(
            &owner,
            &live,
            super::super::procs::Process::current().unwrap(),
            vec![],
            "c".repeat(64),
            "a".repeat(64),
        )
        .unwrap();
        attempt
            .decide(&owner, &live, handover::Verdict::Go)
            .unwrap();
        write_json(
            &attempt.dir.join("watch.ready"),
            &super::super::procs::Process::current().unwrap(),
            true,
        )
        .unwrap();
        live.mark("old-window-passed", "").unwrap();
        owner.release().unwrap();
        let mut normal = Vec::new();
        for _ in 0..8 {
            normal.push(sample(local, "window-passed", "delivered"));
        }
        // This known cache is reusable independently of its retired record.
        write_json(&normal[0].dir.join("cargo-cache.json"), &name, true).unwrap();
        normal[0].mark("checkout-removed", "").unwrap();
        normal[0].mark("cache-returned", &name).unwrap();
        write_json(&normal[2].dir.join("cargo-cache.json"), &name, true).unwrap();
        normal[2]
            .mark("build-finished", "qualified digest")
            .unwrap();
        normal[2].mark("waiting-for-quiet", "").unwrap(); // pre-retention build receipt
        let owner = Owner::take(local).unwrap();
        assert!(sweep(local).unwrap().is_empty());
        owner.release().unwrap();
        let locked = private_file(&normal[1].dir.join("state.lock"), false).unwrap();
        assert!(exclusive(&locked, false).unwrap());
        sweep(local).unwrap();
        assert!(normal[1].dir.exists());
        // Unlock before closing. A child forked by a concurrent test holds a
        // copy of the descriptor until it execs, and a close leaves the lock
        // held for that long, so this sweep would retain the record.
        crate::restart::record::unlock(&locked).unwrap();
        drop(locked);
        sweep(local).unwrap();
        for record in &normal[..3] {
            assert!(!record.dir.exists());
        }
        for record in &normal[3..] {
            assert!(record.dir.is_dir());
        }
        for record in [pending, debt, decision, tree, cache, link, registered, live] {
            assert!(record.dir.is_dir());
        }
        assert_eq!(
            fs::read_to_string(external.join("cache-proof")).unwrap(),
            "still owned"
        );
        assert!(sweep(local).unwrap().is_empty());
    }

    #[test]
    fn an_attempt_holding_a_readiness_receipt_can_retire() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let device = dir.metadata().unwrap().dev();
        fs::write(dir.join("handover.json"), "{}").unwrap();
        fs::write(dir.join("ready-candidate-1764706800123456789.json"), "{}").unwrap();
        fs::write(dir.join("ready-old-17.json"), "{}").unwrap();
        let inventory = Inventory::read(dir, Area::Attempt, device).unwrap();
        assert_eq!(inventory.map(|i| i.entries.len()), Some(3));
        for stray in [
            "ready-other-1.json",
            "ready-old-.json",
            "ready-old-+1.json",
            "ready-old-01x.json",
            "ready-candidate-1.json.partial",
        ] {
            let other = tempfile::tempdir().unwrap();
            fs::write(other.path().join(stray), "{}").unwrap();
            assert!(
                Inventory::read(other.path(), Area::Attempt, device)
                    .unwrap()
                    .is_none(),
                "{stray}"
            );
        }
    }

    #[test]
    fn retirement_never_unlinks_late_or_replaced_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let wake = dir.join("wake");
        fs::create_dir(&wake).unwrap();
        fs::write(wake.join("1.lock"), "owned").unwrap();
        let device = dir.metadata().unwrap().dev();
        let inventory = Inventory::read(dir, Area::Root, device).unwrap().unwrap();
        fs::write(wake.join("operator-note"), "late").unwrap();
        assert!(inventory.remove_contents().is_err());
        assert_eq!(fs::read(wake.join("operator-note")).unwrap(), b"late");

        let second = tempfile::tempdir().unwrap();
        let path = second.path().join("state");
        fs::write(&path, "old").unwrap();
        let inv = Inventory::read(
            second.path(),
            Area::Root,
            second.path().metadata().unwrap().dev(),
        )
        .unwrap()
        .unwrap();
        fs::rename(&path, second.path().join("original")).unwrap();
        fs::write(&path, "replacement").unwrap();
        assert!(inv.remove_contents().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
    }

    #[test]
    fn resumes_an_interrupted_retirement_but_preserves_unrecognized_payloads() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path();
        for fault in [
            "unknown name",
            "late recognized name",
            "replacement",
            "edited",
            "no manifest",
            "partial",
        ] {
            let r = sample(local, "gave-up", "dropped");
            let root = r.dir.parent().unwrap();
            let bin = root.join(format!("{PREFIX}{}", r.id));
            fs::create_dir(&bin).unwrap();
            fs::write(r.dir.join("build.log"), "approved build log").unwrap();
            let md = r.dir.metadata().unwrap();
            let approved = Inventory::read(&r.dir, Area::Root, md.dev())
                .unwrap()
                .unwrap()
                .identities()
                .unwrap();
            if fault == "no manifest" {
                write_json(
                    &bin.join("claim.json"),
                    &serde_json::json!({"id":r.id,"dev":md.dev(),"ino":md.ino()}),
                    true,
                )
                .unwrap();
            } else {
                write_json(
                    &bin.join("claim.json"),
                    &Ticket {
                        id: r.id.clone(),
                        dev: md.dev(),
                        ino: md.ino(),
                        entries: approved,
                    },
                    true,
                )
                .unwrap();
            }
            let payload = bin.join("record");
            fs::rename(&r.dir, &payload).unwrap();
            fs::remove_file(payload.join("request.json")).unwrap();
            let protected = match fault {
                "unknown name" => Some(payload.join("operator-note")),
                "late recognized name" => Some(payload.join("watch.log")),
                "replacement" => {
                    fs::rename(payload.join("build.log"), tmp.path().join("original-log")).unwrap();
                    Some(payload.join("build.log"))
                }
                "edited" => Some(payload.join("build.log")),
                _ => None,
            };
            if let Some(path) = &protected {
                fs::write(path, "keep").unwrap();
            }
            sweep(local).unwrap();
            assert_eq!(bin.exists(), fault != "partial", "{fault}");
            if let Some(path) = protected {
                assert_eq!(fs::read_to_string(path).unwrap(), "keep");
                assert!(
                    payload.join("state").exists(),
                    "manifest validation precedes any unlink"
                );
            }
        }
    }

    /// A schema change's classic copy retires with its settled record; a
    /// record whose databases a person decided about, or must, never does.
    #[test]
    fn records_of_a_database_decision_are_never_retired() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path();
        let restored = sample(local, "old-window-passed", "delivered");
        restored.mark("db-restored-by-choice", "classic a planner b").unwrap();
        let failed = sample(local, "old-window-passed", "delivered");
        failed.mark("restore-failed", "moving").unwrap();
        let kept = sample(local, "old-window-passed", "delivered");
        kept.mark("db-kept-for-decision", "differ").unwrap();
        let unexpected = sample(local, "schemas-unexpected", "delivered");
        let copied = sample(local, "window-passed", "delivered");
        fs::write(copied.dir.join("classic-before.db"), "copy").unwrap();
        for _ in 0..5 {
            sample(local, "window-passed", "delivered");
        }
        let removed = sweep(local).unwrap();
        assert_eq!(removed, vec![copied.id.clone()]);
        for record in [restored, failed, kept, unexpected] {
            assert!(record.dir.is_dir(), "{}", record.id);
        }
    }
}
