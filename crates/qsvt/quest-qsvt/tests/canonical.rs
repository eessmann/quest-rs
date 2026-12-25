//! What ranks compare a common input by: its canonical bytes.
use googletest::prelude::*;
use quest_qsp::{PhaseSequence, WxSymmetric};
use quest_qsvt::canonical::Canonical;
use quest_qsvt::matching::MatchingHeader;
use quest_qsvt::portfolio::{LcuPlan, LcuPlanLimits};
use quest_qsvt::replay::{
	CompactProjector, EncodingDescriptor, EncodingErrors, EncodingLayout, TransformSchedule,
};
use quest_qsvt::{Complex64, NumericalPolicy};

fn bytes(value: &impl Canonical) -> Vec<u8> {
	let mut bytes = Vec::new();
	value.encode(&mut |chunk: &[u8]| bytes.extend_from_slice(chunk));
	bytes
}
/// The rebuilt value encodes equally; no two of `base` and its variants do.
fn encodes_every_field(base: &[u8], rebuilt: &[u8], variants: Vec<(&str, Vec<u8>)>) {
	expect_that!(rebuilt, eq(base));
	let mut seen = vec![("base", base.to_vec())];
	for (field, encoding) in variants {
		for (other, previous) in &seen {
			expect_true!(encoding != *previous, "{field} encodes like {other}");
		}
		seen.push((field, encoding));
	}
}

const fn header() -> MatchingHeader {
	MatchingHeader {
		rows: 3,
		cols: 4,
		system_qubits: 2,
		color_qubits: 1,
		num_colors: 2,
		beta: 0.5,
		alpha: 1.0,
		source_identity: 11,
		record_count: 6,
		record_digest: 13,
	}
}
#[gtest]
fn a_matching_header_encodes_every_field() {
	let changed = |change: fn(&mut MatchingHeader)| {
		let mut header = header();
		change(&mut header);
		bytes(&header)
	};
	encodes_every_field(
		&bytes(&header()),
		&bytes(&header()),
		vec![
			("rows", changed(|h| h.rows = 2)),
			("cols", changed(|h| h.cols = 3)),
			("system qubits", changed(|h| h.system_qubits = 3)),
			("colour qubits", changed(|h| h.color_qubits = 2)),
			("colours", changed(|h| h.num_colors = 1)),
			("beta", changed(|h| h.beta = 0.25)),
			("alpha", changed(|h| h.alpha = 2.0)),
			("source identity", changed(|h| h.source_identity = 12)),
			("record count", changed(|h| h.record_count = 7)),
			("record digest", changed(|h| h.record_digest = 14)),
		],
	);
}

/// Two system bits, one clean flag bit; neither projector fills its cube.
fn descriptor() -> EncodingDescriptor {
	let projector = || CompactProjector {
		fixed_mask: 4,
		fixed_value: 0,
		logical_range: 0..3,
	};
	EncodingDescriptor {
		rows: 3,
		cols: 3,
		normalization: 1.5,
		layout: EncodingLayout {
			num_qubits: 3,
			system_mask: 3,
			workspace_mask: 4,
			clean_workspace_mask: 4,
			clean_workspace_value: 0,
		},
		left: projector(),
		right: projector(),
		errors: EncodingErrors {
			preparation: None,
			encoding: Some(0.0),
			binary64_parameters: true,
		},
		source_identity: 21,
		construction_identity: 22,
	}
}
#[gtest]
fn an_encoding_descriptor_encodes_every_field() {
	let changed = |change: fn(&mut EncodingDescriptor)| {
		let mut descriptor = descriptor();
		change(&mut descriptor);
		bytes(&descriptor)
	};
	encodes_every_field(
		&bytes(&descriptor()),
		&bytes(&descriptor()),
		vec![
			("rows", changed(|d| d.rows = 2)),
			("cols", changed(|d| d.cols = 2)),
			("normalization", changed(|d| d.normalization = 2.5)),
			("width", changed(|d| d.layout.num_qubits = 4)),
			("system mask", changed(|d| d.layout.system_mask = 1)),
			("workspace mask", changed(|d| d.layout.workspace_mask = 6)),
			("clean mask", changed(|d| d.layout.clean_workspace_mask = 0)),
			(
				"clean value",
				changed(|d| d.layout.clean_workspace_value = 4),
			),
			("left mask", changed(|d| d.left.fixed_mask = 5)),
			("left value", changed(|d| d.left.fixed_value = 4)),
			("left start", changed(|d| d.left.logical_range.start = 1)),
			("left end", changed(|d| d.left.logical_range.end = 2)),
			("right mask", changed(|d| d.right.fixed_mask = 5)),
			("right value", changed(|d| d.right.fixed_value = 4)),
			("right start", changed(|d| d.right.logical_range.start = 1)),
			("right end", changed(|d| d.right.logical_range.end = 2)),
			("no encoding bound", changed(|d| d.errors.encoding = None)),
			("encoding bound", changed(|d| d.errors.encoding = Some(0.1))),
			(
				"preparation bound",
				changed(|d| d.errors.preparation = Some(0.0)),
			),
			(
				"rounding",
				changed(|d| d.errors.binary64_parameters = false),
			),
			("source identity", changed(|d| d.source_identity = 23)),
			("construction", changed(|d| d.construction_identity = 23)),
		],
	);
}

fn schedule(
	descriptor: EncodingDescriptor,
	phases: Vec<f64>,
	readout: f64,
) -> googletest::Result<Vec<u8>> {
	Ok(bytes(&TransformSchedule::from_parts(
		descriptor,
		phases,
		readout,
		NumericalPolicy::default(),
	)?))
}
#[gtest]
fn a_transform_schedule_encodes_its_source_phases_readout_and_attestations()
-> googletest::Result<()> {
	let base = || schedule(descriptor(), vec![0.1, -0.2, 0.3], 0.4);
	let mut other_source = descriptor();
	other_source.source_identity = 23;
	// The same projector phases, reached by a conversion whose roundoff the schedule keeps.
	let converted = TransformSchedule::from_phase_sequence(
		descriptor(),
		PhaseSequence::<WxSymmetric>::builder(vec![0.17, -0.23, -0.23, 0.17]).build()?,
		NumericalPolicy::default(),
	)?;
	let supplied = schedule(
		descriptor(),
		converted.values().to_vec(),
		converted.readout_phase(),
	)?;
	expect_that!(converted.conversion_roundoff_estimate(), gt(0.0));
	encodes_every_field(
		&base()?,
		&base()?,
		vec![
			("source", schedule(other_source, vec![0.1, -0.2, 0.3], 0.4)?),
			(
				"a phase",
				schedule(descriptor(), vec![0.1, -0.2, 0.35], 0.4)?,
			),
			(
				"phase order",
				schedule(descriptor(), vec![-0.2, 0.1, 0.3], 0.4)?,
			),
			("degree", schedule(descriptor(), vec![0.1, -0.2], 0.3)?),
			(
				"readout",
				schedule(descriptor(), vec![0.1, -0.2, 0.3], 0.5)?,
			),
			("supplied phases", supplied),
			("converted phases", bytes(&converted)),
		],
	);
	Ok(())
}

fn plan(terms: &[(Complex64, u64)]) -> googletest::Result<Vec<u8>> {
	let terms = terms
		.iter()
		.map(|&(weight, source_identity)| {
			(
				weight,
				EncodingDescriptor {
					source_identity,
					..descriptor()
				},
			)
		})
		.collect();
	Ok(bytes(&LcuPlan::new(terms, LcuPlanLimits::default())?))
}
#[gtest]
fn an_lcu_plan_encodes_its_terms_selection_and_preparation() -> googletest::Result<()> {
	let weight = Complex64::new;
	let terms = [(weight(0.0, 2.0), 1), (weight(-0.25, 0.0), 2)];
	let [first, second] = terms;
	encodes_every_field(
		&plan(&terms)?,
		&plan(&terms)?,
		vec![
			("a source", plan(&[(first.0, 3), second])?),
			("a modulus", plan(&[(weight(0.0, 3.0), 1), second])?),
			("an argument", plan(&[(weight(0.0, -2.0), 1), second])?),
			("term order", plan(&[second, first])?),
			(
				"an omitted zero",
				plan(&[first, (weight(0.0, 0.0), 3), second])?,
			),
			("a term", plan(&[first, second, (weight(0.1, 0.0), 3)])?),
		],
	);
	Ok(())
}
