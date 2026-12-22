//! VST3 plugins in Rust: shell, parameters, state, bar clock.

pub mod clock;
pub mod guard;
pub mod ring;
pub mod shared;
pub mod transport;
pub mod worker;

#[cfg(all(test, debug_assertions))]
#[global_allocator]
static ALLOC: guard::AudioAlloc = guard::AudioAlloc;
