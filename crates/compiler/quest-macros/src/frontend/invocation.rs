//! Emit spanned syntax and type-check each Rust argument before erasing its kind.
use super::{Frontend, emit_span, root_path};
use proc_macro2::{Ident, Span, TokenStream};
use quest_language::{
	semantic::{CompileLimits, template::Requirement},
	syntax::{self, ParseLimits, TokenKind},
};
use quote::{quote, quote_spanned};

impl Frontend {
	pub(super) fn invocation(self) -> syn::Result<TokenStream> {
		let module = syntax::parse_tokens(&self.tokens, ParseLimits::default())
			.map_err(|error| self.error(error.span, error))?;
		let admitted =
			quest_language::qasm::admit_template(module, &self.sources, CompileLimits::default())
				.map_err(|error| {
				self.error(
					error
						.labels
						.first()
						.map(|label| label.span)
						.or(error.occurrence),
					error,
				)
			})?;
		let root = root_path()?;
		let support = quote!(#root::__macro_support);
		let arguments = Ident::new("__arguments", Span::mixed_site());
		let handles = admitted.requirements().len();
		let scalars = self.captures.len().saturating_sub(handles);
		let mut imports = admitted.requirements().peekable();
		let statements = self.captures.iter().enumerate().map(|(position, expr)| {
			match imports.next_if(|(index, _)| *index == position) {
				Some((_, Requirement::Unitary)) => {
					let span = self.rust_span(admitted.exact_span(position));
					quote_spanned!(span=> #arguments.unitary(#position, #expr);)
				}
				Some((_, Requirement::Coherent)) => quote!(#arguments.coherent(#position, #expr);),
				None => quote!(#arguments.angle(#expr)?;),
			}
		});
		let load = self.load(&root);
		Ok(quote! {
			(|| -> ::std::result::Result<#support::Invocation, #support::LanguageError> {
				let mut #arguments = #support::Arguments::new(#scalars, #handles)?;
				#(#statements)*
				#load.invoke(#arguments)
			})()
		})
	}

	fn load(&self, root: &TokenStream) -> TokenStream {
		let support = quote!(#root::__macro_support);
		let cache = Ident::new("__QUEST_TEMPLATE", Span::mixed_site());
		let tokens = Ident::new("__tokens", Span::mixed_site());
		let sources = Ident::new("__sources", Span::mixed_site());
		let locations = Ident::new("__locations", Span::mixed_site());
		let emit_tokens = self.tokens.iter().map(|token| {
			let kind = match &token.kind {
				TokenKind::Identifier(s) => quote!(Identifier(#s.into())),
				TokenKind::Number(s) => quote!(Number(#s.into())),
				TokenKind::String(s) => quote!(String(#s.into())),
				TokenKind::Symbol(s) => quote!(Symbol(#s.into())),
				TokenKind::Capture(index) => quote!(Capture(#index)),
			};
			let span = token.span.map_or_else(
				|| quote!(::std::option::Option::None),
				|span| {
					let span = emit_span(span, root);
					quote!(::std::option::Option::Some(#span))
				},
			);
			quote!(#tokens.push(#support::Token { kind: #support::TokenKind::#kind, span: #span });)
		});
		let token_count = self.tokens.len();
		let emit_sources = self.sources.iter().map(|source| {
			let id = source.id().value();
			let name = source.name();
			let text = source.text();
			quote!(#sources.insert(#support::SourceSnapshot::new(#support::SourceId::new(#id), #name, #text))?;)
		});
		let emit_locations = self.locations.iter().map(|location| {
			let span = emit_span(location.span, root);
			let file = &location.file;
			let line = location.line;
			let column = location.column;
			quote!(#locations.push(#support::MacroLocation { span: #span, file: #file.into(), line: #line, column: #column });)
		});
		let location_count = self.locations.len();
		quote! {{
			static #cache: ::std::sync::OnceLock<::std::result::Result<#support::Template, #support::LanguageError>> = ::std::sync::OnceLock::new();
			#cache.get_or_init(|| {
				let mut #tokens = ::std::vec::Vec::new();
				#tokens.try_reserve_exact(#token_count).map_err(|_| #support::LanguageError::Budget("template tokens"))?;
				#(#emit_tokens)*
				let mut #sources = #support::SourceMap::default();
				#(#emit_sources)*
				let mut #locations = ::std::vec::Vec::new();
				#locations.try_reserve_exact(#location_count).map_err(|_| #support::LanguageError::Budget("source locations"))?;
				#(#emit_locations)*
				#support::Template::load(&#tokens, #sources, #locations)
			}).as_ref().map_err(::std::clone::Clone::clone)?
		}}
	}
}
