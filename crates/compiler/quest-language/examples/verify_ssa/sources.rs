//! Generated `OpenQASM` fixtures shared with interpreter differential tests.

use std::fmt::Write as _;

pub fn loops(body: &str) -> String {
	let mut source = String::from("input int pivot; qubit[64] data;\n");
	for _ in 0..60 {
		source.push_str("for int i in [0:62] { ");
		source.push_str(body);
		source.push_str(" }\n");
	}
	source
}

pub fn straight_line() -> Result<String, std::fmt::Error> {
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

pub fn branches(separate: bool) -> Result<String, std::fmt::Error> {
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
