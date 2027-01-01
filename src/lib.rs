//! A job queue for one Mac. See the README for what it does.

pub mod asking;
pub mod clean;
pub mod cli;
pub mod client;
pub mod command;
pub mod comments;
pub mod config;
#[cfg(test)]
mod config_tests;
pub mod core;
pub mod daemon;
pub mod files;
pub mod folder;
pub mod load;
pub mod logbook;
pub mod mac;
pub mod mcp;
pub mod name;
pub mod paths;
pub mod patient;
pub mod ports;
pub mod proto;
pub mod rebuild;
pub mod runner;
pub mod sched;
pub mod settings;
pub mod setup;
pub mod shown;
pub mod spare;
pub mod sqlite;
#[cfg(test)]
mod testing;
pub mod watchdog;
