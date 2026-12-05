//! What bot-hq last heard of whether a run's session is at rest, and
//! whether that still holds.
//!
//! A session that has ended its turn and is alive takes a message only at
//! its next turn end, and a session that is done has none coming. So a
//! waiting message is delivered to a session **at rest** by stopping it and
//! waking it with the message ([`crate::native::runner`]). Stopping a
//! session is only ever done on a word that is still the last thing known
//! of it, and this module keeps that word.
//!
//! **The word** is what Claude Code named to the run's turn-end hook: how
//! much background work is in flight in the session and how many schedules
//! will wake it later ([`crate::native::hook::TurnEnd`]). It is Claude
//! Code's word to one hook at one moment. It is no promise about the turn:
//! other hooks run beside bot-hq's, and one of them can keep the turn going.
//!
//! **Whether it still holds** is a generation of the run. Everything that
//! is known to happen to the run's session moves the generation:
//!
//! - **A turn-end question that names the run, as it comes in**
//!   ([`Rests::asking`]): before anything is waited for, and before it is
//!   known whose question it is. Its place is the order it came in. A
//!   question that turns out not to be the run's own says nothing, and has
//!   taken the earlier word away all the same: that errs to the side of
//!   leaving a session alone.
//! - **Whatever bot-hq does to the session** ([`Rests::moved`]), before the
//!   effect: a start, a wake, the opening of a view, a stop, a removal.
//! - **A question's word, when it is kept** ([`Rests::publish`]): only if
//!   the generation is still the one the question came in under, so an
//!   exchange that something newer overtook says nothing.
//! - **Activity that a look at Claude Code's list shows**
//!   ([`Rests::observed`]): a session that is seen working or waiting after
//!   it was said to be at rest may have been given something bot-hq does
//!   not know of, and that turn need not end with a turn-end question (an
//!   interruption, an error). A look is older than whatever happened while
//!   the list was being read, so it carries the generation it began under,
//!   and changes nothing when that has moved.
//!
//! - **A turn that an API error ended, read in the session's own record**
//!   ([`Rests::turn_failed`]): Claude Code runs no turn-end hook for such a
//!   turn and names no work of the session's own for it, so a word kept
//!   before that turn says nothing of the session any more. It is taken
//!   away, and so is a claim on it that has not acted yet, when the word
//!   was kept before the error was written. Not fenced by a look's
//!   generation as activity in the list is: the row is in the record
//!   whenever the look began, and a claim moves the generation itself. Only
//!   a turn end heard after the error says "at rest" again.
//!
//! Whoever acts on the word takes it away first ([`Rests::consume`]), and
//! asks once more at the moment of the act, in the same step that moves
//! the run on ([`Rests::advance_if`]). Activity that a look shows between
//! the two takes that claim away too.
//!
//! **What this costs, on purpose:** nothing tells a session that is still
//! ending its turn (other hooks, the turn's last moments) from one that
//! was set going again, so a look that falls between bot-hq's answer and
//! the session's coming to rest takes the word away. The message then
//! waits as it did before, the planner says why, and Deliver now sends it.
//! (Claude Code's list carries no count of turns and no time of a
//! session's last activity; read 2026-11-14 in the rows of 2.1.325.)
//!
//! **What this does not see:** a turn that begins and ends between two
//! looks without a turn-end question, and a turn that begins in the
//! instant before a stop.
//!
//! In memory only: after a restart of the app nothing is known of any
//! session's rest until its next turn end. One small entry per run that was
//! heard of, for as long as the app runs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};

/// What a turn's end said of what is still to come for the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Word {
    /// Nothing in flight and nothing scheduled: both lists were given, and
    /// both were empty.
    AtRest,
    /// Work of the session's own is in flight, or a schedule will wake it:
    /// a turn end will come by itself.
    OwnWork,
    /// The hook was not told, or not in a way that could be read.
    NotKnown,
}

impl Word {
    /// From the two counts of a turn-end question.
    pub fn of(in_flight: Option<u32>, scheduled: Option<u32>) -> Self {
        match (in_flight, scheduled) {
            (Some(0), Some(0)) => Self::AtRest,
            (Some(n), _) | (_, Some(n)) if n > 0 => Self::OwnWork,
            _ => Self::NotKnown,
        }
    }

    /// A word for records and comparisons.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AtRest => "at_rest",
            Self::OwnWork => "own_work",
            Self::NotKnown => "not_known",
        }
    }
}

/// What a look at Claude Code's list showed of a session, as far as its
/// rest is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// Alive, and neither working nor waiting for an answer.
    Idle,
    /// Working, or waiting for an answer.
    Active,
}

/// A turn-end question's place among what happened to its run: the order
/// it came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    run: i64,
    generation: u64,
}

/// What stands for a run now: its generation, and the last word that was
/// kept and not taken away since.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Standing {
    pub generation: u64,
    pub word: Option<Word>,
    /// The generation the word was kept at: with the word, what a look
    /// compares with the look before it.
    said: u64,
}

impl Standing {
    /// For whoever compares one look with the next: the word, and which
    /// keeping of it this is. It changes when a word comes, goes, or is
    /// said anew, and not with anything else.
    pub fn mark(&self) -> String {
        match self.word {
            Some(word) => format!("{}@{}", word.as_str(), self.said),
            None => "-".into(),
        }
    }
}

#[derive(Debug, Default)]
struct State {
    generation: u64,
    word: Option<Word>,
    said: u64,
    /// The word "at rest" was taken to be acted on, and the act is still to
    /// come ([`Rests::consume`], [`Rests::advance_if`]).
    taken: bool,
    /// When the word that stands, or that was taken and not acted on yet,
    /// was kept: bot-hq's clock at [`Rests::publish`].
    said_at: Option<DateTime<Utc>>,
    /// The prompt of the last turn end whose word was kept, when that word
    /// was "at rest" and the hook named its prompt: history, not what
    /// stands. Nothing but a later kept word changes it ([`Rests::rested`]).
    rested: Option<String>,
}

impl State {
    fn move_on(&mut self) {
        self.generation += 1;
        self.word = None;
        self.taken = false;
        self.said_at = None;
    }
}

/// The words of all runs. Clones share them.
#[derive(Debug, Clone, Default)]
pub struct Rests {
    runs: Arc<Mutex<HashMap<i64, State>>>,
}

impl Rests {
    fn with<T>(&self, run: i64, change: impl FnOnce(&mut State) -> T) -> T {
        let mut runs = self.runs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        change(runs.entry(run).or_default())
    }

    /// A turn-end question that names the run has come in: said at once,
    /// before anything is waited for and before it is known whose question
    /// it is. Whatever was said of the run before is gone. The place it
    /// gives is the order the question came in: nothing that is found out
    /// about the question later moves it past what happened meanwhile.
    pub fn asking(&self, run: i64) -> Token {
        self.with(run, |state| {
            state.move_on();
            Token { run, generation: state.generation }
        })
    }

    /// The question's exchange is over: it was the run's own, its answer
    /// was written, and nothing was handed to the session with it. Its word
    /// is kept only if nothing has happened to the run since the question
    /// came in. Says whether it was kept.
    pub fn publish(&self, token: Token, word: Word) -> bool {
        self.publish_for(token, word, None)
    }

    /// [`Self::publish`], for the turn that answers `prompt` (the hook's
    /// `prompt_id`): a word "at rest" kept with its prompt is remembered as
    /// that turn's ([`Self::rested`]), whatever happens to the run after it.
    pub fn publish_for(&self, token: Token, word: Word, prompt: Option<&str>) -> bool {
        self.with(token.run, |state| {
            if state.generation != token.generation {
                return false;
            }
            // Kept under a generation of its own: a look that began before
            // this is older than the word, and changes nothing of it.
            state.move_on();
            (state.word, state.said, state.said_at) = (Some(word), state.generation, Some(Utc::now()));
            state.rested = prompt.filter(|_| word == Word::AtRest).map(str::to_string);
            true
        })
    }

    /// The prompt of the run's last turn end whose word was kept, when that
    /// word was "at rest" (#189): what was known of the session's rest at
    /// THAT turn's end, which is no word of what stands now. Whoever acts on
    /// it binds it to a turn of the session's record by that prompt. In
    /// memory, like everything here: gone at a restart of the app.
    pub fn rested(&self, run: i64) -> Option<String> {
        self.with(run, |state| state.rested.clone())
    }

    /// Move the run on now, only if nothing has happened to it since
    /// `generation` was read: the last asking before an act that no word
    /// stands for, and the act's own moving on, in one step.
    pub fn move_if(&self, run: i64, generation: u64) -> bool {
        self.with(run, |state| {
            let stands = state.generation == generation;
            if stands {
                state.move_on();
            }
            stands
        })
    }

    /// Something happens to the run's session now, by bot-hq's own doing:
    /// said BEFORE the effect. What was said before no longer holds, and no
    /// exchange that began before this can say it again.
    pub fn moved(&self, run: i64) {
        self.with(run, State::move_on);
    }

    /// The run's generation: read before Claude Code's list is, by whoever
    /// will say what the list showed ([`Self::observed`]).
    pub fn generation(&self, run: i64) -> u64 {
        self.with(run, |state| state.generation)
    }

    /// What stands for the run.
    pub fn standing(&self, run: i64) -> Standing {
        self.with(run, |state| Standing { generation: state.generation, word: state.word, said: state.said })
    }

    /// A look at Claude Code's list, begun when the run's generation was
    /// `began`, showed this of the run's session. A look that is older than
    /// something that happened meanwhile changes nothing.
    ///
    /// Seen working or waiting while a word stands, or while the word "at
    /// rest" is taken and its act is still to come: the session may have
    /// been given something since, and the word, or that claim on it, is
    /// gone. Whether it is the same turn ending still is not something the
    /// list tells, so it is not guessed at. Seen idle changes nothing, and
    /// with nothing standing a look changes nothing.
    pub fn observed(&self, run: i64, began: u64, seen: Seen) {
        self.with(run, |state| {
            if state.generation == began && seen == Seen::Active && (state.word.is_some() || state.taken) {
                state.move_on();
            }
        });
    }

    /// Take the word "at rest" away, to act on it once: only if `seen` is
    /// still the run's generation and its word is still that. Gives the
    /// generation after the taking, for [`Self::advance_if`]. A second
    /// taker finds nothing. Until the act, whatever would have taken the
    /// word away takes this claim on it away: something done to the
    /// session, a question that comes in, activity that a look shows.
    pub fn consume(&self, run: i64, seen: u64) -> Option<u64> {
        self.with(run, |state| {
            if state.generation != seen || state.word != Some(Word::AtRest) {
                return None;
            }
            // The claim is on that word: it keeps the word's time.
            let said_at = state.said_at;
            state.move_on();
            (state.taken, state.said_at) = (true, said_at);
            Some(state.generation)
        })
    }

    /// The session's own record shows that an API error ended its last turn,
    /// at `failed_at` (Claude Code's time on that row). A word that was kept
    /// before then, and a claim on such a word that has not acted yet, are
    /// taken away: that turn came after the word, with no turn-end question,
    /// and nothing says what work of its own it left. A word kept after the
    /// error is a newer turn's, and stands. Says whether anything was taken.
    ///
    /// Whenever it is said, by whichever look: the row is in the record, and
    /// a claim has moved the generation by itself, so the generation a look
    /// began under tells nothing here (EYES-2 6f5d2f46).
    pub fn turn_failed(&self, run: i64, failed_at: DateTime<Utc>) -> bool {
        self.with(run, |state| {
            let older = (state.word.is_some() || state.taken) && state.said_at.is_none_or(|said| said <= failed_at);
            if older {
                state.move_on();
            }
            older
        })
    }

    /// The last asking before an act on a word that was consumed, and the
    /// act's own moving on of the run, in one step: true only if nothing
    /// has happened to the run since `generation` was read. Nothing may be
    /// waited for between this and the act.
    pub fn advance_if(&self, run: i64, generation: u64) -> bool {
        self.with(run, |state| {
            let stands = state.taken && state.generation == generation;
            if stands {
                state.move_on();
            }
            stands
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A word kept for `run` by a question that came in just now.
    fn said(rests: &Rests, run: i64, word: Word) -> Standing {
        let place = rests.asking(run);
        assert!(rests.publish(place, word));
        rests.standing(run)
    }

    #[test]
    fn a_word_is_at_rest_only_when_both_lists_were_given_and_empty() {
        assert_eq!(Word::of(Some(0), Some(0)), Word::AtRest);
        // Something of its own is known to be coming, whatever the other list says.
        for (in_flight, scheduled) in [(Some(1), Some(0)), (Some(0), Some(2)), (Some(3), None), (None, Some(1))] {
            assert_eq!(Word::of(in_flight, scheduled), Word::OwnWork, "{in_flight:?} {scheduled:?}");
        }
        // A list that was not given leaves it open, an empty one beside it too.
        for (in_flight, scheduled) in [(None, None), (Some(0), None), (None, Some(0))] {
            assert_eq!(Word::of(in_flight, scheduled), Word::NotKnown, "{in_flight:?} {scheduled:?}");
        }
    }

    #[test]
    fn a_word_stands_only_for_the_question_it_came_with() {
        let rests = Rests::default();
        assert_eq!(rests.standing(7), Standing::default());
        let first = rests.asking(7);
        assert_eq!(rests.standing(7).word, None, "a question that has only come in says nothing yet");
        assert!(rests.publish(first, Word::AtRest));
        assert_eq!(rests.standing(7).word, Some(Word::AtRest));

        // A newer question takes the earlier word away as it comes in, whatever it will say, or whoever asked it.
        let second = rests.asking(7);
        assert_eq!(rests.standing(7).word, None);
        // The earlier exchange, ending late, says nothing any more.
        assert!(!rests.publish(first, Word::AtRest));
        assert_eq!(rests.standing(7).word, None);
        assert!(rests.publish(second, Word::OwnWork));
        assert_eq!(rests.standing(7).word, Some(Word::OwnWork));
        // A word is kept once.
        assert!(!rests.publish(second, Word::AtRest));
        assert_eq!(rests.standing(7).word, Some(Word::OwnWork));
        // Another run's word is its own.
        assert_eq!(rests.standing(8), Standing::default());
    }

    /// EYES-2 4a2325d7: a question's place is the order it came in, and it
    /// is taken before anything is found out about the question. What
    /// happens while that is found out is after it.
    #[test]
    fn what_happens_after_a_question_came_in_is_after_it_however_late_it_is_heard_through() {
        // A wake, a view: said before the effect, while the question is still being looked at.
        let rests = Rests::default();
        let held = rests.asking(7);
        rests.moved(7);
        assert!(!rests.publish(held, Word::AtRest), "an exchange that began before it said the session is at rest after it");
        assert_eq!(rests.standing(7).word, None);

        // A newer question that is heard through first: the older one says nothing, and takes nothing away.
        let (older, newer) = (rests.asking(7), rests.asking(7));
        assert!(rests.publish(newer, Word::OwnWork));
        assert!(!rests.publish(older, Word::AtRest));
        assert_eq!(rests.standing(7).word, Some(Word::OwnWork));

        // Whatever is done to the session afterwards takes the word away for good.
        let later = rests.asking(7);
        assert!(rests.publish(later, Word::AtRest));
        rests.moved(7);
        assert_eq!(rests.standing(7).word, None);
        assert!(!rests.publish(later, Word::AtRest));
    }

    #[test]
    fn the_word_is_taken_once_and_asked_about_again_in_the_step_that_acts() {
        let rests = Rests::default();
        let seen = said(&rests, 7, Word::AtRest).generation;
        // Not with a generation that is no longer the run's.
        assert_eq!(rests.consume(7, seen + 1), None);
        assert_eq!(rests.consume(7, seen - 1), None);
        let taken = rests.consume(7, seen).expect("the word stood");
        assert_eq!(rests.standing(7).word, None);
        assert_eq!(rests.consume(7, seen), None, "taken twice");
        assert_eq!(rests.consume(7, taken), None, "nothing stands after the taking");
        // The act: asked about and moved on in one step, once.
        assert!(rests.advance_if(7, taken));
        assert!(!rests.advance_if(7, taken), "the same asking served two acts");

        // A question that comes in between the taking and the act: the act is not made.
        let taken = rests.consume(7, said(&rests, 7, Word::AtRest).generation).unwrap();
        rests.asking(7);
        assert!(!rests.advance_if(7, taken));

        // Only "at rest" can be taken.
        for word in [Word::OwnWork, Word::NotKnown] {
            let stands = said(&rests, 9, word);
            assert_eq!(rests.consume(9, stands.generation), None, "{word:?}");
            assert_eq!(rests.standing(9), stands, "a refused taking changed what stands");
        }
    }

    /// EYES-2 23273209, 99d4b9ad: a session that is seen working or waiting
    /// after it was said to be at rest may have been given something bot-hq
    /// does not know of. Its word is gone, at once and however soon after
    /// the word it is seen (nothing tells a turn's last moments from a turn
    /// that was set going again), and coming back to idle does not bring it
    /// back.
    #[test]
    fn activity_that_a_look_shows_takes_the_word_away() {
        let rests = Rests::default();
        // Seen idle first, or seen at work straight after the word: the same.
        for seen_idle_first in [true, false] {
            let stands = said(&rests, 7, Word::AtRest);
            if seen_idle_first {
                rests.observed(7, stands.generation, Seen::Idle);
                assert_eq!(rests.standing(7), stands, "seeing a session idle changed what stands");
            }
            rests.observed(7, stands.generation, Seen::Active);
            assert_eq!(rests.standing(7).word, None, "seen idle first: {seen_idle_first}");
            let after = rests.standing(7).generation;
            assert!(after > stands.generation, "the run was not moved on: an older exchange could say the word again");
            rests.observed(7, after, Seen::Idle);
            assert_eq!(rests.standing(7).word, None, "coming back to idle brought the word back");
        }

        // Any word goes that way, not only "at rest".
        let stands = said(&rests, 8, Word::OwnWork);
        rests.observed(8, stands.generation, Seen::Idle);
        rests.observed(8, stands.generation, Seen::Active);
        assert_eq!(rests.standing(8).word, None);
        // With no word, a look changes nothing: a session at work is not moved on at every look.
        let before = rests.standing(8);
        rests.observed(8, before.generation, Seen::Active);
        rests.observed(8, before.generation, Seen::Idle);
        assert_eq!(rests.standing(8), before);
    }

    /// A look is as old as its beginning: one that began before a question
    /// came in, or before its word was kept, changes nothing of that word.
    #[test]
    fn a_look_that_is_older_than_the_word_changes_nothing_of_it() {
        let rests = Rests::default();
        let earlier = said(&rests, 7, Word::AtRest);
        rests.observed(7, earlier.generation, Seen::Idle);
        // The list is being read (it showed the session at work, in its turn); meanwhile that turn ends, and its word is kept.
        let began = rests.generation(7);
        let stands = said(&rests, 7, Word::AtRest);
        rests.observed(7, began, Seen::Active);
        assert_eq!(rests.standing(7), stands, "a look that began before the word took it away");
        // The same for a look that began while the question was being answered.
        let place = rests.asking(7);
        let began = rests.generation(7);
        assert!(rests.publish(place, Word::AtRest));
        let stands = rests.standing(7);
        rests.observed(7, began, Seen::Active);
        assert_eq!(rests.standing(7), stands);
        // And a look during the answering does not keep the word from being kept: there is none yet to take away.
        let place = rests.asking(7);
        rests.observed(7, rests.generation(7), Seen::Active);
        assert!(rests.publish(place, Word::AtRest), "a session seen at work in its own turn-end hook lost its word");
    }

    /// EYES-2 99d4b9ad: the word that was taken to be acted on is no
    /// ordinary "no word". Activity that a look shows between the taking
    /// and the act takes the claim away, and the act is not made.
    #[test]
    fn activity_seen_between_the_taking_and_the_act_takes_the_claim_away() {
        let rests = Rests::default();
        let taken = rests.consume(7, said(&rests, 7, Word::AtRest).generation).unwrap();
        // A look that is older than the taking changes nothing of it.
        rests.observed(7, taken - 1, Seen::Active);
        // Seen idle changes nothing either.
        rests.observed(7, taken, Seen::Idle);
        assert_eq!(rests.generation(7), taken);
        // Seen at work, by a look that began after the taking: the claim is gone.
        rests.observed(7, taken, Seen::Active);
        assert!(!rests.advance_if(7, taken), "a stop was let through after newer activity was seen");
        assert_eq!(rests.standing(7).word, None);

        // Without that, the act is made once; and what is asked about is a taking, not any generation.
        let taken = rests.consume(7, said(&rests, 7, Word::AtRest).generation).unwrap();
        assert!(rests.advance_if(7, taken));
        let now = rests.generation(7);
        assert!(!rests.advance_if(7, now), "a generation that nothing was taken at let an act through");
        // A claim that was never acted on is gone with whatever moves the run on next.
        let taken = rests.consume(7, said(&rests, 7, Word::AtRest).generation).unwrap();
        rests.moved(7);
        assert!(!rests.advance_if(7, taken));
        rests.observed(7, rests.generation(7), Seen::Active);
        assert_eq!(rests.generation(7), taken + 1, "a claim that was gone still let a look move the run on");
    }

    #[test]
    fn a_mark_changes_when_a_word_comes_goes_or_is_said_anew_and_with_nothing_else() {
        let rests = Rests::default();
        let none = rests.standing(7).mark();
        let first = said(&rests, 7, Word::AtRest);
        assert_ne!(first.mark(), none);
        // The same word, kept anew by a later turn end: another mark.
        let second = said(&rests, 7, Word::AtRest);
        assert_ne!(second.mark(), first.mark());
        assert_ne!(said(&rests, 7, Word::OwnWork).mark(), said(&rests, 7, Word::NotKnown).mark());
        // Gone: the mark of no word, whatever moved the run on, and however often.
        rests.moved(7);
        assert_eq!(rests.standing(7).mark(), none);
        rests.asking(7);
        rests.moved(7);
        assert_eq!(rests.standing(7).mark(), none);
        // What a look shows of a session with no word changes no mark.
        rests.observed(7, rests.generation(7), Seen::Active);
        assert_eq!(rests.standing(7).mark(), none);
    }
    /// EYES-2 6f5d2f46: a turn that an API error ended takes away the word
    /// kept before it, and a claim on that word that has not acted yet,
    /// whenever it is read and whatever generation the reading began under;
    /// and nothing but a turn end heard after the error says "at rest"
    /// again.
    #[test]
    fn a_failed_turn_takes_the_older_word_and_any_claim_on_it_away() {
        let later = || Utc::now() + chrono::Duration::seconds(1);
        // The word stands; the error is written after it.
        let rests = Rests::default();
        let standing = said(&rests, 7, Word::AtRest);
        assert!(rests.turn_failed(7, later()));
        assert_eq!(rests.standing(7).word, None);
        assert_eq!(rests.consume(7, standing.generation), None);
        assert_eq!(rests.consume(7, rests.standing(7).generation), None);
        // Said again: nothing more to take.
        assert!(!rests.turn_failed(7, later()));
        // Any other word of before it goes the same way.
        for word in [Word::OwnWork, Word::NotKnown] {
            said(&rests, 7, word);
            assert!(rests.turn_failed(7, later()));
            assert_eq!(rests.standing(7).word, None);
        }

        // A pump has taken the word and has not acted yet (it moved the generation by that): the
        // claim is gone, and its last asking fails.
        let rests = Rests::default();
        let standing = said(&rests, 7, Word::AtRest);
        let taken = rests.consume(7, standing.generation).expect("the word was there to take");
        assert!(rests.turn_failed(7, later()));
        assert!(!rests.advance_if(7, taken), "a session whose last turn failed was stopped on a word from before it");

        // A turn end heard AFTER the error is a newer turn's: its word stands, and can be acted on.
        let rests = Rests::default();
        let failed_at = Utc::now() - chrono::Duration::seconds(5);
        let standing = said(&rests, 7, Word::AtRest);
        assert!(!rests.turn_failed(7, failed_at));
        assert_eq!(rests.standing(7).word, Some(Word::AtRest));
        let taken = rests.consume(7, standing.generation).unwrap();
        assert!(!rests.turn_failed(7, failed_at));
        assert!(rests.advance_if(7, taken));
        // With nothing standing nothing is moved: a question that is being heard is not disturbed.
        let rests = Rests::default();
        let held = rests.asking(7);
        assert!(!rests.turn_failed(7, later()));
        assert!(rests.publish(held, Word::AtRest));
    }
}
