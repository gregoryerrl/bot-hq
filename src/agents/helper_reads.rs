//! Bounded, shell-free repository tools: the session meeting's research
//! reads and the native library's pinned reads. Unix walks use
//! pinned directory handles and openat(O_NOFOLLOW), not check-then-open paths.
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufRead, Read};
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
const MAX_FILE: usize = 256 * 1024;
const MAX_REPLY: usize = 24 * 1024;
/// The most a single read or search call reads from disk. Files are streamed
/// line by line under it, so text past any fixed prefix is reachable by
/// `start_line` and by search (EYES-2 f0420c8d) while every call stays bounded.
const MAX_SCAN: usize = 8 * 1024 * 1024;
/// A line longer than this is cut where it is returned.
const MAX_LINE: usize = 4 * 1024;
const MAX_ENTRIES: usize = 2000;

/// A path a reader must not open, list or search (repo-relative). The
/// meeting's research reads refuse credential-class components and CL files
/// the user hid from agents.
pub type ExcludeFn = std::sync::Arc<dyn Fn(&Path) -> bool + Send + Sync>;

pub struct RepoReads { root: PathBuf, directory: File, exclude: Option<ExcludeFn> }

/// What [`RepoReads::look`] found at a path: each thing a caller may have to
/// tell from the others, under a name of its own.
#[derive(Debug)]
pub enum Looked {
    /// A part of the path is not there.
    Missing,
    /// It could not be opened, and the system's own word says why: a link
    /// stands on the way or at its end, a part of the way is no folder, or
    /// the system refuses the read.
    NotOpened(std::io::Error),
    /// Something that is no regular file: a folder, a pipe, a device.
    NotRegular,
    /// A regular file of more bytes than were asked for: how many, as far
    /// as they were counted.
    Over(u64),
    /// The whole file, as its bytes are.
    Whole(Vec<u8>),
}

impl RepoReads {
    pub fn new(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        #[cfg(unix)]
        let directory = Self::open_from(&File::open("/")?,root.strip_prefix("/")?)?;
        #[cfg(not(unix))]
        let directory = File::open(&root)?;
        ensure!(directory.metadata()?.is_dir(), "helper root is not a directory");
        ensure!(cfg!(unix), "Codex helper file access currently requires Unix descriptor-relative reads");
        Ok(Self { root, directory, exclude: None })
    }

    /// Refuse every path `exclude` names — the direct read of one, and any
    /// candidate a list or search walk reaches, BEFORE it is opened. A
    /// directory the rule names is never entered.
    pub fn with_exclusion(mut self, exclude: ExcludeFn) -> Self {
        self.exclude = Some(exclude);
        self
    }

    /// The rule sees the path NORMALIZED (no `.` components): a walk from
    /// the root yields `./notes/x.md`, and a set of hidden paths names
    /// `notes/x.md`.
    fn excluded(&self, relative: &Path) -> bool {
        let Some(exclude) = self.exclude.as_ref() else { return false };
        let normal: PathBuf = relative.components().filter(|c| matches!(c, Component::Normal(_))).collect();
        exclude(&normal)
    }

    fn relative(&self, raw: &str) -> Result<PathBuf> {
        ensure!(raw.len() <= 4096, "path is too long");
        let path = Path::new(raw);
        let path = if path.is_absolute() { path.strip_prefix(&self.root).context("path is outside the helper repository")? } else { path };
        ensure!(path.components().all(|c|matches!(c, Component::Normal(_) | Component::CurDir)), "path must remain inside the helper repository");
        Ok(path.to_path_buf())
    }

    #[cfg(unix)]
    fn open(&self, relative: &Path) -> Result<File> {
        Self::open_from(&self.directory,relative)
    }

    #[cfg(unix)]
    fn open_from(directory: &File, relative: &Path) -> Result<File> {
        Self::walk(directory, relative)?
            .map_err(|_| anyhow::anyhow!("helper read refused (missing, inaccessible or symlink): {}", relative.display()))
    }

    /// The walk under [`Self::open_from`]. The inner error is what the
    /// system said of the first part that could not be opened: a caller
    /// that has to tell "no such file" from a refusal reads it there.
    #[cfg(unix)]
    fn walk(directory: &File, relative: &Path) -> Result<std::io::Result<File>> {
        use std::os::{fd::{AsRawFd, FromRawFd}, unix::ffi::OsStrExt};
        let mut current = directory.try_clone()?;
        let parts: Vec<_> = relative.components().filter_map(|p| if let Component::Normal(n)=p {Some(n)} else {None}).collect();
        for (index, part) in parts.iter().enumerate() {
            let name = std::ffi::CString::new(part.as_bytes())?;
            let flags = libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK
                | if index + 1 < parts.len() { libc::O_DIRECTORY } else { 0 };
            // The parent descriptor pins each directory even if a path is
            // renamed concurrently. No component may be a symlink.
            let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                // Read before anything else can change what the system last said.
                return Ok(Err(std::io::Error::last_os_error()));
            }
            current = unsafe { File::from_raw_fd(fd) };
        }
        Ok(Ok(current))
    }

    #[cfg(not(unix))]
    fn open(&self, _: &Path) -> Result<File> { anyhow::bail!("descriptor-relative helper reads unavailable") }

    /// Stream a regular file's lines, reading at most `budget` bytes: `visit`
    /// gets each 1-based line number and text and returns false to stop.
    /// Returns the bytes read and whether the budget ended the walk before
    /// the file did. A NUL byte refuses the file as binary.
    fn lines(&self, path: &Path, budget: usize, mut visit: impl FnMut(usize, &str) -> bool) -> Result<(usize, bool)> {
        let file = self.open(path)?;
        ensure!(file.metadata()?.is_file(), "helper reads require a regular file");
        let mut reader = std::io::BufReader::new(file.take(budget as u64));
        let mut line = Vec::new();
        let (mut number, mut read) = (0usize, 0usize);
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            if n == 0 {
                // Stopped by the budget only if the file itself goes on.
                let more = read >= budget && reader.into_inner().into_inner().read(&mut [0u8; 1])? > 0;
                return Ok((read, more));
            }
            read += n;
            ensure!(!line.contains(&0), "binary file is not supported");
            number += 1;
            let text = String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(&line));
            let text = text.strip_suffix('\r').unwrap_or(&text);
            if !visit(number, text) {
                return Ok((read, false));
            }
        }
    }

    fn entries(&self, path: &Path) -> Result<Vec<PathBuf>> {
        self.entries_up_to(path, MAX_ENTRIES)
    }

    /// Children beneath a pinned directory. One extra entry tells the caller
    /// that its budget ended before enumeration did.
    pub(crate) fn entries_up_to(&self, path: &Path, limit: usize) -> Result<Vec<PathBuf>> {
        ensure!(path.components().all(|p| matches!(p, Component::Normal(_) | Component::CurDir))
            && !self.excluded(path), "directory outside the read scope");
        let directory = self.open(path)?;
        ensure!(directory.metadata()?.is_dir(), "helper list requires a directory");
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::ffi::OsStrExt;
            // A fresh description (not dup) gives each enumeration its own
            // directory offset, including concurrent calls at the root.
            let fd = unsafe { libc::openat(directory.as_raw_fd(), c".".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY) };
            ensure!(fd>=0,"cannot enumerate helper directory");
            let stream = unsafe { libc::fdopendir(fd) };
            if stream.is_null() { unsafe {libc::close(fd)}; anyhow::bail!("cannot enumerate helper directory"); }
            struct Directory(*mut libc::DIR);
            impl Drop for Directory { fn drop(&mut self) { unsafe {libc::closedir(self.0)}; } }
            let stream = Directory(stream);
            let mut entries = Vec::new();
            loop {
                #[cfg(target_os="macos")]
                let errno = unsafe { libc::__error() };
                #[cfg(not(target_os="macos"))]
                let errno = unsafe { libc::__errno_location() };
                unsafe { *errno=0; }
                let entry = unsafe { libc::readdir(stream.0) };
                if entry.is_null() { ensure!(unsafe{*errno}==0,"helper directory enumeration failed"); break; }
                let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
                if name==b"." || name==b".." {continue;}
                entries.push(path.join(std::ffi::OsStr::from_bytes(name)));
                if entries.len()>limit {break;}
            }
            entries.sort();
            Ok(entries)
        }
        #[cfg(not(unix))]
        anyhow::bail!("descriptor-relative helper reads unavailable")
    }

    /// Open a plain file for a caller that seeks a bounded distance from its
    /// end. The descriptor is safe to use after a rename of any ancestor.
    #[cfg(unix)]
    pub(crate) fn seekable_file(&self, path: &Path) -> Result<Option<File>> {
        ensure!(path.components().all(|p| matches!(p, Component::Normal(_)))
            && !self.excluded(path), "file outside the read scope");
        let file = match Self::walk(&self.directory, path)? {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(file.metadata()?.is_file(), "expected a regular file");
        Ok(Some(file))
    }

    #[cfg(not(unix))]
    pub(crate) fn seekable_file(&self, _: &Path) -> Result<Option<File>> {
        anyhow::bail!("descriptor-relative reads unavailable")
    }

    /// The whole of one regular file, as its bytes are: read through the
    /// same pinned walk as every other read here (no symlink on the way,
    /// the exclusion asked first), with nothing decoded, cut or left out.
    /// `None` when there is no such file: a part of the path does not
    /// exist. A file over `most` bytes is refused: a part of a file is no
    /// snapshot of it. For a caller that needs one read to stand for both
    /// what it shows and what it later compares against; the bounded line
    /// tools above are unchanged.
    #[cfg(unix)]
    pub fn snapshot(&self, raw: &str, most: usize) -> Result<Option<Vec<u8>>> {
        let path = self.relative(raw)?;
        ensure!(!self.excluded(&path), "that path is a credential-class or hidden file");
        let file = match Self::walk(&self.directory, &path)? {
            Ok(file) => file,
            Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(refused) => anyhow::bail!("a symlink is on the way, or it cannot be opened ({refused})"),
        };
        ensure!(file.metadata()?.is_file(), "it is not a regular file");
        let mut bytes = Vec::new();
        file.take(most as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= most, "it is over {most} bytes, and is not read in part");
        Ok(Some(bytes))
    }

    /// [`Self::snapshot`], with what it found told apart instead of put in
    /// words: the same pinned walk (no link followed at any part of the
    /// way), the same exclusion asked first, the same bound. For a caller
    /// that has to answer differently for a file that is not there, one
    /// that is no file, one that is too large and one that cannot be read.
    #[cfg(unix)]
    pub fn look(&self, raw: &str, most: usize) -> Result<Looked> {
        let path = self.relative(raw)?;
        ensure!(!self.excluded(&path), "that path is a credential-class or hidden file");
        let file = match Self::walk(&self.directory, &path)? {
            Ok(file) => file,
            Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Ok(Looked::Missing),
            Err(refused) => return Ok(Looked::NotOpened(refused)),
        };
        let found = file.metadata()?;
        if !found.is_file() {
            return Ok(Looked::NotRegular);
        }
        if found.len() > most as u64 {
            return Ok(Looked::Over(found.len()));
        }
        let mut bytes = Vec::new();
        file.take(most as u64 + 1).read_to_end(&mut bytes)?;
        // It grew between the look at its size and the read.
        if bytes.len() > most {
            return Ok(Looked::Over(bytes.len() as u64));
        }
        Ok(Looked::Whole(bytes))
    }

    pub fn call(&self, name: &str, arguments: &Value) -> Result<Value> {
        let args = arguments.as_object().context("tool arguments must be an object")?;
        let keys: &[&str] = match name { "repo_read" => &["path","start_line","max_lines"], "repo_list" => &["path"], "repo_search" => &["path","pattern"], _ => anyhow::bail!("unknown helper tool {name}") };
        ensure!(args.keys().all(|k| keys.contains(&k.as_str())), "unknown helper argument");
        let raw = match args.get("path") { None => ".", Some(v) => v.as_str().context("path must be a string")? };
        let path = self.relative(raw)?;
        ensure!(!self.excluded(&path), "read refused: that path is a credential-class or hidden file");
        let mut out = Vec::new();
        let mut bytes = 0;
        let mut truncated = false;
        if name == "repo_read" {
            let number = |key: &str, default: u64| -> Result<u64> { match args.get(key) {None => Ok(default),Some(v) => v.as_u64().context("line bounds must be positive integers")} };
            let start = number("start_line",1)?;
            let count = number("max_lines",200)?;
            ensure!((1..=100_000).contains(&start) && (1..=300).contains(&count), "line bounds out of range");
            let (start, count) = (start as usize, count as usize);
            let (_, cut) = self.lines(&path, MAX_SCAN, |number, line| {
                if number < start { return true; }
                if out.len() >= count { truncated = true; return false; }
                let row = line_row(&path, number, line);
                let size = row.to_string().len();
                if bytes+size > MAX_REPLY { truncated=true; return false; }
                bytes += size; out.push(row);
                true
            })?;
            truncated |= cut;
        } else {
            let initial=self.open(&path)?;
            ensure!(initial.metadata()?.is_file() || initial.metadata()?.is_dir(),"helper reads require regular files or directories");
            let pattern = if name == "repo_search" { Some(args.get("pattern").and_then(Value::as_str).filter(|p|!p.is_empty() && p.len()<=1024).context("search needs a nonempty pattern of at most 1024 bytes")?) } else {None};
            let mut pending = vec![path];
            let mut visited = 0;
            let mut scanned = 0;
            let deadline = std::time::Instant::now()+std::time::Duration::from_secs(2);
            while let Some(path) = pending.pop() {
                // Checked before the open: an excluded file is never read,
                // an excluded directory never listed.
                if self.excluded(&path) { continue; }
                visited += 1;
                if visited > MAX_ENTRIES || scanned >= MAX_SCAN || std::time::Instant::now()>=deadline { truncated=true; break; }
                let file = match self.open(&path) { Ok(f)=>f, Err(_) => continue };
                if file.metadata()?.is_dir() {
                    if path.file_name().is_some_and(|n|n==".git" || n=="node_modules" || n=="target") { continue; }
                    let entries = self.entries(&path)?;
                    if pending.len()+entries.len()>MAX_ENTRIES { truncated=true; }
                    let room = MAX_ENTRIES.saturating_sub(pending.len());
                    pending.extend(entries.into_iter().take(room).rev());
                    continue;
                }
                if !file.metadata()?.is_file() { continue; }
                let rows = if let Some(pattern) = pattern {
                    let mut hits = Vec::new();
                    let found = self.lines(&path, MAX_SCAN - scanned, |number, line| {
                        if line.contains(pattern) { hits.push(line_row(&path, number, line)); }
                        hits.len() <= MAX_REPLY/16
                    });
                    let Ok((read, cut)) = found else { continue };
                    scanned += read; truncated |= cut;
                    hits
                } else { vec![json!({"path":path})] };
                for row in rows {
                    let size = row.to_string().len();
                    if bytes+size>MAX_REPLY { truncated=true; pending.clear(); break; }
                    bytes+=size; out.push(row);
                }
            }
        }
        Ok(json!({"results":out,"truncated":truncated}))
    }
}

/// One returned line: cut at [`MAX_LINE`] characters for display, and marked
/// `clipped` when it was (EYES-2 06a66466) — search matched the whole line.
fn line_row(path: &Path, number: usize, line: &str) -> Value {
    if line.chars().count() > MAX_LINE {
        json!({"path":path,"line":number,"text":line.chars().take(MAX_LINE).collect::<String>(),"clipped":true})
    } else {
        json!({"path":path,"line":number,"text":line})
    }
}

pub fn tool_specs() -> Value {
    json!([
        {"type":"function","name":"repo_read","description":"Read bounded lines of a repository text file; symlinks and outside paths are refused.","inputSchema":{"type":"object","properties":{"path":{"type":"string"},"start_line":{"type":"integer","minimum":1},"max_lines":{"type":"integer","minimum":1,"maximum":300}},"required":["path"],"additionalProperties":false}},
        {"type":"function","name":"repo_list","description":"List repository files recursively, bounded; skips symlinks, .git, target and node_modules.","inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}},
        {"type":"function","name":"repo_search","description":"Search repository text files for a literal string, with path and line citations. Bounded; skips symlinks and generated/dependency directories.","inputSchema":{"type":"object","properties":{"path":{"type":"string"},"pattern":{"type":"string"}},"required":["pattern"],"additionalProperties":false}}
    ])
}

#[cfg(all(test,unix))]
mod tests {
    use super::*;
    /// A snapshot is the file's own bytes, whole, through the pinned walk:
    /// line ends and a missing last one as they are, no symlink on the way,
    /// nothing the exclusion names, no directory, and no part of a file
    /// that is over the cap.
    #[test]
    fn a_snapshot_is_the_whole_file_as_it_is_or_nothing() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("repo");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let raw = b"first\r\nsecond \xc3\xa9\n\nlast, with no line end";
        std::fs::write(root.join("notes/a.md"), raw).unwrap();
        std::fs::write(root.join("notes/hidden.md"), "not for agents").unwrap();
        std::fs::write(t.path().join("outside"), "private").unwrap();
        std::os::unix::fs::symlink(t.path().join("outside"), root.join("escape")).unwrap();
        std::os::unix::fs::symlink(t.path(), root.join("way-out")).unwrap();
        let r = RepoReads::new(&root).unwrap().with_exclusion(std::sync::Arc::new(|p: &Path| p.ends_with("hidden.md")));
        assert_eq!(r.snapshot("notes/a.md", 1024).unwrap().as_deref(), Some(raw.as_slice()));
        assert_eq!(r.snapshot("./notes/a.md", raw.len()).unwrap().as_deref(), Some(raw.as_slice()), "a file of exactly the cap is whole");
        // No such file, also when a folder on the way is not there: said as that, and as nothing else.
        for none in ["notes/none.md", "nowhere/a.md", "none.md"] {
            assert_eq!(r.snapshot(none, 1024).unwrap(), None, "{none}");
        }
        // A file where a folder is asked for is no missing file.
        for refused in ["escape", "way-out/outside", "../outside", "notes/hidden.md", "notes", "notes/a.md/deeper"] {
            assert!(r.snapshot(refused, 1024).is_err(), "{refused}");
        }
        let over = r.snapshot("notes/a.md", raw.len() - 1).unwrap_err();
        assert!(format!("{over:#}").contains("over"), "{over:#}");
        // Something that is no regular file is no file to read: it is refused, not read as an empty one.
        let fifo = std::ffi::CString::new(root.join("notes/pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let refused = r.snapshot("notes/pipe", 1024).unwrap_err();
        assert!(format!("{refused:#}").contains("not a regular file"), "{refused:#}");
        // What the older tools say of a path that cannot be opened is what they said before.
        for (path, said) in [("notes/none.md", "helper read refused (missing, inaccessible or symlink): notes/none.md"), ("escape", "helper read refused (missing, inaccessible or symlink): escape")] {
            let refusal = r.call("repo_read", &json!({"path": path})).unwrap_err();
            assert_eq!(refusal.to_string(), said);
        }
    }

    #[test]
    fn read_list_and_search_stay_inside_pinned_repository() {
        let t=tempfile::tempdir().unwrap(); let root=t.path().join("repo"); std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("source.rs"),"first\nneedle\nthird\n").unwrap();
        std::fs::write(t.path().join("outside"),"private needle").unwrap();
        std::os::unix::fs::symlink(t.path().join("outside"),root.join("escape")).unwrap();
        let r=RepoReads::new(&root).unwrap();
        assert_eq!(r.call("repo_read",&json!({"path":"source.rs","start_line":2,"max_lines":1})).unwrap()["results"][0]["text"],"needle");
        for path in ["../outside".to_string(),t.path().join("outside").display().to_string(),"escape".into()] { assert!(r.call("repo_read",&json!({"path":path})).is_err()); }
        let list=r.call("repo_list",&json!({})).unwrap(); assert_eq!(list["results"].as_array().unwrap().len(),1);
        let search=r.call("repo_search",&json!({"pattern":"needle"})).unwrap(); assert_eq!(search["results"].as_array().unwrap().len(),1);
        assert!(!search.to_string().contains("private"));
        assert!(r.call("repo_read",&json!({"path":"source.rs","command":"anything"})).is_err());
        assert!(r.call("execute",&json!({})).is_err());
    }
    #[test]
    fn replacing_a_directory_with_a_symlink_cannot_redirect_a_read() {
        let t=tempfile::tempdir().unwrap(); let root=t.path().join("repo"); std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(t.path().join("secret"),"outside").unwrap();
        let r=RepoReads::new(&root).unwrap();
        std::fs::remove_dir(root.join("sub")).unwrap(); std::os::unix::fs::symlink(t.path(),root.join("sub")).unwrap();
        assert!(r.call("repo_read",&json!({"path":"sub/secret"})).is_err());
        std::fs::rename(&root,t.path().join("moved")).unwrap(); std::os::unix::fs::symlink(t.path(),&root).unwrap();
        assert!(r.call("repo_read",&json!({"path":"secret"})).is_err());
    }
    /// The meeting's credential rule (EYES-1 2f5dc35a): `env/prod.env` is
    /// refused on a direct read, absent from a list, and never searched — even
    /// when the search pattern is inside it; a symlink alias to it is refused
    /// (descriptor walk, O_NOFOLLOW); a forbidden descendant is not found by
    /// a search from the root; a path the user hid is refused the same way.
    #[test]
    fn an_exclusion_refuses_reads_lists_and_searches_before_opening() {
        let t=tempfile::tempdir().unwrap(); let root=t.path().join("cl"); std::fs::create_dir_all(root.join("env")).unwrap();
        std::fs::create_dir_all(root.join("notes/.ssh")).unwrap();
        std::fs::write(root.join("env/prod.env"),"DB_PASSWORD=hunter2-needle\n").unwrap();
        std::fs::write(root.join("notes/.ssh/id_rsa"),"needle key\n").unwrap();
        std::fs::write(root.join("notes/diary.md"),"private needle\n").unwrap();
        std::fs::write(root.join("notes/plan.md"),"public needle\n").unwrap();
        std::os::unix::fs::symlink(root.join("env/prod.env"),root.join("alias.txt")).unwrap();
        let hidden: std::collections::HashSet<PathBuf> = [PathBuf::from("notes/diary.md")].into_iter().collect();
        let r=RepoReads::new(&root).unwrap().with_exclusion(std::sync::Arc::new(move |p: &Path| {
            p.components().any(|c| matches!(c, Component::Normal(n) if crate::policy::secret_scan::secret_class_component(&n.to_string_lossy())))
                || hidden.contains(p)
        }));
        for path in ["env/prod.env","./env/prod.env","notes/.ssh/id_rsa","notes/diary.md"] {
            assert!(r.call("repo_read",&json!({"path":path})).is_err(), "{path}");
        }
        assert!(r.call("repo_read",&json!({"path":"alias.txt"})).is_err(), "a symlink alias is refused");
        let list=r.call("repo_list",&json!({})).unwrap().to_string();
        assert!(list.contains("notes/plan.md") && !list.contains("prod.env") && !list.contains("id_rsa") && !list.contains("diary"), "{list}");
        let search=r.call("repo_search",&json!({"pattern":"needle"})).unwrap().to_string();
        assert!(search.contains("public needle"), "{search}");
        for leaked in ["hunter2","needle key","private needle"] { assert!(!search.contains(leaked), "{leaked} in {search}"); }
        let inside=r.call("repo_search",&json!({"path":"env","pattern":"needle"})).unwrap().to_string();
        assert!(!inside.contains("hunter2"), "a search started beside the file still never reads it: {inside}");
        assert!(r.call("repo_list",&json!({"path":"notes/.ssh"})).is_err());
    }

    /// EYES-2 f0420c8d: text past the first 256 KiB is reachable — found by
    /// search with its real line number, and read by start_line — while each
    /// reply stays bounded.
    #[test]
    fn text_past_the_first_quarter_megabyte_is_searchable_and_readable() {
        let t=tempfile::tempdir().unwrap(); let r=RepoReads::new(t.path()).unwrap();
        let filler = "a line of notes that says nothing in particular\n".repeat(8000);
        assert!(filler.len() > MAX_FILE);
        std::fs::write(t.path().join("notes.md"), format!("{filler}ScanGuardAccountJob runs every hour\nafter\n")).unwrap();
        let hit = r.call("repo_search",&json!({"pattern":"ScanGuardAccountJob"})).unwrap();
        assert_eq!(hit["results"][0]["line"], 8001, "{hit}");
        let read = r.call("repo_read",&json!({"path":"notes.md","start_line":8001,"max_lines":2})).unwrap();
        assert_eq!(read["results"][0]["text"], "ScanGuardAccountJob runs every hour");
        assert_eq!(read["results"][1]["text"], "after");
        assert_eq!(read["truncated"], false, "the end of the file was reached");
        let head = r.call("repo_read",&json!({"path":"notes.md","max_lines":3})).unwrap();
        assert_eq!((head["results"].as_array().unwrap().len(), head["truncated"].clone()), (3, json!(true)));
        let long = "y".repeat(MAX_LINE * 3);
        std::fs::write(t.path().join("long"), format!("{long}\n")).unwrap();
        let cut = r.call("repo_read",&json!({"path":"long"})).unwrap();
        assert_eq!(cut["results"][0]["text"].as_str().unwrap().len(), MAX_LINE, "a long line is cut where it is returned");
        assert_eq!(cut["results"][0]["clipped"], true);
        // EYES-2 06a66466: a match past the display cut is still found.
        std::fs::write(t.path().join("wide"), format!("{}needle-far-right\n", "z".repeat(MAX_LINE * 2))).unwrap();
        let far = r.call("repo_search",&json!({"path":"wide","pattern":"needle-far-right"})).unwrap();
        assert_eq!((far["results"][0]["line"].clone(), far["results"][0]["clipped"].clone()), (json!(1), json!(true)), "{far}");
        std::fs::write(t.path().join("bin"), b"text\n\0binary\n").unwrap();
        assert!(r.call("repo_read",&json!({"path":"bin"})).is_err());
    }

    #[test]
    fn large_results_are_bounded_and_special_files_refused() {
        let t=tempfile::tempdir().unwrap(); let r=RepoReads::new(t.path()).unwrap();
        std::fs::write(t.path().join("large"),"x\n".repeat(MAX_FILE)).unwrap();
        assert_eq!(r.call("repo_read",&json!({"path":"large"})).unwrap()["truncated"],true);
        assert!(r.call("repo_read",&json!({"path":"."})).is_err());
        let fifo=std::ffi::CString::new(t.path().join("fifo").to_str().unwrap()).unwrap();
        assert_eq!(unsafe{libc::mkfifo(fifo.as_ptr(),0o600)},0);
        assert!(r.call("repo_read",&json!({"path":"fifo"})).is_err());
    }
}
