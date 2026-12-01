//! A task's report, read for a classic session's controller (the task
//! tools' `task_report`).
//!
//! A task that gathers information is briefed to write what it found to
//! `REPORT.md` in the root of its worktree, and not to commit it. This is
//! the one way that file is read: for one run, from that run's own worktree.
//!
//! **Which file.** `<the project's checkout>/.claude/worktrees/<the run's
//! name>/REPORT.md`, and no other: the name is fixed, and the worktree is
//! the one bot-hq wrote down as the run's own (`runs.own_worktree`, see
//! `runner::own_worktree_seen`). A run that has none on record has no
//! report here, whatever its session wrote elsewhere.
//!
//! **What is on record is not trusted to say where to read.** The path is
//! built anew from the project's checkout and the run's name; what is on
//! record has to be that same path, and the checkout has to be a folder of
//! bot-hq's own checkouts folder. Then the file is reached by walking down
//! from that folder, one part at a time, through handles that follow no
//! link ([`crate::native::library::pinned_look`]): a link at the project's folder, at
//! `.claude`, at `worktrees`, at the run's folder or at the file itself
//! refuses the read. A worktree is a session's to write in, so everything in
//! it is a session's doing, the report's place included.
//!
//! **One reading is one text.** The whole file is taken at once, at most
//! [`MOST_BYTES`], decoded, and made safe whole: everything of a recognised
//! credential's shape is taken out before anything is cut into pages. Its
//! [`Text::revision`] names that made-safe text, so that pages asked for one
//! after the other can be told to be of one text.
//!
//! **Nothing is kept.** The report is not copied anywhere. It goes with its
//! worktree when the run's session is removed.
//!
//! **No path is in what this says.** The words of a case name what kind of
//! thing was in the way, never where on this machine it is: they are shown
//! to an agent.
//!
//! Whether the task may be shown to an agent at all is not asked here: it is
//! asked by whoever calls, before this is read.

use std::path::{Path, PathBuf};

#[cfg(unix)]
use sha2::Digest;

#[cfg(unix)]
use crate::native::library::{pinned_look, Pinned};
#[cfg(unix)]
use crate::native::runner::own_worktree;

/// The one name a report has, in the root of its run's worktree.
pub const FILE: &str = "REPORT.md";

/// The most bytes a report may have to be read: a larger one is not read in
/// part.
pub const MOST_BYTES: usize = 256 * 1024;

/// What is on record of the run whose report is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Of {
    /// The project's native checkout (`projects_native.checkout_path`).
    pub checkout: PathBuf,
    /// The run's name (`runs.name_tag`): its worktree's name too.
    pub name: String,
    /// The run's own worktree, when the list has shown its session there
    /// (`runs.own_worktree`).
    pub own_worktree: Option<String>,
}

/// A report as it was read: its text made safe, and what names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    /// The whole text, with everything of a credential's shape taken out.
    pub text: String,
    /// How many bytes the file has.
    pub bytes: u64,
    /// Whether something was taken out.
    pub altered: bool,
    /// The first sixteen hex digits of the SHA-256 of `text`: two readings
    /// with one revision showed one text.
    pub revision: String,
}

impl Text {
    /// How many lines the text has, as a reader counts them.
    pub fn lines(&self) -> usize {
        self.text.split_inclusive('\n').count()
    }
}

/// What a reading of a run's report came to. Each case is told apart, so
/// that "there is none" is never said for "it could not be read".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    /// There is no place to read one from: the words say why.
    Unavailable(String),
    /// The run's worktree, or the file in it, is not there.
    Missing,
    /// Something is there that is not read: a link on the way or at the
    /// file, a folder, anything that is no regular file. The words say what.
    NotAFile(String),
    /// A file of more than [`MOST_BYTES`]: its size.
    Oversized(u64),
    /// It is there and could not be read as text: the words say why.
    Unreadable(String),
    Read(Text),
}

impl Report {
    /// The word for the case, as the task tools answer it.
    pub fn state(&self) -> &'static str {
        match self {
            Report::Unavailable(_) => "unavailable",
            Report::Missing => "missing",
            Report::NotAFile(_) => "not_a_file",
            Report::Oversized(_) => "oversized",
            Report::Unreadable(_) => "unreadable",
            Report::Read(_) => "read",
        }
    }
}

/// The revision of a made-safe text.
#[cfg(unix)]
fn revision_of(text: &str) -> String {
    let digest = sha2::Sha256::digest(text.as_bytes());
    digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

/// Read the report of the run `of`, under `checkouts`, bot-hq's own folder
/// of native checkouts. It reads the disk: not to be called on a thread that
/// must not wait.
#[cfg(unix)]
pub fn read(checkouts: &Path, of: &Of) -> Report {
    let Some(recorded) = of.own_worktree.as_deref() else {
        return Report::Unavailable("this run has no worktree of its own on record: its session was not seen in one that bot-hq had made for it".into());
    };
    let own = own_worktree(&of.checkout, &of.name);
    if Path::new(recorded) != own {
        return Report::Unavailable("the worktree on record for this run is not where this run's worktree would be".into());
    }
    // The project's folder, as a name directly under bot-hq's own checkouts folder.
    let project = match of.checkout.strip_prefix(checkouts).ok().map(|rest| rest.components().collect::<Vec<_>>()) {
        Some(parts) if parts.len() == 1 && matches!(parts[0], std::path::Component::Normal(_)) => PathBuf::from(parts[0].as_os_str()),
        _ => return Report::Unavailable("the project's checkout is not a folder of bot-hq's own checkouts folder".into()),
    };
    let path = project.join(".claude").join("worktrees").join(&of.name).join(FILE);
    let Some(path) = path.to_str() else {
        return Report::Unavailable("the path of this run's report is not text".into());
    };
    let bytes = match pinned_look(checkouts, path, MOST_BYTES) {
        Ok(Pinned::Whole(bytes)) => bytes,
        Ok(Pinned::Missing) => return Report::Missing,
        Ok(Pinned::NotRegular) => return Report::NotAFile("what is at the report's place is no regular file".into()),
        Ok(Pinned::Over(size)) => return Report::Oversized(size),
        Ok(Pinned::NotOpened(refused)) if refused.kind() == std::io::ErrorKind::PermissionDenied => return Report::Unreadable(format!("the system refuses the read: {refused}")),
        Ok(Pinned::NotOpened(refused)) => return Report::NotAFile(format!("a link stands on the way to the report or in its place, or a part of the way is no folder ({refused})")),
        Err(failed) => {
            // Its words name a folder on this machine: they are for the log, and not for an agent.
            tracing::warn!(target: "native", error = %format!("{failed:#}"), "a run's report could not be looked at");
            return Report::Unreadable("bot-hq could not open its own checkouts folder to look at the report".into());
        }
    };
    let size = bytes.len() as u64;
    let Ok(raw) = String::from_utf8(bytes) else {
        return Report::Unreadable("it is not UTF-8 text".into());
    };
    // The whole text is made safe here, before anybody cuts it.
    let text = crate::meeting::external::clip_chars(&raw, usize::MAX);
    let altered = text != raw;
    let revision = revision_of(&text);
    Report::Read(Text { text, bytes: size, altered, revision })
}

/// The pinned read needs Unix: elsewhere there is no report to be had here.
#[cfg(not(unix))]
pub fn read(_: &Path, _: &Of) -> Report {
    Report::Unavailable("a run's report is read only where bot-hq can pin its reads (Unix)".into())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    const NAME: &str = "bhq-pilot-t1-r1-a1b2";

    /// bot-hq's checkouts folder with the project `pilot` in it, and the
    /// worktree of one run; what is on record of that run.
    struct World {
        dir: tempfile::TempDir,
    }

    impl World {
        fn new() -> Self {
            let w = Self { dir: tempfile::tempdir().unwrap() };
            fs::create_dir_all(w.worktree()).unwrap();
            w
        }

        fn checkouts(&self) -> PathBuf {
            self.dir.path().join("native").join("checkouts")
        }

        fn checkout(&self) -> PathBuf {
            self.checkouts().join("pilot")
        }

        fn worktree(&self) -> PathBuf {
            own_worktree(&self.checkout(), NAME)
        }

        fn of(&self) -> Of {
            Of { checkout: self.checkout(), name: NAME.into(), own_worktree: Some(self.worktree().display().to_string()) }
        }

        fn write(&self, text: impl AsRef<[u8]>) {
            fs::write(self.worktree().join(FILE), text).unwrap();
        }

        fn read(&self) -> Report {
            read(&self.checkouts(), &self.of())
        }
    }

    fn text_of(report: Report) -> Text {
        match report {
            Report::Read(text) => text,
            other => panic!("the report was not read: {other:?}"),
        }
    }

    /// A token as the scanner knows one, put together here so that this file
    /// holds none.
    fn token() -> String {
        format!("ghp_{}", "A1b2C3d4E5".repeat(4).chars().take(36).collect::<String>())
    }

    /// The report is the one file of that name in the root of the run's own
    /// worktree: its whole text, its size, and a revision that names the
    /// text.
    #[test]
    fn a_report_is_read_whole_from_the_root_of_the_runs_own_worktree() {
        let w = World::new();
        assert_eq!(w.read(), Report::Missing, "nothing was written yet");
        w.write("# Findings\n\nOne.\nTwo.\n");
        let text = text_of(w.read());
        assert_eq!((text.text.as_str(), text.bytes, text.lines(), text.altered), ("# Findings\n\nOne.\nTwo.\n", 22, 4, false));
        assert!(text.revision.len() == 16 && text.revision.bytes().all(|b| b.is_ascii_hexdigit()), "{}", text.revision);
        // The same text reads as the same revision; another text as another.
        assert_eq!(text_of(w.read()).revision, text.revision);
        w.write("# Findings\n\nOne.\nTwo.\nThree.\n");
        assert_ne!(text_of(w.read()).revision, text.revision);
        // A file of another name, or one below the root, is no report.
        let w = World::new();
        fs::write(w.worktree().join("report.txt"), "x").unwrap();
        fs::create_dir_all(w.worktree().join("docs")).unwrap();
        fs::write(w.worktree().join("docs").join(FILE), "x").unwrap();
        assert_eq!(w.read(), Report::Missing);
        // And a worktree that is gone has none.
        fs::remove_dir_all(w.worktree()).unwrap();
        assert_eq!(w.read(), Report::Missing);
    }

    /// There is no place to read from when the run has no worktree of its
    /// own on record, when what is on record is not where that run's
    /// worktree would be, or when the project's checkout is not a folder of
    /// bot-hq's own checkouts folder. Nothing is read then, whatever is on
    /// disk.
    #[test]
    fn a_run_without_a_worktree_of_its_own_on_record_has_no_report_to_read() {
        let w = World::new();
        w.write("found\n");
        let state = |of: Of| match read(&w.checkouts(), &of) {
            Report::Unavailable(why) => why,
            other => panic!("it was read, or told otherwise: {other:?}"),
        };
        assert!(state(Of { own_worktree: None, ..w.of() }).contains("no worktree of its own on record"));
        // Another run's worktree is on record for it, or a path somewhere else.
        let sibling = own_worktree(&w.checkout(), "bhq-pilot-t2-r1-ffff");
        fs::create_dir_all(&sibling).unwrap();
        fs::write(sibling.join(FILE), "the sibling's\n").unwrap();
        for recorded in [sibling.display().to_string(), w.dir.path().join("elsewhere").display().to_string(), format!("{}/", w.worktree().display()) + "docs"] {
            assert!(state(Of { own_worktree: Some(recorded.clone()), ..w.of() }).contains("not where this run's worktree would be"), "{recorded}");
        }
        // The checkout is not directly under the checkouts folder: outside it, below a folder of it, or the folder itself.
        let outside = w.dir.path().join("outside").join("pilot");
        for checkout in [outside.clone(), w.checkout().join("deeper"), w.checkouts()] {
            let own = own_worktree(&checkout, NAME);
            fs::create_dir_all(&own).unwrap();
            fs::write(own.join(FILE), "not ours\n").unwrap();
            let why = state(Of { checkout: checkout.clone(), name: NAME.into(), own_worktree: Some(own.display().to_string()) });
            assert!(why.contains("not a folder of bot-hq's own checkouts folder"), "{}: {why}", checkout.display());
        }
        // Each run reads its own: the sibling's record reads the sibling's file.
        let sibling_of = Of { checkout: w.checkout(), name: "bhq-pilot-t2-r1-ffff".into(), own_worktree: Some(sibling.display().to_string()) };
        assert_eq!(text_of(read(&w.checkouts(), &sibling_of)).text, "the sibling's\n");
        assert_eq!(text_of(w.read()).text, "found\n");
    }

    /// A link is followed nowhere on the way: not at the file, not at the
    /// run's folder, not at any folder above it inside the checkouts folder.
    /// And what is at the report's place has to be a regular file.
    #[test]
    fn a_link_on_the_way_to_a_report_and_what_is_no_file_are_not_read() {
        let not_a_file = |report: Report| match report {
            Report::NotAFile(what) => what,
            other => panic!("it was read, or told otherwise: {other:?}"),
        };
        // The file is a link: to a file beside it, and to one outside.
        for target in ["inside", "outside"] {
            let w = World::new();
            let real = if target == "inside" { w.worktree().join("real.md") } else { w.dir.path().join("secret.md") };
            fs::write(&real, "what the link leads to\n").unwrap();
            symlink(&real, w.worktree().join(FILE)).unwrap();
            assert!(not_a_file(w.read()).contains("a link"), "{target}");
        }
        // A folder is at the file's place.
        let w = World::new();
        fs::create_dir_all(w.worktree().join(FILE)).unwrap();
        assert!(not_a_file(w.read()).contains("no regular file"));
        // Each folder on the way, replaced by a link to a folder that holds a report.
        for part in [".claude/worktrees/bhq-pilot-t1-r1-a1b2", ".claude/worktrees", ".claude", ""] {
            let w = World::new();
            w.write("the real one\n");
            let place = if part.is_empty() { w.checkout() } else { w.checkout().join(part) };
            let moved = w.dir.path().join("moved");
            fs::rename(&place, &moved).unwrap();
            symlink(&moved, &place).unwrap();
            // The path still leads to the file for anybody who follows links.
            assert_eq!(fs::read_to_string(w.worktree().join(FILE)).unwrap(), "the real one\n");
            assert!(not_a_file(w.read()).contains("a link"), "a link at {part:?} was followed");
        }
    }

    /// A report over the limit is not read in part, and its size is said. A
    /// report that is no text is said to be unreadable.
    #[test]
    fn a_report_that_is_too_large_or_no_text_is_said_to_be_that() {
        let w = World::new();
        w.write("x".repeat(MOST_BYTES));
        assert_eq!(text_of(w.read()).bytes, MOST_BYTES as u64);
        w.write("x".repeat(MOST_BYTES + 1));
        assert_eq!(w.read(), Report::Oversized(MOST_BYTES as u64 + 1));
        // The size that is said is the file's own, also far over the limit: it is not read to find out.
        w.write("x".repeat(MOST_BYTES + 70_000));
        assert_eq!(w.read(), Report::Oversized(MOST_BYTES as u64 + 70_000));
        w.write([b'a', 0xff, 0xfe, b'\n']);
        assert!(matches!(w.read(), Report::Unreadable(why) if why.contains("UTF-8")));
    }

    /// Everything of a credential's shape is taken out of the whole text
    /// before anybody cuts it, and the revision is of the text that is
    /// shown.
    #[test]
    fn a_report_is_made_safe_whole_and_its_revision_is_of_what_is_shown() {
        let w = World::new();
        let token = token();
        w.write(format!("before\nkey: {token}\nafter\n"));
        let text = text_of(w.read());
        assert!(text.altered && !text.text.contains(&token) && !text.text.contains(&token[..12]), "{}", text.text);
        assert!(text.text.starts_with("before\n") && text.text.ends_with("\nafter\n"), "{}", text.text);
        assert_eq!(text.revision, revision_of(&text.text));
        assert_eq!(text.bytes, format!("before\nkey: {token}\nafter\n").len() as u64, "the size said is the file's own");
    }

    #[test]
    fn each_case_has_a_word_of_its_own() {
        let cases = [
            Report::Unavailable(String::new()),
            Report::Missing,
            Report::NotAFile(String::new()),
            Report::Oversized(1),
            Report::Unreadable(String::new()),
            Report::Read(Text { text: String::new(), bytes: 0, altered: false, revision: String::new() }),
        ];
        let words: Vec<&str> = cases.iter().map(Report::state).collect();
        assert_eq!(words, ["unavailable", "missing", "not_a_file", "oversized", "unreadable", "read"]);
    }
}
