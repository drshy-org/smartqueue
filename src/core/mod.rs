//! Rules only. Nothing in here reads a clock, a file or the operating system:
//! facts go in, decisions come out, so every branch can be tested with made-up
//! numbers.

pub mod admission;
pub mod advice;
pub mod crashes;
pub mod gpu;
pub mod load;
pub mod model;
pub mod order;
pub mod pressure;
pub mod reconcile;
pub mod rules;
pub mod shares;
pub mod state;
pub mod units;
pub mod victim;

#[cfg(test)]
mod oracle_tests;
#[cfg(test)]
pub mod reconcile_tests;
