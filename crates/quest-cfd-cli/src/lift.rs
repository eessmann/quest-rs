//! Lift selection for the commands that build a history.
/// Lift selection; Carleman introduces a separately assessed order truncation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum LiftKind {
	/// Configuration-space Koopman-von Neumann generator.
	#[default]
	Kvn,
	/// All normalized symmetric monomials through the requested order.
	Carleman,
}
