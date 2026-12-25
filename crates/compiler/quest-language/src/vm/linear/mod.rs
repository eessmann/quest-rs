//! PROTOTYPE, throwaway: can linear qubit values carry what today's SSA expresses?
//! See <https://github.com/eessmann/quest-rs/issues/115>. Never merge this module.
#![allow(warnings, clippy::all, clippy::pedantic, clippy::nursery, clippy::restriction)]
pub mod facts;
pub mod harness;
pub mod ir;
pub mod mutate;
pub mod promote;
pub mod run;
pub mod schedule;
pub mod show;
pub mod verify;
