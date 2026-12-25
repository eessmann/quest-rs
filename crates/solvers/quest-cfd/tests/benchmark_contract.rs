//! What the benchmark families freeze, apart from any assembly.
#![allow(clippy::unwrap_used, reason = "A checked-in contract must load")]
use quest_cfd::cases::{BenchmarkContract, CaseId};

#[test]
fn every_benchmark_family_and_no_other_case_has_a_contract() {
	for id in CaseId::ALL {
		assert_eq!(
			BenchmarkContract::of(id).is_ok(),
			CaseId::BENCHMARK_FAMILIES.contains(&id),
			"{id}"
		);
	}
	for (id, dimension, reynolds) in [
		(CaseId::Tgv2d, 2, vec![100]),
		(CaseId::Tgv3d, 3, vec![100, 1600]),
		(CaseId::Cavity2d, 2, vec![100, 1000]),
		(CaseId::Cavity3d, 3, vec![100, 1000]),
		(CaseId::Shedding2d, 2, vec![100]),
		(CaseId::Shedding3d, 3, vec![300]),
	] {
		let contract = BenchmarkContract::of(id).unwrap();
		assert_eq!(
			(contract.id, contract.dimension, contract.reynolds),
			(id, dimension, reynolds)
		);
	}
}

#[test]
fn viscosity_follows_the_frozen_reference_scales() {
	// U = 1 and D = 0.1 at Re 100; U = L = 1 at Re 1600.
	let cylinder = BenchmarkContract::of(CaseId::Shedding2d).unwrap();
	assert!((cylinder.viscosity(100).unwrap() - 0.001).abs() < 1e-18);
	assert!(cylinder.viscosity(20).is_err());
	let vortices = BenchmarkContract::of(CaseId::Tgv3d).unwrap();
	assert!((vortices.viscosity(1600).unwrap() - 0.000_625).abs() < 1e-18);
}

#[test]
fn a_malformed_contract_is_rejected() {
	let contract = BenchmarkContract::of(CaseId::Cavity2d).unwrap();
	assert!(contract.validate().is_ok());
	let edits: [fn(&mut BenchmarkContract); 6] = [
		|c| c.dimension = 4,
		|c| c.reynolds.clear(),
		|c| c.reference_velocity = 0.,
		|c| c.reference_length = f64::NAN,
		|c| c.time_window[1] = c.time_window[0],
		|c| c.observables.clear(),
	];
	for edit in edits {
		let mut malformed = contract.clone();
		edit(&mut malformed);
		assert!(malformed.validate().is_err());
	}
}
