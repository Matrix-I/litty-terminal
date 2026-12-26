//! Building the GPU pipelines of `custom-shader` passes within a time limit.
//! A small shader can keep the driver's compiler busy for a minute (Metal
//! inlines every call), and nothing can interrupt it. So each build runs on a
//! thread of its own, and the UI thread stops waiting at the deadline. A build
//! left behind ends by itself; a later load finds what it made.
//!
//! Every window loads the shaders, so what is built is kept for the process
//! and shared: a new window, or a reload that changes no shader, builds nothing.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::render::backend::{Device, ObjPtr, TextureFormat};
use crate::render::translator::{out_of_time, PER_SHADER};

/// Builds that may run at once. Metal compiles a few shaders of an app side by
/// side and lets every other one wait: with 8 slow ones running, a trivial
/// pipeline took 77 s (measured on 12 cores; with 4 it took its usual 15 ms).
/// Litty's own pipelines must never wait like that, and two still leave room
/// for the corrected version of a shader whose old one is being built.
const MAX_RUNNING: usize = 2;
/// As the main thread's: a driver that compiles in this process recurses.
const STACK_SIZE: usize = 8 << 20;
pub(crate) const BUSY: &str = "reload the config later: the GPU driver is still busy with slow shaders";

/// The build ended without an answer: its thread panicked.
const FAILED: &str = "building its pipeline failed";

/// The pipeline of one pass. Dropped on the UI thread only, as Vulkan waits
/// for the GPU to destroy it.
pub(crate) struct Pipeline {
    device: Device,
    raw: ObjPtr,
}

impl Pipeline {
    pub(crate) fn raw(&self) -> &ObjPtr {
        &self.raw
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.device.destroy_postfx_pipeline(&self.raw);
    }
}

/// What a pipeline is built from: the translated shader and the format of its
/// target.
pub(crate) type Key = (Vec<u8>, TextureFormat);

enum Build<T> {
    /// `waited`: how long loads have waited for the answer so far.
    Running { answer: Receiver<Result<T, String>>, waited: Duration },
    Done(Result<Arc<T>, String>),
}

/// The builds of the last load's shaders, and those still running.
pub(crate) struct Builds<T>(Vec<(Key, Build<T>)>);

impl<T: Send + 'static> Builds<T> {
    pub(crate) const fn new() -> Self {
        Builds(Vec::new())
    }

    /// Take the answers that came since the last look.
    fn settle(&mut self) {
        for (_, build) in &mut self.0 {
            let Build::Running { answer, .. } = build else { continue };
            let result = match answer.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => Err(FAILED.into()),
            };
            *build = Build::Done(result.map(Arc::new));
        }
    }

    fn running(&self) -> usize {
        self.0.iter().filter(|(_, build)| matches!(build, Build::Running { .. })).count()
    }

    /// The pipeline of `key`: the kept one, else what `build` makes of it on a
    /// thread, if that is done by `deadline`. The same key is never built
    /// twice at a time, and once a load has waited for it in vain, the next
    /// ones do not wait again.
    pub(crate) fn get(
        &mut self,
        key: Key,
        deadline: Instant,
        build: impl FnOnce(&Key) -> Result<T, String> + Send + 'static,
    ) -> Result<Arc<T>, String> {
        // The time to start the thread holds up the load, too.
        let asked = Instant::now();
        self.settle();
        let at = match self.0.iter().position(|(kept, _)| *kept == key) {
            Some(at) => at,
            None if asked >= deadline => return Err(out_of_time()),
            None if self.running() >= MAX_RUNNING => return Err(BUSY.into()),
            None => {
                let (done, answer) = channel();
                let input = key.clone();
                std::thread::Builder::new()
                    .name("litty-shader".into())
                    .stack_size(STACK_SIZE)
                    // The receiver lives as long as this thread: `keep_only`
                    // drops no running build.
                    .spawn(move || done.send(build(&input)))
                    .map_err(|e| format!("cannot start building it: {e}"))?;
                self.0.push((key, Build::Running { answer, waited: Duration::ZERO }));
                self.0.len() - 1
            }
        };
        let entry = &mut self.0[at].1;
        let result = match entry {
            Build::Done(result) => return result.clone(),
            Build::Running { answer, waited } => {
                // Less than half its time was no fair try: the shaders before
                // it took the rest.
                let patience =
                    if *waited < PER_SHADER / 2 { deadline.saturating_duration_since(Instant::now()) } else { Duration::ZERO };
                match answer.recv_timeout(patience) {
                    Ok(result) => result.map(Arc::new),
                    Err(RecvTimeoutError::Timeout) => {
                        *waited += asked.elapsed();
                        return Err(out_of_time());
                    }
                    Err(RecvTimeoutError::Disconnected) => Err(FAILED.into()),
                }
            }
        };
        *entry = Build::Done(result.clone());
        result
    }

    /// Forget every build that is not among `used`, except running ones: they
    /// still take the driver's time, and their pipeline must be dropped here,
    /// on the UI thread, once they are done.
    pub(crate) fn keep_only(&mut self, used: &[Key]) {
        self.settle();
        self.0.retain(|(key, build)| used.contains(key) || matches!(build, Build::Running { .. }));
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn kept(&self) -> usize {
        self.0.len()
    }

    /// Try again what the driver refused, which may have been for want of
    /// memory. A build that ran out of time goes on and needs no new try.
    fn forget_failures(&mut self) {
        self.0.retain(|(_, build)| !matches!(build, Build::Done(Err(_))));
    }
}

static BUILDS: Mutex<Builds<Pipeline>> = Mutex::new(Builds::new());

/// The process's builds. Only the UI thread loads shaders.
pub(crate) fn builds() -> MutexGuard<'static, Builds<Pipeline>> {
    BUILDS.lock().unwrap_or_else(|e| e.into_inner())
}

/// On a config reload.
pub(crate) fn retry_failures() {
    builds().forget_failures();
}

/// Release the finished pipelines once the last window has closed; running
/// builds go on, as they cannot be stopped.
pub fn release_shared_pipelines() {
    builds().keep_only(&[]);
}

/// Build the pipeline of `key` for `device`; on any thread.
pub(crate) fn build(device: &Device, (code, format): &Key) -> Result<Pipeline, String> {
    let raw = device.create_postfx_pipeline(code, *format)?;
    Ok(Pipeline { device: device.clone(), raw })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::Sender;

    const LONG: Duration = Duration::from_secs(30);

    fn key(name: &str) -> Key {
        (name.into(), TextureFormat::Bgra8Unorm)
    }

    fn within(time: Duration) -> Instant {
        Instant::now() + time
    }

    /// Set when dropped.
    struct Made(Arc<AtomicUsize>);

    impl Drop for Made {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Builds that count what they start and drop, and hang until released.
    struct Driver {
        builds: Builds<Made>,
        started: Arc<AtomicUsize>,
        dropped: Arc<AtomicUsize>,
    }

    impl Driver {
        fn new() -> Self {
            Driver { builds: Builds::new(), started: Default::default(), dropped: Default::default() }
        }

        /// Ask for `name`, whose build hangs until `release` is dropped.
        fn ask_hanging(&mut self, name: &str, time: Duration) -> (Result<Arc<Made>, String>, Sender<()>) {
            let (release, gate) = channel::<()>();
            let (started, dropped) = (self.started.clone(), self.dropped.clone());
            let result = self.builds.get(key(name), within(time), move |_| {
                started.fetch_add(1, Ordering::SeqCst);
                let _ = gate.recv();
                Ok(Made(dropped))
            });
            (result, release)
        }

        /// Start the hanging build of `name` and hardly wait for it. A loaded
        /// machine can use up the time before the build starts.
        fn leave_hanging(&mut self, name: &str) -> Sender<()> {
            let limit = within(LONG);
            loop {
                let builds = self.builds.0.len();
                let (result, release) = self.ask_hanging(name, Duration::from_millis(1));
                assert_eq!(result.err(), Some(out_of_time()));
                if self.builds.0.len() > builds {
                    return release;
                }
                assert!(Instant::now() < limit, "the build never started");
            }
        }

        /// How long the only build was waited for.
        fn waited(&mut self) -> &mut Duration {
            match &mut self.builds.0[..] {
                [(_, Build::Running { waited, .. })] => waited,
                _ => panic!("not one running build"),
            }
        }

        fn started(&self) -> usize {
            self.started.load(Ordering::SeqCst)
        }

        fn dropped(&self) -> usize {
            self.dropped.load(Ordering::SeqCst)
        }

        /// Wait for the builds that were released.
        fn wait_until_running(&mut self, count: usize) {
            let limit = within(LONG);
            while self.builds.running() != count {
                assert!(Instant::now() < limit, "a build never ended");
                std::thread::yield_now();
                self.builds.settle();
            }
        }
    }

    const BRIEF: Duration = Duration::from_millis(300);

    #[test]
    fn a_build_that_takes_too_long_is_given_up_and_its_pipeline_found_later() {
        let mut driver = Driver::new();
        let release = driver.leave_hanging("slow");
        let asked = Instant::now();
        // The waits add up to a fair try, however a loaded machine cuts them.
        while *driver.waited() < PER_SHADER / 2 {
            assert!(asked.elapsed() < LONG, "the waits do not add up");
            assert_eq!(driver.ask_hanging("slow", BRIEF).0.err(), Some(out_of_time()));
        }

        // Another window, or a reload: no second build, and no second wait.
        let asked = Instant::now();
        assert_eq!(driver.ask_hanging("slow", LONG).0.err(), Some(out_of_time()));
        assert!(asked.elapsed() < LONG / 2, "{:?}", asked.elapsed());

        drop(release);
        driver.wait_until_running(0);
        assert!(driver.ask_hanging("slow", LONG).0.is_ok());
        assert_eq!((driver.started(), driver.dropped()), (1, 0));
    }

    /// The shaders before it used up the time: that says nothing about it.
    #[test]
    fn a_build_that_was_hardly_waited_for_is_waited_for_again() {
        let mut driver = Driver::new();
        let release = driver.leave_hanging("late");
        // Not what a loaded machine made of it.
        *driver.waited() = Duration::from_millis(1);
        drop(release);
        assert!(driver.ask_hanging("late", LONG).0.is_ok(), "the next window waits for it");
        assert_eq!(driver.started(), 1);
    }

    #[test]
    fn a_used_up_load_starts_no_build() {
        let mut driver = Driver::new();
        assert_eq!(driver.ask_hanging("late", Duration::ZERO).0.err(), Some(out_of_time()));
        assert_eq!(driver.builds.0.len(), 0);
    }

    /// Litty's own pipelines go through the same compiler.
    #[test]
    fn slow_builds_do_not_pile_up() {
        let mut driver = Driver::new();
        let mut releases = Vec::new();
        for name in ["one", "two"] {
            releases.push(driver.leave_hanging(name));
        }
        assert_eq!(driver.ask_hanging("three", LONG).0.err().as_deref(), Some(BUSY));
        // Also when the config no longer names them.
        driver.builds.keep_only(&[]);
        assert_eq!(driver.ask_hanging("three", LONG).0.err().as_deref(), Some(BUSY));
        releases.pop();
        driver.wait_until_running(1);
        let quick = driver.builds.get(key("three"), within(LONG), |_| Err("no".into()));
        assert_eq!(quick.err().as_deref(), Some("no"));
    }

    #[test]
    fn a_build_nobody_needs_any_more_is_dropped_by_the_next_load() {
        let mut driver = Driver::new();
        let release = driver.leave_hanging("slow");
        driver.builds.keep_only(&[]);
        drop(release);
        driver.wait_until_running(0);
        assert_eq!(driver.dropped(), 0, "not on the build's thread");
        driver.builds.keep_only(&[]);
        assert_eq!((driver.dropped(), driver.builds.0.len()), (1, 0));
    }

    #[test]
    fn windows_share_a_build_until_no_one_uses_it() {
        let mut driver = Driver::new();
        let ask = |driver: &mut Driver| {
            let (started, dropped) = (driver.started.clone(), driver.dropped.clone());
            let result = driver.builds.get(key("good"), within(LONG), move |_| {
                started.fetch_add(1, Ordering::SeqCst);
                Ok(Made(dropped))
            });
            result.expect("built")
        };
        let (first, second) = (ask(&mut driver), ask(&mut driver));
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(driver.started(), 1);
        driver.builds.keep_only(&[key("good")]);
        assert!(Arc::ptr_eq(&first, &ask(&mut driver)));
        // The same code for another target is another pipeline.
        driver.builds.keep_only(&[(b"good".to_vec(), TextureFormat::Rgba8Unorm)]);
        assert_eq!(driver.dropped(), 0, "the windows still draw with it");
        drop((first, second));
        assert_eq!(driver.dropped(), 1);
    }

    #[test]
    fn a_refused_build_is_kept_until_a_reload() {
        let mut builds = Builds::<()>::new();
        let started = Arc::new(AtomicUsize::new(0));
        let ask = |builds: &mut Builds<()>| {
            let started = started.clone();
            let _ = builds.get(key("bad"), within(LONG), move |_| {
                started.fetch_add(1, Ordering::SeqCst);
                Err("no memory".into())
            });
        };
        ask(&mut builds);
        ask(&mut builds);
        assert_eq!(started.load(Ordering::SeqCst), 1);
        builds.forget_failures();
        ask(&mut builds);
        assert_eq!(started.load(Ordering::SeqCst), 2);
    }
}
