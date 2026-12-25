//! Scheduled gates in lines (feedback #252): the approved gates whose window
//! opened run one after another within one working folder and side by side
//! across folders, each folder in a task of its own. The maintenance loop only
//! starts the lines, so a slow gate delays neither another folder's gate nor a
//! watch's wake.
use super::*;
use crate::storage::SessionTrayEntry;
use std::collections::HashSet;
use std::path::PathBuf;

/// The one line of a folder while it runs; given back on drop.
struct Line<'a> {
    bridge: &'a SignalingBridge,
    folder: PathBuf,
}

impl Drop for Line<'_> {
    fn drop(&mut self) {
        self.bridge.gate_lines.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.folder);
    }
}

/// The start of a gate id, as chat and the cards quote it.
fn short(choice_id: &str) -> String {
    choice_id.chars().take(8).collect()
}

/// Whether the scheduler runs this windowed gate: approved before its window
/// opened. One approved inside its window ran at once and stands in no line.
fn runs_scheduled(row: &SessionTrayEntry) -> bool {
    matches!((&row.answered_at, &row.run_not_before), (Some(answered), Some(opens)) if answered < opens)
}

impl SignalingBridge {
    /// Where a session's gates run. Links are resolved, so two sessions that
    /// name one folder differently share its line; a session without a folder
    /// has the empty one (its gate is refused when it runs).
    async fn gate_folder(&self, session_id: &str) -> PathBuf {
        let folder = self.session_working_repo(session_id).await.unwrap_or_default();
        tokio::fs::canonicalize(&folder).await.unwrap_or(folder)
    }

    /// The due gates outside `passed`, in the order they run.
    async fn due_gates(&self, storage: &Storage, passed: &HashSet<String>) -> Vec<SessionTrayEntry> {
        match storage.due_scheduled_gates(&crate::storage::now_utc()).await {
            Ok(rows) => rows.into_iter().filter(|r| !passed.contains(&r.choice_id)).collect(),
            Err(e) => {
                tracing::warn!(error = %e, "the due scheduled gates could not be read");
                Vec::new()
            }
        }
    }

    /// The folders with a due gate, in the order of their first one.
    async fn due_gate_folders(&self) -> Vec<PathBuf> {
        let Some(storage) = self.storage_handle().await else { return Vec::new() };
        let mut folders = Vec::new();
        for row in self.due_gates(&storage, &HashSet::new()).await {
            let folder = self.gate_folder(&row.session_id).await;
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        folders
    }

    /// Run a folder's due gates one after another, unless its line runs
    /// already. The due rows are read again before each: one that was
    /// cancelled or came due while another ran is seen. Returns how many ran
    /// or were refused.
    async fn run_gate_line(&self, folder: PathBuf) -> usize {
        if !self.gate_lines.lock().unwrap_or_else(|e| e.into_inner()).insert(folder.clone()) {
            return 0;
        }
        let line = Line { bridge: self, folder };
        let Some(storage) = self.storage_handle().await else { return 0 };
        let mut passed = HashSet::new();
        let mut ran = 0;
        // The gate that ran last here, and when it ended.
        let mut before: Option<(String, String)> = None;
        'line: loop {
            for row in self.due_gates(&storage, &passed).await {
                if self.gate_folder(&row.session_id).await != line.folder {
                    continue;
                }
                passed.insert(row.choice_id.clone());
                let waited = before
                    .as_ref()
                    .filter(|(_, ended)| row.run_not_before.as_ref().is_some_and(|opens| ended > opens))
                    .map(|(gate, ended)| format!("It waited behind gate {gate}, which ended at {} UTC.\n", action_gate::window_time(ended)));
                if let Some(started) = self.run_scheduled_gate(&storage, &row, waited.as_deref()).await {
                    ran += 1;
                    // Nobody waited for one that was refused.
                    if started {
                        before = Some((short(&row.choice_id), crate::storage::now_utc()));
                    }
                }
                continue 'line;
            }
            return ran;
        }
    }

    /// Start a line for every folder with a due gate; the scheduler's tick.
    pub(super) async fn start_due_gate_lines(self: &Arc<Self>) {
        for folder in self.due_gate_folders().await {
            let bridge = Arc::clone(self);
            tokio::spawn(async move { bridge.run_gate_line(folder).await });
        }
    }

    /// [`Self::start_due_gate_lines`], waited for: how many gates ran or were
    /// refused.
    pub async fn run_due_scheduled_gates(&self) -> usize {
        let folders = self.due_gate_folders().await;
        futures::future::join_all(folders.into_iter().map(|f| self.run_gate_line(f))).await.into_iter().sum()
    }

    /// The gate right in front of `row` in its folder's line, when that one
    /// can still be running as `row`'s window opens: its own window ends
    /// later, or it runs now and `row` is due. `None` also when the rows
    /// cannot be read.
    pub async fn gate_waits_behind(&self, row: &SessionTrayEntry) -> Option<String> {
        let opens = row.run_not_before.as_deref()?;
        let storage = self.storage_handle().await?;
        let folder = self.gate_folder(&row.session_id).await;
        let now = crate::storage::now_utc();
        let mut ahead = None;
        for other in storage.unfinished_scheduled_gates().await.ok()? {
            let running = other.run_started_at.is_some();
            // A running one stands in front of every waiting one.
            let earlier = running || (other.run_not_before.as_deref(), other.id) < (Some(opens), row.id);
            let lasts = other.run_not_after.as_deref().is_some_and(|ends| ends > opens) || (running && opens <= now.as_str());
            if other.choice_id != row.choice_id
                && runs_scheduled(&other)
                && earlier
                && lasts
                && self.gate_folder(&other.session_id).await == folder
            {
                ahead = Some(short(&other.choice_id));
            }
        }
        ahead
    }
}

/// What a waiting gate's text says of its line.
pub(super) fn waits_behind_text(gate: &str) -> String {
    format!(
        " Scheduled gates of one working folder run one after another: this one waits behind gate {gate}, and is \
         refused if its own window closes first."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signaling::bridge::action_gate::{GateRequest, RunWindow};
    use std::time::Duration;

    fn stamp(secs: i64) -> String {
        (chrono::Utc::now() + chrono::Duration::seconds(secs)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    struct Rig {
        bridge: Arc<SignalingBridge>,
        storage: Storage,
        dirs: Vec<tempfile::TempDir>,
    }

    /// `folders[i]` is the folder of session `s{i}`.
    async fn rig(folders: &[usize]) -> Rig {
        let storage = Storage::memory().await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let dirs: Vec<_> = (0..=*folders.iter().max().unwrap()).map(|_| tempfile::tempdir().unwrap()).collect();
        for (i, folder) in folders.iter().enumerate() {
            let id = format!("s{i}");
            storage.create_session(&id, "t", dirs[*folder].path().to_str()).await.unwrap();
            storage.ensure_session_roster(&id, 2).await.unwrap();
        }
        Rig { bridge, storage, dirs }
    }

    impl Rig {
        /// A gate the user approved before its window; the window then opens
        /// `opens` seconds from now.
        async fn approved(&self, session: &str, command: &str, opens: i64) -> String {
            let window = RunWindow { not_before: stamp(600), not_after: stamp(900) };
            let req = GateRequest { command: command.into(), run_window: Some(window), ..GateRequest::default() };
            self.bridge.action_gate_request(session.into(), "hands".into(), req).await.unwrap();
            let gate = self.storage.pending_gate_ids(session).await.unwrap().pop().unwrap();
            self.bridge.resolve_choice(&gate, "Approve".into()).await.unwrap();
            sqlx::query("UPDATE session_tray SET answered_at = ?, run_not_before = ? WHERE choice_id = ?")
                .bind(stamp(-600)).bind(stamp(opens)).bind(&gate).execute(self.storage.pool()).await.unwrap();
            gate
        }

        async fn row(&self, gate: &str) -> SessionTrayEntry {
            self.storage.get_tray_entry(gate).await.unwrap().unwrap()
        }

        async fn output(&self, gate: &str) -> String {
            self.storage.message_content(self.row(gate).await.result_row_id.expect("it ran")).await.unwrap().unwrap()
        }

        async fn until(&self, gate: &str, what: impl Fn(&SessionTrayEntry) -> bool) {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !what(&self.row(gate).await) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the gate got there");
        }
    }

    /// The tick starts the lines and goes on; a gate in another folder runs
    /// while the first folder's is still at work, and a second tick starts no
    /// second run of either.
    #[tokio::test]
    async fn a_slow_gate_holds_up_neither_the_tick_nor_another_folder() {
        let r = rig(&[0, 1]).await;
        let slow = r.approved("s0", "while [ ! -e go ]; do sleep 0.05; done; printf slow-done", -20).await;
        let quick = r.approved("s1", "printf quick-done", -10).await;
        tokio::time::timeout(Duration::from_secs(5), r.bridge.start_due_gate_lines()).await.expect("the tick does not wait");
        r.until(&quick, |row| row.result_row_id.is_some()).await;
        r.until(&slow, |row| row.run_started_at.is_some()).await;
        assert!(r.row(&slow).await.result_row_id.is_none(), "still running");
        assert_eq!(r.bridge.run_due_scheduled_gates().await, 0);
        // A restart waits until the result is stored.
        assert!(!r.bridge.restart_barrier.try_close("r-one").unwrap());
        std::fs::write(r.dirs[0].path().join("go"), "").unwrap();
        r.until(&slow, |row| row.result_row_id.is_some()).await;
        assert!(r.output(&slow).await.contains("slow-done") && r.output(&quick).await.contains("quick-done"));
        let rows = r.storage.messages_for_session("s0", None).await.unwrap();
        assert_eq!(rows.iter().filter(|m| m.content.contains("slow-done") && m.content.contains("result at")).count(), 1);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !r.bridge.restart_barrier.try_close("r-one").unwrap() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the line gives its lease back");
    }

    /// The app's own runner starts the lines.
    #[tokio::test]
    async fn the_background_tick_runs_a_due_gate() {
        let r = rig(&[0]).await;
        let gate = r.approved("s0", "printf by-the-tick", -10).await;
        r.bridge.spawn_scheduled_gate_runner();
        tokio::time::sleep(crate::signaling::bridge::tray::SCHEDULED_GATE_TICK).await;
        r.until(&gate, |row| row.result_row_id.is_some()).await;
        assert!(r.output(&gate).await.contains("by-the-tick"));
    }

    /// Two sessions in one folder: one gate at a time, in the order of the
    /// windows, and the one that waited says behind which. Two passes at once
    /// run each gate once.
    #[tokio::test]
    async fn one_folder_runs_its_gates_in_order_also_for_two_sessions() {
        let r = rig(&[0, 0]).await;
        let step = |name: &str| format!("mkdir busy && echo {name} >> order && sleep 0.3 && rmdir busy");
        let second = r.approved("s1", &step("second"), -10).await;
        let first = r.approved("s0", &step("first"), -20).await;
        let (a, b) = tokio::join!(r.bridge.run_due_scheduled_gates(), r.bridge.run_due_scheduled_gates());
        assert_eq!(a + b, 2);
        let order = std::fs::read_to_string(r.dirs[0].path().join("order")).unwrap();
        assert_eq!(order, "first\nsecond\n");
        for gate in [&first, &second] {
            assert_eq!(r.row(gate).await.exit_code, Some(0), "none met another at work");
        }
        assert!(!r.output(&first).await.contains("waited behind"));
        let waited = format!("It waited behind gate {}, which ended at ", short(&first));
        assert!(r.output(&second).await.contains(&waited), "{}", r.output(&second).await);
    }

    /// A gate refused at its turn held nobody up: the next names none.
    #[tokio::test]
    async fn a_refused_gate_is_not_one_that_was_waited_for() {
        let r = rig(&[0]).await;
        let late = r.approved("s0", "true", -20).await;
        let next = r.approved("s0", "printf ran", -10).await;
        sqlx::query("UPDATE session_tray SET run_not_after = ? WHERE choice_id = ?")
            .bind(stamp(-5)).bind(&late).execute(r.storage.pool()).await.unwrap();
        assert_eq!(r.bridge.run_due_scheduled_gates().await, 2);
        assert!(r.row(&late).await.run_refusal.is_some());
        let output = r.output(&next).await;
        assert!(output.contains("ran") && !output.contains("waited behind"), "{output}");
    }

    /// A gate cancelled while another of its folder runs does not run after it.
    #[tokio::test]
    async fn a_gate_cancelled_in_the_line_does_not_run() {
        let r = rig(&[0]).await;
        let first = r.approved("s0", "while [ ! -e go ]; do sleep 0.05; done", -20).await;
        let second = r.approved("s0", "touch second-ran", -10).await;
        r.bridge.start_due_gate_lines().await;
        r.until(&first, |row| row.run_started_at.is_some()).await;
        r.bridge.cancel_scheduled_gate(&second).await.unwrap();
        std::fs::write(r.dirs[0].path().join("go"), "").unwrap();
        r.until(&first, |row| row.result_row_id.is_some()).await;
        assert_eq!(r.bridge.run_due_scheduled_gates().await, 0);
        assert!(!r.dirs[0].path().join("second-ran").exists());
    }

    /// The card and `gate_status` name the gate in front, in one folder and
    /// only when the windows overlap or it runs over.
    #[tokio::test]
    async fn a_waiting_gate_names_the_one_in_front() {
        let r = rig(&[0, 0, 1]).await;
        let first = r.approved("s0", "true", 100).await;
        let second = r.approved("s1", "true", 200).await;
        let elsewhere = r.approved("s2", "true", 300).await;
        let behind = async |gate: &str| r.bridge.gate_waits_behind(&r.row(gate).await).await;
        assert_eq!(behind(&first).await, None);
        assert_eq!(behind(&second).await, Some(short(&first)));
        assert_eq!(behind(&elsewhere).await, None, "another folder");
        let status = r.bridge.gate_status(&second).await.unwrap();
        assert!(status.contains(&format!("this one waits behind gate {}", short(&first))), "{status}");
        assert!(!r.bridge.gate_status(&first).await.unwrap().contains("waits behind"));
        // The third in the line is told of the second, not of the first.
        let third = r.approved("s0", "true", 300).await;
        assert_eq!(behind(&third).await, Some(short(&second)));
        // Windows that do not overlap.
        let set = async |sql: &str, at: String, gate: &str| {
            sqlx::query(sql).bind(at).bind(gate).execute(r.storage.pool()).await.unwrap();
        };
        set("UPDATE session_tray SET run_not_after = ? WHERE choice_id = ?", stamp(150), &first).await;
        assert_eq!(behind(&second).await, None);
        // It still runs after its own window, and the second is due.
        set("UPDATE session_tray SET run_started_at = ? WHERE choice_id = ?", stamp(-1), &first).await;
        assert_eq!(behind(&second).await, None, "not due yet");
        set("UPDATE session_tray SET run_not_before = ? WHERE choice_id = ?", stamp(-1), &second).await;
        assert_eq!(behind(&second).await, Some(short(&first)));
        // One approved inside its window ran at once: it is in no line.
        set("UPDATE session_tray SET answered_at = ? WHERE choice_id = ?", stamp(500), &first).await;
        assert_eq!(behind(&second).await, None);
    }
}
