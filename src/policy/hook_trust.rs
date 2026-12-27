//! The git hooks' trust anchors for a worker inside Claude Code's sandbox
//! (#217 C2b-2).
//!
//! bot-hq's git hooks run inside whatever runs `git`. Under the sandbox that
//! is the worker's own sandbox, so a hook can read only what the worker can:
//! not the database, not `hook-token`, not the policy snapshots. A hook there
//! has to ask the running app, and nothing it can read can prove to it that
//! the answer came from the app: a worker reads the same files. So:
//!
//! - **Where the hook runs** is decided by a probe file the app keeps in its
//!   data folder ([`PROBE_FILE`]), on the private list that the sandbox denies.
//!   Only a probe that reads back with the exact contents means "not inside a
//!   sandbox" ([`HookPlace::Lenient`]); a denied (EPERM, measured on macOS), a
//!   missing or a changed probe means [`HookPlace::Strict`]. A worker cannot
//!   make the lenient answer appear: it cannot read the probe, and the data
//!   folder is not writable from inside the sandbox. The probe's location is
//!   the `--data-dir` written into the hook at install, never the environment.
//! - **The app signs every answer** on the strict path with an Ed25519 key
//!   whose private half is in the data folder ([`SIGNING_KEY_FILE`], denied)
//!   and whose public half is beside the probe ([`VERIFY_KEY_FILE`], readable,
//!   not writable from the sandbox). The signed message binds the hook's fresh
//!   nonce, the session, the hook's ticket, the endpoint, the exact request and
//!   the whole answer ([`verdict_message`]), so a process that answers on the
//!   app's port without the key, or replays another answer, is refused.
//!
//! What this does not make a git hook: a worker that runs `git` itself can
//! skip its hooks (`--no-verify`, `-c core.hooksPath=…`). The hooks are the
//! commit checkpoint for cooperative work, and this module makes that
//! checkpoint's answer trustworthy when it runs; it is not a file-access
//! boundary.

use anyhow::{anyhow, bail, Context, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// The header a hook presents its ticket in.
pub const HOOK_TICKET_HEADER: &str = "x-bot-hq-hook-ticket";
/// The environment variable a participant's runtime carries its ticket in.
/// Not a private name (`policy::boundary::is_private_env`), so the spawn's
/// scrub and the `SessionStart` unset step keep it for the git hooks.
pub const HOOK_TICKET_ENV: &str = "BOT_HQ_HOOK_TICKET";
/// The two read-only endpoints the strict path asks.
pub const COMPACT_STATE_ENDPOINT: &str = "/hooks/compact-state";
pub const FINDINGS_ENDPOINT: &str = "/hooks/findings";
pub const POLICY_ENDPOINT: &str = "/hooks/policy";
/// The strict path's push approval: the same user decision as
/// `/hooks/pre-push`, asked with the ticket and answered signed.
pub const PRE_PUSH_ENDPOINT: &str = "/hooks/pre-push-signed";

/// The probe file, under `<data_dir>/.local`.
pub const PROBE_FILE: &str = "boundary-probe";
/// What the probe holds. Fixed, so a hook can tell the app's probe from a
/// file of the same name that holds anything else.
pub const PROBE_CONTENTS: &[u8] = b"bot-hq boundary probe v1\n";
/// The folder that holds the app's signing key, under `<data_dir>/.local`
/// (0700). The whole folder is on the private list, so the key is never
/// readable to a worker: not as the key, and not as the temporary file it is
/// written through when it is made or rolled over.
pub const SIGNING_KEY_DIR: &str = "hook-keys";
/// The app's signing key (32 raw bytes, 0600), in [`SIGNING_KEY_DIR`].
pub const SIGNING_KEY_FILE: &str = "hook-signing.key";
/// The matching public key (64 hex characters and a newline), beside it.
pub const VERIFY_KEY_FILE: &str = "hook-verify.pub";
/// The first field of every signed message. A new layout gets a new version.
pub const VERDICT_DOMAIN: &[u8] = b"bhq-hook-verdict/v1";
/// The longest probe a hook reads: anything longer is not the app's.
const PROBE_READ_MOST: u64 = 64;

fn local_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(".local")
}

pub fn probe_path(data_dir: &Path) -> PathBuf {
    local_dir(data_dir).join(PROBE_FILE)
}

pub fn signing_key_dir(data_dir: &Path) -> PathBuf {
    local_dir(data_dir).join(SIGNING_KEY_DIR)
}

pub fn signing_key_path(data_dir: &Path) -> PathBuf {
    signing_key_dir(data_dir).join(SIGNING_KEY_FILE)
}

pub fn verify_key_path(data_dir: &Path) -> PathBuf {
    local_dir(data_dir).join(VERIFY_KEY_FILE)
}

/// Where a git hook runs, as far as it can tell from the probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookPlace {
    /// The probe reads back exactly: no sandbox denies the data folder. The
    /// hook keeps its behaviour from before C2b.
    Lenient,
    /// Anything else, with the reason in plain words. Every path that cannot
    /// establish the state it needs refuses.
    Strict(String),
}

/// Open `path` for reading without following a symlink at its last step, and
/// only if what was opened is a regular file (checked on the descriptor).
fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok(file)
}

/// Read the probe and decide. Never fails: an error is a [`HookPlace::Strict`].
pub fn hook_place(data_dir: &Path) -> HookPlace {
    let path = probe_path(data_dir);
    let mut file = match open_regular(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return HookPlace::Strict(format!("the boundary probe {} is missing", path.display()))
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(libc_eperm()) => {
            return HookPlace::Strict(format!(
                "the boundary probe {} cannot be read here (a sandbox denies it)",
                path.display()
            ))
        }
        Err(e) => return HookPlace::Strict(format!("the boundary probe {} cannot be opened: {e}", path.display())),
    };
    let mut bytes = Vec::new();
    if let Err(e) = (&mut file).take(PROBE_READ_MOST).read_to_end(&mut bytes) {
        return HookPlace::Strict(format!("the boundary probe {} cannot be read: {e}", path.display()));
    }
    if bytes == PROBE_CONTENTS {
        HookPlace::Lenient
    } else {
        HookPlace::Strict(format!("the boundary probe {} does not hold what the app wrote", path.display()))
    }
}

#[cfg(unix)]
fn libc_eperm() -> i32 {
    libc::EPERM
}

#[cfg(not(unix))]
fn libc_eperm() -> i32 {
    1
}

/// Write `bytes` to `path` all at once: a temporary file beside it (so in the
/// same folder, and under the same deny rule when the folder is private), its
/// mode set, synced, then renamed over the target. A reader sees the old file
/// or the new one, never a part.
fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".hook-trust-")
        .tempfile_in(dir)
        .with_context(|| format!("creating a temporary file in {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file().set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| anyhow!("replacing {}: {}", path.display(), e.error))?;
    Ok(())
}

/// Make sure the probe exists with its contents. Called at launch, BEFORE any
/// session installs or refreshes its hooks, and never undone at shutdown: a
/// person's commit with the app closed reads it and keeps today's behaviour.
pub fn ensure_probe(data_dir: &Path) -> Result<()> {
    let path = probe_path(data_dir);
    if let Ok(mut file) = open_regular(&path) {
        let mut bytes = Vec::new();
        if (&mut file).take(PROBE_READ_MOST).read_to_end(&mut bytes).is_ok() && bytes == PROBE_CONTENTS {
            return Ok(());
        }
    }
    write_atomic(&path, PROBE_CONTENTS, 0o600)
}

fn random_bytes() -> Result<[u8; 32]> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| anyhow!("no randomness from the system: {e}"))?;
    Ok(bytes)
}

/// A fresh nonce for one hook request.
pub fn nonce() -> Result<[u8; 32]> {
    random_bytes()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let text = text.trim();
    if text.len() != N * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, chunk) in text.as_bytes().chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(out)
}

/// The app's signing key: read, or made with its public half the first time.
/// Both files are in place before this returns, so no answer is ever signed
/// under a key whose public half a hook cannot read. A key file that is not
/// 32 bytes is replaced by a new pair (a rollover): hooks verifying against
/// the old public key refuse until they read the new one.
pub fn ensure_signing_key(data_dir: &Path) -> Result<SigningKey> {
    let dir = signing_key_dir(data_dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("making {} private", dir.display()))?;
    }
    let path = signing_key_path(data_dir);
    let existing = match open_regular(&path) {
        Ok(mut file) => {
            let mut bytes = Vec::new();
            (&mut file).take(33).read_to_end(&mut bytes)?;
            <[u8; 32]>::try_from(bytes.as_slice()).ok()
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let key = match existing {
        Some(secret) => SigningKey::from_bytes(&secret),
        None => {
            let key = SigningKey::from_bytes(&random_bytes()?);
            write_atomic(&path, &key.to_bytes(), 0o600)?;
            key
        }
    };
    let public = format!("{}\n", hex(key.verifying_key().as_bytes()));
    let verify = verify_key_path(data_dir);
    if std::fs::read_to_string(&verify).ok().as_deref() != Some(public.as_str()) {
        write_atomic(&verify, public.as_bytes(), 0o644)?;
    }
    Ok(key)
}

/// The public key at the pinned location, as a hook reads it.
pub fn read_verify_key(data_dir: &Path) -> Result<VerifyingKey> {
    let path = verify_key_path(data_dir);
    let mut text = String::new();
    open_regular(&path)
        .with_context(|| format!("opening {}", path.display()))?
        .take(PROBE_READ_MOST + 2)
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    let bytes = unhex::<32>(&text).ok_or_else(|| anyhow!("{} does not hold a public key", path.display()))?;
    VerifyingKey::from_bytes(&bytes).map_err(|e| anyhow!("{} does not hold a valid public key: {e}", path.display()))
}

/// SHA-256 of a hook's ticket: the signed message names the ticket without
/// holding it, so a signature never carries the secret.
pub fn ticket_digest(ticket: &str) -> [u8; 32] {
    Sha256::digest(ticket.as_bytes()).into()
}

/// The exact bytes the app signs and the hook verifies. Every field is
/// length-prefixed (8 bytes, big-endian), so no two field lists produce the
/// same bytes.
pub fn verdict_message(
    nonce: &[u8; 32],
    session: &str,
    ticket_digest: &[u8; 32],
    endpoint: &str,
    request: &[u8],
    payload: &[u8],
) -> Vec<u8> {
    let request_digest: [u8; 32] = Sha256::digest(request).into();
    let fields: [&[u8]; 7] = [
        VERDICT_DOMAIN,
        nonce,
        session.as_bytes(),
        ticket_digest,
        endpoint.as_bytes(),
        &request_digest,
        payload,
    ];
    let mut out = Vec::with_capacity(fields.iter().map(|f| f.len() + 8).sum());
    for field in fields {
        out.extend_from_slice(&(field.len() as u64).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

/// What a strict-path endpoint answers: the payload as the exact text that was
/// signed, and the signature.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SignedAnswer {
    pub payload: String,
    pub signature: String,
}

/// The app's side: sign `payload` for the request it answers.
pub fn sign_answer(
    key: &SigningKey,
    nonce: &[u8; 32],
    session: &str,
    ticket_digest: &[u8; 32],
    endpoint: &str,
    request: &[u8],
    payload: String,
) -> SignedAnswer {
    let signature = key.sign(&verdict_message(nonce, session, ticket_digest, endpoint, request, payload.as_bytes()));
    SignedAnswer { payload, signature: hex(&signature.to_bytes()) }
}

/// The hook's side: the payload of `answer` only if it is signed by `key` for
/// exactly this request. Anything else is an error, and the caller refuses.
pub fn verified_payload(
    key: &VerifyingKey,
    nonce: &[u8; 32],
    session: &str,
    ticket_digest: &[u8; 32],
    endpoint: &str,
    request: &[u8],
    answer: &str,
) -> Result<serde_json::Value> {
    let answer: SignedAnswer = serde_json::from_str(answer).context("the app's answer is not a signed answer")?;
    let bytes = unhex::<64>(&answer.signature).ok_or_else(|| anyhow!("the app's answer carries no valid signature"))?;
    let signature = Signature::from_bytes(&bytes);
    let message = verdict_message(nonce, session, ticket_digest, endpoint, request, answer.payload.as_bytes());
    if key.verify(&message, &signature).is_err() {
        bail!("the app's answer is not signed for this request");
    }
    serde_json::from_str(&answer.payload).context("the signed payload is not JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".local")).unwrap();
        dir
    }

    #[test]
    fn only_the_apps_probe_read_back_exactly_is_lenient() {
        let d = data();
        assert!(matches!(hook_place(d.path()), HookPlace::Strict(r) if r.contains("missing")));
        ensure_probe(d.path()).unwrap();
        assert_eq!(hook_place(d.path()), HookPlace::Lenient);
        // Idempotent, and the file is private.
        ensure_probe(d.path()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(probe_path(d.path())).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // Changed contents, a longer file, an empty file: strict.
        for bytes in [&b"bot-hq boundary probe v2\n"[..], &[PROBE_CONTENTS, b"x"].concat(), b""] {
            std::fs::write(probe_path(d.path()), bytes).unwrap();
            assert!(matches!(hook_place(d.path()), HookPlace::Strict(r) if r.contains("does not hold")));
        }
        // ensure_probe repairs it.
        ensure_probe(d.path()).unwrap();
        assert_eq!(hook_place(d.path()), HookPlace::Lenient);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_a_linked_or_a_non_regular_probe_is_strict() {
        use std::os::unix::fs::PermissionsExt;
        let d = data();
        ensure_probe(d.path()).unwrap();
        let path = probe_path(d.path());
        // A denied probe (an unreadable file stands in for the sandbox's EPERM).
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let is_root = unsafe { libc::geteuid() } == 0;
        if !is_root {
            assert!(matches!(hook_place(d.path()), HookPlace::Strict(r) if r.contains("cannot be read here")));
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        // A symlink to a file holding the right contents is not the probe.
        let elsewhere = d.path().join("elsewhere");
        std::fs::write(&elsewhere, PROBE_CONTENTS).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        assert!(matches!(hook_place(d.path()), HookPlace::Strict(_)));
        // A folder, or a pipe, is not the probe either (and a pipe never blocks).
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(matches!(hook_place(d.path()), HookPlace::Strict(_)));
        std::fs::remove_dir(&path).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&path).status().unwrap();
        assert!(made.success());
        assert!(matches!(hook_place(d.path()), HookPlace::Strict(_)));
        // ensure_probe replaces a non-regular entry with the real file.
        std::fs::remove_file(&path).unwrap();
        ensure_probe(d.path()).unwrap();
        assert_eq!(hook_place(d.path()), HookPlace::Lenient);
    }

    #[test]
    fn the_signing_key_is_made_once_with_its_public_half_in_place() {
        let d = data();
        let first = ensure_signing_key(d.path()).unwrap();
        assert_eq!(read_verify_key(d.path()).unwrap(), first.verifying_key());
        let again = ensure_signing_key(d.path()).unwrap();
        assert_eq!(again.to_bytes(), first.to_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(signing_key_path(d.path())), 0o600);
            assert_eq!(mode(verify_key_path(d.path())), 0o644);
        }
        // The key, and every file written while making it, are inside the
        // private folder; `.local` itself holds only the public half.
        assert_eq!(signing_key_path(d.path()).parent().unwrap(), signing_key_dir(d.path()));
        let in_local: Vec<String> = std::fs::read_dir(d.path().join(".local"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        let mut in_local = in_local;
        in_local.sort();
        assert_eq!(in_local, [SIGNING_KEY_DIR, VERIFY_KEY_FILE]);
        let in_keys: Vec<String> = std::fs::read_dir(signing_key_dir(d.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(in_keys, [SIGNING_KEY_FILE]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(signing_key_dir(d.path())).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        // A lost public half is written again from the key.
        std::fs::remove_file(verify_key_path(d.path())).unwrap();
        ensure_signing_key(d.path()).unwrap();
        assert_eq!(read_verify_key(d.path()).unwrap(), first.verifying_key());
        // A damaged key is a rollover: a new pair, and the old public key no
        // longer verifies the new key's answers.
        std::fs::write(signing_key_path(d.path()), b"short").unwrap();
        let rolled = ensure_signing_key(d.path()).unwrap();
        assert_ne!(rolled.to_bytes(), first.to_bytes());
        assert_eq!(read_verify_key(d.path()).unwrap(), rolled.verifying_key());
        let after: Vec<String> = std::fs::read_dir(signing_key_dir(d.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(after, [SIGNING_KEY_FILE], "no staging file left after a rollover");
    }

    /// EYES `afbc0ee5`: the rules a participant is spawned with deny the
    /// key's whole folder (so the file it is staged through on creation and
    /// rollover) and the probe, and leave the public half readable.
    #[test]
    fn the_effective_deny_rules_cover_the_keys_folder_and_the_probe_only() {
        let d = data();
        ensure_signing_key(d.path()).unwrap();
        let rules = crate::policy::boundary::read_deny_rules(Some(d.path()), None);
        // Claude Code's absolute form: `//` then the POSIX path, so
        // `C:\Users\a` is `//c/Users/a` on Windows.
        let rule = |p: PathBuf| format!("Read({})", crate::policy::boundary::absolute_rule_path(&p).unwrap());
        assert!(rules.contains(&rule(signing_key_dir(d.path()).join("**"))), "{rules:?}");
        assert!(rules.contains(&rule(probe_path(d.path()))), "{rules:?}");
        let public = verify_key_path(d.path()).display().to_string();
        assert!(!rules.iter().any(|r| r.contains(&public)), "{rules:?}");
        assert!(!rules.iter().any(|r| r.contains(SIGNING_KEY_FILE)), "only the folder rule names the key: {rules:?}");
    }

    #[test]
    fn a_public_key_file_that_is_not_one_is_an_error() {
        let d = data();
        for text in ["", "zz\n", &"0".repeat(63), &"g".repeat(64)] {
            std::fs::write(verify_key_path(d.path()), text).unwrap();
            assert!(read_verify_key(d.path()).is_err(), "{text:?}");
        }
    }

    fn signed(key: &SigningKey, nonce: &[u8; 32]) -> String {
        serde_json::to_string(&sign_answer(
            key,
            nonce,
            "s1",
            &ticket_digest("ticket-a"),
            "/hooks/findings",
            b"{\"session_id\":\"s1\"}",
            "{\"open\":[]}".to_string(),
        ))
        .unwrap()
    }

    #[test]
    fn an_answer_verifies_only_for_the_request_it_was_signed_for() {
        let d = data();
        let key = ensure_signing_key(d.path()).unwrap();
        let public = read_verify_key(d.path()).unwrap();
        let nonce = nonce().unwrap();
        let answer = signed(&key, &nonce);
        let ok = verified_payload(&public, &nonce, "s1", &ticket_digest("ticket-a"), "/hooks/findings", b"{\"session_id\":\"s1\"}", &answer).unwrap();
        assert_eq!(ok, serde_json::json!({"open": []}));
        let check = |n: &[u8; 32], s: &str, t: &str, e: &str, r: &[u8], a: &str| {
            verified_payload(&public, n, s, &ticket_digest(t), e, r, a).is_err()
        };
        let body: &[u8] = b"{\"session_id\":\"s1\"}";
        assert!(check(&[0u8; 32], "s1", "ticket-a", "/hooks/findings", body, &answer), "stale nonce");
        assert!(check(&nonce, "s2", "ticket-a", "/hooks/findings", body, &answer), "other session");
        assert!(check(&nonce, "s1", "ticket-b", "/hooks/findings", body, &answer), "other ticket");
        assert!(check(&nonce, "s1", "ticket-a", "/hooks/policy", body, &answer), "other endpoint");
        assert!(check(&nonce, "s1", "ticket-a", "/hooks/findings", b"{\"session_id\":\"s2\"}", &answer), "other request");
        // A changed payload under the original signature.
        let mut tampered: SignedAnswer = serde_json::from_str(&answer).unwrap();
        tampered.payload = "{\"open\":[],\"x\":1}".into();
        assert!(check(&nonce, "s1", "ticket-a", "/hooks/findings", body, &serde_json::to_string(&tampered).unwrap()), "payload");
        // Malformed answers.
        for bad in ["", "{}", "{\"payload\":\"{}\",\"signature\":\"00\"}", "not json"] {
            assert!(check(&nonce, "s1", "ticket-a", "/hooks/findings", body, bad), "{bad}");
        }
        // Another key's signature (a process without the app's key).
        let other = SigningKey::from_bytes(&[7u8; 32]);
        assert!(check(&nonce, "s1", "ticket-a", "/hooks/findings", body, &signed(&other, &nonce)), "other key");
    }

    #[test]
    fn the_signed_message_cannot_be_read_two_ways() {
        let t = ticket_digest("t");
        let a = verdict_message(&[1; 32], "ab", &t, "c", b"r", b"p");
        let b = verdict_message(&[1; 32], "a", &t, "bc", b"r", b"p");
        assert_ne!(a, b);
        assert!(a.starts_with(&(VERDICT_DOMAIN.len() as u64).to_be_bytes()));
    }
}
