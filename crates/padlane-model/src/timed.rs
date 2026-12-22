//! What waits for a position of the song. The control side puts it in, the audio thread takes it out and acts.
//! Everything here is atomics of a fixed size: nobody waits and nothing is allocated.
use crate::{Code, Id, PluginError};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

/// So many things of one instance can wait for a beat at the same time.
pub const MAX_TIMED: usize = 64;

/// Something that was sent ahead, for the audio thread. See [`Store::take_timed`](crate::Store::take_timed).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timed {
    pub id: Id,
    /// The position in beats (quarter notes) at which it acts.
    pub beat: f64,
    pub(crate) what: What,
    /// What was sent before the last [`Queue::drop_all`] is void.
    epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum What {
    Set(f64),
    Trigger,
    /// The finger as it was when this was sent: it counts only if nobody let go of it since.
    Hold { finger: usize, turn: u64, on: bool },
}

/// Somebody who holds something and has more waiting. Bit 0: it holds now. Above: how often it let go at once.
#[derive(Default)]
struct Finger {
    state: AtomicU64,
    /// How many of its presses and releases wait.
    waiting: AtomicU32,
}

pub(crate) struct Queue {
    /// Id and kind, beat, value or turn, epoch.
    slots: [[AtomicU64; 4]; MAX_TIMED],
    put: AtomicUsize,
    taken: AtomicUsize,
    /// Places in use, also by what the audio thread took and still keeps.
    used: AtomicUsize,
    epoch: AtomicU64,
    fingers: [Finger; MAX_TIMED],
}

impl Queue {
    pub fn new() -> Self {
        Queue {
            slots: std::array::from_fn(|_| Default::default()),
            put: AtomicUsize::new(0),
            taken: AtomicUsize::new(0),
            used: AtomicUsize::new(0),
            epoch: AtomicU64::new(0),
            fingers: std::array::from_fn(|_| Finger::default()),
        }
    }

    // ---- control side, one at a time ----

    /// Are there places for `n` more?
    pub fn room(&self, n: usize) -> Result<(), PluginError> {
        if self.used.load(Acquire) + n <= MAX_TIMED {
            return Ok(());
        }
        Err(PluginError::new(Code::Busy, format!("{MAX_TIMED} things wait for a beat already. No more fit.")))
    }

    /// Only after [`room`](Self::room) said yes.
    pub fn put(&self, id: Id, beat: f64, what: What) {
        let (kind, x) = match what {
            What::Set(v) => (0, v.to_bits()),
            What::Trigger => (1, 0),
            What::Hold { finger, turn, on } => {
                self.fingers[finger].waiting.fetch_add(1, AcqRel);
                (2 | (on as u64) << 2 | (finger as u64) << 8, turn)
            }
        };
        self.used.fetch_add(1, AcqRel);
        let put = self.put.load(Relaxed);
        let words = [kind | (id.0 as u64) << 32, beat.to_bits(), x, self.epoch.load(Acquire)];
        for (slot, w) in self.slots[put % MAX_TIMED].iter().zip(words) {
            slot.store(w, Relaxed);
        }
        self.put.store(put + 1, Release);
    }

    /// Everything that waits is void. The audio thread clears it away with its next block.
    pub fn drop_all(&self) {
        self.epoch.fetch_add(1, AcqRel);
    }

    /// Nothing of this finger waits, so the audio thread won't touch it.
    pub fn is_idle(&self, finger: usize) -> bool {
        self.fingers[finger].waiting.load(Acquire) == 0
    }
    pub fn is_on(&self, finger: usize) -> bool {
        self.fingers[finger].state.load(Acquire) & 1 == 1
    }
    pub fn turn(&self, finger: usize) -> u64 {
        self.fingers[finger].state.load(Acquire) >> 1
    }
    /// For a finger that is idle.
    pub fn start(&self, finger: usize, on: bool) {
        self.fingers[finger].state.store(on as u64, Release);
    }
    /// Presses at once. True if it didn't hold before.
    pub fn press(&self, finger: usize) -> bool {
        self.fingers[finger].state.fetch_or(1, AcqRel) & 1 == 0
    }
    /// Lets go at once, and what waits for this finger is void. True if it held.
    pub fn let_go(&self, finger: usize) -> bool {
        let next = |s: u64| Some(((s >> 1) + 1) << 1);
        self.fingers[finger].state.fetch_update(AcqRel, Acquire, next).is_ok_and(|s| s & 1 == 1)
    }

    // ---- audio thread ----

    pub fn take(&self) -> Option<Timed> {
        let taken = self.taken.load(Relaxed);
        if taken == self.put.load(Acquire) {
            return None;
        }
        let [head, beat, x, epoch] = std::array::from_fn(|i| self.slots[taken % MAX_TIMED][i].load(Relaxed));
        self.taken.store(taken + 1, Release);
        let what = match head & 3 {
            0 => What::Set(f64::from_bits(x)),
            1 => What::Trigger,
            _ => What::Hold { finger: (head >> 8) as usize & 0xff, turn: x, on: head & 4 != 0 },
        };
        Some(Timed { id: Id((head >> 32) as u32), beat: f64::from_bits(beat), what, epoch })
    }

    pub fn is_void(&self, t: &Timed) -> bool {
        let let_go = matches!(t.what, What::Hold { finger, turn, .. } if self.turn(finger) != turn);
        let_go || t.epoch != self.epoch.load(Acquire)
    }

    /// The finger presses or lets go, unless it let go at once in the meantime. True if that changed something.
    pub fn turn_finger(&self, finger: usize, turn: u64, on: bool) -> bool {
        let (from, to) = (turn << 1 | !on as u64, turn << 1 | on as u64);
        self.fingers[finger].state.compare_exchange(from, to, AcqRel, Acquire).is_ok()
    }

    /// It acted or is void: its place is free again.
    pub fn free(&self, t: &Timed) {
        if let What::Hold { finger, .. } = t.what {
            self.fingers[finger].waiting.fetch_sub(1, AcqRel);
        }
        self.used.fetch_sub(1, AcqRel);
    }
}
