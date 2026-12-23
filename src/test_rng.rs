//! Small deterministic random numbers (xorshift), so a failing test repeats.

pub struct Rng(u64);

impl Rng {
    /// `seed` must not be 0: xorshift would stay there.
    pub fn new(seed: u64) -> Self {
        assert_ne!(seed, 0);
        Self(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// Rounds of a random test: `default`, or `LITTY_FUZZ_ITERS` for a longer run.
pub fn rounds(default: u64) -> u64 {
    std::env::var("LITTY_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
