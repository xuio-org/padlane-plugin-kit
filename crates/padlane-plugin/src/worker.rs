//! Work beside the audio thread: audio goes in, a whole result comes back.
//!
//! The audio thread fills a clip with [`Worker::push`] and hands it over with [`Worker::send`]. A thread of
//! its own calculates. The result appears in [`Worker::latest`]. If it isn't there when the plugin needs
//! it, [`Worker::ready`] says so, and the plugin can do something simpler meanwhile.
use crate::ring::{ring, Receiver, Sender};
use crate::shared::{shared, Shared};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A piece of stereo audio.
pub struct Clip {
    left: Vec<f32>,
    right: Vec<f32>,
    len: usize,
    job: u64,
    flags: Arc<Flags>,
}

impl Clip {
    /// The left channel.
    pub fn left(&self) -> &[f32] {
        &self.left[..self.len]
    }
    /// The right channel.
    pub fn right(&self) -> &[f32] {
        &self.right[..self.len]
    }
    /// Does nobody wait for this work any more? Removing the plugin waits until the work returns, so work that can
    /// take longer than about 50 ms asks between chunks and returns early.
    pub fn cancelled(&self) -> bool {
        self.flags.stop.load(Acquire)
    }
}

/// Which clip a result belongs to. Later clips have larger numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Job(u64);

struct Flags {
    stop: AtomicBool,
    /// Number of the last clip that is finished, with or without a result.
    finished: AtomicU64,
    panics: AtomicU64,
}

/// See the module text. Make it in `Plugin::new`; everything it needs is allocated there.
pub struct Worker<T: Send + 'static> {
    filling: Option<Clip>,
    free: Receiver<Clip>,
    jobs: Sender<Clip>,
    results: Shared<Option<(Job, T)>>,
    sent: u64,
    flags: Arc<Flags>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Worker<T> {
    /// `frames` is the longest clip. `clips` is how many exist: one is filled while the others are being
    /// worked on, so take at least 2. `work` runs on the new thread.
    pub fn new(frames: usize, clips: usize, mut work: impl FnMut(&Clip) -> T + Send + 'static) -> Self {
        let clips = clips.max(1);
        let (mut give_back, free) = ring(clips);
        let (jobs, mut todo) = ring::<Clip>(clips);
        let (publish, results) = shared(None);
        let flags = Arc::new(Flags { stop: AtomicBool::new(false), finished: AtomicU64::new(0), panics: AtomicU64::new(0) });
        for _ in 0..clips {
            // Written once here, so that the audio thread doesn't touch these pages for the first time.
            let mut clip = Clip { left: vec![1.0; frames], right: vec![1.0; frames], len: 0, job: 0, flags: flags.clone() };
            clip.left.fill(0.0);
            clip.right.fill(0.0);
            let _ = give_back.push(clip);
        }
        let f = flags.clone();
        let run = move || {
            while !f.stop.load(Acquire) {
                let Some(clip) = todo.pop() else {
                    std::thread::park();
                    continue;
                };
                let job = clip.job;
                match catch_unwind(AssertUnwindSafe(|| work(&clip))) {
                    Ok(result) => publish.publish(Some((Job(job), result))),
                    Err(_) => {
                        f.panics.fetch_add(1, Relaxed);
                    }
                }
                let _ = give_back.push(clip); // before `finished`, so that a waiting plugin finds it free
                f.finished.store(job, Release);
            }
        };
        let thread = std::thread::Builder::new().name("plugin worker".into()).spawn(run).ok();
        Worker { filling: None, free, jobs, results, sent: 0, flags, thread }
    }

    /// Adds audio to the clip. Returns how many samples fitted: fewer than given when the clip is full,
    /// none when every clip is still being worked on.
    pub fn push(&mut self, left: &[f32], right: &[f32]) -> usize {
        if self.filling.is_none() {
            self.filling = self.free.pop();
            if let Some(c) = &mut self.filling {
                c.len = 0;
            }
        }
        let Some(c) = &mut self.filling else { return 0 };
        let n = left.len().min(right.len()).min(c.left.len() - c.len);
        c.left[c.len..c.len + n].copy_from_slice(&left[..n]);
        c.right[c.len..c.len + n].copy_from_slice(&right[..n]);
        c.len += n;
        n
    }

    /// Samples in the clip that is being filled.
    pub fn filled(&self) -> usize {
        self.filling.as_ref().map_or(0, |c| c.len)
    }

    /// Throws away what was filled so far.
    pub fn clear(&mut self) {
        if let Some(c) = &mut self.filling {
            c.len = 0;
        }
    }

    /// Hands the clip to the thread. `None` when it is empty.
    pub fn send(&mut self) -> Option<Job> {
        let mut clip = self.filling.take_if(|c| c.len > 0)?;
        self.sent += 1;
        clip.job = self.sent;
        // There is a place for every clip, so this can't fail.
        let _ = self.jobs.push(clip);
        if let Some(t) = &self.thread {
            t.thread().unpark(); // an atomic, and a signal if the thread sleeps: it never waits
        }
        Some(Job(self.sent))
    }

    /// Is the result of this clip (or of a later one) there? `false` = late, or the work panicked.
    pub fn ready(&mut self, job: Job) -> bool {
        self.latest().is_some_and(|(j, _)| j >= job)
    }

    /// The newest result and its clip.
    pub fn latest(&mut self) -> Option<(Job, &T)> {
        self.results.get().as_ref().map(|(j, t)| (*j, t))
    }

    /// Is something still being worked on?
    pub fn busy(&self) -> bool {
        self.flags.finished.load(Acquire) < self.sent
    }

    /// How often the work panicked. Such a clip has no result.
    pub fn panics(&self) -> u64 {
        self.flags.panics.load(Relaxed)
    }

    /// Waits for a result. Only for offline rendering, where the host calls faster than real time and
    /// every result would be late. Never call it while playing live.
    pub fn wait(&mut self, job: Job, longest: Duration) -> bool {
        let start = Instant::now();
        while self.flags.finished.load(Acquire) < job.0 && start.elapsed() < longest {
            std::thread::sleep(Duration::from_micros(100));
        }
        self.ready(job)
    }
}

impl<T: Send + 'static> Drop for Worker<T> {
    /// Waits for the work in progress. The shell drops a plugin on the main thread, never on the audio thread.
    fn drop(&mut self) {
        self.flags.stop.store(true, Release);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_no_alloc::assert_no_alloc;

    #[test]
    fn a_result_comes_back_and_lateness_is_visible() {
        let gate = Arc::new(AtomicBool::new(false));
        let g = gate.clone();
        let mut w = Worker::new(100, 2, move |c| {
            while !g.load(Acquire) {
                std::thread::sleep(Duration::from_micros(50));
            }
            vec![c.left().iter().sum::<f32>(), c.right().len() as f32]
        });
        let (a, b) = assert_no_alloc(|| {
            assert!(w.send().is_none(), "nothing filled");
            assert_eq!(w.push(&[1.0; 60], &[0.0; 60]), 60);
            assert_eq!(w.push(&[1.0; 60], &[0.0; 60]), 40, "full");
            let a = w.send().unwrap();
            assert_eq!(w.push(&[2.0; 10], &[0.0; 10]), 10);
            let b = w.send().unwrap();
            assert_eq!(w.push(&[2.0; 10], &[0.0; 10]), 0, "both clips are away");
            assert!(!w.ready(a) && w.busy() && b > a);
            (a, b)
        });
        gate.store(true, Release);
        assert!(w.wait(b, Duration::from_secs(10)));
        assert_no_alloc(|| {
            assert!(w.ready(a), "a later result counts for an earlier clip");
            assert_eq!(w.latest().unwrap().1, &[20.0, 10.0]);
            assert!(!w.busy());
            assert_eq!(w.push(&[2.0; 10], &[0.0; 10]), 10, "clips come back");
        });
    }

    #[test]
    fn a_panic_in_the_work_is_counted_and_the_next_clip_works() {
        let mut w = Worker::new(8, 2, |c| {
            assert!(c.left()[0] > 0.0, "test panic in the work");
            c.left()[0]
        });
        w.push(&[-1.0], &[0.0]);
        let bad = w.send().unwrap();
        assert!(!w.wait(bad, Duration::from_secs(10)));
        assert!(!w.busy() && w.panics() == 1);
        w.push(&[3.0], &[0.0]);
        let good = w.send().unwrap();
        assert!(w.wait(good, Duration::from_secs(10)));
        assert_eq!(*w.latest().unwrap().1, 3.0);
    }

    #[test]
    fn work_that_asks_ends_early_when_the_worker_goes() {
        let (started, wait) = std::sync::mpsc::channel();
        let mut w = Worker::new(8, 2, move |c| {
            let start = Instant::now();
            started.send(()).unwrap();
            while !c.cancelled() && start.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        w.push(&[1.0], &[1.0]);
        w.send().unwrap();
        wait.recv().unwrap();
        let start = Instant::now();
        drop(w);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
