use proc_macro2::Span;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::meta::ParseNestedMeta;
use syn::{
    Attribute, Data, DataEnum, DeriveInput, Fields, GenericArgument, GenericParam, Generics, Ident, LitStr, Member, PathArguments, Type,
    parse_quote,
};
use tyx_ir::{MAX_OPTIONAL_FIELDS, variant_indexes};

#[derive(Default)]
pub(crate) struct ContainerAttrs {
    pub name: Option<String>,
    pub tag: Option<String>,
    pub krate: Option<syn::Path>,
    pub encode_only: bool,
    pub is_screaming_snake_case: bool,
}

#[derive(Default)]
pub(crate) struct FieldAttrs {
    pub default: bool,
    pub skip: bool,
    pub unknown: bool,
    pub with: Option<syn::Path>,
}

pub(crate) struct NewtypeField {
    pub ty: Type,
    pub with: Option<syn::Path>,
}

pub(crate) struct FieldInfo {
    pub member: Member,
    pub name: String,
    pub ty: Type,
    pub optional_inner: Option<Type>,
    pub attrs: FieldAttrs,
    pub binding: Ident,
}

impl FieldInfo {
    pub fn wire_ty(&self) -> &Type {
        self.optional_inner.as_ref().unwrap_or(&self.ty)
    }
}

pub(crate) struct FieldSet {
    pub is_named: bool,
    pub fields: Vec<FieldInfo>,
}

impl FieldSet {
    pub fn wired(&self) -> impl Iterator<Item = &FieldInfo> {
        self.fields.iter().filter(|field| !field.attrs.skip && !field.attrs.unknown)
    }

    pub fn unknown(&self) -> Option<&FieldInfo> {
        self.fields.iter().find(|field| field.attrs.unknown)
    }

    pub fn optional_bits(&self) -> impl Iterator<Item = (u32, &FieldInfo)> {
        self.wired().filter(|field| field.optional_inner.is_some()).zip(0..).map(|(field, bit)| (bit, field))
    }
}

pub(crate) enum VariantKind {
    Unit,
    Newtype(Box<NewtypeField>),
    Fields(FieldSet),
}

pub(crate) struct VariantInfo {
    pub ident: Ident,
    pub kind: VariantKind,
    pub is_other: bool,
    pub index: u32,
    pub pinned: Option<u32>,
}

impl VariantInfo {
    pub fn holds_index(&self) -> bool {
        self.is_other && matches!(self.kind, VariantKind::Newtype(_))
    }
}

pub(crate) enum Body {
    Newtype(Box<NewtypeField>),
    Struct(FieldSet),
    Enum(Vec<VariantInfo>),
}

pub(crate) fn container_attrs(attrs: &[Attribute]) -> syn::Result<ContainerAttrs> {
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
        let case: LitStr = meta.value()?.parse()?;
        if case.value() != "SCREAMING_SNAKE_CASE" {
            let msg = "the only supported case is `SCREAMING_SNAKE_CASE`";
            return Err(syn::Error::new_spanned(case, msg));
        }
        parsed.is_screaming_snake_case = true;
    } else {
        return Err(meta.error("expected `name`, `tag`, `crate`, `encode_only` or `rename_all`"));
    }
    Ok(())
}

pub(crate) fn body(input: &DeriveInput, attrs: &ContainerAttrs) -> syn::Result<Body> {
    match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => Ok(Body::Newtype(Box::new(newtype_field(&unnamed.unnamed[0])?))),
            fields => Ok(Body::Struct(field_set(fields)?)),
        },
        Data::Enum(data) => Ok(Body::Enum(variants(&input.ident, data, attrs.tag.is_some())?)),
        Data::Union(data) => Err(syn::Error::new_spanned(data.union_token, "#[derive(Type)] does not support unions")),
    }
}

fn variants(ident: &Ident, data: &DataEnum, is_tagged: bool) -> syn::Result<Vec<VariantInfo>> {
    let discriminants = data.variants.iter().map(|variant| variant.discriminant.as_ref());
    let pinned = discriminants.map(|pinned| pinned.map(|(_, expr)| pinned_index(expr)).transpose()).collect::<syn::Result<Vec<_>>>()?;

    let indexes = variant_indexes(pinned.iter().copied());
    let mut variants = Vec::with_capacity(data.variants.len());
    for ((variant, pinned), index) in data.variants.iter().zip(&pinned).zip(indexes) {
        let is_other = variant_is_other(&variant.attrs)?;
        let kind = variant_kind(&variant.fields)?;
        validate_variant(variant, &kind, is_other, is_tagged)?;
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

fn validate_variant(variant: &syn::Variant, kind: &VariantKind, is_other: bool, is_tagged: bool) -> syn::Result<()> {
    if is_other {
        validate_other_variant(variant, kind, is_tagged)?;
    }
    if is_tagged && matches!(kind, VariantKind::Fields(set) if !set.is_named) {
        return Err(syn::Error::new_spanned(variant, "internally tagged enum cannot have a tuple variant"));
    }
    Ok(())
}

fn validate_other_variant(variant: &syn::Variant, kind: &VariantKind, is_tagged: bool) -> syn::Result<()> {
    match kind {
        VariantKind::Unit => Ok(()),
        VariantKind::Newtype(inner) if is_other_index_type(&inner.ty) => {
            if is_tagged {
                let msg = "internally tagged enum cannot have an `other` variant holding an index";
                return Err(syn::Error::new_spanned(variant, msg));
            }
            Ok(())
        }
        _ => {
            let msg = "#[tyx(other)] requires a unit variant or one holding a u8, u16 or u32";
            Err(syn::Error::new_spanned(variant, msg))
        }
    }
}

fn is_other_index_type(ty: &Type) -> bool {
    let Type::Path(path) = ty else { return false };
    if path.qself.is_some() {
        return false;
    }
    path.path.get_ident().is_some_and(|ident| matches!(ident.to_string().as_str(), "u8" | "u16" | "u32"))
}

fn variant_kind(fields: &Fields) -> syn::Result<VariantKind> {
    match fields {
        Fields::Unit => Ok(VariantKind::Unit),
        Fields::Unnamed(unnamed) if unnamed.unnamed.len() == 1 => Ok(VariantKind::Newtype(Box::new(newtype_field(&unnamed.unnamed[0])?))),
        fields => Ok(VariantKind::Fields(field_set(fields)?)),
    }
}

pub(crate) fn screaming_snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    for (index, &c) in chars.iter().enumerate() {
        if index > 0 && c.is_uppercase() {
            let prev = chars[index - 1];
            let starts_word = prev.is_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_uppercase() && chars.get(index + 1).is_some_and(|next| next.is_lowercase()));
            if starts_word {
                out.push('_');
            }
        }
        out.extend(c.to_uppercase());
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
            let msg = "optional fields are already absent when missing; drop #[tyx(default)]";
            return Err(syn::Error::new_spanned(field, msg));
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
        let msg = format!("at most {MAX_OPTIONAL_FIELDS} Option fields fit the presence mask");
        return Err(syn::Error::new(Span::call_site(), msg));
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

pub(crate) fn with_bound(generics: &Generics, bound: &proc_macro2::TokenStream) -> Generics {
    let mut generics = generics.clone();
    for param in &mut generics.params {
        if let GenericParam::Type(param) = param {
            param.bounds.push(parse_quote!(#bound));
        }
    }
    generics
}

pub(crate) fn quote_option(value: Option<impl quote::ToTokens>) -> proc_macro2::TokenStream {
    match value {
        Some(value) => quote!(::core::option::Option::Some(#value)),
        None => quote!(::core::option::Option::None),
    }
}

#[cfg(test)]
mod tests {
    use super::screaming_snake_case;

    #[test]
    fn splits_words_at_case_changes() {
        assert_eq!(screaming_snake_case("Async"), "ASYNC");
        assert_eq!(screaming_snake_case("LoremIpsum"), "LOREM_IPSUM");
        assert_eq!(screaming_snake_case("Mp4Video"), "MP4_VIDEO");
        assert_eq!(screaming_snake_case("HTTPServer"), "HTTP_SERVER");
        assert_eq!(screaming_snake_case("APIKey"), "API_KEY");
    }
}
