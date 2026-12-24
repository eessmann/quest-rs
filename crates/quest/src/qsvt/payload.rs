//! A composite's common input: the exact semantic values and the deterministic cache
//! topology of every program it prepares.
use super::stages::Plans;
use crate::{
	Complex64, Result,
	collective::{CommonInput, Step, payload},
	environment::RuntimeResources,
};
use quest_compile::{QuantumRegionBuilder, RegionPlan};
use quest_qsvt::encoding::{
	LogicalSpace, OracleUnitarityEvidence, ProjectedEncoding, Projection, ProjectionSpace,
	ProjectorKind,
};
use quest_qsvt::transform::{Route, ValidatedTransform};

/// The transform, the lowered `plans` that will run and an overlap's input and reference
/// vectors must be equal on every rank. A single process never encodes them.
pub fn require_equal<S: ?Sized>(
	step: &mut Step<'_, S>,
	resources: &RuntimeResources,
	transform: &ValidatedTransform,
	plans: &Plans,
	vectors: Option<[&[Complex64]; 2]>,
) -> Result<()> {
	let limit = resources
		.memory_budget()
		.bytes()
		.saturating_sub(resources.allocated_bytes());
	payload::require_equal(step, |sink| {
		let mut out = Encoder { sink, limit };
		out.transform(transform)?;
		for plan in plans.iter() {
			out.plan(plan)?;
		}
		out.present(vectors.is_some());
		for values in vectors.into_iter().flatten() {
			out.word(values.len());
			for &value in values {
				out.complex(value);
			}
		}
		Ok(())
	})
}
struct Encoder<'s, 'd> {
	sink: &'s mut CommonInput<'d>,
	/// Bounds each plan's identity tables.
	limit: usize,
}
impl Encoder<'_, '_> {
	/// Everything but the main program and its continuation, which their plans carry.
	fn transform(&mut self, transform: &ValidatedTransform) -> Result<()> {
		self.word(2);
		self.word(match transform.route() {
			Route::Standard => 0,
			Route::DirectHermitian => 1,
			Route::HermitianizedFull => 2,
			Route::HermitianizedEven => 3,
			Route::HermitianizedOdd => 4,
			Route::MultiplicationEven => 5,
			Route::MultiplicationOdd => 6,
		});
		self.blob(transform.convention().as_bytes());
		self.word(transform.degree());
		self.real(transform.normalization().get());
		self.word(transform.operands().num_qubits());
		self.word(transform.operands().num_idle_high_qubits());
		self.words(transform.operands().source());
		self.word(transform.operands().response());
		self.present(transform.operands().auxiliary().is_some());
		if let Some(q) = transform.operands().auxiliary() {
			self.word(q);
		}
		let queries = transform.query_counts();
		for n in [
			queries.semantic,
			queries.source_forward,
			queries.source_adjoint,
			queries.retained_oracle_calls,
		] {
			self.word(n);
		}
		let evidence = transform.evidence();
		for value in [
			evidence.whole_oracle_hermiticity_residual,
			evidence.projector_agreement_residual,
		] {
			self.present(value.is_some());
			if let Some(value) = value {
				self.real(value);
			}
		}
		self.real(evidence.phase_conversion_roundoff_estimate);
		self.projection(transform.input());
		// A bridge and a continuation program always come together.
		self.present(transform.bridge().is_some());
		if let Some(p) = transform.bridge() {
			self.projection(p);
		}
		self.projection(transform.output());
		self.encoding(transform.encoding())
	}
	fn encoding(&mut self, encoding: &ProjectedEncoding) -> Result<()> {
		// The source encoding is retained even when a degree-zero program does not
		// invoke it. Include its source body, interface representations and premise.
		self.space(encoding.left());
		self.space(encoding.right());
		self.real(encoding.normalization().get());
		match encoding.unitarity_evidence() {
			OracleUnitarityEvidence::Measured { residual } => {
				self.word(0);
				self.real(*residual);
			}
			OracleUnitarityEvidence::Assumed(premise) => {
				self.word(1);
				self.blob(premise.description().as_bytes());
			}
		}
		let mut source = QuantumRegionBuilder::new(encoding.num_qubits(), 0)?;
		let targets = (0..encoding.num_qubits())
			.map(|q| source.qubit(q))
			.collect::<quest_compile::Result<Vec<_>>>()?;
		source.oracle(encoding.oracle(), &targets, &[])?;
		self.plan(&source.finish()?.bind(&[])?.plan()?)
	}
	fn word(&mut self, n: usize) {
		self.sink.write_word(n);
	}
	fn present(&mut self, present: bool) {
		self.word(usize::from(present));
	}
	fn real(&mut self, value: f64) {
		self.sink.write_float(value);
	}
	fn complex(&mut self, value: Complex64) {
		self.real(value.re);
		self.real(value.im);
	}
	fn blob(&mut self, bytes: &[u8]) {
		self.word(bytes.len());
		self.sink.write_bytes(bytes);
	}
	fn words(&mut self, values: &[usize]) {
		self.word(values.len());
		for &v in values {
			self.word(v);
		}
	}
	fn matrix(&mut self, matrix: faer::MatRef<'_, Complex64>) {
		self.word(matrix.nrows());
		self.word(matrix.ncols());
		for row in 0..matrix.nrows() {
			for col in 0..matrix.ncols() {
				self.complex(matrix[(row, col)]);
			}
		}
	}
	fn plan(&mut self, plan: &RegionPlan) -> Result<()> {
		payload::encode(plan, self.limit, self.sink)
	}
	fn space<S>(&mut self, space: &LogicalSpace<S>) {
		self.real(space.construction_residual());
		self.word(space.physical_dimension());
		self.word(space.logical_dimension());
		// Representation controls native allocation even when projectors agree.
		match space.kind() {
			ProjectorKind::Coordinates(indices) => {
				self.word(0);
				self.words(indices);
			}
			ProjectorKind::Compact {
				fixed_mask,
				fixed_value,
				logical_range,
			} => {
				self.word(3);
				self.word(*fixed_mask);
				self.word(*fixed_value);
				self.word(logical_range.start);
				self.word(logical_range.end);
			}
			ProjectorKind::Isometry => self.word(1),
			ProjectorKind::Dense(matrix) => {
				self.word(2);
				self.matrix(matrix.as_ref().as_ref());
			}
		}
		self.word(usize::from(space.dense_isometry().is_some()));
		if let Some(matrix) = space.dense_isometry() {
			self.matrix(matrix);
		}
	}
	fn projection(&mut self, p: &Projection) {
		self.words(p.targets());
		self.word(p.controls().len());
		for c in p.controls() {
			self.word(c.qubit);
			self.word(usize::from(c.value));
		}
		match p.space() {
			ProjectionSpace::Left(space) => {
				self.word(0);
				self.space(space);
			}
			ProjectionSpace::Right(space) => {
				self.word(1);
				self.space(space);
			}
			ProjectionSpace::Joint { left, right } => {
				self.word(2);
				self.space(left);
				self.space(right);
			}
		}
	}
}
