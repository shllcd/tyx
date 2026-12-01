#![no_std]

extern crate alloc;

use alloc::borrow::ToOwned;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use serde::{Deserialize, Serialize};

mod compat;
mod fingerprint;

pub use compat::{Break, Compat, compat};

pub const MAX_OPTIONAL_FIELDS: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schema {
    pub types: Vec<Def>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Def {
    pub name: String,
    pub module: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
    #[serde(flatten)]
    pub shape: Shape,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shape {
    Newtype {
        ty: Ty,
    },
    Struct {
        fields: Fields,
    },
    Enum {
        variants: Vec<Variant>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        other: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "style", content = "fields", rename_all = "snake_case")]
pub enum Fields {
    Named(Vec<Field>),
    Tuple(Vec<Field>),
}

impl Fields {
    #[must_use]
    pub fn as_slice(&self) -> &[Field] {
        match self {
            Self::Named(fields) | Self::Tuple(fields) => fields,
        }
    }

    /// Each field with its presence mask bit, `None` for a required field.
    pub fn optional_bits(&self) -> impl Iterator<Item = (Option<u32>, &Field)> {
        self.as_slice().iter().scan(0u32, |next, field| {
            let bit = field.optional.then(|| {
                *next += 1;
                *next - 1
            });
            Some((bit, field))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub ty: Ty,
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variant {
    pub name: String,
    /// The pinned wire index; `None` follows the previous variant's index, or is 0 for the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    #[serde(flatten)]
    pub payload: Payload,
}

impl Variant {
    /// The largest unknown index an `other` variant of this shape holds; `None` when it cannot hold one.
    #[must_use]
    pub fn max_held_index(&self) -> Option<u32> {
        match &self.payload {
            Payload::Newtype { ty: Ty::U8 } => Some(u8::MAX.into()),
            Payload::Newtype { ty: Ty::U16 } => Some(u16::MAX.into()),
            Payload::Newtype { ty: Ty::U32 } => Some(u32::MAX),
            _ => None,
        }
    }
}

/// The wire index of each variant from its pinned index, in declaration order.
pub fn variant_indexes(pinned: impl IntoIterator<Item = Option<u32>>) -> impl Iterator<Item = u32> {
    pinned.into_iter().scan(0u32, |next, pinned| {
        let index = pinned.unwrap_or(*next);
        *next = index.wrapping_add(1);
        Some(index)
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "payload", rename_all = "snake_case")]
pub enum Payload {
    Unit,
    Newtype { ty: Ty },
    Fields { fields: Fields },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ty {
    Unit,
    Bool,
    U8,
    U16,
    U32,
    U64,
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    Str,
    Bytes,
    Uuid,
    Timestamp,
    Json,
    Option {
        of: Box<Ty>,
    },
    Seq {
        of: Box<Ty>,
    },
    Set {
        of: Box<Ty>,
    },
    Map {
        key: Box<Ty>,
        value: Box<Ty>,
    },
    Array {
        of: Box<Ty>,
        len: usize,
    },
    Tuple {
        of: Vec<Ty>,
    },
    Named {
        name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<Ty>,
    },
    Param {
        index: usize,
    },
}

impl Ty {
    /// A sequence of `of`; a sequence of `u8` is `Bytes`.
    #[must_use]
    pub fn seq(of: Self) -> Self {
        if of == Self::U8 { Self::Bytes } else { Self::Seq { of: Box::new(of) } }
    }

    /// The value a missing `default` field decodes to, as JSON; `None` for a type without one.
    #[must_use]
    pub fn zero_value(&self) -> Option<serde_json::Value> {
        use serde_json::Value;
        match self {
            Self::Unit | Self::Option { .. } => Some(Value::Null),
            Self::Bool => Some(Value::Bool(false)),
            Self::U8 | Self::U16 | Self::U32 | Self::U64 | Self::I8 | Self::I16 | Self::I32 | Self::I64 => Some(Value::from(0)),
            Self::F32 | Self::F64 => Some(Value::from(0.0)),
            Self::Str | Self::Bytes => Some(Value::String(String::new())),
            Self::Seq { of } if **of == Self::U8 => Some(Value::String(String::new())),
            Self::Seq { .. } | Self::Set { .. } => Some(Value::Array(Vec::new())),
            Self::Map { key, .. } if **key == Self::Str => Some(Value::Object(serde_json::Map::new())),
            Self::Map { .. } => Some(Value::Array(Vec::new())),
            Self::Uuid
            | Self::Timestamp
            | Self::Json
            | Self::Array { .. }
            | Self::Tuple { .. }
            | Self::Named { .. }
            | Self::Param { .. } => None,
        }
    }

    /// Replaces `Param { index }` with `env[index]`; parameters without an argument stay as they are.
    #[must_use]
    pub fn substitute(&self, env: &[Ty]) -> Ty {
        match self {
            Self::Param { index } => env.get(*index).cloned().unwrap_or_else(|| self.clone()),
            Self::Option { of } => Self::Option { of: Box::new(of.substitute(env)) },
            Self::Seq { of } => Self::seq(of.substitute(env)),
            Self::Set { of } => Self::Set { of: Box::new(of.substitute(env)) },
            Self::Array { of, len } => Self::Array { of: Box::new(of.substitute(env)), len: *len },
            Self::Map { key, value } => Self::Map { key: Box::new(key.substitute(env)), value: Box::new(value.substitute(env)) },
            Self::Tuple { of } => Self::Tuple { of: of.iter().map(|ty| ty.substitute(env)).collect() },
            Self::Named { name, args } => Self::Named { name: name.clone(), args: args.iter().map(|ty| ty.substitute(env)).collect() },
            _ => self.clone(),
        }
    }
}

/// Rust-like notation, the inverse of [`Ty::from_str`]: `Vec<Option<str>>`, `Map<str, u32>`, `[u8; 4]`, `Page<Book>`.
impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit => f.write_str("()"),
            Self::Bool => f.write_str("bool"),

            Self::U8 => f.write_str("u8"),
            Self::U16 => f.write_str("u16"),
            Self::U32 => f.write_str("u32"),
            Self::U64 => f.write_str("u64"),

            Self::I8 => f.write_str("i8"),
            Self::I16 => f.write_str("i16"),
            Self::I32 => f.write_str("i32"),
            Self::I64 => f.write_str("i64"),

            Self::F32 => f.write_str("f32"),
            Self::F64 => f.write_str("f64"),

            Self::Str => f.write_str("str"),
            Self::Bytes => f.write_str("Vec<u8>"),

            Self::Uuid => f.write_str("Uuid"),
            Self::Timestamp => f.write_str("OffsetDateTime"),
            Self::Json => f.write_str("Json"),

            Self::Option { of } => write!(f, "Option<{of}>"),
            Self::Seq { of } => write!(f, "Vec<{of}>"),
            Self::Set { of } => write!(f, "Set<{of}>"),
            Self::Map { key, value } => write!(f, "Map<{key}, {value}>"),
            Self::Array { of, len } => write!(f, "[{of}; {len}]"),
            Self::Tuple { of } => {
                f.write_str("(")?;
                comma_separated(f, of)?;
                f.write_str(if of.len() == 1 { ",)" } else { ")" })
            }
            Self::Named { name, args } if args.is_empty() => f.write_str(name),
            Self::Named { name, args } => {
                write!(f, "{name}<")?;
                comma_separated(f, args)?;
                f.write_str(">")
            }
            Self::Param { index } => write!(f, "${index}"),
        }
    }
}

fn comma_separated(f: &mut fmt::Formatter<'_>, items: &[Ty]) -> fmt::Result {
    for (index, ty) in items.iter().enumerate() {
        if index > 0 {
            f.write_str(", ")?;
        }
        write!(f, "{ty}")?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseTyError(String);

impl fmt::Display for ParseTyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl core::error::Error for ParseTyError {}

/// Also accepts the Rust spellings `String`, `Box<T>`, `Arc<T>`, `Rc<T>`, `HashSet`/`BTreeSet` and `HashMap`/`BTreeMap`.
impl core::str::FromStr for Ty {
    type Err = ParseTyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut parser = TyParser { text, pos: 0 };
        let ty = parser.ty()?;
        parser.skip_space();
        if parser.pos == text.len() { Ok(ty) } else { Err(parser.error("unexpected trailing input")) }
    }
}

struct TyParser<'a> {
    text: &'a str,
    pos: usize,
}

impl TyParser<'_> {
    fn error(&self, message: &str) -> ParseTyError {
        ParseTyError(format!("{message} at {} in `{}`", self.pos, self.text))
    }

    fn skip_space(&mut self) {
        self.pos += self.text[self.pos..].len() - self.text[self.pos..].trim_start().len();
    }

    fn eat(&mut self, token: char) -> bool {
        self.skip_space();
        if self.text[self.pos..].starts_with(token) {
            self.pos += token.len_utf8();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, token: char) -> Result<(), ParseTyError> {
        if self.eat(token) { Ok(()) } else { Err(self.error(&format!("expected `{token}`"))) }
    }

    fn word(&mut self) -> Result<&str, ParseTyError> {
        self.skip_space();
        let rest = &self.text[self.pos..];
        let len = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':')).unwrap_or(rest.len());
        if len == 0 {
            return Err(self.error("expected a type"));
        }
        self.pos += len;
        Ok(rest[..len].rsplit("::").next().unwrap_or_default())
    }

    fn list(&mut self, close: char) -> Result<Vec<Ty>, ParseTyError> {
        let mut items = Vec::new();
        while !self.eat(close) {
            items.push(self.ty()?);
            if !self.eat(',') {
                self.expect(close)?;
                break;
            }
        }
        Ok(items)
    }

    fn args(&mut self) -> Result<Vec<Ty>, ParseTyError> {
        if self.eat('<') { self.list('>') } else { Ok(Vec::new()) }
    }

    fn ty(&mut self) -> Result<Ty, ParseTyError> {
        if self.eat('(') {
            let of = self.list(')')?;
            return Ok(if of.is_empty() { Ty::Unit } else { Ty::Tuple { of } });
        }
        if self.eat('[') {
            let of = Box::new(self.ty()?);
            if self.eat(']') {
                return Ok(Ty::seq(*of));
            }
            self.expect(';')?;
            let len = self.word()?.parse().map_err(|_| self.error("expected an array length"))?;
            self.expect(']')?;
            return Ok(Ty::Array { of, len });
        }
        if self.eat('$') {
            let index = self.word()?.parse().map_err(|_| self.error("expected a parameter index"))?;
            return Ok(Ty::Param { index });
        }
        let name = self.word()?.to_owned();
        let mut args = self.args()?;
        let one = |args: &mut Vec<Ty>, parser: &Self| match args.len() {
            1 => Ok(Box::new(args.remove(0))),
            _ => Err(parser.error(&format!("`{name}` takes one type argument"))),
        };

        let primitive = match name.as_str() {
            "bool" => Some(Ty::Bool),

            "u8" => Some(Ty::U8),
            "u16" => Some(Ty::U16),
            "u32" => Some(Ty::U32),
            "u64" | "usize" => Some(Ty::U64),

            "i8" => Some(Ty::I8),
            "i16" => Some(Ty::I16),
            "i32" => Some(Ty::I32),
            "i64" | "isize" => Some(Ty::I64),

            "f32" => Some(Ty::F32),
            "f64" => Some(Ty::F64),

            "str" | "String" => Some(Ty::Str),
            "Bytes" => Some(Ty::Bytes),
            "Uuid" => Some(Ty::Uuid),
            "OffsetDateTime" => Some(Ty::Timestamp),
            "Json" => Some(Ty::Json),
            _ => None,
        };
        if let Some(ty) = primitive {
            if !args.is_empty() {
                return Err(self.error(&format!("`{name}` takes no type arguments")));
            }
            return Ok(ty);
        }

        Ok(match name.as_str() {
            "Box" | "Arc" | "Rc" => *one(&mut args, self)?,
            "Option" => Ty::Option { of: one(&mut args, self)? },
            "Vec" | "VecDeque" => Ty::seq(*one(&mut args, self)?),
            "Set" | "HashSet" | "BTreeSet" => Ty::Set { of: one(&mut args, self)? },
            "Map" | "HashMap" | "BTreeMap" => match <[Ty; 2]>::try_from(args) {
                Ok([key, value]) => Ty::Map { key: Box::new(key), value: Box::new(value) },
                Err(_) => return Err(self.error("`Map` takes two type arguments")),
            },
            _ => Ty::Named { name, args },
        })
    }
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "serde skip_serializing_if passes a reference")]
fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Conflict { name: String, first: String, second: String },
    Unknown { name: String, referenced_by: String },
    DefaultWithoutZero { ty: String, field: String },
    TooManyOptional { ty: String },
    DuplicateVariantIndex { ty: String, index: u32 },
    InvalidOther { ty: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict { name, first, second } => {
                write!(f, "type `{name}` is defined differently in `{first}` and `{second}`; rename one with #[tyx(name = \"...\")]")
            }
            Self::Unknown { name, referenced_by } => write!(f, "`{referenced_by}` references unknown type `{name}`"),
            Self::DefaultWithoutZero { ty, field } => {
                write!(f, "`{ty}.{field}` is marked default, but its type has no zero value")
            }
            Self::TooManyOptional { ty } => write!(f, "`{ty}` has more than {MAX_OPTIONAL_FIELDS} optional fields"),
            Self::DuplicateVariantIndex { ty, index } => write!(f, "`{ty}` has two variants with index {index}"),
            Self::InvalidOther { ty } => write!(f, "the `other` variant of `{ty}` must be a unit or hold a u8, u16 or u32"),
        }
    }
}

impl core::error::Error for Error {}

impl Schema {
    /// Combines schemas exported by several binaries; a name may repeat only with an identical definition.
    pub fn merge(schemas: impl IntoIterator<Item = Self>) -> Result<Self, Error> {
        let mut types = BTreeMap::<String, Def>::new();
        for def in schemas.into_iter().flat_map(|schema| schema.types) {
            if let Some(known) = types.get(&def.name)
                && *known != def
            {
                return Err(Error::Conflict { name: def.name, first: known.module.clone(), second: def.module });
            }
            types.entry(def.name.clone()).or_insert(def);
        }
        let schema = Self { types: types.into_values().collect() };
        schema.validate()?;
        Ok(schema)
    }

    #[must_use]
    pub fn def(&self, name: &str) -> Option<&Def> {
        self.types.iter().find(|def| def.name == name)
    }

    /// Unwraps transparent newtypes and normalizes `Seq<u8>` to `Bytes`; stops on cyclic newtypes.
    #[must_use]
    pub fn resolve(&self, ty: &Ty) -> Ty {
        const MAX_DEPTH: usize = 64;
        let mut current = ty.clone();
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_DEPTH {
            if let Ty::Seq { of } = &current
                && **of == Ty::U8
            {
                return Ty::Bytes;
            }
            if let Ty::Named { name, args } = &current
                && seen.insert(current.clone())
                && let Some(Def { shape: Shape::Newtype { ty: inner }, .. }) = self.def(name)
            {
                current = inner.substitute(args);
                continue;
            }
            return current;
        }
        current
    }

    /// The JSON zero value for `ty`, unwrapping transparent newtypes.
    #[must_use]
    pub fn zero_value(&self, ty: &Ty) -> Option<serde_json::Value> {
        self.resolve(ty).zero_value()
    }

    pub fn validate(&self) -> Result<(), Error> {
        for def in &self.types {
            match &def.shape {
                Shape::Newtype { ty } => self.check_refs(ty, &def.name)?,
                Shape::Struct { fields } => self.check_fields(def, fields)?,
                Shape::Enum { variants, tag, other } => {
                    self.check_variants(def, variants, tag.is_some(), *other)?;
                }
            }
        }
        Ok(())
    }

    /// Fails on the first named type in `ty` that this schema does not define; `owner` names the referrer in the error.
    pub fn check_refs(&self, ty: &Ty, owner: &str) -> Result<(), Error> {
        match ty {
            Ty::Option { of } | Ty::Seq { of } | Ty::Set { of } | Ty::Array { of, .. } => self.check_refs(of, owner),
            Ty::Map { key, value } => {
                self.check_refs(key, owner)?;
                self.check_refs(value, owner)
            }
            Ty::Tuple { of } => of.iter().try_for_each(|ty| self.check_refs(ty, owner)),
            Ty::Named { name, args } => {
                if self.def(name).is_none() {
                    return Err(Error::Unknown { name: name.clone(), referenced_by: owner.to_owned() });
                }
                args.iter().try_for_each(|ty| self.check_refs(ty, owner))
            }
            _ => Ok(()),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("Schema always serializes to JSON")
    }

    pub fn from_json(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }

    /// Deterministic BLAKE3 fingerprint of the schema, independent of type declaration order and Rust module paths.
    #[must_use]
    pub fn fingerprint(&self) -> [u8; 32] {
        fingerprint::schema(self)
    }

    /// Deterministic BLAKE3 fingerprint of a named type and its transitive dependencies; `None` if `name` is undefined.
    #[must_use]
    pub fn fingerprint_of(&self, name: &str) -> Option<[u8; 32]> {
        fingerprint::def(self, name)
    }

    fn check_variants(
        &self,
        def: &Def,
        variants: &[Variant],
        is_tagged: bool,
        other: Option<usize>,
    ) -> Result<(), Error> {
        let pinned = variants.iter().map(|variant| variant.index);
        let mut indexes: Vec<u32> = variant_indexes(pinned).collect();
        indexes.sort_unstable();
        if let Some(pair) = indexes.windows(2).find(|pair| pair[0] == pair[1]) {
            return Err(Error::DuplicateVariantIndex { ty: def.name.clone(), index: pair[0] });
        }

        if let Some(other_index) = other {
            let Some(other_variant) = variants.get(other_index) else {
                return Err(Error::InvalidOther { ty: def.name.clone() });
            };
            let is_unit = other_variant.payload == Payload::Unit;
            let holds_index = other_variant.max_held_index().is_some();
            if (!is_unit && !holds_index) || (is_tagged && holds_index) {
                return Err(Error::InvalidOther { ty: def.name.clone() });
            }
        }

        for variant in variants {
            match &variant.payload {
                Payload::Unit => {}
                Payload::Newtype { ty } => self.check_refs(ty, &def.name)?,
                Payload::Fields { fields } => self.check_fields(def, fields)?,
            }
        }
        Ok(())
    }

    fn check_fields(&self, def: &Def, fields: &Fields) -> Result<(), Error> {
        if fields.as_slice().iter().filter(|field| field.optional).count() > MAX_OPTIONAL_FIELDS {
            return Err(Error::TooManyOptional { ty: def.name.clone() });
        }
        for field in fields.as_slice() {
            if field.default && !field.optional && self.zero_value(&field.ty).is_none() {
                return Err(Error::DefaultWithoutZero { ty: def.name.clone(), field: field.name.clone() });
            }
            self.check_refs(&field.ty, &def.name)?;
        }
        Ok(())
    }
}
