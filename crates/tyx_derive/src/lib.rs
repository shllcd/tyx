use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, format_ident, quote};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::visit_mut::VisitMut;
use syn::{
    Attribute, Data, DataEnum, DeriveInput, Fields, GenericArgument, GenericParam, Generics, Ident, LitStr, Member, PathArguments, Type,
    parse_macro_input, parse_quote,
};
use tyx_ir::{MAX_OPTIONAL_FIELDS, variant_indexes};

#[proc_macro_derive(Type, attributes(tyx))]
pub fn derive_type(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(&input).unwrap_or_else(syn::Error::into_compile_error).into()
}

#[derive(Default)]
struct ContainerAttrs {
    name: Option<String>,
    tag: Option<String>,
    krate: Option<syn::Path>,
    encode_only: bool,
    is_screaming_snake_case: bool,
}

#[derive(Default)]
struct FieldAttrs {
    default: bool,
    skip: bool,
    unknown: bool,
    with: Option<syn::Path>,
}

struct NewtypeField {
    ty: Type,
    with: Option<syn::Path>,
}

struct FieldInfo {
    member: Member,
    name: String,
    ty: Type,
    optional_inner: Option<Type>,
    attrs: FieldAttrs,
    binding: Ident,
}

impl FieldInfo {
    fn wire_ty(&self) -> &Type {
        self.optional_inner.as_ref().unwrap_or(&self.ty)
    }
}

struct FieldSet {
    is_named: bool,
    fields: Vec<FieldInfo>,
}

impl FieldSet {
    fn wired(&self) -> impl Iterator<Item = &FieldInfo> {
        self.fields.iter().filter(|field| !field.attrs.skip && !field.attrs.unknown)
    }

    fn unknown(&self) -> Option<&FieldInfo> {
        self.fields.iter().find(|field| field.attrs.unknown)
    }

    fn optional_bits(&self) -> impl Iterator<Item = (u32, &FieldInfo)> {
        self.wired().filter(|field| field.optional_inner.is_some()).zip(0..).map(|(field, bit)| (bit, field))
    }
}

enum VariantKind {
    Unit,
    Newtype(Box<NewtypeField>),
    Fields(FieldSet),
}

struct VariantInfo {
    ident: Ident,
    kind: VariantKind,
    is_other: bool,
    index: u32,
    pinned: Option<u32>,
}

impl VariantInfo {
    fn holds_index(&self) -> bool {
        self.is_other && matches!(self.kind, VariantKind::Newtype(_))
    }
}

enum Body {
    Newtype(Box<NewtypeField>),
    Struct(FieldSet),
    Enum(Vec<VariantInfo>),
}

fn expand(input: &DeriveInput) -> syn::Result<TokenStream> {
    let attrs = container_attrs(&input.attrs)?;
    if let Some(param) = input.generics.const_params().next() {
        return Err(syn::Error::new_spanned(param, "#[derive(Type)] does not support const generics"));
    }
    let body = body(input)?;
    if attrs.is_screaming_snake_case && !matches!(body, Body::Enum(_)) {
        return Err(syn::Error::new_spanned(&input.ident, "#[tyx(rename_all)] renames enum variants"));
    }
    let name = attrs.name.clone().unwrap_or_else(|| input.ident.unraw().to_string());
    let describe = expand_type(input, &attrs, &name, &body);
    let encode = expand_encode(input, &body);
    let decode = if attrs.encode_only { TokenStream::new() } else { expand_decode(input, &name, &body) };
    let export = expand_export(input);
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

fn body(input: &DeriveInput) -> syn::Result<Body> {
    match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
                Ok(Body::Newtype(Box::new(newtype_field(&unnamed.unnamed[0])?)))
            }
            fields => Ok(Body::Struct(field_set(fields)?)),
        },
        Data::Enum(data) => Ok(Body::Enum(variants(&input.ident, data)?)),
        Data::Union(data) => Err(syn::Error::new_spanned(data.union_token, "#[derive(Type)] does not support unions")),
    }
}

fn variants(ident: &Ident, data: &DataEnum) -> syn::Result<Vec<VariantInfo>> {
    let discriminants = data.variants.iter().map(|variant| variant.discriminant.as_ref());
    let pinned = discriminants.map(|pinned| pinned.map(|(_, expr)| pinned_index(expr)).transpose()).collect::<syn::Result<Vec<_>>>()?;

    let mut variants = Vec::with_capacity(data.variants.len());
    for ((variant, pinned), index) in data.variants.iter().zip(&pinned).zip(variant_indexes(pinned.iter().copied())) {
        let is_other = variant_is_other(&variant.attrs)?;
        let kind = variant_kind(&variant.fields)?;
        if is_other && matches!(kind, VariantKind::Fields(_)) {
            return Err(syn::Error::new_spanned(variant, "#[tyx(other)] requires a unit variant or one holding the index"));
        }
        variants.push(VariantInfo { ident: variant.ident.clone(), kind, is_other, index, pinned: *pinned });
    }

    for (position, variant) in variants.iter().enumerate() {
        let is_repeated = variants[..position].iter().any(|earlier| earlier.index == variant.index);
        if is_repeated {
            let message = format!("variant index {} is already used", variant.index);
            return Err(syn::Error::new_spanned(&data.variants[position], message));
        }
    }
    if variants.iter().filter(|variant| variant.is_other).count() > 1 {
        return Err(syn::Error::new_spanned(ident, "only one variant may be #[tyx(other)]"));
    }
    Ok(variants)
}

fn variant_kind(fields: &Fields) -> syn::Result<VariantKind> {
    match fields {
        Fields::Unit => Ok(VariantKind::Unit),
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => {
            Ok(VariantKind::Newtype(Box::new(newtype_field(&unnamed.unnamed[0])?)))
        }
        fields => Ok(VariantKind::Fields(field_set(fields)?)),
    }
}

fn container_attrs(attrs: &[Attribute]) -> syn::Result<ContainerAttrs> {
    let mut parsed = ContainerAttrs::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("tyx")) {
        attr.parse_nested_meta(|meta| container_attr(&mut parsed, &meta))?;
    }
    Ok(parsed)
}

fn container_attr(parsed: &mut ContainerAttrs, meta: &ParseNestedMeta<'_>) -> syn::Result<()> {
    if meta.path.is_ident("name") {
        parsed.name = Some(meta.value()?.parse::<LitStr>()?.value());
    } else if meta.path.is_ident("tag") {
        parsed.tag = Some(meta.value()?.parse::<LitStr>()?.value());
    } else if meta.path.is_ident("crate") {
        parsed.krate = Some(meta.value()?.parse()?);
    } else if meta.path.is_ident("encode_only") {
        parsed.encode_only = true;
    } else if meta.path.is_ident("rename_all") {
        require_screaming_snake_case(&meta.value()?.parse()?)?;
        parsed.is_screaming_snake_case = true;
    } else {
        return Err(meta.error("expected `name`, `tag`, `crate`, `encode_only` or `rename_all`"));
    }
    Ok(())
}

fn require_screaming_snake_case(case: &LitStr) -> syn::Result<()> {
    if case.value() == "SCREAMING_SNAKE_CASE" {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(case, "the only supported case is `SCREAMING_SNAKE_CASE`"))
    }
}

fn screaming_snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if c.is_uppercase() && previous.is_some_and(|previous| previous.is_lowercase() || previous.is_ascii_digit()) {
            out.push('_');
        }
        out.extend(c.to_uppercase());
        previous = Some(c);
    }
    out
}

fn pinned_index(expr: &syn::Expr) -> syn::Result<u32> {
    match expr {
        syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Int(int), .. }) => int.base10_parse(),
        _ => Err(syn::Error::new_spanned(expr, "#[derive(Type)] needs an integer literal discriminant")),
    }
}

fn field_attrs(attrs: &[Attribute]) -> syn::Result<FieldAttrs> {
    let mut parsed = FieldAttrs::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("tyx")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("default") {
                parsed.default = true;
            } else if meta.path.is_ident("skip") {
                parsed.skip = true;
            } else if meta.path.is_ident("unknown") {
                parsed.unknown = true;
            } else if meta.path.is_ident("with") {
                let path: LitStr = meta.value()?.parse()?;
                parsed.with = Some(path.parse()?);
            } else {
                return Err(meta.error("expected `default`, `skip`, `unknown` or `with`"));
            }
            Ok(())
        })?;
    }
    Ok(parsed)
}

fn newtype_field(field: &syn::Field) -> syn::Result<NewtypeField> {
    let attrs = field_attrs(&field.attrs)?;
    if attrs.default || attrs.skip || attrs.unknown {
        return Err(syn::Error::new_spanned(field, "newtypes only support #[tyx(with = \"...\")]"));
    }
    Ok(NewtypeField { ty: field.ty.clone(), with: attrs.with })
}

fn variant_is_other(attrs: &[Attribute]) -> syn::Result<bool> {
    let mut is_other = false;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("tyx")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("other") {
                is_other = true;
                Ok(())
            } else {
                Err(meta.error("expected `other`"))
            }
        })?;
    }
    Ok(is_other)
}

fn field_set(fields: &Fields) -> syn::Result<FieldSet> {
    let mut infos = Vec::with_capacity(fields.len());
    for (index, field) in fields.iter().enumerate() {
        let attrs = field_attrs(&field.attrs)?;
        let (member, name) = match &field.ident {
            Some(ident) => (Member::Named(ident.clone()), ident.unraw().to_string()),
            None => (Member::Unnamed(index.into()), String::new()),
        };
        let optional_inner = option_inner(&field.ty).cloned();
        if attrs.default && optional_inner.is_some() {
            return Err(syn::Error::new_spanned(field, "optional fields are already absent when missing; drop #[tyx(default)]"));
        }
        if attrs.unknown && (attrs.default || attrs.skip || index + 1 != fields.len()) {
            return Err(syn::Error::new_spanned(field, "#[tyx(unknown)] goes alone on the last field"));
        }
        if attrs.with.is_some() && (attrs.skip || attrs.unknown) {
            let msg = "#[tyx(with)] cannot be combined with skip or unknown";
            return Err(syn::Error::new_spanned(field, msg));
        }
        infos.push(FieldInfo { member, name, ty: field.ty.clone(), optional_inner, attrs, binding: format_ident!("__field{index}") });
    }
    let set = FieldSet { is_named: matches!(fields, Fields::Named(_)), fields: infos };
    if set.optional_bits().count() > MAX_OPTIONAL_FIELDS {
        return Err(syn::Error::new(Span::call_site(), format!("at most {MAX_OPTIONAL_FIELDS} Option fields fit the presence mask")));
    }
    Ok(set)
}

fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(path) = ty else { return None };
    if path.qself.is_some() {
        return None;
    }
    let segment = path.path.segments.last()?;
    if segment.ident != "Option" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else { return None };
    match args.args.first() {
        Some(GenericArgument::Type(inner)) if args.args.len() == 1 => Some(inner),
        _ => None,
    }
}

fn type_param_names(generics: &Generics) -> Vec<Ident> {
    generics.type_params().map(|param| param.ident.clone()).collect()
}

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

fn with_bound(generics: &Generics, bound: &TokenStream) -> Generics {
    let mut generics = generics.clone();
    for param in &mut generics.params {
        if let GenericParam::Type(param) = param {
            param.bounds.push(parse_quote!(#bound));
        }
    }
    generics
}

fn quote_option(value: Option<impl ToTokens>) -> TokenStream {
    match value {
        Some(value) => quote!(::core::option::Option::Some(#value)),
        None => quote!(::core::option::Option::None),
    }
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

fn expand_type(input: &DeriveInput, attrs: &ContainerAttrs, name: &str, body: &Body) -> TokenStream {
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

fn encode_fields(set: &FieldSet) -> TokenStream {
    let mut bits: Vec<TokenStream> = set
        .optional_bits()
        .map(|(bit, field)| {
            let binding = &field.binding;
            quote!(| (u64::from(#binding.is_some()) << #bit))
        })
        .collect();
    let unknown = set.unknown().map(|field| {
        let binding = &field.binding;
        bits.push(quote!(| #binding.mask));
        quote!(w.bytes(&#binding.bytes);)
    });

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

    quote! {
        let frame = w.begin(0u64 #(#bits)*);
        #(#writes)*
        #unknown
        w.end(frame);
    }
}

fn encode_arm(variant: &VariantInfo) -> TokenStream {
    let variant_ident = &variant.ident;
    let index = variant.index;
    match &variant.kind {
        _ if variant.holds_index() => quote!(Self::#variant_ident(index) => w.tag(u32::from(*index), false),),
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

fn expand_encode(input: &DeriveInput, body: &Body) -> TokenStream {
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
    quote! {
        impl #impl_generics __tyx::Encode for #ident #ty_generics #where_clause {
            #[inline]
            fn encode(&self, w: &mut __tyx::Writer) {
                #encode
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

fn expand_decode(input: &DeriveInput, name: &str, body: &Body) -> TokenStream {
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
                VariantKind::Newtype(inner) => {
                    inner.with.is_none().then_some(&inner.ty).into_iter().collect()
                }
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
    set.wired()
        .filter(|field| field.attrs.with.is_none())
        .map(FieldInfo::wire_ty)
        .collect()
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

/// A generic type is exported over `Param<i>`, which yields its generic definition, unless bounds
/// beyond `Type` rule that out; then it reaches the schema only through a non-generic type using it.
fn expand_export(input: &DeriveInput) -> TokenStream {
    let bounded = input.generics.where_clause.is_some() || input.generics.type_params().any(|param| !param.bounds.is_empty());
    if bounded {
        return TokenStream::new();
    }
    let ident = &input.ident;
    let mut index = 0usize;
    let args = input.generics.params.iter().filter_map(|param| match param {
        GenericParam::Lifetime(_) => Some(quote!('static)),
        GenericParam::Type(_) => {
            index += 1;
            let param = index - 1;
            Some(quote!(__tyx::Param<#param>))
        }
        GenericParam::Const(_) => None,
    });
    let args: Vec<TokenStream> = args.collect();
    let ty = if args.is_empty() { quote!(#ident) } else { quote!(#ident<#(#args),*>) };
    quote! {
        __tyx::__export!(<#ty as __tyx::Type>::ty);
    }
}

#[cfg(test)]
mod tests {
    use super::screaming_snake_case;

    #[test]
    fn splits_words_at_case_changes() {
        assert_eq!(screaming_snake_case("Mangalib"), "MANGALIB");
        assert_eq!(screaming_snake_case("CdnlibsApi"), "CDNLIBS_API");
        assert_eq!(screaming_snake_case("Mp4Video"), "MP4_VIDEO");
    }
}
