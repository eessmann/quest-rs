//! # PROTOTYPE: collective step interface shape (throwaway)
//!
//! Answers wayfinder ticket "Collective step: interface sketch against real call
//! sites" (eessmann/quest-rs#11): what shape should the collective step's
//! interface take at its call sites? Three candidates share one protocol engine
//! ([`protocol`]) over an in-process MPI stand-in ([`sim`]):
//!
//! - **A, closure-scoped step** ([`scoped`]): `comm.step(op, touches, |step| { …; step.commit(a, effect) })`
//! - **B, type-state session** ([`session`]): `let s = comm.begin(op, touches); …; s.admit(a)?.effect(…)`
//! - **C, lazy builder** ([`builder`]): `comm.step_builder(op, touches).admit(…).then(…).commit(…)`
//!
//! [`sites`] rewrites `state_vector`, `prepare` and matching-LCU preparation (plus
//! `project`, a `&mut self` call site) once per shape. `cargo run` drives them
//! through the contract's scenarios on four simulated ranks.
//!
//! ## What the type checker rules out
//!
//! **A: a step cannot leave its closure**, so there is no handle to forget:
//! ```compile_fail,E0521
//! use collective_step_shape::{protocol::Rejection, sim::{Comm, Operation, World}};
//! let comm = Comm::new(0, World::new(1));
//! let mut escaped = None;
//! let _: Result<(), Rejection> = comm.step(Operation::StateVector, &[], |step| {
//!     escaped = Some(step);
//!     unreachable!()
//! });
//! ```
//!
//! **A: admission cannot end without committing or failing.** Only `commit` makes
//! the token the closure must return:
//! ```compile_fail,E0308
//! use collective_step_shape::{protocol::Rejection, sim::{Comm, Operation, World}};
//! let comm = Comm::new(0, World::new(1));
//! let _: Result<(), Rejection> = comm.step(Operation::StateVector, &[], |_step| Ok(()));
//! ```
//!
//! **C: admission and effect cannot borrow the same state shared and mutable**,
//! because every phase closure is alive until `commit` runs them:
//! ```compile_fail,E0500
//! use collective_step_shape::{domain::*, sim::Operation};
//! fn project(register: &mut CollectiveRegister<'_, '_>, qubit: usize) -> Result<()> {
//!     let env = register.environment;
//!     env.comm
//!         .step_builder(Operation::Project, &[register.id])
//!         .admit(|_ctx| -> Result<_> { register.inner.check_qubit(qubit) })
//!         .commit(|qubit, _| apply_qubit_projector(register.inner.pin(), qubit, 1, env.comm))
//! }
//! ```
//!
//! **B: nothing stops a session from being forgotten.** This compiles; the
//! scenario "B leaks its session" shows what peers then see:
//! ```no_run
//! use collective_step_shape::sim::{Comm, Operation, World};
//! let comm = Comm::new(0, World::new(2));
//! let session = comm.begin(Operation::StateVector, &[]);
//! std::mem::forget(session);
//! ```
pub mod builder;
pub mod domain;
pub mod protocol;
pub mod scoped;
pub mod session;
pub mod sim;
pub mod sites;
