use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::{DeriveInput, parse_macro_input};

mod codec;
mod ir;
mod parse;

use parse::{Body, body, container_attrs};

#[proc_macro_derive(Type, attributes(tyx))]
pub fn derive_type(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(&input).unwrap_or_else(syn::Error::into_compile_error).into()
}

fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let attrs = container_attrs(&input.attrs)?;
    if let Some(param) = input.generics.const_params().next() {
        return Err(syn::Error::new_spanned(param, "#[derive(Type)] does not support const generics"));
    }
    let body = body(input, &attrs)?;
    if !matches!(body, Body::Enum(_)) {
        if attrs.is_screaming_snake_case {
            return Err(syn::Error::new_spanned(&input.ident, "#[tyx(rename_all)] renames enum variants"));
        }
        if attrs.tag.is_some() {
            return Err(syn::Error::new_spanned(&input.ident, "#[tyx(tag)] is only supported on enums"));
        }
    }
    let name = attrs.name.clone().unwrap_or_else(|| input.ident.unraw().to_string());
    let describe = ir::expand_type(input, &attrs, &name, &body);
    let encode = codec::expand_encode(input, &body);
    let decode = if attrs.encode_only {
        TokenStream::new()
    } else {
        codec::expand_decode(input, &name, &body)
    };
    let export = ir::expand_export(input);
    let krate = attrs.krate.map_or_else(|| quote!(::tyx), |path| quote!(#path));
    Ok(quote! {
        const _: () = {
            use #krate as __tyx;
            #describe
            #encode
            #decode
            #export
        };
    })
}
