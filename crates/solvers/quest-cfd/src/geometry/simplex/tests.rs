#[cfg(test)]
mod retained_source_tests {
	use crate::{
		CfdError,
		geometry::{
			box_geometry::BoxGeometry,
			simplex::{BoxBoundary, SimplexBdm},
		},
		readout::physical_observation::{
			PhysicalObservableKind, PhysicalObservableLimits, PreparedPhysicalObservable,
		},
	};
	#[test]
	#[allow(
		clippy::panic_in_result_fn,
		reason = "Assertions verify bounded source-capacity admission"
	)]
	fn excess_simplex_chart_capacity_is_rejected_by_capture_admission() -> Result<(), CfdError> {
		let mut model =
			SimplexBdm::box_mesh(BoxGeometry::new(2, 1, 1., BoxBoundary::Periodic)?, 0.02)?;
		let base = PreparedPhysicalObservable::simplex(
			&model,
			PhysicalObservableKind::Enstrophy,
			PhysicalObservableLimits::default(),
		)?;
		assert_eq!(
			base.resources().borrowed_source_bytes,
			model.retained_bytes()?
		);
		let previous_bytes = model.retained_bytes()?;
		let previous_capacity = model.chart[0].capacity();
		model.chart[0]
			.try_reserve_exact(100_000)
			.map_err(|_| CfdError::InvalidInput("test capacity allocation"))?;
		assert_eq!(
			model.retained_bytes()? - previous_bytes,
			8 * (model.chart[0].capacity() - previous_capacity)
		);
		assert!(
			PreparedPhysicalObservable::simplex(
				&model,
				PhysicalObservableKind::Enstrophy,
				PhysicalObservableLimits {
					max_prepare_bytes: base.resources().prepare_peak_bytes + 1024,
					..Default::default()
				}
			)
			.is_err()
		);
		Ok(())
	}
}
