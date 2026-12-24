//! Follows the call stack from stop to stop.
//!
//! Reading the variables of a frame in which the debugger has never stopped
//! makes the extension keep memory that is freed too early, and crashes the
//! server a few calls later. So this has to know for sure where it stopped. A
//! routine that is [armed](Track::arm) stops at the start of every call. As
//! long as it is, a frame that was seen can't be replaced by another call
//! without anyone noticing.

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Level {
    routine: u32,
    line: usize,
    /// The debugger has stopped in it.
    is_seen: bool,
    /// It stops at its next statement.
    steps: bool,
}

#[derive(Debug, Default)]
pub struct Track {
    /// Outermost first.
    levels: Vec<Level>,
    /// Those with a breakpoint at their first statement, and whether they have
    /// had it since before any call that is running.
    armed: BTreeMap<u32, bool>,
}

impl Track {
    /// The first statement of the routine has a breakpoint from now on.
    pub fn arm(&mut self, routine: u32) {
        let is_running = self.levels.iter().any(|level| level.routine == routine);
        self.armed.entry(routine).or_insert(!is_running);
    }

    pub fn disarm(&mut self, routine: u32) {
        self.armed.remove(&routine);
    }

    /// The routines whose frames can only be read later if they are armed.
    pub fn callers(&self) -> Vec<u32> {
        let callers = self.levels.iter().rev().skip(1);
        callers
            .filter(|level| level.is_seen)
            .map(|level| level.routine)
            .collect()
    }

    /// It stopped in this routine for a moment, and nobody looked where.
    pub fn passed(&mut self, routine: u32) {
        for level in &mut self.levels {
            level.steps &= level.routine != routine;
        }
    }

    /// The innermost frame was told to go on, to its next statement or not.
    pub fn moves(&mut self, steps: bool) {
        if let Some(top) = self.levels.last_mut() {
            top.steps = steps;
        }
    }

    /// Takes the routines and lines of a new stop, innermost first.
    pub fn stopped(&mut self, frames: impl DoubleEndedIterator<Item = (u32, usize)>) {
        let before = std::mem::take(&mut self.levels);
        for (ix, (routine, line)) in frames.rev().enumerate() {
            let old = before.get(ix).filter(|old| old.routine == routine);
            self.levels.push(Level {
                routine,
                line,
                is_seen: match self.armed.get(&routine) {
                    Some(was_first) => *was_first || old.is_some_and(|old| old.is_seen),
                    None => false,
                },
                steps: old.is_some_and(|old| old.steps && old.line == line),
            });
        }
        if let Some(top) = self.levels.last_mut() {
            top.is_seen = true;
        }
    }

    pub fn depth(&self) -> usize {
        self.levels.len()
    }

    /// The innermost routine.
    pub fn top(&self) -> Option<u32> {
        self.levels.last().map(|top| top.routine)
    }

    /// Whether the variables of a frame can be read, 0 for the innermost.
    pub fn is_seen(&self, frame: usize) -> bool {
        let level = self.levels.iter().rev().nth(frame);
        level.is_some_and(|level| level.is_seen)
    }

    /// Whether the caller of the innermost frame stops once that is done.
    pub fn caller_steps(&self) -> bool {
        let caller = self.levels.iter().rev().nth(1);
        caller.is_some_and(|caller| caller.steps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: u32 = 1;
    const INNER: u32 = 2;

    #[test]
    fn a_frame_without_a_stop_is_never_read() {
        let mut track = Track::default();
        track.stopped([(INNER, 3), (MAIN, 5)].into_iter());
        assert!(track.is_seen(0));
        assert!(!track.is_seen(1) && !track.is_seen(2));
        assert!(!track.caller_steps());
        // The call that is running started without the breakpoint.
        track.arm(MAIN);
        track.stopped([(INNER, 4), (MAIN, 5)].into_iter());
        assert!(!track.is_seen(1));
    }

    #[test]
    fn a_routine_that_was_armed_before_its_call_can_be_read() {
        let mut track = Track::default();
        track.arm(MAIN);
        track.stopped([(INNER, 3), (7, 1), (MAIN, 5)].into_iter());
        assert!(track.is_seen(2) && !track.is_seen(1));
        assert_eq!(track.callers(), [MAIN]);
    }

    #[test]
    fn a_caller_that_was_stepped_can_be_read() {
        let mut track = Track::default();
        track.stopped([(MAIN, 5)].into_iter());
        track.arm(MAIN);
        track.moves(true);
        track.stopped([(INNER, 3), (MAIN, 5)].into_iter());
        assert!(track.is_seen(1));
        assert!(track.caller_steps());
        track.passed(MAIN);
        assert!(!track.caller_steps());
        // Another call of the same routine without a stop could have started
        // in between, if its start has no breakpoint.
        track.disarm(MAIN);
        track.stopped([(INNER, 3), (MAIN, 5)].into_iter());
        assert!(!track.is_seen(1));
    }

    #[test]
    fn another_routine_at_the_same_depth_is_not_the_same_frame() {
        let mut track = Track::default();
        track.stopped([(MAIN, 5)].into_iter());
        track.arm(MAIN);
        track.moves(false);
        track.stopped([(INNER, 3), (7, 5)].into_iter());
        assert!(!track.is_seen(1));
        track.stopped([(INNER, 3), (MAIN, 5)].into_iter());
        assert!(!track.is_seen(1));
        assert!(!track.caller_steps());
    }
}
