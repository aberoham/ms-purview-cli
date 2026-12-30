//! The library behind the `purview` binary. It exists for the binary and its
//! tests and is not a stable API. `cli::execute_with` and `env::Env` are the
//! in-process test harness.

pub mod auth;
pub mod cli;
pub mod commands;
pub mod config;
pub mod download;
pub mod env;
pub mod error;
pub mod export;
pub mod graph;
pub mod holds;
pub mod kql;
pub mod model;
pub mod msg;
pub mod naming;
pub mod origin;
pub mod output;
pub mod panics;
pub mod poll;
pub mod pst;
pub mod redact;
pub mod report;
pub mod routes;
pub mod safety;
pub mod secrets;
pub mod sources;
pub mod token;
pub mod trace;
pub mod zipread;
