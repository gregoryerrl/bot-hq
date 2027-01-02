//! One bounded warning stream for each failing app-window command.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const WARNING_INTERVAL: Duration = Duration::from_secs(60);
const MAX_TRACKED_COMMANDS: usize = 512;

struct WindowWarning {
    last: Instant,
    suppressed: u64,
}

#[derive(Default)]
struct WindowWarnings(Mutex<HashMap<String, WindowWarning>>);

impl WindowWarnings {
    fn should_warn(&self, command: &str, now: Instant) -> Option<u64> {
        let mut by_name = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = by_name.get_mut(command) {
            if now.duration_since(entry.last) < WARNING_INTERVAL {
                entry.suppressed = entry.suppressed.saturating_add(1);
                return None;
            }
            entry.last = now;
            return Some(std::mem::take(&mut entry.suppressed));
        }
        if by_name.len() >= MAX_TRACKED_COMMANDS {
            by_name.retain(|_, warning| now.duration_since(warning.last) < WARNING_INTERVAL);
            if by_name.len() >= MAX_TRACKED_COMMANDS {
                return None;
            }
        }
        by_name.insert(
            command.to_owned(),
            WindowWarning {
                last: now,
                suppressed: 0,
            },
        );
        Some(0)
    }
}

static WINDOW_WARNINGS: LazyLock<WindowWarnings> = LazyLock::new(WindowWarnings::default);

/// A failed invoke from the app window. Accept the command identifier only,
/// so request arguments and error bodies never cross this diagnostic boundary.
#[tauri::command]
#[specta::specta]
pub fn report_window_command_error(command: String) {
    if command.is_empty()
        || command.len() > 96
        || !command
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        || command == "report_window_command_error"
    {
        return;
    }
    if let Some(suppressed) = WINDOW_WARNINGS.should_warn(&command, Instant::now()) {
        tracing::warn!(%command, suppressed, "window command returned an error");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn repeated_window_command_failures_are_counted_at_the_next_warning() {
        let warnings = WindowWarnings::default();
        let start = Instant::now();
        let second = Duration::from_secs(1);
        assert_eq!(warnings.should_warn("list_sessions", start), Some(0));
        assert_eq!(warnings.should_warn("list_sessions", start + second), None);
        assert_eq!(
            warnings.should_warn("list_sessions", start + second * 2),
            None
        );
        assert_eq!(
            warnings.should_warn("list_session_drivers", start + second),
            Some(0)
        );
        assert_eq!(
            warnings.should_warn("list_sessions", start + second * 60),
            Some(2)
        );
        assert_eq!(
            warnings.should_warn("list_sessions", start + second * 120),
            Some(0)
        );
    }
}
