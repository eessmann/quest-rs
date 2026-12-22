//! Trajectories recorded from each model's own RK4 loop, before the loops were merged into one.
//!
//! The recorded words are the only reference: they pin that every model still integrates its
//! drift in the same floating-point order. Initial states use no transcendental functions, so
//! the words do not depend on the platform's `libm`.
#![allow(
	clippy::arithmetic_side_effects,
	clippy::indexing_slicing,
	clippy::panic_in_result_fn,
	clippy::suboptimal_flops,
	reason = "Bit-exact comparison against recorded trajectories on small fixed models"
)]
use quest_cfd::{
	CfdError, PeriodicBdm1,
	burgers::BurgersDg,
	carleman::{CarlemanLimits, SymmetricCarleman},
	kdv::KdvDg,
	physical_space::PhysicalSpace,
	simplex::{BoxBoundary, SimplexBdm},
};

const DT: f64 = 0.001;
const STEPS: u32 = 4;

/// A fixed nonzero state, in exact decimal steps.
fn state(dimension: usize) -> Result<Vec<f64>, CfdError> {
	(0..dimension)
		.map(|i| {
			let step = u32::try_from((7 * i + 3) % 11)
				.map_err(|_| CfdError::InvalidInput("golden state index"))?;
			Ok(f64::from(step) * 0.01 - 0.04)
		})
		.collect()
}

fn assert_words(name: &str, actual: &[f64], golden: &[u64]) {
	let words: Vec<_> = actual.iter().map(|value| value.to_bits()).collect();
	assert_eq!(words, golden, "{name}: {words:#018x?}");
}

#[test]
fn periodic_bdm1_reproduces_its_recorded_trajectory() -> Result<(), CfdError> {
	let model = PeriodicBdm1::assemble(0.01)?;
	let end = model.integrate_rk4(&state(model.dimension())?, DT, 4)?;
	assert_words("periodic BDM1", &end, &PERIODIC_BDM1);
	Ok(())
}

#[test]
fn simplex_bdm_reproduces_its_recorded_trajectories() -> Result<(), CfdError> {
	let periodic = SimplexBdm::box_mesh(2, 1, 1., 0.01, BoxBoundary::Periodic)?;
	let end = periodic.integrate_rk4(&state(periodic.dimension())?, DT, 4)?;
	assert_words("periodic simplex box", &end, &SIMPLEX_PERIODIC);
	let cavity = SimplexBdm::box_mesh(3, 1, 1., 0.01, BoxBoundary::Cavity { lid_speed: 1. })?;
	let end = cavity.integrate_rk4(&vec![0.; cavity.dimension()], DT, 4)?;
	assert_words("simplex cavity", &end, &SIMPLEX_CAVITY);
	Ok(())
}

#[test]
fn physical_space_reproduces_its_recorded_trajectories() -> Result<(), CfdError> {
	// Four steps make the old `duration / steps` exactly DT.
	let periodic = PhysicalSpace::box_mesh(2, 1, 1., 0.01, BoxBoundary::Periodic, 2)?;
	let end = periodic.integrate_rk4(&state(periodic.dimension())?, DT * f64::from(STEPS), 4)?;
	assert_words("periodic physical space", &end, &PHYSICAL_PERIODIC);
	let cavity = PhysicalSpace::box_mesh(2, 1, 1., 0.01, BoxBoundary::Cavity { lid_speed: 1. }, 2)?;
	let end = cavity.integrate_rk4(&vec![0.; cavity.dimension()], DT * f64::from(STEPS), 4)?;
	assert_words("physical space cavity", &end, &PHYSICAL_CAVITY);
	Ok(())
}

#[test]
fn kdv_reproduces_its_recorded_trajectories() -> Result<(), CfdError> {
	let nonlinear = KdvDg::new(3, 2)?;
	let end = nonlinear.integrate_rk4(&state(nonlinear.dimension())?, DT, STEPS)?;
	assert_words("KdV", &end, &KDV);
	let airy = KdvDg::linear_airy(3, 2)?;
	let end = airy.integrate_rk4(&state(airy.dimension())?, DT, STEPS)?;
	assert_words("Airy", &end, &AIRY);
	Ok(())
}

/// Burgers had no RK4 of its own drift, so this is the shared loop written out over it.
#[test]
fn burgers_drift_reproduces_its_recorded_trajectory() -> Result<(), CfdError> {
	let model = BurgersDg::new(4, 1, 0.1)?;
	let mut end = state(model.dimension())?;
	for _ in 0..STEPS {
		let shifted = |slope: &[f64], factor: f64| -> Vec<f64> {
			end.iter()
				.zip(slope)
				.map(|(x, k)| x + factor * DT * k)
				.collect()
		};
		let k1 = model.direct_drift(&end)?;
		let k2 = model.direct_drift(&shifted(&k1, 0.5))?;
		let k3 = model.direct_drift(&shifted(&k2, 0.5))?;
		let k4 = model.direct_drift(&shifted(&k3, 1.))?;
		for i in 0..end.len() {
			end[i] += DT * (k1[i] + 2. * k2[i] + 2. * k3[i] + k4[i]) / 6.;
		}
	}
	assert_words("Burgers drift", &end, &BURGERS_DRIFT);
	Ok(())
}

#[test]
fn polynomial_and_carleman_loops_reproduce_their_recorded_trajectories() -> Result<(), CfdError> {
	let model = BurgersDg::new(2, 1, 0.1)?;
	let initial = state(model.dimension())?;
	let ode = model.polynomial_ode();
	let end = ode.integrate_rk4(&initial, DT, STEPS)?;
	assert_words("Burgers polynomial ODE", &end, &BURGERS_POLYNOMIAL);
	let hierarchy = SymmetricCarleman::new(ode, 2, 0.5, CarlemanLimits::default())?;
	let end = hierarchy.integrate_rk4(&initial, DT, STEPS)?;
	assert_words("symmetric Carleman", &end, &CARLEMAN);
	Ok(())
}

const PERIODIC_BDM1: [u64; 5] = [
	0xbf84_7ae1_47ae_147c,
	0x3fae_71da_f9e8_9546,
	0x3f94_7ae1_47ae_147a,
	0xbf94_573d_961f_d2b2,
	0x3fa9_26a8_614c_de03,
];
const SIMPLEX_PERIODIC: [u64; 5] = [
	0xbf83_5e0f_9bab_8370,
	0x3fae_3cfd_5fb9_3152,
	0x3f93_5928_e727_c92d,
	0xbf93_d708_582b_358c,
	0x3fa8_ebd0_4704_69de,
];
const SIMPLEX_CAVITY: [u64; 13] = [
	0xbeb6_1923_adcb_87ae,
	0x3ebe_3a7d_7337_ba2a,
	0x3f51_9924_705c_e3e8,
	0x3f38_a723_5f10_ecc1,
	0x3f56_d1e4_c695_e385,
	0xbf40_ad23_c2b4_5317,
	0xbf26_141e_d14c_b7b5,
	0xbf36_93fb_4fa7_e243,
	0x3f40_d1ea_ad74_c56a,
	0xbf31_ee94_ce9c_a50f,
	0x3f4b_f28d_a7fe_31fd,
	0xbf30_5458_0ce3_39f7,
	0x3efb_e194_40f5_9b7d,
];
const PHYSICAL_PERIODIC: [u64; 10] = [
	0xbf7b_ced9_bec0_0964,
	0x3fad_9c7f_190d_ba3b,
	0x3f92_cc46_922b_6e97,
	0xbf93_a54d_3346_40aa,
	0x3fa7_5407_ac9e_d31d,
	0x3f88_2d20_2c2a_6a1f,
	0xbf9d_b773_f643_24be,
	0x3fa5_1c97_1763_e436,
	0x3c35_d70a_3d70_a3d7,
	0xbfa2_aa8b_e602_f9e3,
];
const PHYSICAL_CAVITY: [u64; 4] = [
	0x3f5e_f5dd_869b_1f8e,
	0x3f60_76dd_b557_9b71,
	0x3f70_5a70_8a2d_2f54,
	0xbf75_4486_020b_87c5,
];
const KDV: [u64; 18] = [
	0xbf84_4809_2db6_9f79,
	0x3fae_6fdb_7bce_a74e,
	0x3f98_23a0_1d84_9d5c,
	0xbf94_5bfc_ae74_6060,
	0x3fa9_85af_9439_0ac3,
	0x3f91_1267_48ca_d45c,
	0xbf9e_f0a2_91ba_8d55,
	0x3fa4_109b_14ec_8391,
	0x3f74_12cc_8a86_0949,
	0xbfa4_88c5_9bac_8967,
	0x3f9d_fbf3_121c_6958,
	0xbf81_c8d4_8f4f_5cd2,
	0x3fae_a72a_426f_4ffa,
	0x3f93_547c_489c_62aa,
	0xbf93_b1ce_f190_b778,
	0x3fa9_b8a5_96ad_dd45,
	0x3f83_6840_b17d_ed9b,
	0xbf9d_407f_d368_b542,
];
const AIRY: [u64; 18] = [
	0xbf84_3fb1_79b7_4278,
	0x3fae_6de1_d3b3_4130,
	0x3f98_2413_3271_f177,
	0xbf94_5e2b_dd4d_ac31,
	0x3fa9_875e_396c_ea87,
	0x3f91_1386_6fc8_5226,
	0xbf9e_f29f_3ce0_f006,
	0x3fa4_0fd1_a020_c71c,
	0x3f74_4825_3657_4c78,
	0xbfa4_88bf_f68b_a95f,
	0x3f9d_fbd2_f20d_225a,
	0xbf81_c7ec_3fd8_a2c6,
	0x3fae_a72e_04b6_02e5,
	0x3f93_54a4_7df2_da72,
	0xbf93_b14f_6fa4_0cb9,
	0x3fa9_b89c_2f46_4a51,
	0x3f83_683a_2084_2572,
	0xbf9d_4022_a300_b68b,
];
const BURGERS_DRIFT: [u64; 8] = [
	0xbf81_5d99_9ec3_3399,
	0x3fab_16d9_7eb6_9174,
	0x3f9a_ee19_c041_b59c,
	0xbf81_29f8_2ab1_04d2,
	0x3fa3_a2e8_7f4e_13c3,
	0x3f6e_9ab0_2796_1d90,
	0xbf97_d4d3_75e1_a5c7,
	0x3fa0_ff97_a50f_7248,
];
const BURGERS_POLYNOMIAL: [u64; 4] = [
	0xbf83_ac3a_707f_2d68,
	0x3fad_acae_0042_61d4,
	0x3f96_52c4_52ef_d795,
	0xbf93_758c_bf00_74e0,
];
const CARLEMAN: [u64; 14] = [
	0xbf93_ac3b_2a8b_9298,
	0x3fbd_acae_3e83_8855,
	0x3fa6_52c4_412f_b932,
	0xbfa3_758c_d8c9_7cbf,
	0x3f38_1ce0_b4cd_c660,
	0xbf69_c390_f410_7347,
	0xbf53_5b35_0500_8bb0,
	0x3f50_e44e_1169_c68e,
	0x3f8b_8732_c5b2_a609,
	0x3f7d_3f93_5613_87a1,
	0xbf79_863f_e57e_48a9,
	0x3f5f_1378_cc92_fc0e,
	0xbf63_2d23_eb0a_96c5,
	0x3f57_aaa3_1ddf_7a23,
];
