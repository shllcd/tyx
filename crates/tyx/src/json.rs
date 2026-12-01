//! The wire format read and written as JSON through the IR rather than through Rust types, for
//! tools that hold bytes and a type name but not the type itself.
//!
//! Field and variant names are the Rust ones; enums are externally tagged (`"Unit"`,
//! `{"Variant": payload}`; an `other` variant holding the index reads `{"Other": 7}`), or
//! internally tagged (`{"tag": "Variant", ...}`) when `#[tyx(tag = "...")]` is set; uuids are
//! hyphenated strings, bytes are lowercase hex strings, timestamps are RFC 3339, maps with
//! string keys are objects and other maps are arrays of `[key, value]`. An optional field is
//! absent from the object when it is absent on the wire.

use alloc::borrow::ToOwned;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use serde_json::{Map, Number, Value};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tyx_ir::{Def, Fields, Payload, Schema, Shape, Ty, Variant, variant_indexes};

use crate::codec::{json_tag, prealloc};
use crate::{Decode, Encode, Json, Reader, Writer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub path: String,
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() { f.write_str(&self.message) } else { write!(f, "{}: {}", self.path, self.message) }
    }
}

impl core::error::Error for Error {}

pub struct Codec<'s> {
    types: BTreeMap<&'s str, &'s Def>,
}

impl<'s> Codec<'s> {
    #[must_use]
    pub fn new(schema: &'s Schema) -> Self {
        Self { types: schema.types.iter().map(|def| (def.name.as_str(), def)).collect() }
    }

    pub fn encode(&self, ty: &Ty, value: &Value) -> Result<Vec<u8>, Error> {
        let mut cursor = Cursor { codec: self, path: Vec::new() };
        let mut w = Writer::new();
        cursor.write(&mut w, ty, &[], value)?;
        Ok(w.into_vec())
    }

    pub fn decode(&self, ty: &Ty, bytes: &[u8]) -> Result<Value, Error> {
        let mut cursor = Cursor { codec: self, path: Vec::new() };
        let mut r = Reader::new(bytes);
        let value = cursor.read(&mut r, ty, &[])?;
        if r.is_empty() { Ok(value) } else { Err(cursor.fail(crate::Error::TrailingBytes)) }
    }

    fn resolve(&self, ty: &Ty) -> Ty {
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
                && let Some(def) = self.types.get(name.as_str()).copied()
                && let Shape::Newtype { ty: inner } = &def.shape
            {
                current = inner.substitute(args);
                continue;
            }
            return current;
        }
        current
    }
}

struct Cursor<'c, 's> {
    codec: &'c Codec<'s>,
    path: Vec<String>,
}

fn hex_uuid(bytes: [u8; 16]) -> String {
    let mut out = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let (pairs, odd) = text.as_bytes().as_chunks::<2>();
    if !odd.is_empty() {
        return None;
    }
    pairs.iter().map(|pair| u8::from_str_radix(core::str::from_utf8(pair).ok()?, 16).ok()).collect()
}

fn parse_uuid(text: &str) -> Option<[u8; 16]> {
    let bytes = text.as_bytes();
    if bytes.len() != 36 {
        return None;
    }
    if bytes[8] != b'-' || bytes[13] != b'-' || bytes[18] != b'-' || bytes[23] != b'-' {
        return None;
    }
    let mut digits = [0u8; 32];
    let mut pos = 0;
    for (index, &byte) in bytes.iter().enumerate() {
        if matches!(index, 8 | 13 | 18 | 23) {
            continue;
        }
        digits[pos] = byte;
        pos += 1;
    }
    let mut out = [0u8; 16];
    for (slot, pair) in out.iter_mut().zip(digits.as_chunks::<2>().0) {
        *slot = u8::from_str_radix(core::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(out)
}

impl<'s> Cursor<'_, 's> {
    fn fail(&self, message: impl fmt::Display) -> Error {
        Error { path: self.path.concat(), message: message.to_string() }
    }

    fn wire<T>(&self, result: Result<T, crate::Error>) -> Result<T, Error> {
        result.map_err(|error| self.fail(error))
    }

    fn def(&self, name: &str) -> Result<&'s Def, Error> {
        self.codec.types.get(name).copied().ok_or_else(|| self.fail(format_args!("unknown type `{name}`")))
    }

    fn scoped<T>(&mut self, segment: String, run: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        self.path.push(segment);
        let result = run(self);
        self.path.pop();
        result
    }

    fn float(&self, value: &Value) -> Result<f64, Error> {
        match value {
            Value::String(text) if text == "NaN" => Ok(f64::NAN),
            Value::String(text) if text == "Infinity" => Ok(f64::INFINITY),
            Value::String(text) if text == "-Infinity" => Ok(f64::NEG_INFINITY),
            _ => value.as_f64().ok_or_else(|| self.fail("expected a number, \"NaN\", \"Infinity\" or \"-Infinity\"")),
        }
    }

    fn int(&self, value: &Value, min: i128, max: i128) -> Result<i128, Error> {
        let number = value.as_i64().map(i128::from).or_else(|| value.as_u64().map(i128::from));
        match number {
            Some(number) if (min..=max).contains(&number) => Ok(number),
            _ => Err(self.fail(format_args!("expected an integer in {min}..={max}, got {value}"))),
        }
    }

    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "ranges are checked by `int`")]
    fn write(&mut self, w: &mut Writer, ty: &Ty, env: &[Ty], value: &Value) -> Result<(), Error> {
        match ty {
            Ty::Unit => {
                if !value.is_null() {
                    return Err(self.fail("expected null"));
                }
            }
            Ty::Bool => value.as_bool().ok_or_else(|| self.fail("expected a boolean"))?.encode(w),
            Ty::U8 => (self.int(value, 0, u8::MAX.into())? as u8).encode(w),
            Ty::I8 => (self.int(value, i8::MIN.into(), i8::MAX.into())? as i8).encode(w),
            Ty::U16 => (self.int(value, 0, u16::MAX.into())? as u16).encode(w),
            Ty::U32 => (self.int(value, 0, u32::MAX.into())? as u32).encode(w),
            Ty::U64 => (self.int(value, 0, u64::MAX.into())? as u64).encode(w),
            Ty::I16 => (self.int(value, i16::MIN.into(), i16::MAX.into())? as i16).encode(w),
            Ty::I32 => (self.int(value, i32::MIN.into(), i32::MAX.into())? as i32).encode(w),
            Ty::I64 => (self.int(value, i64::MIN.into(), i64::MAX.into())? as i64).encode(w),
            Ty::F32 => {
                let x = self.float(value)?;

                if x.is_finite() && (x as f32).is_infinite() {
                    return Err(self.fail(format_args!("{x:e} does not fit in an f32")));
                }
                (x as f32).encode(w)
            }
            Ty::F64 => self.float(value)?.encode(w),
            Ty::Str => value.as_str().ok_or_else(|| self.fail("expected a string"))?.encode(w),
            Ty::Bytes => self.write_hex(w, value)?,
            Ty::Seq { of } if of.substitute(env) == Ty::U8 => self.write_hex(w, value)?,
            Ty::Json => write_json(w, value),
            Ty::Uuid => w.bytes(&value.as_str().and_then(parse_uuid).ok_or_else(|| self.fail("expected a hyphenated uuid"))?),
            Ty::Timestamp => {
                let text = value.as_str().ok_or_else(|| self.fail("expected an RFC 3339 timestamp"))?;
                OffsetDateTime::parse(text, &Rfc3339).map_err(|error| self.fail(error))?.encode(w);
            }
            Ty::Option { of } => {
                (!value.is_null()).encode(w);
                if !value.is_null() {
                    self.write(w, of, env, value)?;
                }
            }
            Ty::Seq { of } | Ty::Set { of } => {
                let items = value.as_array().ok_or_else(|| self.fail("expected an array"))?;
                w.varint(items.len() as u64);
                self.write_items(w, of, env, items)?;
            }
            Ty::Array { of, len } => {
                let items = value.as_array().filter(|items| items.len() == *len);
                let items = items.ok_or_else(|| self.fail(format_args!("expected an array of {len}")))?;
                self.write_items(w, of, env, items)?;
            }
            Ty::Tuple { of } => {
                let items = value.as_array().filter(|items| items.len() == of.len());
                let items = items.ok_or_else(|| self.fail(format_args!("expected an array of {}", of.len())))?;
                for (index, (ty, item)) in of.iter().zip(items).enumerate() {
                    self.scoped(format!("[{index}]"), |cursor| cursor.write(w, ty, env, item))?;
                }
            }
            Ty::Map { key, value: value_ty } => self.write_map(w, key, value_ty, env, value)?,
            Ty::Named { name, args } => {
                let args: Vec<Ty> = args.iter().map(|ty| ty.substitute(env)).collect();
                self.write_named(w, name, &args, value)?;
            }
            Ty::Param { index } => {
                let ty = env.get(*index).ok_or_else(|| self.fail(format_args!("unbound parameter ${index}")))?;
                self.write(w, ty, &[], value)?;
            }
        }
        Ok(())
    }

    fn write_hex(&self, w: &mut Writer, value: &Value) -> Result<(), Error> {
        let bytes = value.as_str().and_then(parse_hex).ok_or_else(|| self.fail("expected a hex string"))?;
        w.len_prefixed(&bytes);
        Ok(())
    }

    fn write_items(&mut self, w: &mut Writer, ty: &Ty, env: &[Ty], items: &[Value]) -> Result<(), Error> {
        for (index, item) in items.iter().enumerate() {
            self.scoped(format!("[{index}]"), |cursor| cursor.write(w, ty, env, item))?;
        }
        Ok(())
    }

    fn write_map(&mut self, w: &mut Writer, key: &Ty, value_ty: &Ty, env: &[Ty], value: &Value) -> Result<(), Error> {
        if let Value::Object(entries) = value {
            if key.substitute(env) != Ty::Str {
                return Err(self.fail("only maps with string keys are objects; use [[key, value], ...]"));
            }
            w.varint(entries.len() as u64);
            for (name, item) in entries {
                w.len_prefixed(name.as_bytes());
                self.scoped(format!(".{name}"), |cursor| cursor.write(w, value_ty, env, item))?;
            }
            return Ok(());
        }
        let pairs = value.as_array().ok_or_else(|| self.fail("expected an object or an array of [key, value]"))?;
        w.varint(pairs.len() as u64);
        for (index, pair) in pairs.iter().enumerate() {
            self.scoped(format!("[{index}]"), |cursor| match pair.as_array().map(Vec::as_slice) {
                Some([k, v]) => {
                    cursor.write(w, key, env, k)?;
                    cursor.write(w, value_ty, env, v)
                }
                _ => Err(cursor.fail("expected [key, value]")),
            })?;
        }
        Ok(())
    }

    fn write_named(&mut self, w: &mut Writer, name: &str, args: &[Ty], value: &Value) -> Result<(), Error> {
        let def = self.def(name)?;
        match &def.shape {
            Shape::Newtype { ty } => self.write(w, ty, args, value),
            Shape::Struct { fields } => self.write_fields(w, fields, args, value),
            Shape::Enum { variants, tag: Some(tag_field), .. } => self.write_tagged_enum(w, name, variants, tag_field, args, value),
            Shape::Enum { variants, tag: None, other } => self.write_enum(w, name, variants, *other, args, value),
        }
    }

    fn write_tagged_enum(
        &mut self,
        w: &mut Writer,
        name: &str,
        variants: &[Variant],
        tag_field: &str,
        args: &[Ty],
        value: &Value,
    ) -> Result<(), Error> {
        let Some(entries) = value.as_object() else {
            return Err(self.fail(format_args!("expected an object with `{tag_field}` for `{name}`")));
        };
        let Some(variant_name) = entries.get(tag_field).and_then(Value::as_str) else {
            return Err(self.fail(format_args!("missing string `{tag_field}` for `{name}`")));
        };

        let (index, variant) = self.find_variant(name, variants, variant_name)?;

        let mut rest = entries.clone();
        rest.remove(tag_field);

        self.scoped(format!(".{variant_name}"), |cursor| cursor.write_tagged_payload(w, index, &variant.payload, args, rest))
    }

    fn find_variant<'v>(
        &self,
        name: &str,
        variants: &'v [Variant],
        variant_name: &str,
    ) -> Result<(u32, &'v Variant), Error> {
        variant_indexes(variants.iter().map(|variant| variant.index))
            .zip(variants)
            .find(|(_, variant)| variant.name == variant_name)
            .ok_or_else(|| self.fail(format_args!("`{variant_name}` is not a variant of `{name}`")))
    }

    fn write_tagged_payload(
        &mut self,
        w: &mut Writer,
        index: u32,
        payload: &Payload,
        args: &[Ty],
        rest: Map<String, Value>,
    ) -> Result<(), Error> {
        match payload {
            Payload::Unit if rest.is_empty() => {
                w.tag(index, false);
                Ok(())
            }
            Payload::Unit => Err(self.fail("unit variant takes no payload")),
            Payload::Newtype { ty } if self.is_unit_payload(ty, args) => {
                if !rest.is_empty() {
                    return Err(self.fail("unit variant takes no payload"));
                }
                w.tag(index, true);
                let frame = w.begin(0);
                let resolved = self.codec.resolve(&ty.substitute(args));
                let empty = empty_value(&resolved);
                self.write(w, ty, args, &empty)?;
                w.end(frame);
                Ok(())
            }
            Payload::Newtype { ty } => {
                w.tag(index, true);
                let frame = w.begin(0);
                self.write(w, ty, args, &Value::Object(rest))?;
                w.end(frame);
                Ok(())
            }
            Payload::Fields { fields: fields @ Fields::Named(_) } => {
                w.tag(index, true);
                self.write_fields(w, fields, args, &Value::Object(rest))
            }
            Payload::Fields { fields: Fields::Tuple(_) } => Err(self.fail("internally tagged enum cannot have a tuple variant")),
        }
    }

    fn write_enum(
        &mut self,
        w: &mut Writer,
        name: &str,
        variants: &[Variant],
        other: Option<usize>,
        args: &[Ty],
        value: &Value,
    ) -> Result<(), Error> {
        let (variant_name, payload) = match value {
            Value::String(variant) => (variant.as_str(), None),
            Value::Object(entries) if entries.len() == 1 => {
                let Some((k, v)) = entries.iter().next() else { unreachable!("entries.len() == 1") };
                (k.as_str(), Some(v))
            }
            _ => return Err(self.fail(format_args!("expected a `{name}` variant name or {{\"Variant\": payload}}"))),
        };

        let indexed: Vec<_> = variant_indexes(variants.iter().map(|variant| variant.index)).zip(variants).collect();
        let named = indexed.iter().find(|(_, variant)| variant.name == variant_name);
        let (index, variant) = *named.ok_or_else(|| self.fail(format_args!("`{variant_name}` is not a variant of `{name}`")))?;

        let other_variant = other.and_then(|other| variants.get(other));
        let held_index_max = other_variant.filter(|other| other.name == variant_name).and_then(Variant::max_held_index);

        self.scoped(format!(".{variant_name}"), |cursor| match (&variant.payload, payload) {
            (Payload::Newtype { .. }, Some(payload)) if let Some(max) = held_index_max => {
                let held_index = cursor.held_index(payload, max, &indexed, other_variant)?;
                w.tag(held_index, false);
                Ok(())
            }
            (Payload::Unit, None | Some(Value::Null)) => {
                w.tag(index, false);
                Ok(())
            }
            (Payload::Newtype { ty }, Some(payload)) => {
                w.tag(index, true);
                let frame = w.begin(0);
                cursor.write(w, ty, args, payload)?;
                w.end(frame);
                Ok(())
            }
            (Payload::Fields { fields }, Some(payload)) => {
                w.tag(index, true);
                cursor.write_fields(w, fields, args, payload)
            }
            (Payload::Unit, Some(_)) => Err(cursor.fail("unit variant takes no payload")),
            (_, None) => Err(cursor.fail("variant needs a payload")),
        })
    }

    fn held_index(&self, payload: &Value, max: u32, indexed: &[(u32, &Variant)], other_variant: Option<&Variant>) -> Result<u32, Error> {
        let held_index = self.int(payload, 0, max.into())? as u32;
        let is_known =
            |&(index, known): &(u32, &Variant)| index == held_index && other_variant.is_none_or(|other| other.name != known.name);
        if indexed.iter().any(is_known) {
            return Err(self.fail(format_args!("index {held_index} belongs to a known variant")));
        }
        Ok(held_index)
    }

    fn write_fields(&mut self, w: &mut Writer, fields: &Fields, env: &[Ty], value: &Value) -> Result<(), Error> {
        let slice = fields.as_slice();
        let values: Vec<Option<&Value>> = match (fields, value) {
            (Fields::Named(_), Value::Object(entries)) => {
                if let Some(unknown) = entries.keys().find(|key| !slice.iter().any(|field| field.name == **key)) {
                    return Err(self.fail(format_args!("unknown field `{unknown}`")));
                }
                slice.iter().map(|field| entries.get(&field.name)).collect()
            }
            (Fields::Tuple(_), Value::Array(items)) if items.len() == slice.len() => {
                items.iter().zip(slice).map(|(item, field)| (!(field.optional && item.is_null())).then_some(item)).collect()
            }
            (Fields::Named(_), _) => return Err(self.fail("expected an object")),
            (Fields::Tuple(_), _) => return Err(self.fail(format_args!("expected an array of {}", slice.len()))),
        };
        let mut mask = 0u64;
        for ((bit, _), value) in fields.optional_bits().zip(&values) {
            if let (Some(bit), Some(_)) = (bit, value) {
                mask |= 1u64 << bit;
            }
        }
        let frame = w.begin(mask);
        for (index, (field, value)) in slice.iter().zip(&values).enumerate() {
            let segment = if field.name.is_empty() { format!("[{index}]") } else { format!(".{}", field.name) };
            match value {
                Some(value) => self.scoped(segment, |cursor| cursor.write(w, &field.ty, env, value))?,
                None if field.optional => {}
                None => return Err(self.fail(format_args!("missing field `{}`", field.name))),
            }
        }
        w.end(frame);
        Ok(())
    }

    fn read(&mut self, r: &mut Reader<'_>, ty: &Ty, env: &[Ty]) -> Result<Value, Error> {
        Ok(match ty {
            Ty::Unit => Value::Null,
            Ty::Bool => Value::Bool(self.wire(bool::decode(r))?),

            Ty::U8 => Value::from(self.wire(u8::decode(r))?),
            Ty::I8 => Value::from(self.wire(i8::decode(r))?),
            Ty::U16 => Value::from(self.wire(u16::decode(r))?),
            Ty::U32 => Value::from(self.wire(u32::decode(r))?),
            Ty::U64 => Value::from(self.wire(u64::decode(r))?),
            Ty::I16 => Value::from(self.wire(i16::decode(r))?),
            Ty::I32 => Value::from(self.wire(i32::decode(r))?),
            Ty::I64 => Value::from(self.wire(i64::decode(r))?),

            Ty::F32 => float_value(self.wire(f32::decode(r))?.into()),
            Ty::F64 => float_value(self.wire(f64::decode(r))?),

            Ty::Str => Value::String(self.wire(String::decode(r))?),
            Ty::Bytes => Value::String(hex(self.wire(r.len_prefixed())?)),
            Ty::Seq { of } if of.substitute(env) == Ty::U8 => {
                Value::String(hex(self.wire(r.len_prefixed())?))
            }
            Ty::Json => self.wire(read_json(r, Json::MAX_DEPTH))?,
            Ty::Uuid => Value::String(hex_uuid(self.wire(r.array())?)),
            Ty::Timestamp => {
                let at = self.wire(OffsetDateTime::decode(r))?;
                Value::String(at.format(&Rfc3339).map_err(|error| self.fail(error))?)
            }

            Ty::Option { of } => match self.wire(bool::decode(r))? {
                false => Value::Null,
                true => self.read(r, of, env)?,
            },
            Ty::Seq { of } | Ty::Set { of } => {
                let count = self.wire(r.count())?;
                Value::Array(self.read_items(r, of, env, count)?)
            }
            Ty::Array { of, len } => Value::Array(self.read_items(r, of, env, *len)?),
            Ty::Tuple { of } => {
                let mut items = Vec::with_capacity(of.len());
                for (index, ty) in of.iter().enumerate() {
                    items.push(self.scoped(format!("[{index}]"), |cursor| cursor.read(r, ty, env))?);
                }
                Value::Array(items)
            }
            Ty::Map { key, value } if key.substitute(env) == Ty::Str => self.read_object(r, value, env)?,
            Ty::Map { key, value } => self.read_pairs(r, key, value, env)?,
            Ty::Named { name, args } => {
                let args: Vec<Ty> = args.iter().map(|ty| ty.substitute(env)).collect();
                self.read_named(r, name, &args)?
            }
            Ty::Param { index } => {
                let ty = env.get(*index).ok_or_else(|| self.fail(format_args!("unbound parameter ${index}")))?;
                self.read(r, ty, &[])?
            }
        })
    }

    fn read_items(&mut self, r: &mut Reader<'_>, ty: &Ty, env: &[Ty], count: usize) -> Result<Vec<Value>, Error> {
        let mut items = Vec::with_capacity(count.min(r.remaining()));
        for index in 0..count {
            items.push(self.scoped(format!("[{index}]"), |cursor| cursor.read(r, ty, env))?);
        }
        Ok(items)
    }

    fn read_object(&mut self, r: &mut Reader<'_>, value: &Ty, env: &[Ty]) -> Result<Value, Error> {
        let count = self.wire(r.count())?;
        let mut entries = Map::new();
        for _ in 0..count {
            let name = self.wire(String::decode(r))?;
            let item = self.scoped(format!(".{name}"), |cursor| cursor.read(r, value, env))?;
            entries.insert(name, item);
        }
        Ok(Value::Object(entries))
    }

    fn read_pairs(&mut self, r: &mut Reader<'_>, key: &Ty, value: &Ty, env: &[Ty]) -> Result<Value, Error> {
        let count = self.wire(r.count())?;
        let mut pairs = Vec::with_capacity(count);
        for index in 0..count {
            let pair = self.scoped(format!("[{index}]"), |cursor| Ok(vec![cursor.read(r, key, env)?, cursor.read(r, value, env)?]))?;
            pairs.push(Value::Array(pair));
        }
        Ok(Value::Array(pairs))
    }

    fn read_named(&mut self, r: &mut Reader<'_>, name: &str, args: &[Ty]) -> Result<Value, Error> {
        let def = self.def(name)?;
        match &def.shape {
            Shape::Newtype { ty } => self.read(r, ty, args),
            Shape::Struct { fields } => self.read_fields(r, fields, args),
            Shape::Enum { variants, tag, other } => self.read_enum(r, name, variants, tag.as_deref(), *other, args),
        }
    }

    fn read_enum(
        &mut self,
        r: &mut Reader<'_>,
        name: &str,
        variants: &[Variant],
        tag: Option<&str>,
        other: Option<usize>,
        args: &[Ty],
    ) -> Result<Value, Error> {
        let (index, has_payload) = self.wire(r.tag())?;
        let holds_index = |position: usize| Some(position) == other && variants[position].max_held_index().is_some();
        let position = variant_indexes(variants.iter().map(|variant| variant.index))
            .enumerate()
            .position(|(position, known)| known == index && !holds_index(position));

        let Some(variant) = position.map(|position| &variants[position]) else {
            if has_payload {
                self.wire(r.skip_frame())?;
            }
            let fallback = other.and_then(|other| variants.get(other));
            return self.read_unknown_variant(name, index, fallback, tag);
        };

        self.scoped(format!(".{}", variant.name), |cursor| cursor.read_variant(r, variant, tag, has_payload, args))
    }

    fn read_unknown_variant(&self, name: &str, index: u32, fallback: Option<&Variant>, tag: Option<&str>) -> Result<Value, Error> {
        let Some(fallback) = fallback else {
            return Err(self.fail(format_args!("`{name}` has no variant {index}")));
        };
        match (fallback.payload == Payload::Unit, tag) {
            (true, Some(tag_field)) => Ok(tagged_unit(tag_field, &fallback.name)),
            (false, Some(_)) => Err(self.fail("internally tagged enum cannot hold an unknown index")),
            (true, None) => Ok(Value::String(fallback.name.clone())),
            (false, None) => {
                if let Some(max) = fallback.max_held_index()
                    && index > max
                {
                    return Err(self.fail(format_args!("`{name}` has no variant {index}")));
                }
                let entry = (fallback.name.clone(), Value::from(index));
                Ok(Value::Object(Map::from_iter([entry])))
            }
        }
    }

    fn read_variant(
        &mut self,
        r: &mut Reader<'_>,
        variant: &Variant,
        tag: Option<&str>,
        has_payload: bool,
        args: &[Ty],
    ) -> Result<Value, Error> {
        match (&variant.payload, has_payload) {
            (Payload::Unit, false) => Ok(match tag {
                Some(tag_field) => tagged_unit(tag_field, &variant.name),
                None => Value::String(variant.name.clone()),
            }),
            (Payload::Newtype { ty }, true) => {
                let (mut body, _) = self.wire(r.frame())?;
                let value = self.read(&mut body, ty, args)?;
                let is_unit = self.is_unit_payload(ty, args);
                self.wrap_variant(tag, &variant.name, value, is_unit)
            }
            (Payload::Fields { fields }, true) => {
                let value = self.read_fields(r, fields, args)?;
                self.wrap_variant(tag, &variant.name, value, false)
            }
            (Payload::Unit, true) => Err(self.fail("unexpected payload on a unit variant")),
            (_, false) => Err(self.fail("missing payload")),
        }
    }

    fn wrap_variant(&self, tag: Option<&str>, name: &str, value: Value, is_unit: bool) -> Result<Value, Error> {
        let Some(tag_field) = tag else {
            return Ok(Value::Object(Map::from_iter([(name.to_owned(), value)])));
        };
        if is_unit {
            return Ok(tagged_unit(tag_field, name));
        }
        self.tagged_object(tag_field, name, value)
    }

    fn is_unit_payload(&self, ty: &Ty, env: &[Ty]) -> bool {
        match self.codec.resolve(&ty.substitute(env)) {
            Ty::Unit => true,
            Ty::Named { name, .. } => matches!(
                self.codec.types.get(name.as_str()).map(|def| &def.shape),
                Some(Shape::Struct { fields: Fields::Tuple(fields) }) if fields.is_empty()
            ),
            _ => false,
        }
    }

    fn tagged_object(&self, tag_field: &str, variant: &str, payload: Value) -> Result<Value, Error> {
        let Value::Object(entries) = payload else {
            return Err(self.fail("internally tagged enum variant must be a unit or object"));
        };
        if entries.contains_key(tag_field) {
            return Err(self.fail(format_args!("variant payload collides with tag field `{tag_field}`")));
        }
        let mut map = Map::with_capacity(entries.len() + 1);
        map.insert(tag_field.to_owned(), Value::String(variant.to_owned()));
        map.extend(entries);
        Ok(Value::Object(map))
    }

    fn read_fields(&mut self, r: &mut Reader<'_>, fields: &Fields, env: &[Ty]) -> Result<Value, Error> {
        let (mut body, mask) = self.wire(r.frame())?;
        let mut named = Map::new();
        let mut items = Vec::with_capacity(fields.as_slice().len());
        for (index, (bit, field)) in fields.optional_bits().enumerate() {
            let segment = if field.name.is_empty() { format!("[{index}]") } else { format!(".{}", field.name) };
            let value = match bit {
                Some(bit) if mask & (1u64 << bit) == 0 => None,
                _ if field.default && body.is_empty() => Some(self.default_value(field, env)?),
                _ => Some(self.scoped(segment, |cursor| cursor.read(&mut body, &field.ty, env))?),
            };
            match fields {
                Fields::Named(_) => named.extend(value.map(|value| (field.name.clone(), value))),
                Fields::Tuple(_) => items.push(value.unwrap_or(Value::Null)),
            }
        }
        Ok(match fields {
            Fields::Named(_) => Value::Object(named),
            Fields::Tuple(_) => Value::Array(items),
        })
    }

    fn default_value(&self, field: &tyx_ir::Field, env: &[Ty]) -> Result<Value, Error> {
        let resolved = self.codec.resolve(&field.ty.substitute(env));
        resolved
            .zero_value()
            .ok_or_else(|| self.fail(format_args!("default field `{}` has no zero value", field.name)))
    }
}

fn empty_value(ty: &Ty) -> Value {
    if *ty == Ty::Unit { Value::Null } else { Value::Array(Vec::new()) }
}

fn tagged_unit(tag_field: &str, variant: &str) -> Value {
    Value::Object(Map::from_iter([(tag_field.to_owned(), Value::String(variant.to_owned()))]))
}

fn float_value(x: f64) -> Value {
    match Number::from_f64(x) {
        Some(number) => Value::Number(number),
        None if x.is_nan() => Value::from("NaN"),
        None if x > 0.0 => Value::from("Infinity"),
        None => Value::from("-Infinity"),
    }
}

fn write_json(w: &mut Writer, value: &Value) {
    match value {
        Value::Null => w.byte(json_tag::NULL),
        Value::Bool(flag) => w.byte(if *flag { json_tag::TRUE } else { json_tag::FALSE }),
        Value::Number(number) => match (number.as_i64(), number.as_u64(), number.as_f64()) {
            (Some(int), ..) => {
                w.byte(json_tag::INT);
                int.encode(w);
            }
            (None, Some(uint), _) => {
                w.byte(json_tag::UINT);
                uint.encode(w);
            }
            (None, None, Some(float)) => {
                w.byte(json_tag::FLOAT);
                float.encode(w);
            }
            (None, None, None) => w.byte(json_tag::NULL),
        },
        Value::String(text) => {
            w.byte(json_tag::STR);
            text.encode(w);
        }
        Value::Array(items) => {
            w.byte(json_tag::ARRAY);
            w.varint(items.len() as u64);
            for item in items {
                write_json(w, item);
            }
        }
        Value::Object(members) => {
            w.byte(json_tag::OBJECT);
            w.varint(members.len() as u64);
            for (name, member) in members {
                name.encode(w);
                write_json(w, member);
            }
        }
    }
}

fn read_json(r: &mut Reader<'_>, depth_left: usize) -> Result<Value, crate::Error> {
    Ok(match r.byte()? {
        json_tag::NULL => Value::Null,
        json_tag::FALSE => Value::Bool(false),
        json_tag::TRUE => Value::Bool(true),
        json_tag::INT => Value::from(i64::decode(r)?),
        json_tag::UINT => Value::from(u64::decode(r)?),
        json_tag::FLOAT => Number::from_f64(f64::decode(r)?).map_or(Value::Null, Value::Number),
        json_tag::STR => Value::String(String::decode(r)?),
        json_tag::ARRAY => {
            let depth_left = depth_left.checked_sub(1).ok_or(crate::Error::JsonTooDeep)?;
            let count = r.count()?;
            let mut items = Vec::with_capacity(prealloc::<Value>(count, r));
            for _ in 0..count {
                items.push(read_json(r, depth_left)?);
            }
            Value::Array(items)
        }
        json_tag::OBJECT => {
            let depth_left = depth_left.checked_sub(1).ok_or(crate::Error::JsonTooDeep)?;
            let count = r.count()?;
            let mut members = Map::with_capacity(prealloc::<(String, Value)>(count, r));
            for _ in 0..count {
                members.insert(String::decode(r)?, read_json(r, depth_left)?);
            }
            Value::Object(members)
        }
        tag => return Err(crate::Error::InvalidJsonTag(tag)),
    })
}
