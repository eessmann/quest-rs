//! Time portable SSA candidate verification in a release build.

use quest_language::{
	SourceId, SourceSnapshot,
	qasm::{self, ImportLimits, NoIncludes},
	semantic::{CompileLimits, SemanticError},
	ssa::Program,
};
use std::{
	error::Error,
	fmt::Write as _,
	hint::black_box,
	time::{Duration, Instant},
};

const FEEDBACK: &str = "
	qubit[4] data;
	h data;
	bit parity = measure data[0];
	if (bool(parity)) { reset data[1]; } else { cx data[2], data[1]; }
	output bit result = measure data[1];
";

const CALLS: &str = "
	def rotate(qubit target, float angle_value) { ry(angle_value) target; }
	def read(qubit target, float angle_value) -> bit {
		rotate(target, angle_value);
		return measure target;
	}
	input float theta;
	input int index;
	qubit[8] data;
	let chosen = data[index];
	output bit result = read(chosen, theta);
";

const EARLY_EXIT: &str = "
	input int stop;
	qubit[8] data;
	for int i in [0:6] {
		if (i == stop) { break; }
		cx data[i], data[i+1];
	}
	barrier data;
";

fn loops(body: &str) -> String {
	let mut source = String::from("input int pivot; qubit[64] data;\n");
	for _ in 0..60 {
		source.push_str("for int i in [0:62] { ");
		source.push_str(body);
		source.push_str(" }\n");
	}
	source
}

fn straight_line() -> Result<String, std::fmt::Error> {
	let mut source = String::from("qubit[64] q;\n");
	let mut seed = 171_u64;
	for _ in 0..5_000 {
		// Disjoint bits of one xorshift64 draw choose the two positions and gate.
		seed ^= seed << 13;
		seed ^= seed >> 7;
		seed ^= seed << 17;
		let first = seed & 63;
		let second = (seed >> 6) & 63;
		if first == second || seed & (1 << 12) == 0 {
			writeln!(source, "h q[{first}];")?;
		} else {
			writeln!(source, "cx q[{first}], q[{second}];")?;
		}
	}
	Ok(source)
}

fn branches(separate: bool) -> Result<String, std::fmt::Error> {
	let mut source = String::from("input bool choose;\n");
	if separate {
		for position in 0..64 {
			writeln!(source, "qubit q{position};")?;
		}
	} else {
		source.push_str("qubit[64] q;\n");
	}
	let wire = |position: usize| {
		if separate {
			format!("q{position}")
		} else {
			format!("q[{position}]")
		}
	};
	for position in (0..64).cycle().take(200) {
		let first = wire(position);
		let second = wire(position ^ 1);
		writeln!(
			source,
			"if (choose) {{ x {first}; }} else {{ cx {first}, {second}; }}"
		)?;
	}
	Ok(source)
}

fn candidate(name: &str, source: String) -> Result<Program, Box<dyn Error>> {
	let imported = qasm::import(
		SourceSnapshot::new(SourceId::new(1), name, source),
		&mut NoIncludes,
		ImportLimits::default(),
		CompileLimits::default(),
	)?;
	Ok(imported.into_typed().into_ssa()?.into_unverified())
}

fn sample(program: &Program) -> Result<Duration, SemanticError> {
	let work = black_box(program.clone());
	let limits = CompileLimits::default();
	let start = Instant::now();
	let result = black_box(work.verify(limits));
	let elapsed = start.elapsed();
	drop(result?);
	Ok(elapsed)
}

fn batch(program: &Program, calls: u32) -> Result<Duration, SemanticError> {
	let mut total = Duration::ZERO;
	for _ in 0..calls {
		total = total.saturating_add(sample(program)?);
	}
	total
		.checked_div(calls)
		.ok_or_else(|| SemanticError::invalid("empty verification batch"))
}

fn main() -> Result<(), Box<dyn Error>> {
	println!(
		"case,bytes,regions,blocks,instructions,arguments,samples,calls_per_sample,p25_ns,median_ns,p75_ns"
	);
	for (name, calls, source) in [
		("feedback", 100, FEEDBACK.into()),
		("calls", 100, CALLS.into()),
		("early_exit", 100, EARLY_EXIT.into()),
		("straight", 1, straight_line()?),
		(
			"adjacent_loops",
			1,
			loops("cx data[i], data[i+1]; h data[0];"),
		),
		(
			"indexed_loops",
			1,
			loops("if (i != pivot) { cx data[pivot], data[i]; }"),
		),
		("register", 1, branches(false)?),
		("separate", 1, branches(true)?),
	] {
		let bytes = source.len();
		let program = candidate(name, source)?;
		for _ in 0..10 {
			batch(&program, calls)?;
		}
		let mut samples = [Duration::ZERO; 101];
		for time in &mut samples {
			*time = batch(&program, calls)?;
		}
		samples.sort_unstable();
		println!(
			"{name},{bytes},{},{},{},{},{},{calls},{},{},{}",
			program.regions.len(),
			program.blocks.len(),
			program
				.blocks
				.iter()
				.map(|block| block.instructions.len())
				.sum::<usize>(),
			program
				.blocks
				.iter()
				.map(|block| block.arguments.len())
				.sum::<usize>(),
			samples.len(),
			samples[25].as_nanos(),
			samples[50].as_nanos(),
			samples[75].as_nanos(),
		);
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use googletest::{Result, prelude::*};
	use quest_language::ssa::{InstructionKind, Terminator};

	#[gtest]
	fn both_declarations_verify_two_hundred_branches() -> Result<()> {
		for separate in [false, true] {
			let program = super::candidate("branches", super::branches(separate)?)
				.map_err(|error| std::io::Error::other(error.to_string()))?;
			let checked = program.verify(super::CompileLimits::default())?;
			let count = checked
				.blocks()
				.iter()
				.filter(|block| matches!(block.terminator, Some(Terminator::Branch { .. })))
				.count();
			expect_eq!(count, 200);
		}
		Ok(())
	}

	#[gtest]
	fn straight_line_verifies_five_thousand_gates() -> Result<()> {
		let program = super::candidate("straight", super::straight_line()?)
			.map_err(|error| std::io::Error::other(error.to_string()))?;
		let checked = program.verify(super::CompileLimits::default())?;
		let gates = checked
			.blocks()
			.iter()
			.flat_map(|block| &block.instructions)
			.filter(|inst| matches!(inst.kind, InstructionKind::Gate { .. }))
			.count();
		verify_eq!(gates, 5_000)
	}
}
