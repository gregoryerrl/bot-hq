//! Native tasks: the per-project planner that starts, follows and steers
//! Claude Code's own background sessions.
//!
//! Plan: `docs/plans/2026-11-10-native-tasks-and-driver.md` (its slice 2,
//! the project Driver on Codex, was built and later removed).
//!
//! **The border.** This area runs no coding agent of its own and leans on
//! almost nothing else in the crate. What it may import is the short list in
//! `tests/native_border_test.rs`; the turn ring, the policy layer, the roster
//! and the participant connectors are off limits, and only `library.rs` may
//! touch the signaling bridge (for the Context Library) and the meeting's
//! read rule. The test fails the suite on any other `crate::` path named
//! under `src/native/`.

pub mod archive;
pub mod area;
pub mod asked;
pub mod board;
pub mod checkout;
pub mod claude_cli;
pub mod codex;
pub mod db;
pub mod deferred;
#[cfg(all(test, unix))]
pub(crate) mod fixture;
pub mod followups;
pub mod handle;
pub mod hook;
pub mod launch;
pub mod library;
pub mod models;
pub mod registry;
pub mod report;
pub mod rest;
pub mod review;
pub mod runner;
pub mod taskfile;
pub mod tasks;
pub mod tools;
pub mod transcript;
pub mod view;
pub mod watch;

/// The synthetic assignment the redaction tests plant (#217 Part B): the
/// native area's copy of `policy::secret_scan`'s canary, which the border
/// keeps out of reach. A test beside the original holds the two equal.
#[cfg(test)]
pub(crate) mod canary {
    pub(crate) const CANARY_ASSIGNMENT: &str = "CANARY_DB_PASSWORD=canary-value-0001";
    pub(crate) const CANARY_VALUE: &str = "canary-value-0001";
    pub(crate) const CANARY_REDACTED: &str = "CANARY_DB_PASSWORD=[redacted: assigned secret]";
}
