//! Meeting notes saved to the work session (slice 1b G; the user, 2026-11-03
//! 06:11Z: "give the voice agent the capability to write session docs
//! (example use is the conclusion/summary of meeting, or meeting notes)").
//!
//! **The meeting only drafts; the user's Save writes.** The researcher's
//! `draft_meeting_notes` tool stores a draft here and nothing else. The
//! dialog shows it, editable, with its destination; the user's Save commits
//! exactly the text shown, edits included. A model cannot confirm its own
//! draft: nothing but `MeetingRegistry::save_notes` writes the document.
//!
//! **The host decides where and whether.** The document is always this
//! session's `meeting-<n>-notes`, untagged. It is written only if it is still
//! what the draft saw — absent, or the same body and time — in one statement
//! (`Storage::write_session_document_if`), so another writer's edit is never
//! buried: the save is refused until a fresh draft is made over it. The
//! replaced body is kept as an archive, the meeting is stamped as the writer,
//! and the body opens with a fixed line saying who drafted and who saved it.
//!
//! Nothing here edits files, runs anything, or acts on what the notes say.

use super::store;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The longest notes a draft or a save accepts.
pub const NOTES_MAX_CHARS: usize = 50_000;

/// The writer stamped on a saved notes document.
pub const NOTES_WRITER: &str = "meeting";

/// The document a meeting's notes are saved as.
pub fn notes_slug(meeting_no: u64) -> String {
    format!("meeting-{meeting_no}-notes")
}

/// The notes document as a draft found it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ExpectedDoc {
    pub updated_at: String,
    pub body: String,
    pub last_writer: Option<String>,
}

/// One draft of a meeting's notes, waiting for the user's Save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NotesDraft {
    pub draft_id: String,
    pub meeting_no: u64,
    /// Where a Save writes: always [`notes_slug`] of `meeting_no`.
    pub slug: String,
    /// The researcher's text, redacted.
    pub body: String,
    pub created_at: String,
    /// The meeting's transcript lines when the draft was made, and the last
    /// one's time: what the draft could cover.
    pub lines_covered: u32,
    pub covers_to: Option<String>,
    /// The notes document when the draft was made (`None`: not there yet).
    /// A Save writes only over exactly this.
    pub expected: Option<ExpectedDoc>,
    /// Set by the Save that wrote it: a draft saves once.
    pub saved_at: Option<String>,
}

fn draft_path(data_dir: &Path, session_id: &str) -> Result<PathBuf> {
    Ok(store::meeting_dir(data_dir, session_id)?.join("notes-draft.json"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("draft path has no folder")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".notes-draft.{}.tmp", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The session's current draft, if any (saved or not).
pub fn load_draft(data_dir: &Path, session_id: &str) -> Result<Option<NotesDraft>> {
    let path = draft_path(data_dir, session_id)?;
    match std::fs::read(&path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).with_context(|| format!("reading {}", path.display()))?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub(crate) fn store_draft(data_dir: &Path, session_id: &str, draft: &NotesDraft) -> Result<()> {
    write_atomic(&draft_path(data_dir, session_id)?, &serde_json::to_vec_pretty(draft)?)
}

/// Make the newest meeting's draft from the researcher's text (the caller
/// holds the slot's notes lock and passes the notes document as it is now).
/// It replaces any earlier draft; it writes no document.
pub fn make_draft(data_dir: &Path, session_id: &str, meeting_no: u64, notes: &str, current: Option<ExpectedDoc>) -> Result<NotesDraft> {
    let notes = notes.trim();
    ensure!(!notes.is_empty(), "the notes are empty");
    ensure!(notes.chars().count() <= NOTES_MAX_CHARS, "the notes are longer than {NOTES_MAX_CHARS} characters");
    // The draft is its origin meeting's (EYES-2 4f12edda): an ended meeting's
    // late request replaces no newer meeting's draft and borrows no label.
    match store::load(data_dir, session_id) {
        store::Loaded::Valid(state) if state.meeting_no == meeting_no && meeting_no >= 1 => {}
        store::Loaded::Valid(_) => bail!("meeting {meeting_no} has ended; its notes can no longer be drafted"),
        _ => bail!("this session has no meeting to take notes of"),
    }
    let (rows, _) = store::read_transcript(data_dir, session_id, 100_000)?;
    let lines: Vec<_> = rows.iter().filter(|r| r.meeting_no == meeting_no).collect();
    let draft = NotesDraft {
        draft_id: uuid::Uuid::new_v4().to_string(),
        meeting_no,
        slug: notes_slug(meeting_no),
        body: crate::policy::secret_scan::redact(notes).into_owned(),
        created_at: crate::storage::now_utc(),
        lines_covered: lines.len() as u32,
        covers_to: lines.last().map(|r| r.at.clone()),
        expected: current,
        saved_at: None,
    };
    store_draft(data_dir, session_id, &draft)?;
    Ok(draft)
}

/// The document a Save writes: a fixed line saying who drafted it, from what,
/// and that the user saved it (and whether they edited it), then the text.
pub fn compose(draft: &NotesDraft, body: &str, saved_at: &str) -> String {
    let edited = if body.trim() != draft.body.trim() { "; the user edited it before saving" } else { "" };
    let to = draft.covers_to.as_deref().map(|t| format!(" up to {t}")).unwrap_or_default();
    format!(
        "_Meeting {} notes. Drafted by the meeting's researcher from the meeting transcript (it had {} lines{to} when \
         drafted) and saved by the user from the meeting dialog at {saved_at}{edited}._\n\n{}\n",
        draft.meeting_no, draft.lines_covered, body.trim()
    )
}

/// What a Save did.
#[derive(Debug, Clone, Serialize, Type)]
pub struct SaveOutcome {
    pub slug: String,
    pub saved_at: String,
    /// The same draft had already been saved (a repeated click): nothing new
    /// was written.
    pub already: bool,
}

impl super::MeetingRegistry {
    /// The lock the researcher's draft tool takes (it runs on a blocking
    /// thread and uses `blocking_lock`).
    pub fn notes_lock(&self, session_id: &str) -> Result<std::sync::Arc<tokio::sync::Mutex<()>>> {
        Ok(std::sync::Arc::clone(&self.slot(session_id)?.notes))
    }

    /// The user's Save of the draft `draft_id`, with the text the dialog
    /// shows (their edits included). Written only over the document the
    /// draft saw; a repeated Save of a saved draft writes nothing more. The
    /// meeting need not be running: a finished meeting's notes save too.
    pub async fn save_notes(&self, storage: &crate::storage::Storage, session_id: &str, draft_id: &str, body: &str)
        -> Result<SaveOutcome> {
        let lock = self.notes_lock(session_id)?;
        let _guard = lock.lock().await;
        let mut draft = load_draft(self.data_dir(), session_id)?.context("there is no meeting-notes draft to save")?;
        ensure!(draft.draft_id == draft_id, "that draft was replaced by a newer one; review the newest draft");
        if let Some(saved_at) = &draft.saved_at {
            return Ok(SaveOutcome { slug: draft.slug.clone(), saved_at: saved_at.clone(), already: true });
        }
        let body = body.trim();
        ensure!(!body.is_empty(), "the notes are empty");
        ensure!(body.chars().count() <= NOTES_MAX_CHARS, "the notes are longer than {NOTES_MAX_CHARS} characters");
        let body = crate::policy::secret_scan::redact(body);
        let saved_at = crate::storage::now_utc();
        let doc = compose(&draft, &body, &saved_at);
        let expected = draft.expected.as_ref().map(|e| (e.updated_at.as_str(), e.body.as_str()));
        if !storage.write_session_document_if(session_id, &draft.slug, expected, &doc, NOTES_WRITER).await? {
            let now = storage.session_document_by_slug(session_id, &draft.slug).await?;
            let by = now.and_then(|d| d.last_writer).map(|w| format!(" (last changed by {w})")).unwrap_or_default();
            bail!("{} changed after this draft was made{by}, so nothing was saved. Prepare the notes again to include \
                   that change.", draft.slug);
        }
        if let Some(previous) = &draft.expected {
            crate::signaling::SignalingBridge::archive_untagged_doc_body(storage, session_id, &draft.slug, &previous.body).await;
        }
        draft.saved_at = Some(saved_at.clone());
        store_draft(self.data_dir(), session_id, &draft)?;
        let row = store::TranscriptRow { turn: None, ms: None,
            meeting_no: draft.meeting_no, run_id: draft.meeting_no, role: "system".into(), source: "notes".into(),
            text: format!("You saved meeting {}'s notes to this session as {}.", draft.meeting_no, draft.slug),
            item_id: None, conn: None, at: saved_at.clone(),
        };
        if let Err(e) = store::append_transcript(self.data_dir(), session_id, &row) {
            tracing::warn!(target: "meeting", session_id, error = %e, "the notes-saved row was not written");
        }
        tracing::info!(target: "meeting", session_id, meeting_no = draft.meeting_no, "meeting notes saved");
        Ok(SaveOutcome { slug: draft.slug, saved_at, already: false })
    }

    /// The user's Discard of the draft `draft_id`: it is deleted; nothing is
    /// written.
    pub async fn discard_notes(&self, session_id: &str, draft_id: &str) -> Result<()> {
        let lock = self.notes_lock(session_id)?;
        let _guard = lock.lock().await;
        match load_draft(self.data_dir(), session_id)? {
            Some(draft) if draft.draft_id == draft_id => {
                std::fs::remove_file(draft_path(self.data_dir(), session_id)?)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_meeting(dir: &Path, meeting_no: u64) {
        let mut state = store::MeetingState::fresh();
        state.meeting_no = meeting_no;
        store::save(dir, "s-1", &state).unwrap();
        for (n, text) in [(meeting_no - 1, "an earlier meeting's line"), (meeting_no, "we agreed to ship on Friday")] {
            let row = store::TranscriptRow { turn: None, ms: None, meeting_no: n, run_id: n, role: "user".into(), source: "speech".into(),
                text: text.into(), item_id: None, conn: Some(1), at: "2026-11-03T06:00:00Z".into() };
            store::append_transcript(dir, "s-1", &row).unwrap();
        }
    }

    async fn storage_with_session(dir: &Path) -> crate::storage::Storage {
        let storage = crate::storage::Storage::open(&dir.join("bot-hq.db")).await.unwrap();
        storage.create_session("s-1", "a session", None).await.unwrap();
        storage
    }

    /// The user's Save writes exactly the confirmed text — edits included —
    /// to this meeting's document, once, with its provenance line and the
    /// meeting as the writer; a repeat saves nothing more.
    #[tokio::test]
    async fn a_save_writes_the_confirmed_text_once() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage_with_session(dir.path()).await;
        let reg = super::super::MeetingRegistry::new(dir.path().to_path_buf());
        with_meeting(dir.path(), 2);
        let draft = make_draft(dir.path(), "s-1", 2, "Decided: ship Friday.", None).unwrap();
        assert!(reg.save_notes(&storage, "s-1", "not-the-draft", "x").await.is_err(), "another draft id");
        let saved = reg.save_notes(&storage, "s-1", &draft.draft_id, "Decided: ship Friday.\nOpen: who tells QA?").await.unwrap();
        assert_eq!((saved.slug.as_str(), saved.already), ("meeting-2-notes", false));
        let doc = storage.session_document_by_slug("s-1", "meeting-2-notes").await.unwrap().unwrap();
        assert!(doc.body.contains("Open: who tells QA?") && doc.body.contains("the user edited it before saving"), "{}", doc.body);
        assert_eq!((doc.phase.as_deref(), doc.last_writer.as_deref()), (None, Some(NOTES_WRITER)));
        let again = reg.save_notes(&storage, "s-1", &draft.draft_id, "different").await.unwrap();
        assert!(again.already);
        assert_eq!(storage.session_document_by_slug("s-1", "meeting-2-notes").await.unwrap().unwrap().body, doc.body);
        let rows = store::read_transcript(dir.path(), "s-1", 50).unwrap().0;
        assert!(rows.iter().any(|r| r.source == "notes" && r.text.contains("meeting-2-notes")));
    }

    /// Another writer's change to the notes document after the draft was made
    /// is never buried: the Save is refused; a fresh draft made over it can
    /// replace it, and the replaced text is kept as an archive. A document
    /// that appeared after the draft is not overwritten either.
    #[tokio::test]
    async fn a_save_never_buries_a_change_made_after_its_draft() {
        let dir = tempfile::tempdir().unwrap();
        let storage = storage_with_session(dir.path()).await;
        let reg = super::super::MeetingRegistry::new(dir.path().to_path_buf());
        with_meeting(dir.path(), 2);
        // Appeared after the draft.
        let draft = make_draft(dir.path(), "s-1", 2, "Draft one.", None).unwrap();
        storage.upsert_session_document("s-1", "meeting-2-notes", "HANDS wrote this first.", None).await.unwrap();
        let err = reg.save_notes(&storage, "s-1", &draft.draft_id, "Draft one.").await.unwrap_err().to_string();
        assert!(err.contains("changed after this draft was made"), "{err}");
        assert_eq!(storage.session_document_by_slug("s-1", "meeting-2-notes").await.unwrap().unwrap().body, "HANDS wrote this first.");
        // A fresh draft over it may replace it; the old text is archived.
        let current = storage.session_document_by_slug("s-1", "meeting-2-notes").await.unwrap().unwrap();
        let expected = ExpectedDoc { updated_at: current.updated_at.clone(), body: current.body.clone(), last_writer: current.last_writer.clone() };
        let fresh = make_draft(dir.path(), "s-1", 2, "Draft two.", Some(expected)).unwrap();
        reg.save_notes(&storage, "s-1", &fresh.draft_id, "Draft two.").await.unwrap();
        assert!(storage.session_document_by_slug("s-1", "meeting-2-notes@1").await.unwrap().unwrap().body.contains("HANDS wrote this first."));
        // Edited after that save: the next draft's save, made before the edit, is refused.
        let saved = storage.session_document_by_slug("s-1", "meeting-2-notes").await.unwrap().unwrap();
        let expected = ExpectedDoc { updated_at: saved.updated_at.clone(), body: saved.body.clone(), last_writer: saved.last_writer.clone() };
        let third = make_draft(dir.path(), "s-1", 2, "Draft three.", Some(expected)).unwrap();
        storage.upsert_session_document("s-1", "meeting-2-notes", "The user's own edit.", None).await.unwrap();
        assert!(reg.save_notes(&storage, "s-1", &third.draft_id, "Draft three.").await.is_err());
        assert_eq!(storage.session_document_by_slug("s-1", "meeting-2-notes").await.unwrap().unwrap().body, "The user's own edit.");
        // Discard deletes the draft and writes nothing.
        reg.discard_notes("s-1", &third.draft_id).await.unwrap();
        assert_eq!(load_draft(dir.path(), "s-1").unwrap(), None);
    }

    /// A draft is the newest meeting's, for its own document, redacted and
    /// bounded, records what it covered and what it would replace, and
    /// writes no document.
    #[test]
    fn a_draft_is_the_newest_meetings_and_names_its_own_document() {
        let dir = tempfile::tempdir().unwrap();
        assert!(make_draft(dir.path(), "s-1", 2, "notes", None).is_err(), "no meeting yet");
        with_meeting(dir.path(), 2);
        let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let draft = make_draft(dir.path(), "s-1", 2, &format!("Decided: ship Friday. Token {token}"), None).unwrap();
        assert_eq!((draft.meeting_no, draft.slug.as_str(), draft.lines_covered), (2, "meeting-2-notes", 1));
        assert!(!draft.body.contains(&token), "{}", draft.body);
        assert_eq!(load_draft(dir.path(), "s-1").unwrap(), Some(draft.clone()));
        assert!(make_draft(dir.path(), "s-1", 2, "   ", None).is_err());
        assert!(make_draft(dir.path(), "s-1", 2, &"x".repeat(NOTES_MAX_CHARS + 1), None).is_err());
        let doc = compose(&draft, &draft.body, "2026-11-03T06:30:00Z");
        assert!(doc.starts_with("_Meeting 2 notes. Drafted by the meeting's researcher") && doc.contains("saved by the user"), "{doc}");
        assert!(!doc.contains("edited"));
        assert!(compose(&draft, "My own words.", "t").contains("the user edited it before saving"));
    }
}
