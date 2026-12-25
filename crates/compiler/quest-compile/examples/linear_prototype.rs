//! PROTOTYPE, throwaway. Drives the linear-qubit prototype over a folder of programs.
//! `cargo run --release -p quest-compile --example linear_prototype -- <corpus> <out>`
#![allow(warnings, clippy::all, clippy::pedantic, clippy::nursery, clippy::restriction)]
use quest_compile::classical;
use quest_compile::language::semantic::{CompileLimits, admit};
use quest_compile::language::ssa::VerifiedProgram;
use quest_compile::language::syntax::parse_source;
use quest_compile::language::vm::linear::{harness, promote::Options, show};
use quest_compile::language::{SourceId, SourceSnapshot};
use std::fmt::Write as _;

fn compile(text: &str) -> Result<VerifiedProgram, String> {
	let source = SourceSnapshot::new(SourceId::new(1), "p", text);
	let parsed = parse_source(&source).map_err(|e| e.to_string())?;
	admit(parsed, CompileLimits::default()).and_then(|m| m.into_ssa()).map_err(|e| e.to_string())
}
fn main() {
	let mut args = std::env::args().skip(1);
	let (corpus, out) = (args.next().unwrap(), args.next().unwrap());
	let mut names = std::fs::read_dir(&corpus).unwrap().map(|e| e.unwrap().path())
		.filter(|p| p.extension().is_some_and(|e| e == "qasm")).collect::<Vec<_>>();
	names.sort();
	let modes = [
		("whole", Options { elements: false, prove: false, reuse: true }),
		("elements", Options { elements: true, prove: false, reuse: true }),
		("proven", Options { elements: true, prove: true, reuse: true }),
	];
	let mut table = String::new();
	let (mut accepted, mut failures) = (0, 0);
	let mut attacks = vec![[0usize; 4]; 9];
	for path in names {
		let name = path.file_stem().unwrap().to_string_lossy().into_owned();
		let text = std::fs::read_to_string(&path).unwrap();
		let program = match compile(&text) {
			Ok(p) => p,
			Err(e) => {
				if corpus.ends_with("written") { println!("does not compile: {name}: {e}"); }
				continue;
			}
		};
		accepted += 1;
		let folded = classical::optimize(program.clone(), classical::OptimizationLimits::default())
			.map_or_else(|e| { println!("folding failed: {name}: {e}"); program.clone() }, |p| p.0);
		for (stage, program) in [("source", &program), ("folded", &folded)] {
			for (mode, options) in modes {
				let (mut s, linear) = match harness::measure(program, options, 3) {
					Ok(r) => r,
					Err(e) => { println!("FAIL {name} {stage} {mode}: {e}"); failures += 1; continue; }
				};
				let r = program.requirements();
				if s.qubits <= 9 && !r.payload() && !r.oracle() {
					if let Err(e) = harness::compare(program, &linear, &mut s, 8, 6) {
						println!("FAIL {name} {stage} {mode}: {e}");
						failures += 1;
					}
				}
				if stage == "source" && mode != "elements" && s.qubits <= 9 && !r.payload() && !r.oracle() {
					for (total, row) in attacks.iter_mut().zip(harness::attack(program, &linear, s.qubits, 40)) {
						for (t, n) in total.iter_mut().zip(row) { *t += n; }
					}
				}
				let r = s.report;
				let _ = writeln!(table, "{}", [name.clone(), stage.into(), mode.into()].into_iter().chain([
					s.qubits, s.blocks, s.instructions, s.linear_instructions, s.moves, r.static_accesses, r.whole_accesses,
					r.dynamic_accesses, r.takes, r.proven_takes, r.reused_takes, r.ordered, r.held_across_blocks, r.retaken_in_block,
					s.linear_arguments, s.order_arguments, s.pass_through, s.edges, s.depth_register, s.depth_flow, s.depth_linear,
					s.runs, s.failed_runs, s.shuffles, s.limited, s.samples, s.unordered, s.unordered_changed,
				].map(|n| n.to_string())).chain([s.ns_verify_today, s.ns_flow_today, s.ns_facts, s.ns_promote, s.ns_verify_linear, s.ns_verify_order].map(|n| n.to_string()))
					.chain([format!("{:e}", s.worst_amplitude)]).collect::<Vec<_>>().join("\t"));
				if stage == "folded" && mode == "proven" {
					std::fs::write(format!("{out}/{name}.linear"), show::show(&linear, &program.clone().into_unverified())).unwrap();
				}
			}
		}
	}
	std::fs::write(format!("{out}/table.tsv"), table).unwrap();
	for (kind, [made, refused, same, holes]) in quest_compile::language::vm::linear::mutate::KINDS.iter().zip(&attacks) {
		println!("{kind}\t{made}\t{refused}\t{same}\t{holes}");
	}
	println!("{accepted} programs, {failures} failures");
}
