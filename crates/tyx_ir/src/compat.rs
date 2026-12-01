use alloc::borrow::ToOwned;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use crate::{Def, Field, Fields, Payload, Schema, Shape, Ty, Variant, variant_indexes};

/// A change from a frozen schema that an old peer cannot survive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Break {
    pub path: String,
    pub message: String,
}

impl fmt::Display for Break {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

/// Every change from `old` to `new` that breaks an old reader or writer of a type defined in both, by the evolution
/// rules of SPEC.md. Type names are not on the wire, so a type that disappears breaks only the types referring to it;
/// field and variant names are in JSON, so renaming those breaks. Use [`Compat`] to diff from roots of your own.
#[must_use]
pub fn compat(old: &Schema, new: &Schema) -> Vec<Break> {
    let mut diff = Compat::new(old, new);
    for old_def in &old.types {
        let Some(new_def) = new.def(&old_def.name) else { continue };
        if old_def.params.len() != new_def.params.len() {
            let msg = format!(
                "type parameter count changed from {} to {}",
                old_def.params.len(),
                new_def.params.len(),
            );
            diff.fail(&old_def.name, msg);
            continue;
        }
        let args = (0..old_def.params.len()).map(|index| Ty::Param { index }).collect();
        let ty = Ty::Named { name: old_def.name.clone(), args };
        diff.ty(&old_def.name, &ty, &ty);
    }
    diff.into_breaks()
}

pub struct Compat<'s> {
    old: &'s Schema,
    new: &'s Schema,
    seen: BTreeSet<(Ty, Ty)>,
    breaks: Vec<Break>,
}

impl<'s> Compat<'s> {
    #[must_use]
    pub fn new(old: &'s Schema, new: &'s Schema) -> Self {
        Self { old, new, seen: BTreeSet::new(), breaks: Vec::new() }
    }

    #[must_use]
    pub fn into_breaks(self) -> Vec<Break> {
        self.breaks
    }

    pub fn fail(&mut self, path: &str, message: impl Into<String>) {
        self.breaks.push(Break { path: path.to_owned(), message: message.into() });
    }

    /// Diffs `old` (a type of the old schema) against `new` (a type of the new one); each named pair is diffed once.
    pub fn ty(&mut self, path: &str, old: &Ty, new: &Ty) {
        let (old, new) = (self.old.resolve(old), self.new.resolve(new));
        match (&old, &new) {
            (Ty::Option { of: a }, Ty::Option { of: b })
            | (Ty::Seq { of: a }, Ty::Seq { of: b })
            | (Ty::Set { of: a }, Ty::Set { of: b }) => {
                self.ty(path, a, b);
            }
            (Ty::Map { key: ak, value: av }, Ty::Map { key: bk, value: bv }) => {
                self.ty(&format!("{path} key"), ak, bk);
                self.ty(&format!("{path} value"), av, bv);
            }
            (Ty::Array { of: a, len: al }, Ty::Array { of: b, len: bl }) => {
                if al != bl {
                    self.fail(path, format!("array length changed from {al} to {bl}"));
                }
                self.ty(path, a, b);
            }
            (Ty::Tuple { of: a }, Ty::Tuple { of: b }) => self.tuple(path, a, b),
            (Ty::Named { name: an, args: aa }, Ty::Named { name: bn, args: ba }) => {
                let is_first_visit = self.seen.insert((old.clone(), new.clone()));
                if is_first_visit {
                    self.named(path, an, aa, bn, ba);
                }
            }
            _ if old == new => {}
            _ => self.fail(path, format!("retyped from `{old}` to `{new}`")),
        }
    }

    fn tuple(&mut self, path: &str, old: &[Ty], new: &[Ty]) {
        if old.len() != new.len() {
            self.fail(path, format!("tuple length changed from {} to {}", old.len(), new.len()));
        }
        for (index, (a, b)) in old.iter().zip(new).enumerate() {
            self.ty(&format!("{path}.{index}"), a, b);
        }
    }

    fn named(&mut self, path: &str, old_name: &str, old_args: &[Ty], new_name: &str, new_args: &[Ty]) {
        let (Some(old), Some(new)) = (self.old.def(old_name), self.new.def(new_name)) else {
            self.fail(path, format!("refers to an undefined type `{old_name}` or `{new_name}`"));
            return;
        };
        self.def(&format!("{path} {new_name}"), old, old_args, new, new_args);
    }

    fn def(&mut self, path: &str, old: &Def, old_args: &[Ty], new: &Def, new_args: &[Ty]) {
        match (&old.shape, &new.shape) {
            (Shape::Struct { fields: a }, Shape::Struct { fields: b }) => self.fields(path, a, old_args, b, new_args),
            (Shape::Enum { variants: a, tag: at, other: ao }, Shape::Enum { variants: b, tag: bt, other: bo }) => {
                let (before, after) = (indexed(a), indexed(b));
                let old_other = ao.and_then(|pos| before.get(pos).copied());
                let new_other = bo.and_then(|pos| after.get(pos).copied());
                self.enum_attrs(path, at.as_deref(), old_other, bt.as_deref(), new_other);
                self.variants(path, &before, old_args, &after, new_args);
                self.added_variants(path, old_other.map(|(_, variant)| variant), &before, &after);
            }
            _ => self.fail(path, "changed between struct, enum and newtype"),
        }
    }

    fn enum_attrs(
        &mut self,
        path: &str,
        old_tag: Option<&str>,
        old_other: Option<(u32, &Variant)>,
        new_tag: Option<&str>,
        new_other: Option<(u32, &Variant)>,
    ) {
        if old_tag != new_tag {
            self.fail(path, format!("JSON tag changed from {old_tag:?} to {new_tag:?}"));
        }
        if let Some((old_index, old_variant)) = old_other {
            let still_matches = new_other.is_some_and(|(new_index, new_variant)| {
                new_index == old_index && new_variant.name == old_variant.name
            });
            if !still_matches {
                self.fail(path, "moved or dropped its `other` variant");
            }
        }
    }

    fn added_variants(
        &mut self,
        path: &str,
        old_other: Option<&Variant>,
        old: &[(u32, &Variant)],
        new: &[(u32, &Variant)],
    ) {
        for &(index, added) in new {
            if old.iter().any(|&(known, _)| known == index) {
                continue;
            }
            let Some(fallback) = old_other else {
                let msg = format!("added `{}`, but old readers have no `other` variant", added.name);
                self.fail(path, msg);
                continue;
            };
            if let Some(max) = fallback.max_held_index()
                && index > max
            {
                let msg = format!(
                    "added `{}` with index {index}, exceeding `other` capacity {max}",
                    added.name,
                );
                self.fail(path, msg);
            }
        }
    }

    fn variants(&mut self, path: &str, old: &[(u32, &Variant)], old_args: &[Ty], new: &[(u32, &Variant)], new_args: &[Ty]) {
        for (index, before) in old {
            let at = format!("{path}::{}", before.name);
            let Some((_, after)) = new.iter().find(|(after, _)| after == index) else {
                self.fail(&at, "removed");
                continue;
            };
            if after.name != before.name {
                self.fail(&at, format!("renamed or reordered to `{}`", after.name));
            }
            match (&before.payload, &after.payload) {
                (Payload::Unit, Payload::Unit) => {}
                (Payload::Newtype { ty: x }, Payload::Newtype { ty: y }) => self.ty(&at, &x.substitute(old_args), &y.substitute(new_args)),
                (Payload::Fields { fields: x }, Payload::Fields { fields: y }) => self.fields(&at, x, old_args, y, new_args),
                _ => self.fail(&at, "payload kind changed"),
            }
        }
    }

    fn fields(&mut self, path: &str, old: &Fields, old_args: &[Ty], new: &Fields, new_args: &[Ty]) {
        let style_changed = matches!(
            (old, new),
            (Fields::Named(_), Fields::Tuple(_)) | (Fields::Tuple(_), Fields::Named(_))
        );
        if style_changed {
            self.fail(path, "changed between named and tuple fields");
            return;
        }
        let (a, b) = (old.as_slice(), new.as_slice());
        for (index, before) in a.iter().enumerate() {
            let at = format!("{path}.{}", label(before, index));
            let Some(after) = b.get(index) else {
                self.fail(&at, "removed");
                continue;
            };
            if after.name != before.name {
                self.fail(&at, format!("renamed or reordered to `{}`", label(after, index)));
            }
            if after.optional != before.optional || after.default != before.default {
                self.fail(&at, "changed between required, optional and default");
            }
            self.ty(&at, &before.ty.substitute(old_args), &after.ty.substitute(new_args));
        }
        for (index, after) in b.iter().enumerate().skip(a.len()) {
            if !after.optional && !after.default {
                self.fail(&format!("{path}.{}", label(after, index)), "appended without being optional or default");
            }
        }
    }
}

fn indexed(variants: &[Variant]) -> Vec<(u32, &Variant)> {
    variant_indexes(variants.iter().map(|variant| variant.index)).zip(variants).collect()
}

fn label(field: &Field, index: usize) -> String {
    if field.name.is_empty() { index.to_string() } else { field.name.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Variant;
    use alloc::vec;

    fn field(name: &str, ty: Ty, optional: bool, default: bool) -> Field {
        Field { name: name.to_owned(), ty, optional, default }
    }

    fn named(name: &str) -> Ty {
        Ty::Named { name: name.to_owned(), args: Vec::new() }
    }

    fn schema(types: Vec<Def>) -> Schema {
        Schema { types }
    }

    fn strukt(fields: Vec<Field>) -> Schema {
        schema(vec![Def {
            name: "T".to_owned(),
            module: "m".to_owned(),
            params: Vec::new(),
            shape: Shape::Struct { fields: Fields::Named(fields) },
        }])
    }

    fn enumeration(names: &[&str], other: Option<usize>) -> Schema {
        let variants = names.iter().map(|name| Variant { name: (*name).to_owned(), index: None, payload: Payload::Unit }).collect();
        schema(vec![Def {
            name: "T".to_owned(),
            module: "m".to_owned(),
            params: Vec::new(),
            shape: Shape::Enum { variants, tag: None, other },
        }])
    }

    #[test]
    fn struct_rules() {
        let base = strukt(vec![field("a", Ty::U32, false, false)]);
        assert!(compat(&base, &strukt(vec![field("a", Ty::U32, false, false), field("b", Ty::Str, true, false)])).is_empty());
        assert!(compat(&base, &strukt(vec![field("a", Ty::U32, false, false), field("b", Ty::Str, false, true)])).is_empty());
        assert_eq!(compat(&base, &strukt(vec![field("a", Ty::U32, false, false), field("b", Ty::Str, false, false)])).len(), 1);
        assert_eq!(compat(&base, &strukt(vec![])).len(), 1);
        assert_eq!(compat(&base, &strukt(vec![field("a", Ty::I32, false, false)])).len(), 1);
        assert_eq!(compat(&base, &strukt(vec![field("z", Ty::U32, false, false)])).len(), 1);
        assert_eq!(compat(&base, &strukt(vec![field("a", Ty::U32, true, false)])).len(), 1);
    }

    #[test]
    fn enum_rules() {
        assert!(compat(&enumeration(&["A", "Other"], Some(1)), &enumeration(&["A", "Other", "B"], Some(1))).is_empty());
        assert_eq!(compat(&enumeration(&["A"], None), &enumeration(&["A", "B"], None)).len(), 1);
        assert_eq!(compat(&enumeration(&["A"], None), &enumeration(&["A", "B", "C"], None)).len(), 2);
        assert_eq!(compat(&enumeration(&["A", "B"], None), &enumeration(&["B", "A"], None)).len(), 2);
        assert_eq!(compat(&enumeration(&["A", "B"], None), &enumeration(&["A"], None)).len(), 1);

        let other_u8 = Variant {
            name: "Other".to_owned(),
            index: Some(1),
            payload: Payload::Newtype { ty: Ty::U8 },
        };
        let u8_other = schema(vec![Def {
            name: "T".to_owned(),
            module: "m".to_owned(),
            params: Vec::new(),
            shape: Shape::Enum {
                variants: vec![
                    Variant { name: "A".to_owned(), index: Some(0), payload: Payload::Unit },
                    other_u8.clone(),
                ],
                tag: None,
                other: Some(1),
            },
        }]);
        let added_wide = schema(vec![Def {
            name: "T".to_owned(),
            module: "m".to_owned(),
            params: Vec::new(),
            shape: Shape::Enum {
                variants: vec![
                    Variant { name: "A".to_owned(), index: Some(0), payload: Payload::Unit },
                    other_u8,
                    Variant { name: "Big".to_owned(), index: Some(300), payload: Payload::Unit },
                ],
                tag: None,
                other: Some(1),
            },
        }]);
        assert_eq!(compat(&u8_other, &added_wide).len(), 1);
    }

    #[test]
    fn newtypes_and_renames_are_transparent() {
        let id = Def { name: "Id".to_owned(), module: "m".to_owned(), params: Vec::new(), shape: Shape::Newtype { ty: Ty::Uuid } };
        let wrapped = schema(vec![
            id,
            Def {
                name: "T".to_owned(),
                module: "m".to_owned(),
                params: Vec::new(),
                shape: Shape::Struct { fields: Fields::Named(vec![field("id", named("Id"), false, false)]) },
            },
        ]);
        assert!(compat(&wrapped, &strukt(vec![field("id", Ty::Uuid, false, false)])).is_empty());
    }
}
