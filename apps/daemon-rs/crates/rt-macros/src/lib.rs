//! `#[rt::test]` / `#[rt::test(paused)]`: an async test on the daemon's runtime (one thread, `LocalSet`).
use proc_macro::TokenStream;
use quote::quote;
use syn::{ItemFn, parse_macro_input};

#[proc_macro_attribute]
pub fn test(args: TokenStream, item: TokenStream) -> TokenStream {
    let paused = args.to_string().contains("paused");
    let ItemFn { attrs, vis, sig, block } = parse_macro_input!(item as ItemFn);
    let (name, output) = (&sig.ident, &sig.output);
    quote! {
        #(#attrs)*
        #[::core::prelude::v1::test]
        #vis fn #name() #output { ::rt::runtime::run_test(#paused, async move #block) }
    }
    .into()
}
