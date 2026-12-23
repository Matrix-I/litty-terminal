//! Units of work (pixels, instructions) done on the calling test thread, so a
//! test can bound a parser's cost without a clock.
use std::cell::Cell;

thread_local! {
    static COST: Cell<u64> = const { Cell::new(0) };
}

/// Called by the inner loops of the parsers in test builds only.
pub fn charge(units: usize) {
    COST.set(COST.get().saturating_add(units as u64));
}

pub fn measure<R>(f: impl FnOnce() -> R) -> (R, u64) {
    let before = COST.get();
    let result = f();
    (result, COST.get() - before)
}
