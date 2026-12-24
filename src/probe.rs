//! File system questions that can block on a dead network mount (RV-39), asked
//! on a worker thread so the caller waits only for a bounded time.
//!
//! How long a caller waits is in `Wait`. A refresh (title, hover, inspector)
//! waits only for the question it sends, until its deadline, never for one
//! already in flight. A user action waits up to `UI_WAIT`, each time it asks.
//! A late answer is kept with its question for every refresh that asks it again
//! within `LATE_ANSWER_MAX_AGE`: title, hover and inspector ask the same ones,
//! so the first to read it must not use it up. A user action never takes the
//! answer to an earlier question.

use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a user action (new tab, split, window) waits for an answer.
pub const UI_WAIT: Duration = Duration::from_millis(100);

/// All that one refresh waits, over every pane it asks. A healthy disk answers
/// well under a millisecond; the rest covers waking the worker on a loaded
/// machine, and is still under a third of a 60 Hz frame.
pub const REFRESH_WAIT: Duration = Duration::from_millis(5);

/// How old a late answer may be. A question names processes, not the directory
/// their shell is in, so an old answer can be wrong; this is just above the
/// once-a-second title refresh, the slowest thing that comes back for one.
pub const LATE_ANSWER_MAX_AGE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
pub enum Wait {
    /// Repeats by itself: share one deadline between everything one refresh asks.
    Refresh(Instant),
    /// The user asked and is waiting for the result.
    Action(Duration),
}

impl Wait {
    pub fn refresh() -> Self {
        Self::Refresh(Instant::now() + REFRESH_WAIT)
    }
}

/// The ends a probe keeps: questions out, and answers back with the time the
/// worker finished them.
type Worker<Q, A> = (SyncSender<Q>, Receiver<(Instant, A)>);

/// One worker thread, started on first use, with at most one question in
/// flight: a hung one holds back later ones instead of piling them up.
pub struct Probe<Q, A> {
    job: Arc<dyn Fn(Q) -> A + Send + Sync>,
    worker: Option<Worker<Q, A>>,
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    /// The question the worker has not answered in time.
    pending: Option<Q>,
    /// An answer that arrived after a different question was asked.
    late: Option<(Q, Instant, A)>,
    was_late: bool,
    /// Every wait asked for, added up.
    #[cfg(test)]
    pub asked: Duration,
}

impl<Q: Clone + PartialEq + Send + 'static, A: Clone + Send + 'static> Probe<Q, A> {
    pub fn new(job: impl Fn(Q) -> A + Send + Sync + 'static) -> Self {
        Self {
            job: Arc::new(job),
            worker: None,
            clock: Arc::new(Instant::now),
            pending: None,
            late: None,
            was_late: false,
            #[cfg(test)]
            asked: Duration::ZERO,
        }
    }

    /// Whether the last answer was to an earlier `ask`, not one sent by it.
    pub fn was_late(&self) -> bool {
        self.was_late
    }

    /// The answer to `question`, or `None` if there is none within `wait`.
    pub fn ask(&mut self, question: Q, wait: Wait) -> Option<A> {
        let (deadline, waits_for_pending) = match wait {
            Wait::Refresh(deadline) => (deadline, false),
            Wait::Action(limit) => (Instant::now() + limit, true),
        };
        let left = || deadline.saturating_duration_since(Instant::now());
        self.was_late = false;
        if let Some(pending) = self.pending.take() {
            let patience = if waits_for_pending { left() } else { Duration::ZERO };
            #[cfg(test)]
            {
                self.asked += patience;
            }
            match self.worker.as_ref()?.1.recv_timeout(patience) {
                // The user asked now: an earlier answer is discarded.
                Ok(_) if waits_for_pending => {}
                Ok((finished, answer)) => self.late = Some((pending, finished, answer)),
                Err(RecvTimeoutError::Timeout) => {
                    self.pending = Some(pending);
                    return if waits_for_pending { None } else { self.kept(&question) };
                }
                Err(RecvTimeoutError::Disconnected) => self.worker = None,
            }
        }
        if waits_for_pending {
            self.late.take_if(|(asked, ..)| *asked == question);
        } else if let Some(answer) = self.kept(&question) {
            return Some(answer);
        }
        if self.worker.is_none() {
            self.worker = self.start();
        }
        let (questions, answers) = self.worker.as_ref()?;
        let patience = left();
        #[cfg(test)]
        {
            self.asked += patience;
        }
        // The worker is idle, so the one-slot channel has room.
        let answer = match questions.try_send(question.clone()) {
            Ok(()) => answers.recv_timeout(patience),
            Err(_) => Err(RecvTimeoutError::Disconnected),
        };
        match answer {
            Ok((_, answer)) => Some(answer),
            Err(RecvTimeoutError::Timeout) => {
                self.pending = Some(question);
                None
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.worker = None;
                None
            }
        }
    }

    /// The kept answer to `question`, unless it has expired.
    fn kept(&mut self, question: &Q) -> Option<A> {
        let (_, finished, answer) = self.late.as_ref().filter(|(asked, ..)| asked == question)?;
        self.was_late = (self.clock)().saturating_duration_since(*finished) <= LATE_ANSWER_MAX_AGE;
        let answer = self.was_late.then(|| answer.clone());
        if answer.is_none() {
            self.late = None;
        }
        answer
    }

    /// The worker ends when the probe is dropped and its current job returns.
    fn start(&self) -> Option<Worker<Q, A>> {
        let (questions, inbox) = std::sync::mpsc::sync_channel::<Q>(1);
        let (outbox, answers) = std::sync::mpsc::sync_channel::<(Instant, A)>(1);
        let (job, clock) = (self.job.clone(), self.clock.clone());
        let spawned = std::thread::Builder::new().name("litty-fs-probe".into()).stack_size(128 * 1024).spawn(move || {
            while let Ok(question) = inbox.recv() {
                let answer = job(question);
                if outbox.send((clock(), answer)).is_err() {
                    break;
                }
            }
        });
        match spawned {
            Ok(_) => Some((questions, answers)),
            Err(error) => {
                eprintln!("litty: cannot start a file system probe: {error}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const LONG: Duration = Duration::from_secs(30);
    const ACTION: Wait = Wait::Action(LONG);
    const NO_WAIT: Wait = Wait::Action(Duration::ZERO);

    /// A probe whose job for question 1 hangs until the sender is used or
    /// dropped, with the list of questions that reached the worker.
    fn hanging_probe() -> (Probe<u32, u32>, mpsc::Sender<()>, mpsc::Receiver<u32>) {
        let (release, gate) = mpsc::channel::<()>();
        let gate = parking_lot::Mutex::new(gate);
        let (started, starts) = mpsc::channel::<u32>();
        let probe = Probe::new(move |n: u32| {
            let _ = started.send(n);
            if n == 1 {
                let _ = gate.lock().recv();
            }
            n
        });
        (probe, release, starts)
    }

    #[test]
    fn a_refresh_picks_up_a_late_answer_without_asking_again() {
        let (mut probe, release, starts) = hanging_probe();
        assert_eq!(probe.ask(1, NO_WAIT), None);
        drop(release);
        let deadline = Instant::now() + LONG;
        while probe.ask(1, Wait::Refresh(Instant::now())) != Some(1) {
            assert!(Instant::now() < deadline, "the late answer never came");
            std::thread::yield_now();
        }
        assert_eq!(probe.ask(1, Wait::Refresh(Instant::now())), Some(1), "not used up");
        assert_eq!(starts.try_iter().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn a_user_action_asks_again_instead_of_taking_a_pending_answer() {
        let (mut probe, release, starts) = hanging_probe();
        assert_eq!(probe.ask(1, NO_WAIT), None);
        drop(release);
        assert_eq!(probe.ask(1, ACTION), Some(1));
        assert_eq!(starts.try_iter().collect::<Vec<_>>(), [1, 1], "asked again");
    }

    #[test]
    fn a_late_answer_is_kept_while_another_question_is_asked() {
        let (mut probe, release, starts) = hanging_probe();
        assert_eq!(probe.ask(1, NO_WAIT), None);
        drop(release);
        let refresh = || Wait::Refresh(Instant::now() + LONG);
        let deadline = Instant::now() + LONG;
        let answer = loop {
            if let Some(answer) = probe.ask(2, refresh()) {
                break answer;
            }
            assert!(Instant::now() < deadline, "the late answer never came");
            std::thread::yield_now();
        };
        assert_eq!(answer, 2, "not the late answer to 1");
        assert_eq!(probe.ask(1, refresh()), Some(1));
        assert!(probe.was_late());
        assert_eq!(starts.try_iter().collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn a_user_action_asks_again_instead_of_taking_a_kept_answer() {
        let (mut probe, release, starts) = hanging_probe();
        assert_eq!(probe.ask(1, NO_WAIT), None);
        drop(release);
        let deadline = Instant::now() + LONG;
        // Displaces question 1, whose answer is then kept.
        while probe.ask(2, Wait::Refresh(deadline)).is_none() {
            assert!(Instant::now() < deadline, "the late answer never came");
            std::thread::yield_now();
        }
        assert_eq!(probe.ask(1, ACTION), Some(1));
        assert_eq!(starts.try_iter().collect::<Vec<_>>(), [1, 2, 1], "asked again");
    }

    #[test]
    fn a_late_answer_expires() {
        let fresh = LATE_ANSWER_MAX_AGE;
        for (age, expected) in [(fresh, 1), (fresh + Duration::from_millis(1), 2)] {
            let (release, gate) = mpsc::channel::<()>();
            let gate = parking_lot::Mutex::new(gate);
            let calls = std::sync::atomic::AtomicU32::new(0);
            let mut probe = Probe::new(move |_: u32| {
                let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if call == 1 {
                    let _ = gate.lock().recv();
                }
                call
            });
            let start = Instant::now();
            let passed = Arc::new(parking_lot::Mutex::new(Duration::ZERO));
            let (stamped, stamps) = mpsc::channel();
            let clock_passed = passed.clone();
            probe.clock = Arc::new(move || {
                let now = start + *clock_passed.lock();
                let _ = stamped.send(());
                now
            });
            assert_eq!(probe.ask(7, NO_WAIT), None);
            drop(release);
            stamps.recv_timeout(LONG).expect("the worker stamps its answer");
            *passed.lock() = age;
            let deadline = Instant::now() + LONG;
            let answer = loop {
                if let Some(answer) = probe.ask(7, Wait::Refresh(deadline)) {
                    break answer;
                }
                assert!(Instant::now() < deadline, "no answer");
                std::thread::yield_now();
            };
            assert_eq!(answer, expected, "an answer {age:?} old");
        }
    }

    #[test]
    fn answers_on_another_thread() {
        let mut probe = Probe::new(|n: u32| (n * 2, std::thread::current().id()));
        let (doubled, thread) = probe.ask(4, ACTION).expect("answer");
        assert_eq!(doubled, 8);
        assert_ne!(thread, std::thread::current().id());
        assert_eq!(probe.ask(5, ACTION).map(|a| a.0), Some(10));
    }

    #[test]
    fn a_hung_question_holds_back_later_ones_without_piling_up() {
        let (mut probe, release, starts) = hanging_probe();
        assert_eq!(probe.ask(1, NO_WAIT), None);
        // Returns although its deadline is far off: a refresh never waits
        // for a question already in flight.
        assert_eq!(probe.ask(2, Wait::Refresh(Instant::now() + LONG)), None);
        assert_eq!(starts.recv_timeout(LONG), Ok(1));
        drop(release);
        assert_eq!(probe.ask(3, ACTION), Some(3));
        assert_eq!(starts.try_iter().collect::<Vec<_>>(), [3], "question 2 never ran");
    }
}
