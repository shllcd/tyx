use crate::wire::{Error, Reader, Writer};
use alloc::borrow::{Cow, ToOwned};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::marker::PhantomData;
use core::num::{NonZeroI8, NonZeroI16, NonZeroI32, NonZeroI64, NonZeroIsize, NonZeroU8, NonZeroU16, NonZeroU32, NonZeroU64, NonZeroUsize};
#[cfg(feature = "std")]
use std::collections::{HashMap, HashSet};
#[cfg(feature = "std")]
use std::hash::{BuildHasher, Hash};

pub trait Encode {
    fn encode(&self, w: &mut Writer);

    /// Estimated number of bytes [`Encode::encode`] writes, when the type can bound it.
    fn size_hint(&self) -> Option<usize> {
        None
    }

    #[doc(hidden)]
    #[inline]
    fn encode_slice(items: &[Self], w: &mut Writer)
    where
        Self: Sized,
    {
        for item in items {
            item.encode(w);
        }
    }
}

pub trait Decode<'de>: Sized {
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error>;

    #[doc(hidden)]
    #[inline]
    fn decode_vec(r: &mut Reader<'de>, count: usize) -> Result<Vec<Self>, Error> {
        let mut items = Vec::with_capacity(prealloc::<Self>(count, r));
        for _ in 0..count {
            items.push(Self::decode(r)?);
        }
        Ok(items)
    }

    #[doc(hidden)]
    #[inline]
    fn decode_array<const N: usize>(r: &mut Reader<'de>) -> Result<[Self; N], Error> {
        let mut error = None;
        let items: [Option<Self>; N] = core::array::from_fn(|_| match error {
            Some(_) => None,
            None => Self::decode(r).map_err(|e| error = Some(e)).ok(),
        });
        match error {
            Some(error) => Err(error),
            None => Ok(items.map(|item| item.unwrap_or_else(|| unreachable!()))),
        }
    }
}

const PREALLOC_FLOOR_BYTES: usize = 64 * 1024;

pub(crate) fn prealloc<T>(count: usize, r: &Reader<'_>) -> usize {
    count.min(PREALLOC_FLOOR_BYTES.max(r.remaining()) / size_of::<T>().max(1))
}

/// The optional-field mask bits and trailing frame bytes of fields a newer schema appended, kept by a
/// `#[tyx(unknown)]` field so that re-encoding a decoded value writes them back unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Unknown {
    pub mask: u64,
    pub bytes: Vec<u8>,
}

impl Unknown {
    /// Takes the rest of a frame body whose first `known_optional` mask bits belong to known fields.
    pub fn rest(body: &mut Reader<'_>, mask: u64, known_optional: u32) -> Result<Self, Error> {
        let rest = UnknownRef::rest(body, mask, known_optional)?;
        Ok(Self { mask: rest.mask, bytes: rest.bytes.to_vec() })
    }
}

/// [`Unknown`] borrowing its trailing bytes from the decoded input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct UnknownRef<'a> {
    pub mask: u64,
    pub bytes: &'a [u8],
}

impl<'a> UnknownRef<'a> {
    /// Takes the rest of a frame body whose first `known_optional` mask bits belong to known fields.
    pub fn rest<'de: 'a>(body: &mut Reader<'de>, mask: u64, known_optional: u32) -> Result<Self, Error> {
        let mask = mask & u64::MAX.checked_shl(known_optional).unwrap_or(0);
        Ok(Self { mask, bytes: body.take(body.remaining())? })
    }
}

impl Encode for () {
    #[inline]
    fn encode(&self, _: &mut Writer) {}

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        Some(0)
    }
}

impl Decode<'_> for () {
    #[inline]
    fn decode(_: &mut Reader<'_>) -> Result<Self, Error> {
        Ok(())
    }
}

impl Encode for bool {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.byte(u8::from(*self));
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        Some(1)
    }
}

impl Decode<'_> for bool {
    #[inline]
    fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
        match r.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            byte => Err(Error::InvalidBool(byte)),
        }
    }
}

impl Encode for u8 {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.byte(*self);
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        Some(1)
    }

    #[inline]
    fn encode_slice(items: &[Self], w: &mut Writer) {
        w.bytes(items);
    }
}

impl Decode<'_> for u8 {
    #[inline]
    fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
        r.byte()
    }

    #[inline]
    fn decode_vec(r: &mut Reader<'_>, count: usize) -> Result<Vec<Self>, Error> {
        r.take(count).map(<[u8]>::to_vec)
    }

    #[inline]
    fn decode_array<const N: usize>(r: &mut Reader<'_>) -> Result<[Self; N], Error> {
        r.array()
    }
}

impl Encode for i8 {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.byte(*self as u8);
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        Some(1)
    }
}

impl Decode<'_> for i8 {
    #[inline]
    fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
        r.byte().map(|byte| byte as i8)
    }
}

macro_rules! unsigned {
    ($($ty:ty),+) => {$(
        impl Encode for $ty {
            #[inline]
            fn encode(&self, w: &mut Writer) {
                w.varint(*self as u64);
            }

            #[inline]
            fn size_hint(&self) -> Option<usize> {
                Some(crate::wire::varint_len(*self as u64))
            }
        }

        impl Decode<'_> for $ty {
            #[inline]
            fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
                <$ty>::try_from(r.varint()?).map_err(|_| Error::VarintOverflow)
            }
        }
    )+};
}

macro_rules! signed {
    ($($ty:ty),+) => {$(
        impl Encode for $ty {
            #[inline]
            fn encode(&self, w: &mut Writer) {
                w.zigzag(*self as i64);
            }

            #[inline]
            fn size_hint(&self) -> Option<usize> {
                let value = *self as i64;
                Some(crate::wire::varint_len(((value << 1) ^ (value >> 63)) as u64))
            }
        }

        impl Decode<'_> for $ty {
            #[inline]
            fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
                <$ty>::try_from(r.zigzag()?).map_err(|_| Error::VarintOverflow)
            }
        }
    )+};
}

unsigned!(u16, u32, u64, usize);
signed!(i16, i32, i64, isize);

macro_rules! non_zero {
    ($($ty:ty => $inner:ty),+ $(,)?) => {$(
        impl Encode for $ty {
            #[inline]
            fn encode(&self, w: &mut Writer) {
                self.get().encode(w);
            }

            #[inline]
            fn size_hint(&self) -> Option<usize> {
                self.get().size_hint()
            }
        }

        impl Decode<'_> for $ty {
            #[inline]
            fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
                Self::new(<$inner>::decode(r)?).ok_or(Error::ZeroValue)
            }
        }
    )+};
}

non_zero! {
    NonZeroU8 => u8, NonZeroU16 => u16, NonZeroU32 => u32, NonZeroU64 => u64, NonZeroUsize => usize,
    NonZeroI8 => i8, NonZeroI16 => i16, NonZeroI32 => i32, NonZeroI64 => i64, NonZeroIsize => isize,
}

macro_rules! float {
    ($($ty:ty),+) => {$(
        impl Encode for $ty {
            #[inline]
            fn encode(&self, w: &mut Writer) {
                w.bytes(&self.to_le_bytes());
            }

            #[inline]
            fn size_hint(&self) -> Option<usize> {
                Some(size_of::<$ty>())
            }
        }

        impl Decode<'_> for $ty {
            #[inline]
            fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
                r.array().map(<$ty>::from_le_bytes)
            }
        }
    )+};
}

float!(f32, f64);

impl Encode for str {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.len_prefixed(self.as_bytes());
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        crate::wire::varint_len(self.len() as u64).checked_add(self.len())
    }
}

impl<'de: 'a, 'a> Decode<'de> for &'a str {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        core::str::from_utf8(r.len_prefixed()?).map_err(|_| Error::InvalidUtf8)
    }
}

impl<'de: 'a, 'a> Decode<'de> for &'a [u8] {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        r.len_prefixed()
    }
}

impl<'de: 'a, 'a> Decode<'de> for Cow<'a, str> {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        <&str>::decode(r).map(Cow::Borrowed)
    }
}

impl<'de: 'a, 'a> Decode<'de> for Cow<'a, [u8]> {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        <&[u8]>::decode(r).map(Cow::Borrowed)
    }
}

impl Encode for String {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        self.as_str().encode(w);
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        self.as_str().size_hint()
    }
}

impl Decode<'_> for String {
    #[inline]
    fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
        <&str>::decode(r).map(str::to_owned)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(String),
    Array(Vec<Self>),
    Object(Vec<(String, Self)>),
}

pub(crate) mod json_tag {
    pub const NULL: u8 = 0;
    pub const FALSE: u8 = 1;
    pub const TRUE: u8 = 2;
    pub const INT: u8 = 3;
    pub const UINT: u8 = 4;
    pub const FLOAT: u8 = 5;
    pub const STR: u8 = 6;
    pub const ARRAY: u8 = 7;
    pub const OBJECT: u8 = 8;
}

impl Json {
    pub const MAX_DEPTH: usize = 128;

    fn decode_nested(r: &mut Reader<'_>, depth_left: usize) -> Result<Self, Error> {
        Ok(match r.byte()? {
            json_tag::NULL => Self::Null,
            json_tag::FALSE => Self::Bool(false),
            json_tag::TRUE => Self::Bool(true),
            json_tag::INT => Self::Int(i64::decode(r)?),
            json_tag::UINT => Self::Uint(u64::decode(r)?),
            json_tag::FLOAT => Self::Float(f64::decode(r)?),
            json_tag::STR => Self::Str(String::decode(r)?),
            json_tag::ARRAY => {
                let depth_left = depth_left.checked_sub(1).ok_or(Error::JsonTooDeep)?;
                let count = r.count()?;
                let mut items = Vec::with_capacity(prealloc::<Self>(count, r));
                for _ in 0..count {
                    items.push(Self::decode_nested(r, depth_left)?);
                }
                Self::Array(items)
            }
            json_tag::OBJECT => {
                let depth_left = depth_left.checked_sub(1).ok_or(Error::JsonTooDeep)?;
                let count = r.count()?;
                let mut members = Vec::with_capacity(prealloc::<(String, Self)>(count, r));
                for _ in 0..count {
                    members.push((String::decode(r)?, Self::decode_nested(r, depth_left)?));
                }
                Self::Object(members)
            }
            tag => return Err(Error::InvalidJsonTag(tag)),
        })
    }
}

impl Encode for Json {
    fn encode(&self, w: &mut Writer) {
        match self {
            Self::Float(float) if float.is_finite() => {
                w.byte(json_tag::FLOAT);
                float.encode(w);
            }
            Self::Null | Self::Float(_) => w.byte(json_tag::NULL),
            Self::Bool(flag) => w.byte(if *flag { json_tag::TRUE } else { json_tag::FALSE }),
            Self::Int(int) => {
                w.byte(json_tag::INT);
                int.encode(w);
            }
            Self::Uint(uint) => {
                w.byte(json_tag::UINT);
                uint.encode(w);
            }
            Self::Str(text) => {
                w.byte(json_tag::STR);
                text.encode(w);
            }
            Self::Array(items) => {
                w.byte(json_tag::ARRAY);
                items.encode(w);
            }
            Self::Object(members) => {
                w.byte(json_tag::OBJECT);
                w.varint(members.len() as u64);
                for (name, value) in members {
                    name.encode(w);
                    value.encode(w);
                }
            }
        }
    }
}

impl Decode<'_> for Json {
    #[inline]
    fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
        Self::decode_nested(r, Self::MAX_DEPTH)
    }
}

macro_rules! shared_str {
    ($($ptr:ident),+) => {$(
        impl Decode<'_> for $ptr<str> {
            #[inline]
            fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
                <&str>::decode(r).map(<$ptr<str>>::from)
            }
        }
    )+};
}

shared_str!(Box, Rc, Arc);

macro_rules! pointer {
    ($($ptr:ident),+) => {$(
        impl<T: Encode + ?Sized> Encode for $ptr<T> {
            #[inline]
            fn encode(&self, w: &mut Writer) {
                (**self).encode(w);
            }

            #[inline]
            fn size_hint(&self) -> Option<usize> {
                (**self).size_hint()
            }
        }

        impl<'de, T: Decode<'de>> Decode<'de> for $ptr<T> {
            #[inline]
            fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
                T::decode(r).map($ptr::new)
            }
        }
    )+};
}

pointer!(Box, Rc, Arc);

impl<T: Encode + ?Sized> Encode for &T {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        (**self).encode(w);
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        (**self).size_hint()
    }
}

impl<T: Encode + ToOwned + ?Sized> Encode for Cow<'_, T> {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        (**self).encode(w);
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        (**self).size_hint()
    }
}

impl<T: Encode> Encode for [T] {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.varint(self.len() as u64);
        T::encode_slice(self, w);
    }

    fn size_hint(&self) -> Option<usize> {
        let mut size = crate::wire::varint_len(self.len() as u64);
        for item in self {
            size = size.checked_add(item.size_hint()?)?;
        }
        Some(size)
    }
}

impl<T: Encode> Encode for Vec<T> {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        self.as_slice().encode(w);
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        self.as_slice().size_hint()
    }
}

impl<'de, T: Decode<'de>> Decode<'de> for Vec<T> {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        let count = r.count()?;
        T::decode_vec(r, count)
    }
}

impl<T: Encode> Encode for VecDeque<T> {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.varint(self.len() as u64);
        let (front, back) = self.as_slices();
        T::encode_slice(front, w);
        T::encode_slice(back, w);
    }
}

impl<'de, T: Decode<'de>> Decode<'de> for VecDeque<T> {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        Vec::<T>::decode(r).map(Self::from)
    }
}

macro_rules! shared_slice {
    ($($ptr:ident),+) => {$(
        impl<'de, T: Decode<'de>> Decode<'de> for $ptr<[T]> {
            #[inline]
            fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
                Vec::<T>::decode(r).map(<$ptr<[T]>>::from)
            }
        }
    )+};
}

shared_slice!(Box, Rc, Arc);

/// A `seq` left encoded in the input: decoding validates every item without allocating, and each iteration
/// decodes the items again.
pub struct SeqRef<'a, T> {
    len: usize,
    bytes: &'a [u8],
    items: PhantomData<fn() -> T>,
}

impl<'a, T: Decode<'a>> SeqRef<'a, T> {
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn iter(&self) -> SeqIter<'a, T> {
        SeqIter { left: self.len, r: Reader::new(self.bytes), items: PhantomData }
    }
}

impl<T> Clone for SeqRef<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for SeqRef<'_, T> {}

impl<'a, T: Decode<'a> + fmt::Debug> fmt::Debug for SeqRef<'a, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<'a, T: Decode<'a>> IntoIterator for SeqRef<'a, T> {
    type Item = T;
    type IntoIter = SeqIter<'a, T>;

    fn into_iter(self) -> SeqIter<'a, T> {
        self.iter()
    }
}

impl<'a, T: Decode<'a>> IntoIterator for &SeqRef<'a, T> {
    type Item = T;
    type IntoIter = SeqIter<'a, T>;

    fn into_iter(self) -> SeqIter<'a, T> {
        self.iter()
    }
}

impl<T> Encode for SeqRef<'_, T> {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.varint(self.len as u64);
        w.bytes(self.bytes);
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        crate::wire::varint_len(self.len as u64).checked_add(self.bytes.len())
    }
}

impl<'de: 'a, 'a, T: Decode<'a>> Decode<'de> for SeqRef<'a, T> {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        let len = r.count()?;
        let rest: &'a [u8] = r.clone().take(r.remaining())?;
        let mut items = Reader::new(rest);
        for _ in 0..len {
            T::decode(&mut items)?;
        }
        let bytes = r.take(rest.len() - items.remaining())?;
        Ok(Self { len, bytes, items: PhantomData })
    }
}

pub struct SeqIter<'a, T> {
    left: usize,
    r: Reader<'a>,
    items: PhantomData<fn() -> T>,
}

impl<'a, T: Decode<'a>> Iterator for SeqIter<'a, T> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<T> {
        self.left = self.left.checked_sub(1)?;
        T::decode(&mut self.r).ok()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl<'a, T: Decode<'a>> ExactSizeIterator for SeqIter<'a, T> {}

impl<T: Encode, const N: usize> Encode for [T; N] {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        T::encode_slice(self, w);
    }

    fn size_hint(&self) -> Option<usize> {
        let mut size = 0usize;
        for item in self {
            size = size.checked_add(item.size_hint()?)?;
        }
        Some(size)
    }
}

impl<'de, T: Decode<'de>, const N: usize> Decode<'de> for [T; N] {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        T::decode_array(r)
    }
}

impl<T: Encode> Encode for Option<T> {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        match self {
            None => w.byte(0),
            Some(value) => {
                w.byte(1);
                value.encode(w);
            }
        }
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        match self {
            None => Some(1),
            Some(value) => value.size_hint()?.checked_add(1),
        }
    }
}

impl<'de, T: Decode<'de>> Decode<'de> for Option<T> {
    #[inline]
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        if bool::decode(r)? { T::decode(r).map(Some) } else { Ok(None) }
    }
}

fn encode_iter<'a, T: Encode + 'a>(w: &mut Writer, len: usize, items: impl Iterator<Item = &'a T>) {
    w.varint(len as u64);
    for item in items {
        item.encode(w);
    }
}

fn encode_pairs<'a, K: Encode + 'a, V: Encode + 'a>(w: &mut Writer, len: usize, pairs: impl Iterator<Item = (&'a K, &'a V)>) {
    w.varint(len as u64);
    for (key, value) in pairs {
        key.encode(w);
        value.encode(w);
    }
}

fn decode_iter<'de, T: Decode<'de>, C: FromIterator<T>>(r: &mut Reader<'de>) -> Result<C, Error> {
    let count = r.count()?;
    (0..count).map(|_| T::decode(r)).collect()
}

fn decode_pairs<'de, K: Decode<'de>, V: Decode<'de>, C: FromIterator<(K, V)>>(r: &mut Reader<'de>) -> Result<C, Error> {
    let count = r.count()?;
    (0..count).map(|_| Ok((K::decode(r)?, V::decode(r)?))).collect()
}

#[cfg(feature = "std")]
impl<T: Encode, S> Encode for HashSet<T, S> {
    fn encode(&self, w: &mut Writer) {
        encode_iter(w, self.len(), self.iter());
    }
}

#[cfg(feature = "std")]
impl<'de, T: Decode<'de> + Eq + Hash, S: BuildHasher + Default> Decode<'de> for HashSet<T, S> {
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        let count = r.count()?;
        let mut set = Self::with_capacity_and_hasher(prealloc::<T>(count, r), S::default());
        for _ in 0..count {
            set.insert(T::decode(r)?);
        }
        Ok(set)
    }
}

impl<T: Encode> Encode for BTreeSet<T> {
    fn encode(&self, w: &mut Writer) {
        encode_iter(w, self.len(), self.iter());
    }
}

impl<'de, T: Decode<'de> + Ord> Decode<'de> for BTreeSet<T> {
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        decode_iter(r)
    }
}

#[cfg(feature = "std")]
impl<K: Encode, V: Encode, S> Encode for HashMap<K, V, S> {
    fn encode(&self, w: &mut Writer) {
        encode_pairs(w, self.len(), self.iter());
    }
}

#[cfg(feature = "std")]
impl<'de, K: Decode<'de> + Eq + Hash, V: Decode<'de>, S: BuildHasher + Default> Decode<'de> for HashMap<K, V, S> {
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        let count = r.count()?;
        let mut map = Self::with_capacity_and_hasher(prealloc::<(K, V)>(count, r), S::default());
        for _ in 0..count {
            map.insert(K::decode(r)?, V::decode(r)?);
        }
        Ok(map)
    }
}

impl<K: Encode, V: Encode> Encode for BTreeMap<K, V> {
    fn encode(&self, w: &mut Writer) {
        encode_pairs(w, self.len(), self.iter());
    }
}

impl<'de, K: Decode<'de> + Ord, V: Decode<'de>> Decode<'de> for BTreeMap<K, V> {
    fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
        decode_pairs(r)
    }
}

macro_rules! tuple {
    ($($name:ident),+) => {
        impl<$($name: Encode),+> Encode for ($($name,)+) {
            #[inline]
            #[allow(non_snake_case, reason = "bindings reuse the type parameter names")]
            fn encode(&self, w: &mut Writer) {
                let ($($name,)+) = self;
                $($name.encode(w);)+
            }

            #[allow(non_snake_case, reason = "bindings reuse the type parameter names")]
            fn size_hint(&self) -> Option<usize> {
                let ($($name,)+) = self;
                let mut size = 0usize;
                $(size = size.checked_add($name.size_hint()?)?;)+
                Some(size)
            }
        }

        impl<'de, $($name: Decode<'de>),+> Decode<'de> for ($($name,)+) {
            #[inline]
            fn decode(r: &mut Reader<'de>) -> Result<Self, Error> {
                Ok(($($name::decode(r)?,)+))
            }
        }
    };
}

tuple!(A);
tuple!(A, B);
tuple!(A, B, C);
tuple!(A, B, C, D);
tuple!(A, B, C, D, E);
tuple!(A, B, C, D, E, F);

#[cfg(feature = "bytes")]
impl Encode for bytes::Bytes {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.len_prefixed(self);
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        crate::wire::varint_len(self.len() as u64).checked_add(self.len())
    }
}

#[cfg(feature = "bytes")]
impl Decode<'_> for bytes::Bytes {
    #[inline]
    fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
        r.len_prefixed().map(Self::copy_from_slice)
    }
}

#[cfg(feature = "uuid")]
impl Encode for uuid::Uuid {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.bytes(self.as_bytes());
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        Some(16)
    }
}

#[cfg(feature = "uuid")]
impl Decode<'_> for uuid::Uuid {
    #[inline]
    fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
        r.array().map(Self::from_bytes)
    }
}

#[cfg(feature = "time")]
impl Encode for time::OffsetDateTime {
    #[inline]
    fn encode(&self, w: &mut Writer) {
        w.zigzag(self.unix_timestamp() * 1000 + i64::from(self.millisecond()));
    }
}

#[cfg(feature = "time")]
impl Decode<'_> for time::OffsetDateTime {
    #[inline]
    fn decode(r: &mut Reader<'_>) -> Result<Self, Error> {
        let millis = r.zigzag()?;
        Self::from_unix_timestamp(millis.div_euclid(1000))
            .and_then(|at| at.replace_millisecond(millis.rem_euclid(1000) as u16))
            .map_err(|_| Error::InvalidTimestamp)
    }
}
