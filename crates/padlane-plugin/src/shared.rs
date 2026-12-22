//! Whole values for the audio thread.
//!
//! [`shared`] makes two ends. Any thread puts a complete value into the [`Publisher`]; the audio thread
//! reads the newest one from [`Shared`]. The audio thread never sees half a value, never waits and never
//! frees memory: old values are freed by the publishing side.
use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU8, Ordering::*};
use std::sync::{Arc, Mutex};

/// Set in `middle` when the value there is newer than the one the reader has.
const NEW: u8 = 4;

/// Three places for a value. The writer owns one, the reader owns one, and `middle` names the third.
/// Both sides only ever swap their place with the middle one, so they never touch the same place.
struct Cells<T> {
    cells: [UnsafeCell<Option<T>>; 3],
    middle: AtomicU8,
}

// SAFETY: see above; the AcqRel swap of `middle` hands a place from one side to the other.
unsafe impl<T: Send> Send for Cells<T> {}
unsafe impl<T: Send> Sync for Cells<T> {}

/// The writing end. Can be cloned and used from any thread except the audio thread (it frees old values).
pub struct Publisher<T> {
    cells: Arc<Cells<T>>,
    /// The writer's place. The lock is only between publishers; the audio thread never takes it.
    mine: Arc<Mutex<u8>>,
}

impl<T> Clone for Publisher<T> {
    fn clone(&self) -> Self {
        Publisher { cells: self.cells.clone(), mine: self.mine.clone() }
    }
}

/// The reading end, for the audio thread. Two threads can share it only if they could share the value itself:
///
/// ```compile_fail
/// fn needs_sync<T: Sync>() {}
/// needs_sync::<padlane_plugin::shared::Shared<std::cell::Cell<u64>>>();
/// ```
pub struct Shared<T> {
    cells: Arc<Cells<T>>,
    mine: u8,
    /// `current` lends the value, so this is `Sync` only if the value is.
    value: PhantomData<T>,
}

/// A pair of ends that starts with `first`.
pub fn shared<T: Send>(first: T) -> (Publisher<T>, Shared<T>) {
    let cells = [UnsafeCell::new(Some(first)), UnsafeCell::new(None), UnsafeCell::new(None)];
    let cells = Arc::new(Cells { cells, middle: AtomicU8::new(1) });
    (Publisher { cells: cells.clone(), mine: Arc::new(Mutex::new(2)) }, Shared { cells, mine: 0, value: PhantomData })
}

impl<T: Send> Publisher<T> {
    /// Hands over a complete value. If the audio thread hasn't read the one before, it never will.
    pub fn publish(&self, value: T) {
        let old = {
            let mut mine = self.mine.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: this place belongs to the writer, and the lock makes this the only writer.
            let old = unsafe { (*self.cells.cells[*mine as usize].get()).replace(value) };
            *mine = self.cells.middle.swap(*mine | NEW, AcqRel) & !NEW;
            old
        };
        drop(old); // outside the lock: freeing something big may take a while
    }

    /// Is there still a reading end?
    pub fn is_read(&self) -> bool {
        Arc::strong_count(&self.cells) > Arc::strong_count(&self.mine)
    }
}

impl<T: Send> Shared<T> {
    /// The newest value. It stays the same until the next call.
    pub fn get(&mut self) -> &T {
        self.refresh();
        self.current()
    }

    /// Takes over a newer value if there is one. `true` = there was.
    pub fn refresh(&mut self) -> bool {
        if self.cells.middle.load(Relaxed) & NEW == 0 {
            return false;
        }
        self.mine = self.cells.middle.swap(self.mine, AcqRel) & !NEW;
        true
    }

    /// The value of the last [`get`](Self::get) or [`refresh`](Self::refresh), even if there is a newer one.
    /// Use it to change over on a bar line: `refresh` there, `current` everywhere else.
    pub fn current(&self) -> &T {
        // SAFETY: this place belongs to the reader, and `&self` keeps `refresh` from giving it away.
        let value = unsafe { &*self.cells.cells[self.mine as usize].get() };
        value.as_ref().expect("the reader only ever gets places that were filled")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_no_alloc::assert_no_alloc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn never_half_never_back_never_frees_on_the_reader() {
        let (tx, mut rx) = shared(vec![0u64; 512]);
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let reader = std::thread::spawn(move || {
            assert_no_alloc(|| {
                let (mut last, mut seen) = (0, 0u64);
                loop {
                    let end = done.load(Acquire);
                    let v = rx.get();
                    let first = v[0];
                    assert!(v.iter().all(|x| *x == first), "half a value");
                    assert!(first >= last, "went back");
                    seen += (first != last) as u64;
                    last = first;
                    if end {
                        return (last, seen);
                    }
                }
            })
        });
        let writers: Vec<_> = (0..2).map(|_| tx.clone()).collect();
        for i in 1..=40_000u64 {
            writers[i as usize % 2].publish(vec![i; 512]);
        }
        stop.store(true, Release);
        let (last, seen) = reader.join().unwrap();
        assert_eq!(last, 40_000, "the newest one arrives");
        assert!(seen > 10);
    }

    #[test]
    fn current_waits_for_refresh_and_nothing_leaks() {
        let item = Arc::new(1);
        let (tx, mut rx) = shared(item.clone());
        tx.publish(Arc::new(2));
        assert_eq!(**rx.current(), 1);
        assert!(rx.refresh() && !rx.refresh());
        assert_eq!(**rx.current(), 2);
        for i in 3..9 {
            tx.publish(Arc::new(i));
        }
        assert_eq!(**rx.get(), 8);
        assert_eq!(Arc::strong_count(&item), 1);
    }
}
