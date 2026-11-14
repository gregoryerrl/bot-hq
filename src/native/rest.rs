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
//! happens to the run's session, as far as bot-hq knows of it, moves the
//! generation before its effect: a turn-end question of the run's own
//! session when it comes in (whatever it says), a start, a wake, the opening
//! of a view, a stop. A question's word is kept only if the generation is
//! still the one the question came in under ([`Rests::publish`]), so an
//! exchange that was held open across something newer says nothing.
//! Whoever acts on the word takes it away first ([`Rests::consume`]), and
//! asks once more right before the act ([`Rests::still`]).
//!
//! In memory only: after a restart of the app nothing is known of any
//! session's rest until its next turn end. One small entry per run that was
//! heard of, for as long as the app runs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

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

/// A turn-end question's place among what happened to its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    run: i64,
    generation: u64,
}

/// What stands for a run now: its generation, and the last word that was
/// kept under it. No word: nothing was said since the last thing that
/// happened to the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Standing {
    pub generation: u64,
    pub word: Option<Word>,
}

impl Standing {
    /// For whoever compares one look with the next: differs whenever the
    /// generation or the word does.
    pub fn mark(&self) -> String {
        format!("{}:{}", self.generation, self.word.map_or("-", Word::as_str))
    }
}

/// The words of all runs. Clones share them.
#[derive(Debug, Clone, Default)]
pub struct Rests {
    runs: Arc<Mutex<HashMap<i64, Standing>>>,
}

impl Rests {
    fn with<T>(&self, run: i64, change: impl FnOnce(&mut Standing) -> T) -> T {
        let mut runs = self.runs.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        change(runs.entry(run).or_default())
    }

    /// A turn-end question of the run's own session has come in. Whatever
    /// was said of the run before is gone, whatever this question says: the
    /// session has done something since.
    pub fn arrived(&self, run: i64) -> Token {
        self.with(run, |standing| {
            standing.generation += 1;
            standing.word = None;
            Token { run, generation: standing.generation }
        })
    }

    /// The question's exchange is over: its answer was written, and nothing
    /// was handed to the session with it. Its word is kept only if nothing
    /// has happened to the run since the question came in. Says whether it
    /// was kept.
    pub fn publish(&self, token: Token, word: Word) -> bool {
        self.with(token.run, |standing| {
            let stands = standing.generation == token.generation;
            if stands {
                standing.word = Some(word);
            }
            stands
        })
    }

    /// Something happens to the run's session now, by bot-hq's own doing or
    /// to its knowledge: said BEFORE the effect. What was said before no
    /// longer holds, and no exchange that began before this can say it
    /// again.
    pub fn moved(&self, run: i64) {
        self.with(run, |standing| {
            standing.generation += 1;
            standing.word = None;
        });
    }

    /// What stands for the run.
    pub fn standing(&self, run: i64) -> Standing {
        self.with(run, |standing| *standing)
    }

    /// Take the word "at rest" away, to act on it once: only if `seen` is
    /// still the run's generation and its word is still that. Gives the
    /// generation after the taking, for [`Self::still`]. A second taker
    /// finds nothing.
    pub fn consume(&self, run: i64, seen: u64) -> Option<u64> {
        self.with(run, |standing| {
            if standing.generation != seen || standing.word != Some(Word::AtRest) {
                return None;
            }
            standing.generation += 1;
            standing.word = None;
            Some(standing.generation)
        })
    }

    /// Whether nothing has happened to the run since `generation` was read:
    /// asked right before acting on a word that was consumed.
    pub fn still(&self, run: i64, generation: u64) -> bool {
        self.with(run, |standing| standing.generation == generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let first = rests.arrived(7);
        assert_eq!(rests.standing(7).word, None, "a question that has only come in says nothing yet");
        assert!(rests.publish(first, Word::AtRest));
        assert_eq!(rests.standing(7).word, Some(Word::AtRest));

        // A newer question takes the earlier word away as it comes in, whatever it will say.
        let second = rests.arrived(7);
        assert_eq!(rests.standing(7).word, None);
        // The earlier exchange, ending late, says nothing any more.
        assert!(!rests.publish(first, Word::AtRest));
        assert_eq!(rests.standing(7).word, None);
        assert!(rests.publish(second, Word::OwnWork));
        assert_eq!(rests.standing(7).word, Some(Word::OwnWork));
        // Another run's word is its own.
        assert_eq!(rests.standing(8), Standing::default());
    }

    #[test]
    fn what_happens_to_a_session_takes_its_word_away_for_good() {
        let rests = Rests::default();
        let held = rests.arrived(7);
        // A wake, a view: said before the effect, while the question's exchange is still open.
        rests.moved(7);
        assert!(!rests.publish(held, Word::AtRest), "an exchange that began before it said the session is at rest after it");
        assert_eq!(rests.standing(7).word, None);

        let later = rests.arrived(7);
        assert!(rests.publish(later, Word::AtRest));
        rests.moved(7);
        assert_eq!(rests.standing(7).word, None);
        assert!(!rests.publish(later, Word::AtRest));
    }

    #[test]
    fn the_word_is_taken_once_and_asked_again_before_the_act() {
        let rests = Rests::default();
        let token = rests.arrived(7);
        rests.publish(token, Word::AtRest);
        let seen = rests.standing(7).generation;
        // Not with a generation that is no longer the run's.
        assert_eq!(rests.consume(7, seen + 1), None);
        assert_eq!(rests.consume(7, seen.wrapping_sub(1)), None);
        let taken = rests.consume(7, seen).expect("the word stood");
        assert_eq!(rests.standing(7).word, None);
        assert_eq!(rests.consume(7, seen), None, "taken twice");
        assert_eq!(rests.consume(7, taken), None, "nothing stands after the taking");
        assert!(rests.still(7, taken));
        // A question that comes in between the taking and the act: no longer.
        rests.arrived(7);
        assert!(!rests.still(7, taken));

        // Only "at rest" can be taken.
        for word in [Word::OwnWork, Word::NotKnown] {
            let token = rests.arrived(9);
            rests.publish(token, word);
            assert_eq!(rests.consume(9, rests.standing(9).generation), None, "{word:?}");
            assert_eq!(rests.standing(9).word, Some(word), "a refused taking changed what stands");
        }
    }

    #[test]
    fn a_mark_differs_whenever_the_generation_or_the_word_does() {
        let rests = Rests::default();
        let mut marks = vec![rests.standing(7).mark()];
        let token = rests.arrived(7);
        marks.push(rests.standing(7).mark());
        rests.publish(token, Word::AtRest);
        marks.push(rests.standing(7).mark());
        rests.moved(7);
        marks.push(rests.standing(7).mark());
        let unique: std::collections::HashSet<&String> = marks.iter().collect();
        assert_eq!(unique.len(), marks.len(), "{marks:?}");
    }
}
