use proc_macro2::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::visit_mut::VisitMut;
use syn::{DeriveInput, GenericParam, Generics, Ident, Type, parse_quote};

use crate::parse::{
    Body, ContainerAttrs, FieldInfo, FieldSet, VariantInfo, VariantKind, quote_option,
    screaming_snake_case, with_bound,
};

struct SubstituteParams<'a>(&'a [Ident]);

impl VisitMut for SubstituteParams<'_> {
    fn visit_type_mut(&mut self, ty: &mut Type) {
        if let Type::Path(path) = ty
            && path.qself.is_none()
            && let Some(ident) = path.path.get_ident()
            && let Some(index) = self.0.iter().position(|param| param == ident)
        {
            *ty = parse_quote!(__tyx::Param<#index>);
            return;
        }
        syn::visit_mut::visit_type_mut(self, ty);
    }
}

fn type_param_names(generics: &Generics) -> Vec<Ident> {
    generics.type_params().map(|param| param.ident.clone()).collect()
}

fn describe(params: &[Ident], ty: &Type, with: Option<&syn::Path>) -> TokenStream {
    if let Some(path) = with {
        return quote!(#path::ty(reg));
    }
    let mut ty = ty.clone();
    SubstituteParams(params).visit_type_mut(&mut ty);
    quote!(<#ty as __tyx::Type>::ty(reg))
}

fn describe_field(params: &[Ident], field: &FieldInfo) -> TokenStream {
    let name = &field.name;
    let ty = describe(params, field.wire_ty(), field.attrs.with.as_ref());
    let optional = field.optional_inner.is_some();
    let default = field.attrs.default;

    quote!(__tyx::ir::Field {
        name: __tyx::__private::ToOwned::to_owned(#name),
        ty: #ty,
        optional: #optional,
        default: #default,
    })
}

fn describe_fields(params: &[Ident], set: &FieldSet) -> TokenStream {
    let fields = set.wired().map(|field| describe_field(params, field));
    let style = if set.is_named { quote!(Named) } else { quote!(Tuple) };
    quote!(__tyx::ir::Fields::#style(__tyx::__private::vec![#(#fields),*]))
}

fn describe_variant(params: &[Ident], attrs: &ContainerAttrs, variant: &VariantInfo) -> TokenStream {
    let name = variant.ident.unraw().to_string();
    let name = if attrs.is_screaming_snake_case { screaming_snake_case(&name) } else { name };
    let payload = match &variant.kind {
        VariantKind::Unit => quote!(__tyx::ir::Payload::Unit),
        VariantKind::Newtype(inner) => {
            let ty = describe(params, &inner.ty, inner.with.as_ref());
            quote!(__tyx::ir::Payload::Newtype { ty: #ty })
        }
        VariantKind::Fields(set) => {
            let fields = describe_fields(params, set);
            quote!(__tyx::ir::Payload::Fields { fields: #fields })
        }
    };
    let index = quote_option(variant.pinned);

    quote!(__tyx::ir::Variant {
        name: __tyx::__private::ToOwned::to_owned(#name),
        index: #index,
        payload: #payload,
    })
}

pub(crate) fn expand_type(
    input: &DeriveInput,
    attrs: &ContainerAttrs,
    name: &str,
    body: &Body,
) -> TokenStream {
    let ident = &input.ident;
    let params = type_param_names(&input.generics);
    let generics = with_bound(&input.generics, &quote!(__tyx::Type));
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let shape = match body {
        Body::Newtype(inner) => {
            let ty = describe(&params, &inner.ty, inner.with.as_ref());
            quote!(__tyx::ir::Shape::Newtype { ty: #ty })
        }
        Body::Struct(set) => {
            let fields = describe_fields(&params, set);
            quote!(__tyx::ir::Shape::Struct { fields: #fields })
        }
        Body::Enum(variants) => {
            let entries = variants.iter().map(|variant| describe_variant(&params, attrs, variant));
            let owned_tag = attrs
                .tag
                .as_ref()
                .map(|tag| quote!(__tyx::__private::ToOwned::to_owned(#tag)));
            let tag = quote_option(owned_tag);
            let other = quote_option(variants.iter().position(|variant| variant.is_other));
            quote!(__tyx::ir::Shape::Enum {
                variants: __tyx::__private::vec![#(#entries),*],
                tag: #tag,
                other: #other,
            })
        }
    };
    let param_names = params.iter().map(Ident::to_string);
    let args = params.iter().map(|param| quote!(<#param as __tyx::Type>::ty(reg)));
    quote! {
        impl #impl_generics __tyx::Type for #ident #ty_generics #where_clause {
            fn ty(reg: &mut __tyx::Registry) -> __tyx::ir::Ty {
                let args = __tyx::__private::vec![#(#args),*];
                reg.define(#name, ::core::module_path!(), &[#(#param_names),*], args, |reg| #shape)
            }
        }
    }
}

pub(crate) fn expand_export(input: &DeriveInput) -> TokenStream {
    let has_param_bounds = input.generics.type_params().any(|param| !param.bounds.is_empty());
    if input.generics.where_clause.is_some() || has_param_bounds {
        return TokenStream::new();
    }
    let ident = &input.ident;
    let mut index = 0usize;
    let args: Vec<TokenStream> = input
        .generics
        .params
        .iter()
        .map(|param| match param {
            GenericParam::Lifetime(_) => quote!('static),
            GenericParam::Type(_) => {
                let param = index;
                index += 1;
                quote!(__tyx::Param<#param>)
            }
            GenericParam::Const(_) => unreachable!("const generics rejected in expand"),
        })
        .collect();
    let ty = if args.is_empty() { quote!(#ident) } else { quote!(#ident<#(#args),*>) };
    quote! {
        __tyx::__export!(<#ty as __tyx::Type>::ty);
    }
}
