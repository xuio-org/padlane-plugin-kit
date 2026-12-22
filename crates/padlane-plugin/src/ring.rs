//! A fixed queue from one thread to one other thread. Never waits and never allocates after `ring()`.
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicUsize, Ordering::*};
use std::sync::Arc;

struct Inner<T> {
    slots: Box<[UnsafeCell<MaybeUninit<T>>]>,
    /// Items ever taken and ever put. The difference is how many are waiting.
    taken: AtomicUsize,
    put: AtomicUsize,
}

// SAFETY: a slot is touched by one side at a time: by the sender while it is outside taken..put, by the
// receiver while it is inside. The Release store of a counter hands the slot over to the other side.
unsafe impl<T: Send> Send for Inner<T> {}
unsafe impl<T: Send> Sync for Inner<T> {}

impl<T> Drop for Inner<T> {
    fn drop(&mut self) {
        for i in *self.taken.get_mut()..*self.put.get_mut() {
            let slot = i % self.slots.len();
            // SAFETY: taken..put are exactly the slots that hold a value, and nobody else is left.
            unsafe { self.slots[slot].get_mut().assume_init_drop() };
        }
    }
}

/// The sending end of a [`ring`].
pub struct Sender<T>(Arc<Inner<T>>);
/// The receiving end of a [`ring`].
pub struct Receiver<T>(Arc<Inner<T>>);

/// A queue with room for `size` items.
pub fn ring<T: Send>(size: usize) -> (Sender<T>, Receiver<T>) {
    let slots = (0..size.max(1)).map(|_| UnsafeCell::new(MaybeUninit::uninit())).collect();
    let inner = Arc::new(Inner { slots, taken: AtomicUsize::new(0), put: AtomicUsize::new(0) });
    (Sender(inner.clone()), Receiver(inner))
}

impl<T: Send> Sender<T> {
    /// Puts an item in, or gives it back when the queue is full.
    pub fn push(&mut self, item: T) -> Result<(), T> {
        let r = &*self.0;
        let put = r.put.load(Relaxed);
        if put - r.taken.load(Acquire) == r.slots.len() {
            return Err(item);
        }
        // SAFETY: the slot is outside taken..put and `&mut self` makes this the only sender.
        unsafe { (*r.slots[put % r.slots.len()].get()).write(item) };
        r.put.store(put + 1, Release);
        Ok(())
    }
}

impl<T: Send> Receiver<T> {
    /// The oldest item, if there is one.
    pub fn pop(&mut self) -> Option<T> {
        let r = &*self.0;
        let taken = r.taken.load(Relaxed);
        if taken == r.put.load(Acquire) {
            return None;
        }
        // SAFETY: the slot is inside taken..put and `&mut self` makes this the only receiver.
        let item = unsafe { (*r.slots[taken % r.slots.len()].get()).assume_init_read() };
        r.taken.store(taken + 1, Release);
        Some(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_order_across_threads_and_drops_the_rest() {
        let (mut tx, mut rx) = ring::<u32>(8);
        let t = std::thread::spawn(move || {
            for i in 0..50_000 {
                while tx.push(i).is_err() {
                    std::thread::yield_now();
                }
            }
        });
        for i in 0..50_000 {
            let got = loop {
                match rx.pop() {
                    Some(v) => break v,
                    None => std::thread::yield_now(),
                }
            };
            assert_eq!(got, i);
        }
        t.join().unwrap();

        let item = Arc::new(());
        let (mut tx, rx) = ring(2);
        assert!(tx.push(item.clone()).is_ok() && tx.push(item.clone()).is_ok());
        assert!(tx.push(item.clone()).is_err(), "full");
        drop((tx, rx));
        assert_eq!(Arc::strong_count(&item), 1);
    }
}
