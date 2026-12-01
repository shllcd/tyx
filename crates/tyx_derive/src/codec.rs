use proc_macro2::TokenStream;
use quote::quote;
use syn::{DeriveInput, Type, parse_quote};

use crate::parse::{Body, FieldInfo, FieldSet, VariantInfo, VariantKind, with_bound};

fn encode_value(value: TokenStream, with: Option<&syn::Path>) -> TokenStream {
    match with {
        Some(path) => quote!(#path::encode(#value, w)),
        None => quote!(__tyx::Encode::encode(#value, w)),
    }
}

fn decode_value(reader: TokenStream, with: Option<&syn::Path>) -> TokenStream {
    match with {
        Some(path) => quote!(#path::decode(#reader)?),
        None => quote!(__tyx::Decode::decode(#reader)?),
    }
}

fn destructure(path: &TokenStream, set: &FieldSet) -> TokenStream {
    let bindings = set.wired().chain(set.unknown()).map(|field| {
        let member = &field.member;
        let binding = &field.binding;
        quote!(#member: #binding)
    });
    quote!(#path { #(#bindings,)* .. })
}

fn mask_expr(set: &FieldSet) -> TokenStream {
    let mut bits: Vec<TokenStream> = set
        .optional_bits()
        .map(|(bit, field)| {
            let binding = &field.binding;
            quote!(| (u64::from(#binding.is_some()) << #bit))
        })
        .collect();
    if let Some(field) = set.unknown() {
        let binding = &field.binding;
        bits.push(quote!(| #binding.mask));
    }
    quote!(0u64 #(#bits)*)
}

fn encode_fields(set: &FieldSet) -> TokenStream {
    let mask = mask_expr(set);
    let writes = set.wired().map(|field| {
        let binding = &field.binding;
        let with = field.attrs.with.as_ref();
        if field.optional_inner.is_some() {
            let call = encode_value(quote!(value), with);
            quote!(if let ::core::option::Option::Some(value) = #binding { #call; })
        } else {
            let call = encode_value(quote!(#binding), with);
            quote!(#call;)
        }
    });
    let unknown = set.unknown().map(|field| {
        let binding = &field.binding;
        quote!(w.bytes(&#binding.bytes);)
    });

    quote! {
        let frame = w.begin(#mask);
        #(#writes)*
        #unknown
        w.end(frame);
    }
}

fn size_hint_value(value: TokenStream, with: Option<&syn::Path>) -> TokenStream {
    match with {
        Some(_) => quote!(::core::option::Option::None),
        None => quote!(__tyx::Encode::size_hint(#value)),
    }
}

fn size_hint_fields(set: &FieldSet) -> TokenStream {
    let mask = mask_expr(set);
    let wires = set.wired().map(|field| {
        let binding = &field.binding;
        if field.optional_inner.is_some() {
            let hint = size_hint_value(quote!(value), field.attrs.with.as_ref());
            quote! {
                if let ::core::option::Option::Some(value) = #binding {
                    __size = __size.checked_add((#hint)?)?;
                }
            }
        } else {
            let hint = size_hint_value(quote!(#binding), field.attrs.with.as_ref());
            quote!(__size = __size.checked_add((#hint)?)?;)
        }
    });
    let unknown = set.unknown().map(|field| {
        let binding = &field.binding;
        quote!(__size = __size.checked_add(#binding.bytes.len())?;)
    });

    quote! {
        {
            let mut __size = 0usize;
            let __mask = #mask;
            if __mask != 0 {
                __size = __size.checked_add(__tyx::__private::varint_len(__mask))?;
            }
            #(#wires)*
            #unknown
            let __header = ((u64::try_from(__size).ok()?) << 1) | u64::from(__mask != 0);
            __size.checked_add(__tyx::__private::varint_len(__header))
        }
    }
}

fn size_hint_arm(variant: &VariantInfo) -> TokenStream {
    let variant_ident = &variant.ident;
    let index = variant.index;
    match &variant.kind {
        _ if variant.holds_index() => {
            quote! {
                Self::#variant_ident(index) => ::core::option::Option::Some(
                    __tyx::__private::varint_len(u64::from(*index) << 1)
                ),
            }
        }
        VariantKind::Unit => {
            quote!(Self::#variant_ident => ::core::option::Option::Some(__tyx::__private::varint_len((#index as u64) << 1)),)
        }
        VariantKind::Newtype(inner) => {
            let hint = size_hint_value(quote!(value), inner.with.as_ref());
            quote! {
                Self::#variant_ident(value) => {
                    let __inner = #hint?;
                    let __frame = __inner.checked_add(
                        __tyx::__private::varint_len((u64::try_from(__inner).ok()?) << 1)
                    )?;
                    __frame.checked_add(__tyx::__private::varint_len((#index as u64) << 1 | 1))
                }
            }
        }
        VariantKind::Fields(set) => {
            let pattern = destructure(&quote!(Self::#variant_ident), set);
            let fields = size_hint_fields(set);
            quote! {
                #pattern => {
                    let __frame = (#fields)?;
                    __frame.checked_add(__tyx::__private::varint_len((#index as u64) << 1 | 1))
                }
            }
        }
    }
}

fn encode_arm(variant: &VariantInfo) -> TokenStream {
    let variant_ident = &variant.ident;
    let index = variant.index;
    match &variant.kind {
        _ if variant.holds_index() => {
            quote!(Self::#variant_ident(index) => w.tag(u32::from(*index), false),)
        }
        VariantKind::Unit => quote!(Self::#variant_ident => w.tag(#index, false),),
        VariantKind::Newtype(inner) => {
            let call = encode_value(quote!(value), inner.with.as_ref());
            quote! {
                Self::#variant_ident(value) => {
                    w.tag(#index, true);
                    let frame = w.begin(0);
                    #call;
                    w.end(frame);
                }
            }
        }
        VariantKind::Fields(set) => {
            let pattern = destructure(&quote!(Self::#variant_ident), set);
            let fields = encode_fields(set);
            quote!(#pattern => { w.tag(#index, true); #fields })
        }
    }
}

pub(crate) fn expand_encode(input: &DeriveInput, body: &Body) -> TokenStream {
    let ident = &input.ident;
    let generics = with_bound(&input.generics, &quote!(__tyx::Encode));
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    let encode = match body {
        Body::Newtype(inner) => {
            let call = encode_value(quote!(&self.0), inner.with.as_ref());
            quote!(#call;)
        }
        Body::Struct(set) => {
            let pattern = destructure(&quote!(Self), set);
            let fields = encode_fields(set);
            quote! {
                let #pattern = self;
                #fields
            }
        }
        Body::Enum(variants) if variants.is_empty() => quote!(match *self {}),
        Body::Enum(variants) => {
            let arms = variants.iter().map(encode_arm);
            quote!(match self { #(#arms)* })
        }
    };
    let size_hint = match body {
        Body::Newtype(inner) => size_hint_value(quote!(&self.0), inner.with.as_ref()),
        Body::Struct(set) => {
            let pattern = destructure(&quote!(Self), set);
            let fields = size_hint_fields(set);
            quote! {
                let #pattern = self;
                #fields
            }
        }
        Body::Enum(variants) if variants.is_empty() => quote!(match *self {}),
        Body::Enum(variants) => {
            let arms = variants.iter().map(size_hint_arm);
            quote!(match self { #(#arms)* })
        }
    };
    quote! {
        impl #impl_generics __tyx::Encode for #ident #ty_generics #where_clause {
            #[inline]
            fn encode(&self, w: &mut __tyx::Writer) {
                #encode
            }

            #[inline]
            fn size_hint(&self) -> ::core::option::Option<usize> {
                #size_hint
            }
        }
    }
}

fn decode_field(set: &FieldSet, field: &FieldInfo, known_optional: u32) -> TokenStream {
    if field.attrs.unknown {
        let ty = &field.ty;
        return quote!(<#ty>::rest(r, mask, #known_optional)?);
    }
    if field.attrs.skip {
        return quote!(::core::default::Default::default());
    }

    let call = decode_value(quote!(r), field.attrs.with.as_ref());
    let bit = set.optional_bits().find(|(_, optional)| optional.member == field.member).map(|(bit, _)| bit);
    if let Some(bit) = bit {
        return quote! {
            if mask & (1u64 << #bit) != 0 {
                ::core::option::Option::Some(#call)
            } else {
                ::core::option::Option::None
            }
        };
    }
    if field.attrs.default {
        return quote!(if r.is_empty() { ::core::default::Default::default() } else { #call });
    }
    call
}

fn decode_arm(name: &str, variant: &VariantInfo) -> TokenStream {
    let variant_ident = &variant.ident;
    let index = variant.index;
    let missing_payload = quote! {
        (#index, false) => ::core::result::Result::Err(
            __tyx::Error::MissingPayload { ty: #name, index: #index }
        ),
    };
    match &variant.kind {
        VariantKind::Unit => quote! {
            (#index, false) => ::core::result::Result::Ok(Self::#variant_ident),
            (#index, true) => ::core::result::Result::Err(
                __tyx::Error::UnexpectedPayload { ty: #name, index: #index }
            ),
        },
        VariantKind::Newtype(inner) => {
            let call = decode_value(quote!(&mut body), inner.with.as_ref());
            quote! {
                (#index, true) => {
                    let (mut body, _) = r.frame()?;
                    ::core::result::Result::Ok(Self::#variant_ident(#call))
                }
                #missing_payload
            }
        }
        VariantKind::Fields(set) => {
            let fields = decode_fields(&quote!(Self::#variant_ident), set);
            quote! {
                (#index, true) => { #fields }
                #missing_payload
            }
        }
    }
}

fn decode_fallback(name: &str, variants: &[VariantInfo]) -> TokenStream {
    let Some(other) = variants.iter().find(|variant| variant.is_other) else {
        return quote!(::core::result::Result::Err(__tyx::Error::UnknownVariant { ty: #name, index }));
    };
    let variant_ident = &other.ident;
    if other.holds_index() {
        quote! {
            ::core::convert::TryFrom::try_from(index)
                .map(Self::#variant_ident)
                .map_err(|_| __tyx::Error::UnknownVariant { ty: #name, index })
        }
    } else {
        quote!(::core::result::Result::Ok(Self::#variant_ident))
    }
}

fn decode_enum(name: &str, variants: &[VariantInfo]) -> TokenStream {
    let arms = variants.iter().filter(|variant| !variant.holds_index()).map(|variant| decode_arm(name, variant));
    let skip_payload = quote!(if has_payload {
        r.skip_frame()?;
    });
    let fallback = decode_fallback(name, variants);
    quote! {
        match r.tag()? {
            #(#arms)*
            (index, has_payload) => {
                #skip_payload
                #fallback
            }
        }
    }
}

fn decode_fields(path: &TokenStream, set: &FieldSet) -> TokenStream {
    let known_optional = set.optional_bits().count() as u32;
    let mask = if known_optional > 0 || set.unknown().is_some() { quote!(mask) } else { quote!(_) };
    let inits = set.fields.iter().map(|field| {
        let member = &field.member;
        let value = decode_field(set, field, known_optional);
        quote!(#member: #value)
    });
    quote! {
        let (mut body, #mask) = r.frame()?;
        let r = &mut body;
        ::core::result::Result::Ok(#path { #(#inits),* })
    }
}

pub(crate) fn expand_decode(input: &DeriveInput, name: &str, body: &Body) -> TokenStream {
    let ident = &input.ident;
    let mut generics = input.generics.clone();
    let lifetimes: Vec<_> = generics.lifetimes().map(|param| param.lifetime.clone()).collect();
    generics.params.insert(0, parse_quote!('de));
    let where_clause = generics.make_where_clause();
    for lifetime in &lifetimes {
        where_clause.predicates.push(parse_quote!('de: #lifetime));
    }
    let decoded_types: Vec<&Type> = match body {
        Body::Newtype(inner) => inner.with.is_none().then_some(&inner.ty).into_iter().collect(),
        Body::Struct(set) => decoded_field_types(set),
        Body::Enum(variants) => variants
            .iter()
            .flat_map(|variant| match &variant.kind {
                VariantKind::Unit => Vec::new(),
                VariantKind::Newtype(inner) => inner.with.is_none().then_some(&inner.ty).into_iter().collect(),
                VariantKind::Fields(set) => decoded_field_types(set),
            })
            .collect(),
    };
    for param in input.generics.type_params() {
        let param = &param.ident;
        where_clause.predicates.push(parse_quote!(#param: __tyx::Decode<'de>));
    }
    for ty in decoded_types.into_iter().filter(|ty| mentions_static(ty)) {
        where_clause.predicates.push(parse_quote!(#ty: __tyx::Decode<'de>));
    }
    let (impl_generics, _, where_clause) = generics.split_for_impl();
    let (_, ty_generics, _) = input.generics.split_for_impl();
    let decode = match body {
        Body::Newtype(inner) => {
            let call = decode_value(quote!(r), inner.with.as_ref());
            quote!(::core::result::Result::Ok(Self(#call)))
        }
        Body::Struct(set) => decode_fields(&quote!(Self), set),
        Body::Enum(variants) => decode_enum(name, variants),
    };
    quote! {
        #[allow(private_bounds)]
        impl #impl_generics __tyx::Decode<'de> for #ident #ty_generics #where_clause {
            #[inline]
            fn decode(r: &mut __tyx::Reader<'de>) -> ::core::result::Result<Self, __tyx::Error> {
                #decode
            }
        }
    }
}

fn decoded_field_types(set: &FieldSet) -> Vec<&Type> {
    set.wired().filter(|field| field.attrs.with.is_none()).map(FieldInfo::wire_ty).collect()
}

fn mentions_static(ty: &Type) -> bool {
    struct Finder(bool);
    impl<'ast> syn::visit::Visit<'ast> for Finder {
        fn visit_lifetime(&mut self, lifetime: &'ast syn::Lifetime) {
            self.0 |= lifetime.ident == "static";
        }
    }
    let mut finder = Finder(false);
    syn::visit::Visit::visit_type(&mut finder, ty);
    finder.0
}
