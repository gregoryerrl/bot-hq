//! **The prompt gate** (#216): while a session is paused, no turn of a
//! participant begins and no model call is made, whatever started the turn.
//!
//! Claude Code runs its `UserPromptSubmit` hook before EVERY turn's first model
//! call: one bot-hq dealt on stdin, and one the CLI started by itself — a
//! background command that ended (by exit or by kill), a `Monitor` source that
//! ended, a `CronCreate` job that fired (probed on CLI 2.1.347, s-1215guard). A
//! hook that exits 2 stops that turn before any request: the `result` reads
//! `UserPromptSubmit operation blocked by hook` with zero tokens, and quotes the
//! hook's stderr. The hook (`policy-check prompt-gate`) asks the running app
//! through the participant's own MCP address, and THIS type decides, per
//! participant, in memory:
//!
//! - **paused** → block, with a fresh block id the hook prints, so the pump
//!   can tell from the turn's result WHICH prompt was blocked (a dealt page, or
//!   one the runtime raised itself). What was blocked is HELD: a blocked prompt
//!   is otherwise lost to the model (probed: "No completion notice has reached
//!   me").
//! - **not paused, and the prompt is a page bot-hq dealt** → allow, and hand
//!   back what is held as the hook's `additionalContext`. The release is an
//!   OFFER: it is dropped only when the pump sees the model run that turn, and
//!   restored when the hook's turn ends blocked anyway (its answer was lost).
//! - **not paused, anything else** → allow; nothing is released (a turn a
//!   participant starts by itself while the session runs is D3's sanctioned
//!   path).
//!
//! A dealt page is recognised by its exact text, recorded by the sequencer
//! BEFORE it is written to stdin (the hook's `prompt` equals the stdin text
//! byte for byte — probed with multi-line, Unicode and block content). Claude
//! Code gives the hook no identity of ours (`prompt_id` is its own random id,
//! not the stdin `uuid` — probed), so text is the only link; a page is consumed
//! by its first match. When the hook gets no answer it prints the prompt's
//! digest instead of a block id, and the pump matches that.
//!
//! Lifecycle: held prompts belong to the participant's SLOT, not its process —
//! a replacement of the same slug keeps them (they are channel rows past its
//! cursor, or what its runtime raised) and retires everything else
//! ([`PromptGate::retire_runtime`]). Nothing here is stored: a relaunch loses
//! what is held, and the relaunch also ends the process whose prompt it was
//! (stated limit).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Most prompts held per participant; the oldest go first.
pub const HELD_MAX_ITEMS: usize = 32;
/// Most bytes held per participant; the oldest go first, and one prompt
/// larger than this is cut to it.
pub const HELD_MAX_BYTES: usize = 64 * 1024;
/// Most dealt pages remembered per participant before the hook sees them.
pub const DEALT_MAX: usize = 8;
/// Most block records kept per participant before the pump reads them.
pub const BLOCKS_MAX: usize = 64;

/// What the hook is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Let the turn start. `context` is what was held, for `additionalContext`.
    Allow { context: Option<String> },
    /// Stop it before the model call. `id` is printed by the hook and comes
    /// back in the turn's result; `dealt` says the blocked prompt was the page
    /// bot-hq dealt for that epoch (a Pause landing at the handover); `first`
    /// that it is this participant's first block since it last ran a turn
    /// (the channel is told once, not per blocked prompt).
    Block { id: u64, dealt: Option<u64>, first: bool },
}

/// What a gate-blocked turn's result says about which prompt it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateMark {
    /// The app decided: the block id it handed the hook.
    Block(u64),
    /// The hook got no answer: the digest of the prompt it blocked.
    Unconfirmed(String),
    /// Ours, but neither mark could be read.
    Unknown,
}

/// The pump's resolution of a gate-blocked turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// The app blocked the page dealt for this epoch (paused): bot-hq's own
    /// interrupt of that turn.
    Dealt(u64),
    /// The app blocked a prompt the runtime raised itself; it is held. No
    /// turn of the ring.
    Stray,
    /// The hook got no answer for the page dealt for this epoch; the page and
    /// anything offered with it are held again for the next deal.
    DealtUnconfirmed(u64),
    /// A prompt the app never saw and no page it knows: not a turn of the
    /// ring, and lost.
    Unknown,
}

#[derive(Debug, Clone)]
struct Held {
    /// A page bot-hq dealt that never reached the model, or a prompt the
    /// participant's runtime raised by itself.
    dealt: bool,
    text: String,
}

#[derive(Debug)]
struct Page {
    epoch: u64,
    text: String,
    digest: String,
}

/// A release handed to a dealt page's hook and not yet seen to reach a model.
#[derive(Debug)]
struct Offer {
    epoch: u64,
    page: String,
    digest: String,
    items: Vec<Held>,
    dropped: usize,
}

#[derive(Debug)]
struct BlockRecord {
    id: u64,
    dealt: Option<u64>,
    digest: String,
}

#[derive(Debug, Default)]
struct Slot {
    /// Dealt pages not yet seen by the hook, oldest first. A turn can be dealt
    /// in several pages (the drain), so more than one can be in flight; at
    /// most [`DEALT_MAX`] are kept.
    dealt: VecDeque<Page>,
    /// Blocks the app decided, until the pump reads their turn's result.
    blocks: VecDeque<BlockRecord>,
    offer: Option<Offer>,
    held: VecDeque<Held>,
    held_bytes: usize,
    /// Held prompts dropped to keep within the caps, since the last release.
    dropped: usize,
    /// Prompts blocked since this participant last ran a turn.
    blocked: usize,
    /// The newest epoch dealt to this participant (0: none yet). A delayed
    /// retry of an older turn expires once a newer one was dealt.
    last_dealt: u64,
    /// Has this participant's hook asked at all since its runtime started?
    asked: bool,
}

impl Slot {
    fn hold(&mut self, mut item: Held) {
        if item.text.len() > HELD_MAX_BYTES {
            let total = item.text.len();
            let mut cut = HELD_MAX_BYTES - 64;
            while !item.text.is_char_boundary(cut) {
                cut -= 1;
            }
            item.text.truncate(cut);
            item.text.push_str(&format!("\n[… cut by bot-hq: {total} bytes in all]"));
        }
        self.held_bytes += item.text.len();
        self.held.push_back(item);
        while self.held.len() > HELD_MAX_ITEMS || self.held_bytes > HELD_MAX_BYTES {
            let Some(gone) = self.held.pop_front() else { break };
            self.held_bytes -= gone.text.len();
            self.dropped += 1;
        }
    }

    /// Put an offer that never reached a model back in front of what is held.
    fn restore_offer(&mut self, with_page: bool) {
        let Some(offer) = self.offer.take() else { return };
        let mut back: VecDeque<Held> = offer.items.into();
        if with_page {
            back.push_back(Held { dealt: true, text: offer.page });
        }
        let later: Vec<Held> = self.held.drain(..).collect();
        self.held_bytes = 0;
        self.dropped += offer.dropped;
        for item in back.into_iter().chain(later) {
            self.hold(item);
        }
    }

    fn render(items: &[Held], dropped: usize) -> Option<String> {
        if items.is_empty() && dropped == 0 {
            return None;
        }
        let mut out = String::from(
            "[bot-hq] While this session was paused, your runtime received what follows and bot-hq held it \
             instead of starting a turn. It is yours to act on now, in this turn.",
        );
        if dropped > 0 {
            out.push_str(&format!(
                " ({dropped} older held item(s) were dropped to keep within {HELD_MAX_ITEMS} items / {} KiB.)",
                HELD_MAX_BYTES / 1024
            ));
        }
        for (n, item) in items.iter().enumerate() {
            let what = if item.dealt {
                "a page bot-hq delivered, which did not reach you"
            } else {
                "raised by your runtime itself"
            };
            out.push_str(&format!("\n\n--- held item {} ({what}) ---\n{}", n + 1, item.text));
        }
        Some(out)
    }
}

/// The digest the hook prints for a prompt it could not get decided, and the
/// gate compares with the pages it recorded: 16 hex digits of SHA-256.
pub fn prompt_digest(prompt: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(prompt.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Per-session prompt gate, one slot per participant slug.
#[derive(Debug, Default)]
pub struct PromptGate {
    slots: Mutex<HashMap<String, Slot>>,
    next_block: AtomicU64,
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
            s.dealt.retain(|p| p.epoch >= epoch);
            s.dealt.push_back(Page { epoch, text: text.to_string(), digest: prompt_digest(text) });
            s.last_dealt = s.last_dealt.max(epoch);
            while s.dealt.len() > DEALT_MAX {
                s.dealt.pop_front();
            }
        });
    }

    /// The hook's question: may `prompt` start `slug`'s turn now?
    pub fn decide(&self, slug: &str, prompt: &str, paused: bool) -> Decision {
        let id = self.next_block.fetch_add(1, Ordering::Relaxed) + 1;
        self.with(slug, |s| {
            s.asked = true;
            let dealt = s.dealt.iter().position(|p| p.text == prompt).and_then(|at| s.dealt.remove(at));
            if paused {
                s.blocks.push_back(BlockRecord {
                    id,
                    dealt: dealt.as_ref().map(|p| p.epoch),
                    digest: prompt_digest(prompt),
                });
                while s.blocks.len() > BLOCKS_MAX {
                    s.blocks.pop_front();
                }
                s.blocked += 1;
                s.hold(Held { dealt: dealt.is_some(), text: prompt.to_string() });
                return Decision::Block { id, dealt: dealt.map(|p| p.epoch), first: s.blocked == 1 };
            }
            s.blocked = 0;
            let Some(page) = dealt else { return Decision::Allow { context: None } };
            // An offer of an earlier page of THIS turn was taken by this turn;
            // one of an older turn never reached a model: back in the hold.
            match &s.offer {
                Some(offer) if offer.epoch >= page.epoch => s.offer = None,
                Some(_) => s.restore_offer(true),
                None => {}
            }
            let items: Vec<Held> = s.held.drain(..).collect();
            s.held_bytes = 0;
            let dropped = std::mem::take(&mut s.dropped);
            let context = Slot::render(&items, dropped);
            s.offer = Some(Offer { epoch: page.epoch, page: page.text, digest: page.digest, items, dropped });
            Decision::Allow { context }
        })
    }

    /// The pump saw the model run `slug`'s turn of `epoch`: what was offered
    /// with that turn's page reached it.
    pub fn accept(&self, slug: &str, epoch: u64) {
        self.with(slug, |s| {
            if s.offer.as_ref().is_some_and(|o| o.epoch <= epoch) {
                s.offer = None;
            }
        });
    }

    /// Which prompt did a gate-blocked turn of `slug` carry? `bound` is the
    /// epoch the pump bound that turn to, if any. Consumes what it matches.
    pub fn resolve(&self, slug: &str, bound: Option<u64>, mark: &GateMark) -> Blocked {
        self.with(slug, |s| {
            let decided = |s: &mut Slot, at: Option<usize>| {
                at.and_then(|at| s.blocks.remove(at)).map(|r| match r.dealt {
                    Some(epoch) => Blocked::Dealt(epoch),
                    None => Blocked::Stray,
                })
            };
            match mark {
                GateMark::Block(id) => {
                    let at = s.blocks.iter().position(|r| r.id == *id);
                    decided(s, at).unwrap_or(Blocked::Unknown)
                }
                GateMark::Unconfirmed(digest) => {
                    // The app may have decided it and the answer was lost.
                    let at = s.blocks.iter().position(|r| &r.digest == digest);
                    if let Some(found) = decided(s, at) {
                        return found;
                    }
                    let Some(epoch) = bound else { return Blocked::Unknown };
                    if s.offer.as_ref().is_some_and(|o| o.epoch == epoch && &o.digest == digest) {
                        s.restore_offer(true);
                        return Blocked::DealtUnconfirmed(epoch);
                    }
                    let at = s.dealt.iter().position(|p| p.epoch == epoch && &p.digest == digest);
                    match at.and_then(|at| s.dealt.remove(at)) {
                        Some(page) => {
                            s.hold(Held { dealt: true, text: page.text });
                            Blocked::DealtUnconfirmed(epoch)
                        }
                        None => Blocked::Unknown,
                    }
                }
                GateMark::Unknown => Blocked::Unknown,
            }
        })
    }

    /// The newest epoch dealt to `slug` (0: none recorded).
    pub fn last_dealt(&self, slug: &str) -> u64 {
        self.with(slug, |s| s.last_dealt)
    }

    /// Has `slug`'s hook asked since its runtime started? `false` after a
    /// turn ran means the gate is not armed for it.
    pub fn asked(&self, slug: &str) -> bool {
        self.with(slug, |s| s.asked)
    }

    /// A new runtime took `slug`'s place. Its pending pages, block records
    /// and offer were the old process's: an offer it never confirmed, and a
    /// page it never asked about, go back to the hold (they did not reach a
    /// model) — unless that process never asked at all, which means it ran
    /// unguarded and may have used them. What is held stays: it is the
    /// slot's.
    pub fn retire_runtime(&self, slug: &str) {
        self.with(slug, |s| {
            s.restore_offer(true);
            let pages: Vec<Page> = s.dealt.drain(..).collect();
            if s.asked {
                for page in pages {
                    s.hold(Held { dealt: true, text: page.text });
                }
            }
            s.blocks.clear();
            s.asked = false;
            s.blocked = 0;
        });
    }

    /// How many prompts are held for `slug` now.
    pub fn held(&self, slug: &str) -> usize {
        self.with(slug, |s| s.held.len())
    }

    /// How many prompts are held across the session.
    pub fn held_total(&self) -> usize {
        self.slots.lock().unwrap_or_else(|p| p.into_inner()).values().map(|s| s.held.len()).sum()
    }

    /// Keep only the slots of this roster.
    pub fn retain(&self, slugs: &[String]) {
        self.slots.lock().unwrap_or_else(|p| p.into_inner()).retain(|slug, _| slugs.contains(slug));
    }
}

/// The text claude-code puts in a turn's `result` when a `UserPromptSubmit`
/// hook blocked it (CLI 2.1.347): `UserPromptSubmit operation blocked by
/// hook:\n[<command>]: <stderr>`.
pub const BLOCKED_RESULT_PREFIX: &str = "UserPromptSubmit operation blocked by hook";

/// The subcommand that marks OUR hook in that text — a user's own
/// `UserPromptSubmit` hook may block a prompt too, and that is not this gate.
pub const GATE_SUBCOMMAND: &str = "policy-check prompt-gate";

/// The `TurnComplete.stop_reason` of a turn the prompt gate blocked; the mark
/// follows it after a space (`prompt_blocked block=7`,
/// `prompt_blocked prompt=<digest>`).
pub const PROMPT_BLOCKED: &str = "prompt_blocked";

/// The marks the hook prints on stderr.
pub const BLOCK_TAG: &str = "[block ";
pub const PROMPT_TAG: &str = "[prompt ";

/// Is a turn's `result` text a block by bot-hq's prompt gate?
pub fn is_gate_block(result: &str) -> bool {
    result.starts_with(BLOCKED_RESULT_PREFIX) && result.contains(GATE_SUBCOMMAND)
}

/// The mark in a gate-blocked result: read from the hook's stderr, after the
/// quoted command.
pub fn mark_of_result(result: &str) -> GateMark {
    let stderr = result.split_once("]: ").map(|(_, rest)| rest).unwrap_or("");
    let tag = |tag: &str| {
        stderr.find(tag).and_then(|at| {
            let rest = &stderr[at + tag.len()..];
            rest.find(']').map(|end| rest[..end].to_string())
        })
    };
    if let Some(id) = tag(BLOCK_TAG).and_then(|id| id.parse().ok()) {
        return GateMark::Block(id);
    }
    match tag(PROMPT_TAG) {
        Some(digest) if digest.len() == 16 && digest.bytes().all(|b| b.is_ascii_hexdigit()) => GateMark::Unconfirmed(digest),
        _ => GateMark::Unknown,
    }
}

/// The stop reason a gate-blocked result translates to.
pub fn stop_reason_of(mark: &GateMark) -> String {
    match mark {
        GateMark::Block(id) => format!("{PROMPT_BLOCKED} block={id}"),
        GateMark::Unconfirmed(digest) => format!("{PROMPT_BLOCKED} prompt={digest}"),
        GateMark::Unknown => PROMPT_BLOCKED.to_string(),
    }
}

/// The mark of a stop reason, if the turn was gate-blocked.
pub fn mark_of_stop_reason(reason: &str) -> Option<GateMark> {
    let rest = reason.strip_prefix(PROMPT_BLOCKED)?;
    let rest = rest.trim_start();
    if let Some(id) = rest.strip_prefix("block=") {
        return Some(id.parse().map(GateMark::Block).unwrap_or(GateMark::Unknown));
    }
    if let Some(digest) = rest.strip_prefix("prompt=") {
        return Some(GateMark::Unconfirmed(digest.to_string()));
    }
    rest.is_empty().then_some(GateMark::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_id(d: Decision) -> u64 {
        match d {
            Decision::Block { id, .. } => id,
            other => panic!("expected a block, got {other:?}"),
        }
    }

    #[test]
    fn a_paused_session_blocks_and_holds_and_only_a_dealt_page_releases() {
        let gate = PromptGate::default();
        // A background task's notification while paused: blocked, held.
        let id = block_id(gate.decide("hands", "<task-notification>a</task-notification>", true));
        assert_eq!(gate.held("hands"), 1);
        assert_eq!(gate.resolve("hands", None, &GateMark::Block(id)), Blocked::Stray);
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
        gate.accept("hands", 7);
        // The same text again is not the dealt page any more: consumed by its match.
        assert_eq!(gate.decide("hands", "[user · 10:00] go on", false), Decision::Allow { context: None });
    }

    #[test]
    fn a_pause_at_the_handover_blocks_the_dealt_page_and_names_its_epoch() {
        let gate = PromptGate::default();
        gate.record_dealt("eyes", 3, "page three");
        let Decision::Block { id, dealt: Some(3), first: true } = gate.decide("eyes", "page three", true) else { panic!() };
        assert_eq!(gate.resolve("eyes", Some(3), &GateMark::Block(id)), Blocked::Dealt(3));
        assert_eq!(gate.resolve("eyes", Some(3), &GateMark::Block(id)), Blocked::Unknown, "consumed");
        // Held as a page that did not reach the model, released with the next deal.
        gate.record_dealt("eyes", 4, "page four");
        let Decision::Allow { context: Some(ctx) } = gate.decide("eyes", "page four", false) else { panic!() };
        assert!(ctx.contains("page three") && ctx.contains("did not reach you"), "{ctx}");
    }

    /// EYES 6da3576e: a stray blocked while paused whose result arrives after
    /// Resume and a new deal is the stray's — it neither completes nor holds
    /// the new deal's page, and the real deal still releases what was held.
    #[test]
    fn a_blocked_stray_resolved_after_a_new_deal_leaves_that_deal_alone() {
        let gate = PromptGate::default();
        let id = block_id(gate.decide("hands", "page six", true));
        // Resume; the ring deals epoch 6 with the SAME text before the stray's
        // result is read.
        gate.record_dealt("hands", 6, "page six");
        assert_eq!(gate.resolve("hands", Some(6), &GateMark::Block(id)), Blocked::Stray);
        let Decision::Allow { context: Some(ctx) } = gate.decide("hands", "page six", false) else { panic!("the deal still pending") };
        assert_eq!(ctx.matches("held item").count(), 1, "replayed once: {ctx}");
    }

    #[test]
    fn a_dealt_page_the_app_never_decided_is_held_for_the_next_deal() {
        let gate = PromptGate::default();
        gate.record_dealt("hands", 9, "page nine");
        let mark = GateMark::Unconfirmed(prompt_digest("page nine"));
        assert_eq!(gate.resolve("hands", Some(9), &GateMark::Unconfirmed(prompt_digest("other"))), Blocked::Unknown, "another prompt");
        assert_eq!(gate.resolve("hands", Some(9), &mark), Blocked::DealtUnconfirmed(9));
        assert_eq!(gate.resolve("hands", Some(9), &mark), Blocked::Unknown, "only once");
        gate.record_dealt("hands", 10, "page ten");
        let Decision::Allow { context: Some(ctx) } = gate.decide("hands", "page ten", false) else { panic!() };
        assert!(ctx.contains("page nine"), "{ctx}");
    }

    /// EYES 47ebc755: an allow whose answer never reached the hook blocks the
    /// turn; what it offered and its page come back at the next deal, and an
    /// accepted offer is never replayed.
    #[test]
    fn a_lost_allow_keeps_what_it_offered_for_the_next_deal() {
        let gate = PromptGate::default();
        gate.decide("hands", "<task-notification>held</task-notification>", true);
        gate.record_dealt("hands", 4, "page four");
        let Decision::Allow { context: Some(first) } = gate.decide("hands", "page four", false) else { panic!() };
        assert!(first.contains("held"));
        // The hook timed out: the turn ended blocked, unconfirmed.
        assert_eq!(gate.resolve("hands", Some(4), &GateMark::Unconfirmed(prompt_digest("page four"))), Blocked::DealtUnconfirmed(4));
        assert_eq!(gate.held("hands"), 2, "the held notification and the page");
        // The retry's deal carries both; once accepted, nothing comes again.
        gate.record_dealt("hands", 5, "page five");
        let Decision::Allow { context: Some(second) } = gate.decide("hands", "page five", false) else { panic!() };
        assert!(second.contains("held") && second.contains("page four"), "{second}");
        gate.accept("hands", 5);
        gate.record_dealt("hands", 6, "page six");
        assert_eq!(gate.decide("hands", "page six", false), Decision::Allow { context: None });
    }

    #[test]
    fn an_older_offer_never_accepted_returns_but_a_same_turn_page_does_not_repeat_it() {
        let gate = PromptGate::default();
        gate.decide("hands", "x", true);
        gate.record_dealt("hands", 5, "five a");
        gate.record_dealt("hands", 5, "five b");
        assert!(matches!(gate.decide("hands", "five a", false), Decision::Allow { context: Some(_) }));
        assert_eq!(gate.decide("hands", "five b", false), Decision::Allow { context: None }, "same turn: not twice");
        gate.accept("hands", 5);
        gate.decide("hands", "y", true);
        gate.record_dealt("hands", 6, "six");
        let Decision::Allow { context: Some(ctx) } = gate.decide("hands", "six", false) else { panic!() };
        assert!(ctx.contains("\ny") && !ctx.contains("\nx"), "{ctx}");
        gate.record_dealt("hands", 8, "eight");
        let Decision::Allow { context: Some(ctx) } = gate.decide("hands", "eight", false) else { panic!() };
        assert!(ctx.contains("\ny") && ctx.contains("six"), "an offer of epoch 6 never accepted: {ctx}");
    }

    #[test]
    fn a_lost_block_answer_still_resolves_to_what_the_app_decided() {
        let gate = PromptGate::default();
        gate.record_dealt("hands", 3, "page three");
        gate.decide("hands", "page three", true);
        assert_eq!(gate.resolve("hands", Some(3), &GateMark::Unconfirmed(prompt_digest("page three"))), Blocked::Dealt(3));
    }

    #[test]
    fn a_turn_dealt_in_two_pages_recognises_both() {
        let gate = PromptGate::default();
        gate.record_dealt("hands", 5, "page one");
        gate.record_dealt("hands", 5, "page two");
        assert!(matches!(gate.decide("hands", "page one", true), Decision::Block { dealt: Some(5), first: true, .. }));
        assert!(matches!(gate.decide("hands", "page two", true), Decision::Block { dealt: Some(5), first: false, .. }));
        // A newer deal forgets the older epoch's unseen pages.
        gate.record_dealt("hands", 6, "old");
        gate.record_dealt("hands", 7, "new");
        assert!(matches!(gate.decide("hands", "old", true), Decision::Block { dealt: None, .. }));
    }

    #[test]
    fn a_replacement_keeps_the_hold_and_retires_the_rest() {
        let gate = PromptGate::default();
        gate.decide("hands", "held", true);
        gate.record_dealt("hands", 2, "never asked");
        gate.retire_runtime("hands");
        assert_eq!(gate.held("hands"), 2, "the hold and the unasked page of a runtime that asked");
        assert!(!gate.asked("hands"));
        // A runtime that never asked ran unguarded: its pages are not replayed.
        gate.record_dealt("hands", 3, "maybe used");
        gate.retire_runtime("hands");
        assert_eq!(gate.held("hands"), 2);
        gate.retain(&["eyes".to_string()]);
        assert_eq!(gate.held_total(), 0);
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
        gate.accept("hands", 1);
        // One prompt over the byte cap is cut to it, never kept whole.
        let big = format!("{}tail", "ü".repeat(HELD_MAX_BYTES));
        gate.decide("hands", "small", true);
        gate.decide("hands", &big, true);
        gate.record_dealt("hands", 2, "q");
        let Decision::Allow { context: Some(ctx) } = gate.decide("hands", "q", false) else { panic!() };
        assert!(ctx.len() < HELD_MAX_BYTES + 1024, "{}", ctx.len());
        assert!(ctx.contains("cut by bot-hq") && !ctx.contains("tail"));
    }

    #[test]
    fn only_our_hook_s_block_is_the_gate_s_and_its_mark_is_read() {
        let ours = |stderr: &str| format!("UserPromptSubmit operation blocked by hook:\n[\"/x/bot-hq\" policy-check prompt-gate --data-dir \"/d\"]: {stderr}\n");
        assert!(is_gate_block(&ours("x")));
        assert!(!is_gate_block("UserPromptSubmit operation blocked by hook:\n[/home/u/my-hook.sh]: no\n"));
        assert!(!is_gate_block("All done."));
        assert_eq!(mark_of_result(&ours("bot-hq prompt-gate [block 42]: paused")), GateMark::Block(42));
        let digest = prompt_digest("p");
        assert_eq!(mark_of_result(&ours(&format!("bot-hq prompt-gate: no answer [prompt {digest}] (timed out)"))), GateMark::Unconfirmed(digest.clone()));
        assert_eq!(mark_of_result(&ours("something else")), GateMark::Unknown);
        for mark in [GateMark::Block(9), GateMark::Unconfirmed(digest), GateMark::Unknown] {
            assert_eq!(mark_of_stop_reason(&stop_reason_of(&mark)), Some(mark));
        }
        assert_eq!(mark_of_stop_reason("end_turn"), None);
        assert_eq!(mark_of_stop_reason("prompt_blockedX"), None);
    }
}
