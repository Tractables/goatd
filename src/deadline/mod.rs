//! A wall-clock cutoff for every search on a thread, held by [`WallGuard`].
//!
//! Inside the crate, this module also builds and reads the deadlines the
//! searches pace themselves with. `None` is an unbounded run and never expires.

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::time::{Duration, Instant};

use crate::Error;

/// The soft and hard cutoffs used by elimination-based searches.
pub(crate) struct TwoStage {
    pub(crate) soft: Option<Instant>,
    pub(crate) hard: Option<Instant>,
}

/// Add `budget` to `start`, with a consistent input error on overflow.
pub(crate) fn checked(start: Instant, budget: Duration, operation: &str) -> Result<Instant, Error> {
    start
        .checked_add(budget)
        .ok_or_else(|| Error::InvalidInput(format!("{operation} budget is too large")))
}

/// Build soft and hard cutoffs, using twice the soft budget when no separate
/// hard budget is given.
pub(crate) fn staged(
    start: Instant,
    soft_budget: Option<Duration>,
    hard_budget: Option<Duration>,
    operation: &str,
) -> Result<TwoStage, Error> {
    let effective_hard = match (soft_budget, hard_budget) {
        (None, None) => None,
        (None, Some(_)) => {
            return Err(Error::InvalidInput(format!(
                "{operation} hard budget needs a soft budget"
            )));
        }
        (Some(soft), Some(hard)) if hard < soft => {
            return Err(Error::InvalidInput(format!(
                "{operation} hard budget must be at least its soft budget"
            )));
        }
        (Some(_), Some(hard)) => Some(hard),
        (Some(soft), None) => Some(soft.saturating_mul(2)),
    };
    let soft = soft_budget
        .map(|duration| checked(start, duration, operation))
        .transpose()?;
    let hard = effective_hard
        .map(|duration| checked(start, duration, operation))
        .transpose()?;
    Ok(TwoStage { soft, hard })
}

/// Whether `deadline` has passed, or the caller asked the solve to stop.
///
/// A set stop flag answers here exactly as an expired deadline does, including
/// on a run that was given no deadline at all.
pub(crate) fn expired(deadline: Option<Instant>) -> bool {
    if crate::stop::requested() {
        return true;
    }
    match (wall_cutoff(), deadline) {
        (None, None) => false,
        (Some(wall), None) => Instant::now() >= wall,
        (None, Some(deadline)) => crate::meter::now() >= deadline,
        (Some(wall), Some(deadline)) => {
            if crate::meter::is_armed() {
                Instant::now() >= wall || crate::meter::now() >= deadline
            } else {
                Instant::now() >= wall.min(deadline)
            }
        }
    }
}

thread_local! {
    static WALL_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    static NEXT_WALL_ID: Cell<u64> = const { Cell::new(0) };
    static WALL_GUARDS: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
}

/// A wall-clock cutoff for every search on this thread while the guard is held.
///
/// Once the instant passes, each search returns the best decomposition it
/// holds, as it does at its own deadline; the vendored FlowCutter still
/// finishes its first decomposition. The cutoff holds whether or not
/// [`crate::meter::arm`] has put the run's budgets on the work clock, so a
/// metered run is repeatable up to the cutoff and bounded in wall time after
/// it.
///
/// Guards may nest and may be dropped in any order: the cutoff in force is the
/// earliest deadline among the live guards, so an inner guard cannot extend an
/// enclosing one, and dropping a guard removes only its own deadline. `None`
/// adds no cutoff. The guard belongs to the thread that made it.
#[must_use = "the cutoff lasts as long as the guard is held"]
pub struct WallGuard {
    id: Option<u64>,
    _thread: PhantomData<*const ()>,
}

impl WallGuard {
    /// Stop searches on this thread at `deadline`, or at the cutoff already in
    /// force if that is earlier.
    pub fn new(deadline: Option<Instant>) -> Self {
        let id = deadline.map(|end| {
            let id = NEXT_WALL_ID.with(|next| {
                let id = next.get();
                next.set(id.wrapping_add(1));
                id
            });
            WALL_GUARDS.with(|guards| guards.borrow_mut().push((id, end)));
            WALL_DEADLINE.with(|limit| {
                limit.set(Some(match limit.get() {
                    Some(current) => current.min(end),
                    None => end,
                }));
            });
            id
        });
        Self {
            id,
            _thread: PhantomData,
        }
    }
}

impl Drop for WallGuard {
    fn drop(&mut self) {
        let Some(id) = self.id else {
            return;
        };
        let _ = WALL_GUARDS.try_with(|guards| {
            let mut guards = guards.borrow_mut();
            if let Some(pos) = guards.iter().rposition(|&(guard_id, _)| guard_id == id) {
                guards.swap_remove(pos);
            }
            let earliest = guards.iter().map(|&(_, end)| end).min();
            let _ = WALL_DEADLINE.try_with(|limit| limit.set(earliest));
        });
    }
}

/// The wall-clock cutoff in force on this thread: the earliest instant of the
/// [`WallGuard`]s held, or `None` without one.
#[must_use]
pub fn wall_cutoff() -> Option<Instant> {
    WALL_DEADLINE.with(Cell::get)
}

/// How long there is until `deadline` — zero once it has passed, and zero
/// whenever [`expired`] answers true for one of its other reasons: the caller
/// asked the solve to stop, or an enclosing wall cutoff has run out. Callers
/// size a sub-budget from this and then pace it with `expired`, so the two
/// have to agree about whether there is time left.
pub(crate) fn remaining(deadline: Instant) -> Duration {
    if expired(None) {
        return Duration::ZERO;
    }
    deadline.saturating_duration_since(crate::meter::now())
}

/// Ceiling on the number of loop iterations between deadline reads, for a loop
/// whose work the meter is not charged for.
const DEADLINE_CHECK_STRIDE: u32 = 64;

/// Work that may pass between deadline reads, in the units the meter charges:
/// one millisecond's worth at the meter's rate.
const DEADLINE_CHECK_UNITS: u64 = crate::meter::UNITS_PER_MS;

/// Decides when a loop should read the deadline, from the work charged since
/// the last read.
///
/// A count of iterations is the wrong interval where one iteration can cost
/// orders of magnitude more than another. The work every operation charges
/// [`crate::meter`] is already the library's own measure of cost, so the pacer
/// asks for the clock once a millisecond's worth of it has been charged. The
/// iteration count stays as a ceiling, so a loop that charges nothing still
/// reads the clock every 64 steps.
///
/// Elimination, partitioning, and minimalization loops all pace themselves
/// through this type so every search in the library reads the clock on the
/// same rule.
pub(crate) struct DeadlinePacer {
    steps: u32,
    mark: u64,
}

impl DeadlinePacer {
    /// The first [`due`](Self::due) reads the clock, so a loop that finishes
    /// inside one stride still honours a deadline that had already passed
    /// when it started.
    pub(crate) fn new() -> Self {
        Self {
            steps: DEADLINE_CHECK_STRIDE,
            mark: crate::meter::units_spent(),
        }
    }

    /// Count one iteration and report whether the deadline should be read.
    #[inline]
    pub(crate) fn due(&mut self) -> bool {
        self.steps += 1;
        let spent = crate::meter::units_spent();
        if self.steps >= DEADLINE_CHECK_STRIDE
            || spent.saturating_sub(self.mark) >= DEADLINE_CHECK_UNITS
        {
            self.steps = 0;
            self.mark = spent;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests;
