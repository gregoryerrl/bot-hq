//! **The prompt gate** (#216): while a session is paused, no turn of a
//! participant begins and no model call is made, whatever started the turn.
//!
//! Claude Code runs its `UserPromptSubmit` hook before EVERY turn's first model
//! call: one bot-hq dealt on stdin, and one the CLI started by itself — a
//! background command that ended (by exit or by kill), a `Monitor` source that
//! ended, a `CronCreate` job that fired (probed on CLI 2.1.347, s-1215guard). A
//! hook that exits 2 stops that turn before any request: the `result` reads
//! `UserPromptSubmit operation blocked by hook` with zero tokens. The hook
//! (`policy-check prompt-gate`) asks the running app through the participant's
//! own MCP address, and THIS type decides, per participant, in memory:
//!
//! - **paused** → block. What was blocked is HELD: a blocked prompt is
//!   otherwise lost to the model (probed: "No completion notice has reached
//!   me").
//! - **not paused, and the prompt is the page bot-hq dealt** → allow, and hand
//!   back what is held as the hook's `additionalContext`. Release is tied to a
//!   dealt turn, never to the next arbitrary prompt (EYES, plan review).
//! - **not paused, anything else** → allow; nothing is released (a turn a
//!   participant starts by itself while the session runs is D3's sanctioned
//!   path).
//!
//! A dealt page is recognised by its exact text, recorded by the sequencer
//! BEFORE it is written to stdin (the hook's `prompt` equals the stdin text
//! byte for byte — probed with multi-line, Unicode and block content), and is
//! consumed by its first match, so a later prompt with the same text is not
//! taken for it.
//!
//! Nothing here is stored: a relaunch loses what is held, and the relaunch
//! also ends the process whose prompt it was (stated limit).

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

/// Most prompts held per participant; the oldest go first.
pub const HELD_MAX_ITEMS: usize = 32;
/// Most bytes held per participant; the oldest go first.
pub const HELD_MAX_BYTES: usize = 64 * 1024;

/// Most dealt pages remembered per participant before the hook sees them.
pub const DEALT_MAX: usize = 8;

/// What the hook is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Let the turn start. `context` is what was held, for `additionalContext`.
    Allow { context: Option<String> },
    /// Stop it before the model call. `dealt` says the blocked prompt was the
    /// page bot-hq dealt for that epoch (a Pause landing at the handover);
    /// `first` that it is this participant's first block since it last ran a
    /// turn (the channel is told once, not per blocked prompt).
    Block { dealt: Option<u64>, first: bool },
}

#[derive(Debug, Clone)]
struct Held {
    /// A page bot-hq dealt that never reached the model, or a prompt the
    /// participant's runtime raised by itself.
    dealt: bool,
    text: String,
}

#[derive(Debug, Default)]
struct Slot {
    /// Dealt pages not yet seen by the hook, oldest first: (epoch, text). A
    /// turn can be dealt in several pages (the drain), so more than one can
    /// be in flight; at most [`DEALT_MAX`] are kept.
    dealt: VecDeque<(u64, String)>,
    /// Epochs whose dealt page this gate BLOCKED (paused). The pump asks, at
    /// that turn's blocked completion, whether the app decided it.
    blocked_dealt: Vec<u64>,
    held: VecDeque<Held>,
    held_bytes: usize,
    /// Held prompts dropped to keep within the caps, since the last release.
    dropped: usize,
    /// Prompts blocked since this participant last ran a turn.
    blocked: usize,
    /// The newest epoch dealt to this participant (0: none yet). A delayed
    /// retry of an older turn expires once a newer one was dealt.
    last_dealt: u64,
}

impl Slot {
    fn hold(&mut self, item: Held) {
        self.held_bytes += item.text.len();
        self.held.push_back(item);
        while self.held.len() > HELD_MAX_ITEMS || (self.held_bytes > HELD_MAX_BYTES && self.held.len() > 1) {
            if let Some(gone) = self.held.pop_front() {
                self.held_bytes -= gone.text.len();
                self.dropped += 1;
            }
        }
    }

    fn release(&mut self) -> Option<String> {
        if self.held.is_empty() && self.dropped == 0 {
            return None;
        }
        let mut out = String::from(
            "[bot-hq] While this session was paused, your runtime received what follows and bot-hq held it \
             instead of starting a turn. It is yours to act on now, in this turn.",
        );
        if self.dropped > 0 {
            out.push_str(&format!(
                " ({} older held item(s) were dropped to keep within {} items / {} KiB.)",
                self.dropped,
                HELD_MAX_ITEMS,
                HELD_MAX_BYTES / 1024
            ));
        }
        for (n, item) in self.held.drain(..).enumerate() {
            let what = if item.dealt {
                "a page bot-hq delivered, which did not reach you"
            } else {
                "raised by your runtime itself"
            };
            out.push_str(&format!("\n\n--- held item {} ({what}) ---\n{}", n + 1, item.text));
        }
        self.held_bytes = 0;
        self.dropped = 0;
        self.blocked = 0;
        Some(out)
    }
}

/// Per-session prompt gate, one slot per participant slug.
#[derive(Debug, Default)]
pub struct PromptGate {
    slots: Mutex<HashMap<String, Slot>>,
}

impl PromptGate {
    fn with<R>(&self, slug: &str, f: impl FnOnce(&mut Slot) -> R) -> R {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        f(slots.entry(slug.to_string()).or_default())
    }

    /// The sequencer is about to write `text` to `slug`'s stdin for `epoch`.
    /// Recorded before the write, so the hook it triggers can recognise it.
    pub fn record_dealt(&self, slug: &str, epoch: u64, text: &str) {
        self.with(slug, |s| {
            // Older epochs' pages the hook never asked about cannot start a
            // turn any more: a newer deal replaced that turn.
            s.dealt.retain(|(e, _)| *e >= epoch);
            s.dealt.push_back((epoch, text.to_string()));
            s.last_dealt = s.last_dealt.max(epoch);
            while s.dealt.len() > DEALT_MAX {
                s.dealt.pop_front();
            }
        });
    }

    /// The hook's question: may `prompt` start `slug`'s turn now?
    pub fn decide(&self, slug: &str, prompt: &str, paused: bool) -> Decision {
        self.with(slug, |s| {
            let dealt = s.dealt.iter().position(|(_, text)| text == prompt).and_then(|at| s.dealt.remove(at)).map(|(epoch, _)| epoch);
            if paused {
                if let Some(epoch) = dealt {
                    s.blocked_dealt.push(epoch);
                }
                s.blocked += 1;
                s.hold(Held { dealt: dealt.is_some(), text: prompt.to_string() });
                return Decision::Block { dealt, first: s.blocked == 1 };
            }
            s.blocked = 0;
            Decision::Allow { context: if dealt.is_some() { s.release() } else { None } }
        })
    }

    /// At a dealt turn's blocked completion: did THIS gate block `epoch`'s
    /// page (the session was paused)? Consumes the mark. `false` means the
    /// app never decided it — the hook could not reach it, or timed out.
    pub fn take_blocked_dealt(&self, slug: &str, epoch: u64) -> bool {
        self.with(slug, |s| {
            let before = s.blocked_dealt.len();
            s.blocked_dealt.retain(|e| *e != epoch);
            s.blocked_dealt.len() != before
        })
    }

    /// A dealt page the hook blocked WITHOUT the app's decision: hold it, so
    /// the participant's next dealt turn hands it back (the cursor already
    /// moved past those rows at delivery). Returns whether there was one.
    pub fn hold_undecided_dealt(&self, slug: &str, epoch: u64) -> bool {
        self.with(slug, |s| {
            let (mine, rest): (VecDeque<_>, VecDeque<_>) = s.dealt.drain(..).partition(|(e, _)| *e == epoch);
            s.dealt = rest;
            let any = !mine.is_empty();
            for (_, text) in mine {
                s.hold(Held { dealt: true, text });
            }
            any
        })
    }

    /// The newest epoch dealt to `slug` (0: none recorded).
    pub fn last_dealt(&self, slug: &str) -> u64 {
        self.with(slug, |s| s.last_dealt)
    }

    /// How many prompts are held for `slug` now.
    pub fn held(&self, slug: &str) -> usize {
        self.with(slug, |s| s.held.len())
    }

    /// How many prompts are held across the session.
    pub fn held_total(&self) -> usize {
        self.slots.lock().unwrap_or_else(|p| p.into_inner()).values().map(|s| s.held.len()).sum()
    }

    /// Forget a participant that left the roster.
    pub fn forget(&self, slug: &str) {
        self.slots.lock().unwrap_or_else(|p| p.into_inner()).remove(slug);
    }
}

/// The text claude-code puts in a turn's `result` when a `UserPromptSubmit`
/// hook blocked it (CLI 2.1.347): `UserPromptSubmit operation blocked by
/// hook:\n[<command>]: <stderr>`.
pub const BLOCKED_RESULT_PREFIX: &str = "UserPromptSubmit operation blocked by hook";

/// The subcommand that marks OUR hook in that text — a user's own
/// `UserPromptSubmit` hook may block a prompt too, and that is not this gate.
pub const GATE_SUBCOMMAND: &str = "policy-check prompt-gate";

/// The `TurnComplete.stop_reason` of a turn the prompt gate blocked.
pub const PROMPT_BLOCKED: &str = "prompt_blocked";

/// Is a turn's `result` text a block by bot-hq's prompt gate?
pub fn is_gate_block(result: &str) -> bool {
    result.starts_with(BLOCKED_RESULT_PREFIX) && result.contains(GATE_SUBCOMMAND)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_session_blocks_and_holds_and_only_a_dealt_page_releases() {
        let gate = PromptGate::default();
        // A background task's notification while paused: blocked, held.
        assert_eq!(gate.decide("hands", "<task-notification>a</task-notification>", true), Decision::Block { dealt: None, first: true });
        assert_eq!(gate.held("hands"), 1);
        // Resume; a self-started prompt races the deal: allowed, nothing released.
        assert_eq!(gate.decide("hands", "<task-notification>b</task-notification>", false), Decision::Allow { context: None });
        assert_eq!(gate.held("hands"), 1);
        // The dealt page: allowed, and what was held comes with it, once.
        gate.record_dealt("hands", 7, "[user · 10:00] go on");
        match gate.decide("hands", "[user · 10:00] go on", false) {
            Decision::Allow { context: Some(ctx) } => {
                assert!(ctx.contains("<task-notification>a</task-notification>"), "{ctx}");
                assert!(ctx.contains("raised by your runtime itself"), "{ctx}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(gate.held("hands"), 0);
        // The same text again is not the dealt page any more: consumed by its match.
        assert_eq!(gate.decide("hands", "[user · 10:00] go on", false), Decision::Allow { context: None });
    }

    #[test]
    fn a_pause_at_the_handover_blocks_the_dealt_page_and_marks_its_epoch() {
        let gate = PromptGate::default();
        gate.record_dealt("eyes", 3, "page three");
        assert_eq!(gate.decide("eyes", "page three", true), Decision::Block { dealt: Some(3), first: true });
        assert!(gate.take_blocked_dealt("eyes", 3));
        assert!(!gate.take_blocked_dealt("eyes", 3), "the mark is consumed");
        // Held as a page that did not reach the model, released with the next deal.
        gate.record_dealt("eyes", 4, "page four");
        let Decision::Allow { context: Some(ctx) } = gate.decide("eyes", "page four", false) else { panic!() };
        assert!(ctx.contains("page three") && ctx.contains("did not reach you"), "{ctx}");
    }

    #[test]
    fn a_dealt_page_the_app_never_decided_is_held_for_the_next_deal() {
        let gate = PromptGate::default();
        gate.record_dealt("hands", 9, "page nine");
        assert!(!gate.take_blocked_dealt("hands", 9), "the app did not decide it");
        assert!(gate.hold_undecided_dealt("hands", 9));
        assert!(!gate.hold_undecided_dealt("hands", 9), "only once");
        gate.record_dealt("hands", 10, "page ten");
        let Decision::Allow { context: Some(ctx) } = gate.decide("hands", "page ten", false) else { panic!() };
        assert!(ctx.contains("page nine"), "{ctx}");
    }

    #[test]
    fn a_turn_dealt_in_two_pages_recognises_both() {
        let gate = PromptGate::default();
        gate.record_dealt("hands", 5, "page one");
        gate.record_dealt("hands", 5, "page two");
        assert_eq!(gate.decide("hands", "page one", true), Decision::Block { dealt: Some(5), first: true });
        assert_eq!(gate.decide("hands", "page two", true), Decision::Block { dealt: Some(5), first: false });
        // A newer deal forgets the older epoch's unseen pages.
        gate.record_dealt("hands", 6, "old");
        gate.record_dealt("hands", 7, "new");
        assert_eq!(gate.decide("hands", "old", true), Decision::Block { dealt: None, first: false });
    }

    #[test]
    fn a_newer_deal_is_not_held_for_an_older_blocked_epoch() {
        let gate = PromptGate::default();
        gate.record_dealt("hands", 11, "page eleven");
        assert!(!gate.hold_undecided_dealt("hands", 10));
        assert_eq!(gate.decide("hands", "page eleven", false), Decision::Allow { context: None });
    }

    #[test]
    fn participants_do_not_share_what_is_held() {
        let gate = PromptGate::default();
        gate.decide("hands", "hands' own", true);
        gate.record_dealt("eyes", 1, "eyes page");
        assert_eq!(gate.decide("eyes", "eyes page", false), Decision::Allow { context: None });
        assert_eq!(gate.held("hands"), 1);
        assert_eq!(gate.held_total(), 1);
    }

    #[test]
    fn the_hold_is_capped_oldest_first_and_says_so() {
        let gate = PromptGate::default();
        for n in 0..(HELD_MAX_ITEMS + 3) {
            gate.decide("hands", &format!("item-{n}"), true);
        }
        assert_eq!(gate.held("hands"), HELD_MAX_ITEMS);
        gate.record_dealt("hands", 1, "p");
        let Decision::Allow { context: Some(ctx) } = gate.decide("hands", "p", false) else { panic!() };
        assert!(ctx.contains("3 older held item(s) were dropped"), "{ctx}");
        assert!(!ctx.contains("item-0\n") && !ctx.contains("item-2\n") && ctx.contains(&format!("item-{}", HELD_MAX_ITEMS + 2)));
        let big = "x".repeat(HELD_MAX_BYTES);
        gate.decide("hands", "small", true);
        gate.decide("hands", &big, true);
        assert_eq!(gate.held("hands"), 1, "bytes cap drops the older one");
    }

    #[test]
    fn only_our_hook_s_block_is_the_gate_s() {
        assert!(is_gate_block("UserPromptSubmit operation blocked by hook:\n[\"/x/bot-hq\" policy-check prompt-gate --data-dir \"/d\"]: paused\n"));
        assert!(!is_gate_block("UserPromptSubmit operation blocked by hook:\n[/home/u/my-hook.sh]: no\n"));
        assert!(!is_gate_block("All done."));
    }
}
