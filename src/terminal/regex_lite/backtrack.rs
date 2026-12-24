//! Bounded backtracker: the fast path for anchored attempts at prefilter
//! candidates.
//!
//! Depth-first search in `Split` priority order returns the leftmost-first
//! match of an anchored attempt directly. A visited bitset over `(offset, pc)`
//! of `Split` states makes each of them run at most once; it is shared by all
//! attempts of one `find_at`, which is sound because whether `(pc, idx)` can
//! reach `Match` does not depend on where the attempt started. Every loop
//! passes a `Split`, so only the straight runs between them can repeat, and
//! work stays linear in the text (times the pattern size). Past the bitset
//! window the caller falls back to the PikeVM.
//!
//! When the window covers the whole text, the bits also outlive the
//! `find_at`, so listing every match does not read the same text again for
//! each match. A search returns the first match in priority order, so every
//! state it visited past the match end had failed, and the next search starts
//! at or after that end: only the states at its own start offset can be stale.
//! This holds for one program and one text, with start offsets that never
//! decrease, which is how [`super::Matches`] uses its scratch;
//! [`super::Regex::find_at`] makes a fresh one.
//!
//! The job stack has a budget too. A greedy loop over one char leaves one job
//! for all its exits, but a longer loop body leaves jobs on every turn. At the
//! budget the stack drops the jobs that the next char rejects and those under
//! one that goes straight to `Match`, which could never run. A loop whose exit
//! may go on, as in `(?:ab)*(?:a!)?`, keeps its jobs; the caller then falls
//! back to the PikeVM as well. Each such fallback takes half a budget of new
//! states first.
//!
//! The bits stay after such a fallback, and the PikeVM adds to them: it often
//! reads far past the match it returns, and without its marks each later
//! overflow would read that text again. Its marks obey the rule above. Say its
//! match ends at `e`. A thread that lives past `e` has a higher priority than
//! the match, and no match cut it off, so it was followed until it failed: a
//! state past `e` cannot reach `Match`. The states at `e` may belong to
//! threads the match did cut off, but the next search either starts at `e`,
//! and clears them, or past it. A pass without a match ends the scan, and
//! every state it saw had failed. What the aborted attempt itself marked past
//! `e` is on no way to the match either, or the PikeVM would have found a
//! later or a higher one.

use super::compile::{Inst, Prog};
use super::exec::{byte_eq, decode, eval_assert};

/// Visited bitset budget (256 KiB), as in the `regex` crate's backtracker.
pub(super) const VISITED_BITS: usize = 256 * 1024 * 8;

/// A text whose states all fit this budget (16 MiB) gets one window over all
/// of it instead. Freed with the scan's scratch.
const WHOLE_TEXT_BITS: usize = 16 * 1024 * 1024 * 8;

/// Most jobs the stack holds, and so keeps allocated until the scan ends: 12
/// MiB on 64-bit, 18 while `Vec` moves to it. A power of two, so that growth
/// never passes it.
const MAX_JOBS: usize = 1 << 19;

/// What resuming at some `(pc, idx)` does before the next `Split`.
enum Resume {
    /// Fails at once.
    Dead,
    /// Returns a match at once.
    Matches,
    Open,
}

fn probe(prog: &Prog, text: &str, mut pc: usize, idx: usize) -> Resume {
    loop {
        let inst = &prog.insts[pc];
        match *inst {
            Inst::Jump { target } => pc = target,
            Inst::Assert { kind, next } if eval_assert(kind, text, idx) => pc = next,
            Inst::Assert { .. } => return Resume::Dead,
            Inst::Match => return Resume::Matches,
            Inst::Split { .. } => return Resume::Open,
            Inst::Byte { .. } | Inst::Char { .. } | Inst::Set { .. } | Inst::Any { .. } => {
                let accepted = decode(text, idx).is_some_and(|(c, _)| prog.step(inst, c).is_some());
                return if accepted { Resume::Open } else { Resume::Dead };
            }
        }
    }
}

/// UTF-8 length of the char that ends at `idx`, which is past the text start.
fn char_before(text: &str, idx: usize) -> usize {
    text[..idx].chars().next_back().map_or(1, char::len_utf8)
}

/// The attempt needs text beyond the visited window, or more jobs.
pub(super) struct Overflow;

/// Resume at `pc` at every char boundary from `to` back down to `from`.
#[derive(Clone, Copy)]
struct Job {
    pc: usize,
    from: usize,
    to: usize,
}

pub(super) struct Backtracker {
    jobs: Vec<Job>,
    visited: Vec<u64>,
    /// Text offset of visited row 0.
    base: usize,
    /// Highest bit set since the last clear, plus one.
    dirty: usize,
    /// Text offsets the window covers, set by `prepare`.
    width: usize,
    /// `(instructions, text length)` the bitset was last sized for.
    sized_for: (usize, usize),
    /// Budget of a window that slides over a longer text.
    window_bits: usize,
    /// Largest budget for a window over the whole text.
    whole_text_bits: usize,
    /// Largest length of the job stack.
    pub(super) max_jobs: usize,
}

impl Backtracker {
    pub(super) fn new() -> Self {
        Self::with_budgets(VISITED_BITS, WHOLE_TEXT_BITS)
    }

    pub(super) fn with_budgets(window_bits: usize, whole_text_bits: usize) -> Self {
        Backtracker { jobs: Vec::new(), visited: Vec::new(), base: 0, dirty: 0, width: 0, sized_for: (0, 0), window_bits, whole_text_bits, max_jobs: MAX_JOBS }
    }

    /// Heap held by the job stack, which only grows while a scan runs.
    #[cfg(test)]
    pub(super) fn job_bytes(&self) -> usize {
        self.jobs.capacity() * std::mem::size_of::<Job>()
    }

    /// Start a `find_at` from `pos`, which is at least that of the call
    /// before. A window over the whole text keeps what earlier calls proved;
    /// a partial one starts over, so that it has its full width ahead of `pos`.
    pub(super) fn resume(&mut self, n: usize, pos: usize) {
        if self.covers_text() {
            self.clear_row(n, pos);
        } else {
            self.reset(pos);
        }
    }

    /// Whether one window holds every offset of the text, so that the bits
    /// outlive a `find_at`.
    pub(super) fn covers_text(&self) -> bool {
        self.width > self.sized_for.1
    }

    /// Record a `Split` state seen outside [`Self::run`], in a window that
    /// [`Self::covers_text`].
    pub(super) fn mark(&mut self, n: usize, pc: usize, idx: usize) {
        // Such a window holds every offset, so this cannot overflow.
        let _ = self.visit(n, pc, idx);
    }

    /// Forget the states at offset `idx` of a window over the whole text.
    fn clear_row(&mut self, n: usize, idx: usize) {
        let (first, end) = (idx * n, (idx + 1) * n);
        let words = first / 64..end.div_ceil(64);
        for (word, bits) in words.clone().zip(&mut self.visited[words]) {
            let low = first.saturating_sub(word * 64);
            let high = (end - word * 64).min(64);
            *bits &= !((u64::MAX << low) & (u64::MAX >> (64 - high)));
        }
    }

    /// Forget every state and move the window to `pos`.
    pub(super) fn reset(&mut self, pos: usize) {
        self.visited[..self.dirty.div_ceil(64)].fill(0);
        self.dirty = 0;
        self.base = pos;
    }

    /// Re-base the window at `start` once it has drifted past half of it,
    /// unless it already reaches the end of the text; clearing costs no more
    /// than the exploration that dirtied the bits.
    pub(super) fn slide(&mut self, start: usize) {
        if start - self.base >= self.width / 2 && self.base + self.width <= self.sized_for.1 {
            self.reset(start);
        }
    }

    /// Size the bitset for `text`; a no-op on later calls of the same scan.
    pub(super) fn prepare(&mut self, prog: &Prog, text_len: usize) {
        let n = prog.insts.len().max(1);
        if self.sized_for == (n, text_len) {
            return;
        }
        self.sized_for = (n, text_len);
        let whole = text_len + 1;
        self.width = if whole.saturating_mul(n) <= self.whole_text_bits { whole } else { (self.window_bits / n).min(whole) };
        // A new bitset, so no state of another program or text survives.
        self.visited = vec![0; (self.width * n).div_ceil(64)];
        (self.base, self.dirty) = (0, 0);
    }

    /// Mark Split state `(pc, idx)` visited; `Ok(false)` if it already was.
    #[inline(always)]
    fn visit(&mut self, n: usize, pc: usize, idx: usize) -> Result<bool, Overflow> {
        let row = idx - self.base;
        if row >= self.width {
            return Err(Overflow);
        }
        let bit = row * n + pc;
        let (word, mask) = (bit / 64, 1u64 << (bit % 64));
        if self.visited[word] & mask != 0 {
            return Ok(false);
        }
        self.visited[word] |= mask;
        self.dirty = self.dirty.max(bit + 1);
        Ok(true)
    }

    /// Keep `job` for later, within the budget.
    #[inline(always)]
    fn push(&mut self, prog: &Prog, text: &str, job: Job) -> Result<(), Overflow> {
        if self.jobs.len() >= self.max_jobs {
            self.compact(prog, text);
            // Leaving half free pays for the pass before the next one.
            if self.jobs.len() > self.max_jobs / 2 {
                return Err(Overflow);
            }
        }
        self.jobs.push(job);
        Ok(())
    }

    /// Drop, from the top down, the offsets that would fail at once, and all
    /// under a job that returns a match at once. No match changes.
    #[cold]
    fn compact(&mut self, prog: &Prog, text: &str) {
        let mut kept = self.jobs.len();
        for read in (0..self.jobs.len()).rev() {
            let mut job = self.jobs[read];
            let resume = loop {
                match probe(prog, text, job.pc, job.to) {
                    Resume::Dead if job.from < job.to => job.to -= char_before(text, job.to),
                    resume => break resume,
                }
            };
            if let Resume::Dead = resume {
                continue;
            }
            kept -= 1;
            self.jobs[kept] = job;
            if let Resume::Matches = resume {
                self.jobs[kept].from = job.to;
                break;
            }
        }
        self.jobs.drain(..kept);
    }

    /// End of the leftmost-first match anchored at `start`, if any.
    pub(super) fn run(&mut self, prog: &Prog, text: &str, start: usize) -> Result<Option<usize>, Overflow> {
        let bytes = text.as_bytes();
        let n = prog.insts.len();
        self.jobs.clear();
        self.jobs.push(Job { pc: prog.start, from: start, to: start });
        while let Some(Job { mut pc, from, to }) = self.jobs.pop() {
            let mut idx = to;
            if from < to {
                // Takes the place of the job just popped, so within budget.
                self.jobs.push(Job { pc, from, to: to - char_before(text, to) });
            }
            loop {
                #[cfg(test)]
                crate::test_cost::charge(1);
                let inst = &prog.insts[pc];
                match *inst {
                    Inst::Match => return Ok(Some(idx)),
                    Inst::Jump { target } => pc = target,
                    Inst::Split { first, second } => {
                        let body = &prog.insts[first];
                        if let Inst::Byte { next, .. } | Inst::Char { next, .. } | Inst::Set { next, .. } | Inst::Any { next, .. } = *body
                            && next == pc
                        {
                            self.run_char_loop(prog, text, pc, body, second, idx)?;
                            break;
                        }
                        if !self.visit(n, pc, idx)? {
                            break;
                        }
                        self.push(prog, text, Job { pc: second, from: idx, to: idx })?;
                        pc = first;
                    }
                    Inst::Assert { kind, next } => {
                        if !eval_assert(kind, text, idx) {
                            break;
                        }
                        pc = next;
                    }
                    Inst::Byte { b, ci, next } => {
                        if !bytes.get(idx).is_some_and(|&h| byte_eq(h, b, ci)) {
                            break;
                        }
                        (pc, idx) = (next, idx + 1);
                    }
                    Inst::Set { class, next } if bytes.get(idx).is_some_and(|&b| b < 0x80) => {
                        if !prog.classes[class].matches_ascii(bytes[idx]) {
                            break;
                        }
                        (pc, idx) = (next, idx + 1);
                    }
                    _ => {
                        let Some((c, len)) = decode(text, idx) else { break };
                        let Some(next) = prog.step(inst, c) else { break };
                        (pc, idx) = (next, idx + len);
                    }
                }
            }
        }
        Ok(None)
    }

    /// A greedy loop over one char (`Split { first: body -> split, second:
    /// exit }`) run in place: the same visits and exits as stepping through it,
    /// without dispatching each instruction per char. The exits are the char
    /// boundaries passed, so one job holds them all.
    fn run_char_loop(&mut self, prog: &Prog, text: &str, split: usize, body: &Inst, exit: usize, start: usize) -> Result<(), Overflow> {
        let n = prog.insts.len();
        let bytes = text.as_bytes();
        let (mut idx, mut last) = (start, None);
        while self.visit(n, split, idx)? {
            #[cfg(test)]
            crate::test_cost::charge(1);
            last = Some(idx);
            let len = match (body, bytes.get(idx)) {
                (&Inst::Set { class, .. }, Some(&b)) if b < 0x80 => usize::from(prog.classes[class].matches_ascii(b)),
                _ => decode(text, idx).filter(|&(c, _)| prog.step(body, c).is_some()).map_or(0, |(_, len)| len),
            };
            if len == 0 {
                break;
            }
            idx += len;
        }
        match last {
            Some(to) => self.push(prog, text, Job { pc: exit, from: start, to }),
            None => Ok(()),
        }
    }
}
