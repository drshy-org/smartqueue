//! The real implementations, for macOS on Apple silicon.

pub mod awake;
mod cf;
pub mod clock;
pub mod disk;
pub mod exec;
pub mod gpu;
pub(crate) mod helper;
pub mod load;
pub mod lock;
pub mod memory;
pub mod open;
pub mod others;
pub mod proc;
pub mod shared;
pub mod signal;
pub mod spawn;
pub mod sys;
