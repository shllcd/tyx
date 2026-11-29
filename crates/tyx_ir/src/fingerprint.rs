use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use blake3::Hasher;

use crate::{Def, Fields, Payload, Schema, Shape, Ty, variant_indexes};

const DOMAIN: &[u8] = b"tyx-ir/fingerprint/v1\0";

pub(crate) fn schema(schema: &Schema) -> [u8; 32] {
    let mut defs: Vec<&Def> = schema.types.iter().collect();
    defs.sort_unstable_by(|left, right| left.name.cmp(&right.name));

    let mut hasher = Hasher::new();
    hasher.update(DOMAIN);
    hasher.update(b"S");
    hash_len(&mut hasher, defs.len());
    for def in defs {
        hash_def(&mut hasher, def);
    }
    *hasher.finalize().as_bytes()
}

pub(crate) fn def(schema: &Schema, name: &str) -> Option<[u8; 32]> {
    let root = schema.def(name)?;
    let mut reachable = BTreeMap::new();
    collect_def(schema, root, &mut reachable);

    let mut hasher = Hasher::new();
    hasher.update(DOMAIN);
    hasher.update(b"T");
    hash_str(&mut hasher, name);
    hash_len(&mut hasher, reachable.len());
    for def in reachable.into_values() {
        hash_def(&mut hasher, def);
    }
    Some(*hasher.finalize().as_bytes())
}

fn collect_def<'s>(schema: &'s Schema, def: &'s Def, seen: &mut BTreeMap<&'s str, &'s Def>) {
    if seen.insert(def.name.as_str(), def).is_some() {
        return;
    }
    match &def.shape {
        Shape::Newtype { ty } => collect_ty(schema, ty, seen),
        Shape::Struct { fields } => collect_fields(schema, fields, seen),
        Shape::Enum { variants, .. } => {
            for variant in variants {
                collect_payload(schema, &variant.payload, seen);
            }
        }
    }
}

fn collect_payload<'s>(schema: &'s Schema, payload: &'s Payload, seen: &mut BTreeMap<&'s str, &'s Def>) {
    match payload {
        Payload::Unit => {}
        Payload::Newtype { ty } => collect_ty(schema, ty, seen),
        Payload::Fields { fields } => collect_fields(schema, fields, seen),
    }
}

fn collect_fields<'s>(schema: &'s Schema, fields: &'s Fields, seen: &mut BTreeMap<&'s str, &'s Def>) {
    for field in fields.as_slice() {
        collect_ty(schema, &field.ty, seen);
    }
}

fn collect_ty<'s>(schema: &'s Schema, ty: &'s Ty, seen: &mut BTreeMap<&'s str, &'s Def>) {
    match ty {
        Ty::Option { of } | Ty::Seq { of } | Ty::Set { of } | Ty::Array { of, .. } => {
            collect_ty(schema, of, seen);
        }
        Ty::Map { key, value } => {
            collect_ty(schema, key, seen);
            collect_ty(schema, value, seen);
        }
        Ty::Tuple { of } => {
            for item in of {
                collect_ty(schema, item, seen);
            }
        }
        Ty::Named { name, args } => {
            if let Some(target) = schema.def(name) {
                collect_def(schema, target, seen);
            }
            for arg in args {
                collect_ty(schema, arg, seen);
            }
        }
        _ => {}
    }
}

fn hash_def(hasher: &mut Hasher, def: &Def) {
    hash_str(hasher, &def.name);
    hash_len(hasher, def.params.len());
    for param in &def.params {
        hash_str(hasher, param);
    }
    match &def.shape {
        Shape::Newtype { ty } => {
            hasher.update(&[0]);
            hash_ty(hasher, ty);
        }
        Shape::Struct { fields } => {
            hasher.update(&[1]);
            hash_fields(hasher, fields);
        }
        Shape::Enum { variants, tag, other } => {
            hasher.update(&[2]);
            match tag {
                Some(tag) => {
                    hasher.update(&[1]);
                    hash_str(hasher, tag);
                }
                None => {
                    hasher.update(&[0]);
                }
            }
            match other {
                Some(index) => {
                    hasher.update(&[1]);
                    hash_len(hasher, *index);
                }
                None => {
                    hasher.update(&[0]);
                }
            }
            hash_len(hasher, variants.len());
            let indexes = variant_indexes(variants.iter().map(|variant| variant.index));
            for (variant, index) in variants.iter().zip(indexes) {
                hash_str(hasher, &variant.name);
                hasher.update(&index.to_le_bytes());
                hash_payload(hasher, &variant.payload);
            }
        }
    }
}

fn hash_payload(hasher: &mut Hasher, payload: &Payload) {
    match payload {
        Payload::Unit => {
            hasher.update(&[0]);
        }
        Payload::Newtype { ty } => {
            hasher.update(&[1]);
            hash_ty(hasher, ty);
        }
        Payload::Fields { fields } => {
            hasher.update(&[2]);
            hash_fields(hasher, fields);
        }
    }
}

fn hash_fields(hasher: &mut Hasher, fields: &Fields) {
    let style = match fields {
        Fields::Named(_) => 0u8,
        Fields::Tuple(_) => 1u8,
    };
    hasher.update(&[style]);
    let slice = fields.as_slice();
    hash_len(hasher, slice.len());
    for field in slice {
        hash_str(hasher, &field.name);
        hash_ty(hasher, &field.ty);
        hasher.update(&[u8::from(field.optional), u8::from(field.default)]);
    }
}

fn hash_ty(hasher: &mut Hasher, ty: &Ty) {
    match ty {
        Ty::Unit => {
            hasher.update(&[0]);
        }
        Ty::Bool => {
            hasher.update(&[1]);
        }
        Ty::U8 => {
            hasher.update(&[2]);
        }
        Ty::U16 => {
            hasher.update(&[3]);
        }
        Ty::U32 => {
            hasher.update(&[4]);
        }
        Ty::U64 => {
            hasher.update(&[5]);
        }
        Ty::I8 => {
            hasher.update(&[6]);
        }
        Ty::I16 => {
            hasher.update(&[7]);
        }
        Ty::I32 => {
            hasher.update(&[8]);
        }
        Ty::I64 => {
            hasher.update(&[9]);
        }
        Ty::F32 => {
            hasher.update(&[10]);
        }
        Ty::F64 => {
            hasher.update(&[11]);
        }
        Ty::Str => {
            hasher.update(&[12]);
        }
        Ty::Bytes => {
            hasher.update(&[13]);
        }
        Ty::Seq { of } if **of == Ty::U8 => {
            hasher.update(&[13]);
        }
        Ty::Uuid => {
            hasher.update(&[14]);
        }
        Ty::Timestamp => {
            hasher.update(&[15]);
        }
        Ty::Json => {
            hasher.update(&[16]);
        }
        Ty::Option { of } => {
            hasher.update(&[17]);
            hash_ty(hasher, of);
        }
        Ty::Seq { of } => {
            hasher.update(&[18]);
            hash_ty(hasher, of);
        }
        Ty::Set { of } => {
            hasher.update(&[19]);
            hash_ty(hasher, of);
        }
        Ty::Map { key, value } => {
            hasher.update(&[20]);
            hash_ty(hasher, key);
            hash_ty(hasher, value);
        }
        Ty::Array { of, len } => {
            hasher.update(&[21]);
            hash_len(hasher, *len);
            hash_ty(hasher, of);
        }
        Ty::Tuple { of } => {
            hasher.update(&[22]);
            hash_len(hasher, of.len());
            for item in of {
                hash_ty(hasher, item);
            }
        }
        Ty::Named { name, args } => {
            hasher.update(&[23]);
            hash_str(hasher, name);
            hash_len(hasher, args.len());
            for arg in args {
                hash_ty(hasher, arg);
            }
        }
        Ty::Param { index } => {
            hasher.update(&[24]);
            hash_len(hasher, *index);
        }
    }
}

fn hash_str(hasher: &mut Hasher, text: &str) {
    hash_len(hasher, text.len());
    hasher.update(text.as_bytes());
}

fn hash_len(hasher: &mut Hasher, len: usize) {
    hasher.update(&(len as u64).to_le_bytes());
}
