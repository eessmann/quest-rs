//! PROTOTYPE: throwaway interface sketch for the preparation **ledger** and **stamp**.
//! Lives only on branch `prototype/preparation-shape`; never merged.
//!
//! Question ([Preparation ledger and stamp: interface sketch against real call sites]
//! (https://github.com/eessmann/quest-rs/issues/24)): what shape should the ledger's and
//! the stamp's interfaces take at their call sites?
//!
//! # Compile checks
//!
//! A run token cannot be forged outside the module that mints it (design A):
//! ```compile_fail,E0451
//! # use preparation_shape::a_requests::RunToken;
//! fn forge<'env>(env: &'env preparation_shape::domain::RuntimeResources) -> RunToken<'env> {
//!     RunToken { environment: env, width: 3, density: false }
//! }
//! ```
//!
//! Nor copied, so a stale one cannot be kept for a later run:
//! ```compile_fail,E0599
//! # use preparation_shape::a_requests::RunToken;
//! fn keep(token: RunToken<'_>) -> (RunToken<'_>, RunToken<'_>) { (token.clone(), token) }
//! ```
//!
//! The token borrows neither the register nor the owner: an effect holds `&mut` on both beside it.
//! ```
//! # use preparation_shape::{domain::*, a_requests::*, sites::a::*};
//! fn effect<'env>(region: &mut PreparedRegion<'env>, register: &mut Register<'env, StateVector>) -> Result<()> {
//!     let token = region.admit_run(register.shape(), &Fingerprint::GOOD)?;
//!     region.run_admitted(register, &token)?;          // &mut region, &mut register, &token
//!     region.run_admitted(register, &token)            // and again: parts of a tree take &RunToken
//! }
//! ```
//!
//! Design B's branded token cannot leave its closure:
//! ```compile_fail,E0521
//! # use preparation_shape::{domain::*, b_visitor::*};
//! fn leak<'env>(stamp: &Stamp<'env>) {
//!     let mut out = None;
//!     stamp.run(None, None, || Ok(()), |token| { out = Some(token); }).unwrap();
//! }
//! ```
//!
//! A measured entry cannot be built without the value it charges for, and its charge
//! drops with the value (design A): there is no public `Measured { .. }`.
//! ```compile_fail,E0451
//! # use preparation_shape::{domain::*, a_requests::*};
//! fn charge<'env>(r: Reservation<'env>) -> Measured<'env, Vec<u8>> { Measured { value: Vec::new(), reservation: r } }
//! ```
pub mod a_requests;
pub mod b_visitor;
pub mod c_shell;
pub mod domain;
pub mod sites;
pub mod step;
