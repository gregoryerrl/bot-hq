//! Why bot-hq ended a participant's turn, said on its next page.
//!
//! A turn that bot-hq interrupts ends in the participant's own context with
//! the runtime's words for it: "[Request interrupted by user]", or a tool call
//! shown as refused by the user. Neither says who did it, and a participant
//! has read them as the user's refusal of what it was doing.
//!
//! So whoever interrupts a participant IN a turn notes why, in a small file
//! beside its unposted count (`agents::handoff`), and the ring puts the
//! sentence first on the next page it deals that participant. The note goes
//! when the page has landed. It is a file because it must outlive bot-hq: a
//! turn cut by bot-hq's own stop is told after the next start.
//!
//! Best-effort throughout: a turn, an interrupt or a delivery never fails on it.

use std::path::{Path, PathBuf};

/// Who or what ended the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnCut {
    /// The participant declared a halt, plain or temporary.
    OwnHalt,
    /// bot-hq declared a halt under the participant's name.
    HostHalt,
    /// The session was paused.
    Pause,
    /// A typed message was handed over at once.
    NewerMessage,
    /// The turn started by itself while another participant held the ring.
    Stray,
    /// The turn started by itself, or still ran, while the session was paused.
    PausedStray,
    /// bot-hq's own process ended.
    HostStopped,
    /// A configuration change required restarting the roster.
    SessionRestart,
    /// A stale session handle took a still-running peer with it.
    StaleRuntime,
    /// The Codex connector requested an interrupt after a hook failed.
    GateHookFailed,
}

impl TurnCut {
    const ALL: [TurnCut; 10] = [
        TurnCut::OwnHalt,
        TurnCut::HostHalt,
        TurnCut::Pause,
        TurnCut::NewerMessage,
        TurnCut::Stray,
        TurnCut::PausedStray,
        TurnCut::HostStopped,
        TurnCut::SessionRestart,
        TurnCut::StaleRuntime,
        TurnCut::GateHookFailed,
    ];

    /// Its line in the file.
    fn code(self) -> &'static str {
        match self {
            TurnCut::OwnHalt => "own-halt",
            TurnCut::HostHalt => "host-halt",
            TurnCut::Pause => "pause",
            TurnCut::NewerMessage => "newer-message",
            TurnCut::Stray => "stray",
            TurnCut::PausedStray => "paused-stray",
            TurnCut::HostStopped => "host-stopped",
            TurnCut::SessionRestart => "session-restart",
            TurnCut::StaleRuntime => "stale-runtime",
            TurnCut::GateHookFailed => "gate-hook-failed",
        }
    }

    fn sentence(self) -> &'static str {
        match self {
            TurnCut::OwnHalt => "bot-hq ended your last turn because you declared a halt.",
            TurnCut::HostHalt => "bot-hq ended your last turn because it halted the session itself.",
            TurnCut::Pause => "bot-hq ended your last turn because the session was paused.",
            TurnCut::NewerMessage => "bot-hq ended your last turn to hand you a newer message.",
            TurnCut::Stray => {
                "bot-hq ended a turn that you had started without being dealt one, because another \
                 participant held the turn."
            }
            TurnCut::PausedStray => {
                "bot-hq ended a turn that you had started without being dealt one, because the session \
                 was paused."
            }
            TurnCut::HostStopped => "Your last turn was cut because bot-hq itself stopped or restarted.",
            TurnCut::SessionRestart => "bot-hq stopped your running turn to restart this session’s agents after a configuration change.",
            TurnCut::StaleRuntime => "bot-hq stopped your running turn while replacing this session’s stale runtime.",
            TurnCut::GateHookFailed => "bot-hq requested an interrupt of your turn because the Codex tool gate hook failed to run.",
        }
    }

    /// Someone pressed Pause or sent a message, perhaps because of what the
    /// turn was doing: the text must not say that nothing was meant by it.
    fn by_someones_act(self) -> bool {
        matches!(self, TurnCut::Pause | TurnCut::NewerMessage | TurnCut::SessionRestart)
    }
}

/// What the participant is told of `cuts`, oldest first; `None` for none. One
/// is the rule. Several stand together when no page reached the participant
/// between them, and share one ending.
pub fn text(cuts: &[TurnCut]) -> Option<String> {
    if cuts.is_empty() {
        return None;
    }
    let reasons: Vec<&str> = cuts.iter().map(|c| c.sentence()).collect();
    let end = if cuts.iter().any(|c| c.by_someones_act()) {
        ", and no answer to the call it cut. What is wanted now is in the messages that follow; if none \
         follows, go on with your work."
    } else {
        ": the user refused nothing by it."
    };
    Some(format!(
        "[bot-hq] {} A line such as \"[Request interrupted by user]\" or a tool call shown as refused at \
         its end is that stop{end} A call cut that way may not have run to its end.",
        reasons.join(" ")
    ))
}

/// The note's file for one participant of one session, or `None` when either
/// name is not a safe path segment.
pub fn path(handoff_dir: &Path, session_id: &str, participant: &str) -> Option<PathBuf> {
    use crate::agents::handoff::safe_segment;
    (safe_segment(session_id) && safe_segment(participant))
        .then(|| handoff_dir.join(session_id).join(format!("{participant}.cut")))
}

/// The cuts not told yet, oldest first. A line that names none is skipped.
pub fn peek(path: &Path) -> Vec<TurnCut> {
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .filter_map(|line| TurnCut::ALL.into_iter().find(|c| c.code() == line.trim()))
            .collect(),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(?e, path = %path.display(), "reading why a turn was cut");
            }
            Vec::new()
        }
    }
}

// The Codex connector can now note a hook failure at the same time as
// the host notes a Pause or settles a page. Serialize the short file
// updates, including the read before a rewrite, so neither loses the other.
static UPDATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Note one more; one that already waits to be told is told once, as the
/// newest.
pub fn note(path: &Path, cut: TurnCut) {
    let _guard = UPDATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut cuts = peek(path);
    cuts.retain(|c| *c != cut);
    cuts.push(cut);
    write(path, &cuts);
}

/// `told` reached the participant: what came since stays for the next page.
pub fn settle(path: &Path, told: &[TurnCut]) {
    let _guard = UPDATE.lock().unwrap_or_else(|e| e.into_inner());
    let mut cuts = peek(path);
    cuts.retain(|c| !told.contains(c));
    write(path, &cuts);
}

/// Drop the note.
pub fn clear(path: &Path) {
    let _guard = UPDATE.lock().unwrap_or_else(|e| e.into_inner());
    write(path, &[]);
}

fn write(path: &Path, cuts: &[TurnCut]) {
    let done = if cuts.is_empty() {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    } else {
        let lines: Vec<&str> = cuts.iter().map(|c| c.code()).collect();
        crate::agents::handoff::write_file(path, &lines.join("\n"))
    };
    if let Err(e) = done {
        tracing::warn!(?e, path = %path.display(), "writing why a turn was cut");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REFUSED_NOTHING: &str = " A line such as \"[Request interrupted by user]\" or a tool call shown as \
        refused at its end is that stop: the user refused nothing by it. A call cut that way may not have \
        run to its end.";
    const SOMEONES_ACT: &str = " A line such as \"[Request interrupted by user]\" or a tool call shown as \
        refused at its end is that stop, and no answer to the call it cut. What is wanted now is in the \
        messages that follow; if none follows, go on with your work. A call cut that way may not have run \
        to its end.";

    /// The whole text of every cut. After a Pause or a newer message it does
    /// not say that the user refused nothing: someone may have pressed it
    /// because of that very call.
    #[test]
    fn every_cut_says_who_ended_the_turn_and_ends_right() {
        for (cut, reason, end) in [
            (TurnCut::OwnHalt, "bot-hq ended your last turn because you declared a halt.", REFUSED_NOTHING),
            (TurnCut::HostHalt, "bot-hq ended your last turn because it halted the session itself.", REFUSED_NOTHING),
            (TurnCut::Pause, "bot-hq ended your last turn because the session was paused.", SOMEONES_ACT),
            (TurnCut::NewerMessage, "bot-hq ended your last turn to hand you a newer message.", SOMEONES_ACT),
            (
                TurnCut::Stray,
                "bot-hq ended a turn that you had started without being dealt one, because another participant held the turn.",
                REFUSED_NOTHING,
            ),
            (
                TurnCut::PausedStray,
                "bot-hq ended a turn that you had started without being dealt one, because the session was paused.",
                REFUSED_NOTHING,
            ),
            (TurnCut::HostStopped, "Your last turn was cut because bot-hq itself stopped or restarted.", REFUSED_NOTHING),
            (TurnCut::SessionRestart, "bot-hq stopped your running turn to restart this session’s agents after a configuration change.", SOMEONES_ACT),
            (TurnCut::StaleRuntime, "bot-hq stopped your running turn while replacing this session’s stale runtime.", REFUSED_NOTHING),
            (TurnCut::GateHookFailed, "bot-hq requested an interrupt of your turn because the Codex tool gate hook failed to run.", REFUSED_NOTHING),
        ] {
            assert_eq!(text(&[cut]).unwrap(), format!("[bot-hq] {reason}{end}"));
        }
        assert_eq!(text(&[]), None);
        let both = text(&[TurnCut::Pause, TurnCut::PausedStray]).unwrap();
        assert!(both.contains("was paused. bot-hq ended a turn that you had started"), "{both}");
        assert!(both.ends_with(SOMEONES_ACT), "one ending, the careful one: {both}");
    }

    /// The file keeps every reason once, in order, and a page that landed
    /// takes off only what it told.
    #[test]
    fn a_note_stays_until_it_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path(), "s-1", "hands").unwrap();
        assert_eq!(peek(&file), vec![], "no file, nothing to tell");
        for cut in TurnCut::ALL {
            note(&file, cut);
        }
        assert_eq!(peek(&file), TurnCut::ALL.to_vec(), "every kind reads back");
        note(&file, TurnCut::OwnHalt);
        assert_eq!(peek(&file).last(), Some(&TurnCut::OwnHalt), "again: once, as the newest");
        assert_eq!(peek(&file).len(), TurnCut::ALL.len());
        let told = [TurnCut::OwnHalt, TurnCut::Pause];
        settle(&file, &told);
        assert_eq!(
            peek(&file),
            vec![TurnCut::HostHalt, TurnCut::NewerMessage, TurnCut::Stray, TurnCut::PausedStray, TurnCut::HostStopped,
                 TurnCut::SessionRestart, TurnCut::StaleRuntime, TurnCut::GateHookFailed]
        );
        clear(&file);
        assert!(!file.exists());
        clear(&file);
        std::fs::write(&file, "something else\npause\n").unwrap();
        assert_eq!(peek(&file), vec![TurnCut::Pause], "a foreign line is skipped");
        assert_eq!(path(dir.path(), "../s-1", "hands"), None);
        assert_eq!(path(dir.path(), "s-1", "a/b"), None);
    }
}
