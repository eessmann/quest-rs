//! Harvest complete Rust string literals and circuit macro bodies without
//! manufacturing source by joining unrelated literals or matching line numbers.
use googletest::{Result, prelude::*};
use proc_macro2::{TokenStream, TokenTree};
use std::{
	collections::BTreeSet,
	fs, io,
	path::{Path, PathBuf},
};

fn candidate(text: &str) -> bool {
	let first = text
		.trim_start()
		.split(|ch: char| !ch.is_alphanumeric())
		.next()
		.unwrap_or_default();
	if matches!(text.trim(), "cx q, unknown;" | "example q;" | "a; reset q") {
		return true;
	}
	// The native build tests compile C and C++ functions returning int.
	if text.starts_with("int ") && text.contains(") { return ") && !text.contains("def ") {
		return false;
	}
	// CMake, shell fixtures and Rust diagnostics can start with the same words.
	if text.contains("quest_sys::")
		|| text.starts_with("if(EXISTS ")
		|| text.starts_with("if test ")
		|| text.starts_with("input=")
		|| text == "gate table: {error}"
	{
		return false;
	}
	(text.contains(';')
		|| matches!(
			first,
			"if" | "while" | "def" | "defcal" | "for" | "switch" | "gate"
		) && text.contains('{'))
		&& matches!(
			first,
			"qubit"
				| "gate"
				| "routine"
				| "def"
				| "OPENQASM"
				| "include"
				| "input"
				| "output"
				| "int"
				| "bool"
				| "uint"
				| "angle"
				| "array"
				| "bit"
				| "float"
				| "const"
				| "let"
				| "if"
				| "for"
				| "switch"
				| "while"
				| "end"
				| "break"
				| "continue"
				| "return"
				| "delay"
				| "defcal"
				| "x"
				| "gphase"
				| "barrier"
				| "reset"
				| "measure"
		)
}

fn rust(tokens: TokenStream) -> Result<Vec<String>> {
	let mut sources = Vec::new();
	let mut tokens = tokens.into_iter().peekable();
	while let Some(token) = tokens.next() {
		match token {
			TokenTree::Ident(name)
				if (name == "circuit" || name == "quote")
					&& matches!(tokens.peek(),Some(TokenTree::Punct(p)) if p.as_char()=='!') =>
			{
				tokens.next();
				let Some(TokenTree::Group(group)) = tokens.next() else {
					return Err(io::Error::other("missing macro body").into());
				};
				let body = group.stream().to_string();
				if name == "circuit" || candidate(&body) {
					sources.push(body);
				} else {
					sources.extend(rust(group.stream())?);
				}
			}
			TokenTree::Literal(lit) => {
				if let Ok(literal) = syn::parse2::<syn::LitStr>(TokenTree::Literal(lit).into()) {
					let text = literal.value();
					if text.contains("{crate_name}::circuit!") {
						// The native consumer is a format string. Expand the crate
						// placeholder and escaped braces before reading its macro.
						let source = text
							.replace("{crate_name}", "quest")
							.replace("{{", "{")
							.replace("}}", "}");
						sources.extend(rust(source.parse()?)?);
					} else if text.contains("::circuit!") && text.contains("fn main") {
						sources.extend(rust(text.parse()?)?);
					} else if candidate(&text) {
						sources.push(text);
					}
				}
			}
			// proc_macro2 turns individual Rust documentation lines into
			// #[doc = "..."] attributes, including snippets such as "let".
			TokenTree::Group(group)
				if group.delimiter() == proc_macro2::Delimiter::Bracket
					&& group.stream().to_string().starts_with("doc = ") => {}
			TokenTree::Group(group) => sources.extend(rust(group.stream())?),
			_ => {}
		}
	}
	Ok(sources)
}

fn files(root: &Path) -> io::Result<Vec<PathBuf>> {
	let mut paths = Vec::new();
	for entry in fs::read_dir(root)? {
		let entry = entry?;
		let path = entry.path();
		if entry.file_type()?.is_dir() {
			paths.extend(files(&path)?);
		} else if matches!(
			path.extension().and_then(|s| s.to_str()),
			Some("qasm" | "rs" | "md")
		) {
			paths.push(path);
		}
	}
	Ok(paths)
}

// Follow book paths relative to each chapter. Exercise the enclosing files so
// that a Rust anchor which starts inside a macro retains the complete body.
fn book_sources(root: &Path) -> Result<BTreeSet<PathBuf>> {
	let mut sources = BTreeSet::new();
	for chapter in files(&root.join("docs/book/src"))? {
		if chapter.extension().is_some_and(|ext| ext == "qasm") {
			sources.insert(chapter);
			continue;
		}
		let contents = fs::read_to_string(&chapter)?;
		for directive in contents.split("{{#include ").skip(1) {
			let (target, _) = directive.split_once("}}").or_fail()?;
			let (file, anchor) = target
				.split_once(':')
				.map_or((target, None), |(file, id)| (file, Some(id)));
			let file = chapter.parent().or_fail()?.join(file).canonicalize()?;
			verify_true!(file.starts_with(root))?;
			if let Some(id) = anchor {
				let text = fs::read_to_string(&file)?;
				verify_true!(text.contains(&format!("ANCHOR: {id}")))?;
				verify_true!(text.contains(&format!("ANCHOR_END: {id}")))?;
			}
			if file
				.extension()
				.is_some_and(|ext| ext == "rs" || ext == "qasm")
			{
				sources.insert(file);
			}
		}
	}
	Ok(sources)
}

// Record construction in the enclosing Rust function. Count repeated sites
// individually, including calls inside loops, closures and helper functions.
fn constructors(tokens: TokenStream, enclosing: &str) -> Vec<(String, String)> {
	use proc_macro2::Delimiter;
	let mut tokens = tokens.into_iter().peekable();
	let mut result = Vec::new();
	let mut pending = None;
	let mut previous = String::new();
	let mut receiver = String::new();
	while let Some(token) = tokens.next() {
		match token {
			TokenTree::Ident(ident) => {
				let name = ident.to_string();
				if previous == "fn" {
					pending = Some(name.clone());
				}
				let kind = match name.as_str() {
					"new" | "with_limits"
						if matches!(receiver.as_str(), "Builder" | "ProgramBuilder") =>
					{
						Some(receiver.clone())
					}
					"from_region" | "from_bound_region" if receiver == "Program" => {
						Some(name.clone())
					}
					"Capture" if receiver == "ExpressionKind" => Some(name.clone()),
					"Finite" if receiver == "StatementKind" => Some(name.clone()),
					"into_executable" | "into_verified" | "region" | "append_finite_fragment"
						if previous == "."
							&& matches!(tokens.peek(), Some(TokenTree::Group(g)) if g.delimiter()==Delimiter::Parenthesis) =>
					{
						Some(name.clone())
					}
					_ => None,
				};
				if let Some(kind) = kind {
					result.push((enclosing.to_owned(), kind));
				}
				if !matches!(name.as_str(), "Constructed" | "Executable" | "Verified") {
					receiver.clone_from(&name);
				}
				previous = name;
			}
			TokenTree::Group(group) => {
				let scope = if group.delimiter() == Delimiter::Brace {
					pending.take()
				} else {
					None
				};
				result.extend(constructors(
					group.stream(),
					scope.as_deref().unwrap_or(enclosing),
				));
				previous.clear();
				receiver.clear();
			}
			TokenTree::Punct(p) => previous = p.to_string(),
			TokenTree::Literal(_) => previous.clear(),
		}
	}
	result
}

#[derive(Default)]
pub(super) struct Inventory {
	pub sources: Vec<(String, String)>,
	pub sites: std::collections::BTreeMap<String, Vec<String>>,
}

pub(super) fn discover() -> Result<Inventory> {
	let root = Path::new(env!("CARGO_MANIFEST_DIR"))
		.join("../../..")
		.canonicalize()?;
	let book = book_sources(&root)?;
	let mut paths = files(&root.join("crates"))?;
	let mpi_consumer = root.join("docs/verification/fixtures/native-mpi-consumer/src");
	paths.extend(files(&mpi_consumer)?);
	paths.extend(book.iter().cloned());
	paths.sort();
	paths.dedup();
	let mut inventory = Inventory::default();
	for path in paths {
		let name = path.strip_prefix(&root)?.to_string_lossy();
		if name.ends_with(".qasm") {
			inventory
				.sources
				.push((name.into(), fs::read_to_string(&path)?));
			continue;
		}
		if !name.ends_with(".rs")
			|| name.ends_with("examples/verify_ssa/sources.rs")
			|| name.contains("/vm/reference/corpus/")
		{
			continue;
		}
		let text = fs::read_to_string(&path)?;
		let unit_test =
			name.contains("/src/") && (text.contains("#[gtest]") || text.contains("#[test]"));
		if book.contains(&path)
			|| path.starts_with(&mpi_consumer)
			|| name.contains("/tests/")
			|| name.contains("/examples/")
			|| unit_test
		{
			let tokens: TokenStream = text.parse()?;
			for (function, site) in constructors(tokens.clone(), "") {
				inventory
					.sites
					.entry(format!("{name}#{function}"))
					.or_default()
					.push(site);
			}
			for source in rust(tokens)? {
				inventory.sources.push((name.to_string(), source));
			}
		}
	}
	Ok(inventory)
}
