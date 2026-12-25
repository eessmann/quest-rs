//! The case catalogue: one request is admitted once, then assembled and integrated.
#![allow(
	clippy::unwrap_used,
	clippy::arithmetic_side_effects,
	clippy::float_cmp,
	clippy::indexing_slicing,
	clippy::panic,
	reason = "Fixed small cases and literal expectations"
)]
use quest_cfd::{
	CfdError,
	cases::{
		AdmittedCase, BoxObservables, BoxPressure, Case, CaseId, CaseObservables, CaseRequest,
		ReferenceRequest,
	},
	geometry::cylinder::CylinderMesh,
};
use quest_mathcore::multivariate::PolynomialLimits;

/// Every case the catalogue can execute.
const ADMISSIBLE: [CaseId; 9] = [
	CaseId::Smoke,
	CaseId::Burgers,
	CaseId::Kdv,
	CaseId::Airy,
	CaseId::Tgv2d,
	CaseId::Tgv3d,
	CaseId::Cavity2d,
	CaseId::Cavity3d,
	CaseId::Shedding2d,
];

/// Every case at every order it supports.
const ORDERS: [(CaseId, &[usize]); 9] = [
	(CaseId::Smoke, &[1]),
	(CaseId::Burgers, &[1, 2]),
	(CaseId::Kdv, &[2, 3]),
	(CaseId::Airy, &[2, 3]),
	(CaseId::Tgv2d, &[1, 2]),
	(CaseId::Tgv3d, &[1, 2]),
	(CaseId::Cavity2d, &[1, 2]),
	(CaseId::Cavity3d, &[1, 2]),
	(CaseId::Shedding2d, &[1]),
];

const fn with_order(id: CaseId, order: usize) -> CaseRequest {
	CaseRequest {
		order: Some(order),
		..CaseRequest::new(id)
	}
}

#[test]
fn admission_fills_in_every_default_and_leaves_inapplicable_parameters_out() {
	for id in ADMISSIBLE {
		let expected = match id {
			CaseId::Smoke => CaseRequest {
				order: Some(1),
				reynolds: Some(100),
				..CaseRequest::new(id)
			},
			CaseId::Burgers => CaseRequest {
				order: Some(1),
				cells: Some(4),
				amplitude: Some(0.01),
				..CaseRequest::new(id)
			},
			CaseId::Kdv | CaseId::Airy => CaseRequest {
				order: Some(2),
				cells: Some(4),
				amplitude: Some(0.05),
				..CaseRequest::new(id)
			},
			CaseId::Shedding2d | CaseId::Shedding3d => CaseRequest {
				order: Some(1),
				reynolds: Some(100),
				cylinder: Some(CylinderMesh {
					sectors: 4,
					layers: 1,
				}),
				..CaseRequest::new(id)
			},
			CaseId::Tgv2d | CaseId::Tgv3d | CaseId::Cavity2d | CaseId::Cavity3d => CaseRequest {
				order: Some(1),
				reynolds: Some(100),
				mesh: Some(1),
				..CaseRequest::new(id)
			},
		};
		let admitted = CaseRequest::new(id).admit().unwrap();
		assert_eq!(*admitted.request(), expected);
		let line = matches!(id, CaseId::Burgers | CaseId::Kdv | CaseId::Airy);
		let defaults = admitted.reference_defaults();
		assert_eq!(
			(defaults.dt.to_bits(), defaults.steps, defaults.max_work),
			(
				if line { 0.0001_f64 } else { 0.001 }.to_bits(),
				if line { 1000 } else { 1 },
				1_000_000_000
			)
		);
	}
}

#[test]
fn every_inapplicable_parameter_is_rejected_by_name() {
	type Set = fn(&mut CaseRequest);
	let parameters: [(&str, Set); 5] = [
		("reynolds", |r| r.reynolds = Some(100)),
		("mesh", |r| r.mesh = Some(2)),
		("cells", |r| r.cells = Some(4)),
		("amplitude", |r| r.amplitude = Some(0.01)),
		("cylinder", |r| r.cylinder = Some(CylinderMesh::default())),
	];
	for id in ADMISSIBLE {
		let applicable: &[&str] = match id {
			CaseId::Smoke => &["reynolds"],
			CaseId::Burgers | CaseId::Kdv | CaseId::Airy => &["cells", "amplitude"],
			CaseId::Shedding2d | CaseId::Shedding3d => &["reynolds", "cylinder"],
			CaseId::Tgv2d | CaseId::Tgv3d | CaseId::Cavity2d | CaseId::Cavity3d => {
				&["reynolds", "mesh"]
			}
		};
		for (name, set) in parameters {
			let mut request = CaseRequest::new(id);
			set(&mut request);
			if applicable.contains(&name) {
				assert!(request.admit().is_ok(), "{id} takes {name}");
				continue;
			}
			let error = request.admit().unwrap_err();
			assert!(
				matches!(error, CfdError::InapplicableParameter { case, parameter }
					if case == id && parameter == name),
				"{id} {name}: {error}"
			);
			assert!(error.to_string().contains(name));
		}
	}
}

/// The parameter whose value a request was rejected for.
fn rejected_parameter(admitted: Result<AdmittedCase, CfdError>) -> &'static str {
	match admitted {
		Err(CfdError::InvalidParameter { parameter, .. }) => parameter,
		other => panic!("no parameter was rejected: {other:?}"),
	}
}

#[test]
fn unsupported_cases_orders_and_reynolds_numbers_are_rejected() {
	assert!(matches!(
		CaseRequest::new(CaseId::Shedding3d).admit(),
		Err(CfdError::Unsupported(_))
	));
	for (id, orders) in ORDERS {
		for order in 0..=4 {
			let admitted = with_order(id, order).admit();
			if orders.contains(&order) {
				assert!(admitted.is_ok(), "{id} order {order}");
			} else {
				assert_eq!(rejected_parameter(admitted), "order", "{id} order {order}");
			}
		}
	}
	let with_reynolds = |id, reynolds| CaseRequest {
		reynolds: Some(reynolds),
		..CaseRequest::new(id)
	};
	for (id, reynolds, frozen) in [
		(CaseId::Smoke, 0, false),
		(CaseId::Smoke, 37, true),
		(CaseId::Tgv2d, 1600, false),
		(CaseId::Tgv3d, 1600, true),
		(CaseId::Cavity2d, 400, false),
		(CaseId::Cavity3d, 1000, true),
		(CaseId::Shedding2d, 20, false),
	] {
		let admitted = with_reynolds(id, reynolds).admit();
		assert_eq!(admitted.is_ok(), frozen, "{id} Re {reynolds}");
		if !frozen {
			assert_eq!(rejected_parameter(admitted), "reynolds");
		}
	}
}

#[test]
fn malformed_values_are_rejected_at_admission() {
	let line = CaseRequest::new(CaseId::Burgers);
	let box_case = CaseRequest::new(CaseId::Cavity2d);
	let cylinder = |sectors, layers| CaseRequest {
		cylinder: Some(CylinderMesh { sectors, layers }),
		..CaseRequest::new(CaseId::Shedding2d)
	};
	for (request, parameter) in [
		(
			CaseRequest {
				cells: Some(0),
				..line
			},
			"cells",
		),
		(
			CaseRequest {
				amplitude: Some(f64::NAN),
				..line
			},
			"amplitude",
		),
		(
			CaseRequest {
				amplitude: Some(1.),
				..line
			},
			"amplitude",
		),
		(
			CaseRequest {
				amplitude: Some(f64::INFINITY),
				..CaseRequest::new(CaseId::Kdv)
			},
			"amplitude",
		),
		(
			CaseRequest {
				cells: Some(1),
				..CaseRequest::new(CaseId::Kdv)
			},
			"cells",
		),
		(
			CaseRequest {
				mesh: Some(0),
				..box_case
			},
			"mesh",
		),
		(
			CaseRequest {
				mesh: Some(u32::MAX),
				..CaseRequest::new(CaseId::Tgv3d)
			},
			"mesh",
		),
		(cylinder(3, 1), "cylinder_sectors"),
		(cylinder(65, 1), "cylinder_sectors"),
		(cylinder(4, 0), "cylinder_layers"),
		(cylinder(4, 9), "cylinder_layers"),
	] {
		assert_eq!(
			rejected_parameter(request.admit()),
			parameter,
			"{request:?}"
		);
	}
}

#[test]
fn case_names_round_trip() {
	for id in CaseId::ALL {
		assert_eq!(id.to_string().parse::<CaseId>().unwrap(), id);
	}
	assert_eq!("shedding2d".parse::<CaseId>().unwrap(), CaseId::Shedding2d);
	assert!(matches!(
		"unknown".parse::<CaseId>(),
		Err(CfdError::Unsupported(_))
	));
}

#[test]
fn admitted_dimensions_match_the_assembled_model() {
	for (id, orders) in ORDERS {
		for &order in orders {
			let admitted = with_order(id, order).admit().unwrap();
			let dimensions = admitted.dimensions();
			let case = admitted.assemble().unwrap();
			assert_eq!(
				dimensions.local_velocity - dimensions.constraint_rank,
				case.model().dimension(),
				"{id} order {order}"
			);
			assert_eq!(case.initial_state().len(), case.model().dimension());
		}
	}
	// Independent counts beyond what assembly admits: 2 triangles or 6 tetrahedra per square or
	// cube, with every facet normal and divergence row but one independent.
	for (id, order, mesh, expected) in [
		(CaseId::Tgv2d, 1, 100, (120_000, 79_999)),
		(CaseId::Tgv3d, 1, 100, (72_000_000, 41_999_999)),
	] {
		let dimensions = CaseRequest {
			mesh: Some(mesh),
			..with_order(id, order)
		}
		.admit()
		.unwrap()
		.dimensions();
		assert_eq!(
			(dimensions.local_velocity, dimensions.constraint_rank),
			expected
		);
	}
}

#[test]
fn cylinder_dimensions_follow_every_admitted_mesh() {
	for (sectors, layers) in [(4, 1), (8, 1), (12, 2), (5, 3)] {
		let admitted = CaseRequest {
			cylinder: Some(CylinderMesh { sectors, layers }),
			..CaseRequest::new(CaseId::Shedding2d)
		}
		.admit()
		.unwrap();
		let dimensions = admitted.dimensions();
		assert_eq!(
			dimensions.local_velocity - dimensions.constraint_rank,
			admitted.assemble().unwrap().model().dimension(),
			"{sectors} sectors, {layers} layers"
		);
	}
}

fn assemble(request: CaseRequest) -> Case {
	request.admit().unwrap().assemble().unwrap()
}

const fn steps(dt: f64, steps: u32) -> ReferenceRequest {
	ReferenceRequest {
		dt,
		steps,
		max_work: ReferenceRequest::DEFAULT_MAX_WORK,
	}
}

#[test]
fn every_reference_reports_what_it_integrated_and_admits_exactly_its_work() {
	for (id, orders) in ORDERS {
		for &order in orders {
			let case = assemble(with_order(id, order));
			let request = steps(1e-5, 2);
			let reference = case.reference(request).unwrap();
			assert_eq!(reference.case, id);
			assert_eq!(reference.physical_order, order);
			assert_eq!(
				(reference.dt.to_bits(), reference.steps),
				(1e-5_f64.to_bits(), 2)
			);
			assert!((reference.time - 2e-5).abs() < 1e-19);
			assert_eq!(reference.independent_dimension, case.model().dimension());
			assert!(reference.method.starts_with("classical RK4"));
			let work = 2 * case.model().work_per_step().unwrap();
			assert_eq!(reference.integration_modeled_work, work);
			assert_eq!(reference.integration_work_limit, request.max_work);
			assert_eq!(
				reference.final_state,
				case.model()
					.integrate(case.initial_state(), 1e-5, 2, work)
					.unwrap()
			);
			let limited = |max_work| {
				case.reference(ReferenceRequest {
					max_work,
					..request
				})
			};
			assert!(limited(work - 1).is_err(), "{id} order {order}");
			assert_eq!(limited(work).unwrap().integration_work_limit, work);
		}
	}
}

#[test]
fn malformed_steps_and_times_beyond_the_contract_are_rejected() {
	for id in ADMISSIBLE {
		let case = assemble(CaseRequest::new(id));
		for request in [
			steps(0., 1),
			steps(-0.001, 1),
			steps(f64::NAN, 1),
			steps(f64::INFINITY, 1),
			steps(0.001, 0),
		] {
			assert!(case.reference(request).is_err(), "{id} {request:?}");
		}
	}
	// The frozen windows end at t = 10, 20, 100, 100 and 8.
	for (id, end) in [
		(CaseId::Tgv2d, 10.),
		(CaseId::Tgv3d, 20.),
		(CaseId::Cavity2d, 100.),
		(CaseId::Cavity3d, 100.),
		(CaseId::Shedding2d, 8.),
	] {
		let error = assemble(CaseRequest::new(id))
			.reference(steps(end * 1.001, 1))
			.unwrap_err();
		assert!(error.to_string().contains("window"), "{id}: {error}");
	}
}

#[test]
fn smoke_reference_loses_energy_and_recovers_its_pressure() {
	let reference = assemble(CaseRequest::new(CaseId::Smoke))
		.reference(steps(0.001, 10))
		.unwrap();
	let CaseObservables::Smoke(smoke) = reference.observables else {
		panic!("smoke observables")
	};
	// Half the squared norm of the initial (0.15, -0.1, 0.07, 0.11, -0.04).
	assert!(smoke.energy < 0.025_55 && smoke.energy > 0.025);
	assert!(smoke.pressure.momentum_residual < 1e-13);
	assert!(smoke.pressure.continuity_residual < 1e-13);
}

#[test]
fn burgers_reference_follows_the_cole_hopf_solution() {
	let observe = |order| {
		let admitted = with_order(CaseId::Burgers, order).admit().unwrap();
		let reference = admitted
			.assemble()
			.unwrap()
			.reference(admitted.reference_defaults())
			.unwrap();
		assert!((reference.time - 0.1).abs() < 1e-15);
		match reference.observables {
			CaseObservables::Burgers(burgers) => burgers,
			other => panic!("{other:?}"),
		}
	};
	let linear = observe(1);
	// Half the squared norm of 2πν a sin(πx), a = 0.01 decaying at rate νπ² with ν = 0.1.
	let pi = std::f64::consts::PI;
	let energy = |time: f64| {
		let amplitude = 2. * pi * 0.1 * 0.01 * (-0.1 * pi * pi * time).exp();
		0.25 * amplitude * amplitude
	};
	assert!((linear.initial_energy / energy(0.) - 1.).abs() < 0.02);
	assert!((linear.final_energy / energy(0.1) - 1.).abs() < 0.02);
	// Below a twentieth of the solution's own norm, and falling with the order.
	let norm = (2. * energy(0.1)).sqrt();
	assert!(linear.cole_hopf_l2_error < 0.06 * norm);
	assert!(observe(2).cole_hopf_l2_error < linear.cole_hopf_l2_error / 5.);
}

#[test]
fn kdv_and_airy_references_conserve_and_only_airy_has_an_analytic_error() {
	for id in [CaseId::Kdv, CaseId::Airy] {
		let mut errors = Vec::new();
		for order in [2, 3] {
			let reference = assemble(with_order(id, order))
				.reference(steps(0.0001, 1000))
				.unwrap();
			let CaseObservables::Kdv(observed) = reference.observables else {
				panic!("KdV observables")
			};
			// The squared norm of 0.05 cos x over one period, less its projection error.
			let energy = 0.05 * 0.05 * std::f64::consts::PI;
			assert!((observed.initial_energy / energy - 1.).abs() < 1e-3);
			assert!((observed.final_energy - observed.initial_energy).abs() < 1e-9);
			for (initial, last) in observed.initial_masses.iter().zip(observed.final_masses) {
				assert!((initial - last).abs() < 1e-13);
			}
			assert!(observed.auxiliary_l2_norm > 0.);
			assert_eq!(observed.airy_l2_error.is_some(), id == CaseId::Airy);
			errors.extend(observed.airy_l2_error);
		}
		if let [quadratic, cubic] = errors[..] {
			eprintln!("Airy errors {quadratic} {cubic}");
			assert!(quadratic < 0.2 * (0.05 * 0.05 * std::f64::consts::PI).sqrt());
			assert!(cubic < quadratic / 3.);
		}
	}
}

fn observe_box(id: CaseId, order: usize, mesh: u32) -> BoxObservables {
	let reference = assemble(CaseRequest {
		mesh: Some(mesh),
		..with_order(id, order)
	})
	.reference(steps(0.001, 2))
	.unwrap();
	match reference.observables {
		CaseObservables::Box(observed) => observed,
		other => panic!("{other:?}"),
	}
}

#[test]
fn taylor_green_reference_converges_to_the_decaying_vortex() {
	let coarse = observe_box(CaseId::Tgv2d, 1, 2);
	let fine = observe_box(CaseId::Tgv2d, 1, 4);
	let quadratic = observe_box(CaseId::Tgv2d, 2, 4);
	let errors = |observed: &BoxObservables| {
		(
			observed.analytic_velocity_error_l2.unwrap(),
			observed.analytic_pressure_error_l2.unwrap(),
		)
	};
	eprintln!(
		"{:?} {:?} {:?} energy {} enstrophy {}",
		errors(&coarse),
		errors(&fine),
		errors(&quadratic),
		quadratic.mean_kinetic_energy,
		quadratic.mean_enstrophy
	);
	assert!(errors(&fine).0 < errors(&coarse).0);
	assert!(errors(&fine).1 < errors(&coarse).1);
	assert!(errors(&quadratic).0 < errors(&fine).0 / 3.);
	assert!(errors(&quadratic).1 < errors(&fine).1);
	// (sin x cos y, -cos x sin y) has mean kinetic energy 1/4.
	assert!((quadratic.mean_kinetic_energy - 0.25).abs() < 0.01);
	assert!(matches!(fine.pressure, BoxPressure::Bdm1(_)));
	assert!(matches!(quadratic.pressure, BoxPressure::Bdm2(_)));
	assert!(quadratic.centerline_profiles.is_empty());
	let spatial = observe_box(CaseId::Tgv3d, 1, 1);
	assert_eq!(spatial.analytic_velocity_error_l2, None);
	assert_eq!(spatial.analytic_pressure_error_l2, None);
}

#[test]
fn cavity_references_probe_the_flow_the_lid_drives_from_rest() {
	for (id, order) in [
		(CaseId::Cavity2d, 1),
		(CaseId::Cavity2d, 2),
		(CaseId::Cavity3d, 1),
		(CaseId::Cavity3d, 2),
	] {
		let observed = observe_box(id, order, 1);
		assert!(observed.mean_kinetic_energy > 0.);
		assert!(observed.drift_l2 > 0.);
		let spatial = id == CaseId::Cavity3d;
		assert_eq!(observed.cavity_3d.is_some(), spatial);
		assert_eq!(observed.primary_vortex_candidate.is_some(), !spatial);
		// Eleven points on each of two centerlines, and an 11 by 11 midplane.
		assert_eq!(observed.centerline_profiles.len(), 22);
		assert_eq!(observed.midplane_samples.len(), 121);
		let depth = if spatial { 0.5 } else { 0. };
		let center = observed
			.midplane_samples
			.iter()
			.find(|probe| probe.point == [0.5, 0.5, depth])
			.unwrap();
		assert_eq!(center.velocity, observed.center_velocity);
		let residuals = match &observed.pressure {
			BoxPressure::Bdm1(p) => [p.momentum_residual, p.continuity_residual],
			BoxPressure::Bdm2(p) => [p.momentum_residual, p.continuity_residual],
		};
		assert!(residuals.iter().all(|&r| r < 1e-8), "{residuals:?}");
	}
}

#[test]
fn cylinder_reference_observes_its_own_final_state() {
	use quest_cfd::geometry::cylinder::CylinderFlow;
	let reference = assemble(CaseRequest::new(CaseId::Shedding2d))
		.reference(steps(1e-6, 2))
		.unwrap();
	let flow = CylinderFlow::new(100, CylinderMesh::default()).unwrap();
	let expected = flow
		.snapshot_at(&reference.final_state, reference.time)
		.unwrap();
	let CaseObservables::Cylinder(observed) = reference.observables else {
		panic!("cylinder observables")
	};
	assert_eq!(
		observed.drag_coefficient.to_bits(),
		expected.drag_coefficient.to_bits()
	);
	// F = C q D with q = 1/2, D = 0.1.
	assert!((observed.cylinder_force[0] / 0.05 - observed.drag_coefficient).abs() < 1e-9);
	assert!((observed.cylinder_force[1] / 0.05 - observed.lift_coefficient).abs() < 1e-9);
	assert!(observed.drag_coefficient > 0.);
	assert!(observed.pressure_difference > 0.);
	assert!(observed.boundary_residual < 1e-8);
}

#[test]
fn every_polynomial_ode_agrees_with_its_drift_on_probe_states() {
	// The allowance of a command-line build; the 31 coordinates of the Taylor-Green cube need it.
	let limits = PolynomialLimits {
		max_bytes: 1 << 28,
		..PolynomialLimits::default()
	};
	for (id, orders) in ORDERS {
		for &order in orders {
			let case = assemble(with_order(id, order));
			let model = case.model();
			let product = case.polynomial_ode(limits);
			// Two quadratic cubes stay unchecked. The Taylor-Green cube has 85 coordinates, and
			// extraction takes at most 64 whatever its limits. The cavity's 49 fit with 16 times
			// the default work, but extracting them takes about 24 s in a debug build.
			if order == 2 && matches!(id, CaseId::Tgv3d | CaseId::Cavity3d) {
				assert!(product.is_err());
				continue;
			}
			let ode = product.unwrap().ode;
			for seed in 0..3_u32 {
				let state: Vec<_> = (0..model.dimension())
					.map(|i| {
						let phase = f64::from(u32::try_from(i).unwrap() * 7 + seed * 13 + 1);
						0.4 * phase.sin()
					})
					.collect();
				let drift = model.drift(&state).unwrap();
				let polynomial = ode.drift(0., &state).unwrap();
				let scale = drift.iter().fold(1_f64, |scale, v| scale.max(v.abs()));
				for (a, b) in drift.iter().zip(&polynomial) {
					assert!((a - b).abs() < 1e-10 * scale, "{id} order {order}: {a} {b}");
				}
			}
		}
	}
}
