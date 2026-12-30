//! Chaperone's ledger and engine, and the deadline-bounded child processes
//! (git, daisy-cli) the CLI uses. No CLI, no terminal I/O, no
//! home directory.

pub mod backend;
pub mod bots;
pub mod card;
pub mod cases;
pub mod checks;
pub mod child;
pub mod comments;
pub mod cursor;
pub mod decide;
pub mod decisions;
mod engine;
pub mod explain;
pub mod extra;
pub mod full_send;
pub mod git;
pub mod github;
pub mod holds;
pub mod ledger;
pub mod merge;
pub mod merged_ci;
pub mod orchestrators;
pub mod overlap;
pub mod pipeline;
pub mod plan;
pub mod procs;
pub mod questions;
pub mod queue;
pub mod review;
pub mod risk;
pub mod room;
pub mod runner;
pub mod said;
pub mod slot;
pub mod spec;
pub mod stats;
pub mod steps;
pub mod suites;
pub mod test_changes;
pub mod tidy;
pub mod unreliable;
pub mod usage;
pub mod verdict;
pub mod why;
pub mod work;
