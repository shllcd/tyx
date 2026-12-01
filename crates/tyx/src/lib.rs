#![no_std]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

use alloc::vec::Vec;

mod codec;
#[cfg(feature = "json")]
pub mod json;
mod schema;
mod wire;

pub use codec::{Decode, Encode, Json, SeqIter, SeqRef, Unknown, UnknownRef};
#[cfg(feature = "export")]
pub use schema::schema;
pub use schema::{Param, Registry, Type};
pub use tyx_derive::Type;
pub use tyx_ir as ir;
pub use wire::{Error, Frame, Reader, Writer};

#[must_use]
pub fn to_vec<T: Encode + ?Sized>(value: &T) -> Vec<u8> {
    match value.size_hint() {
        Some(capacity) => to_vec_with_capacity(value, capacity),
        None => {
            let mut w = Writer::new();
            value.encode(&mut w);
            w.into_vec()
        }
    }
}

/// Encodes `value` into a fresh buffer with at least `capacity` bytes reserved.
#[must_use]
pub fn to_vec_with_capacity<T: Encode + ?Sized>(value: &T, capacity: usize) -> Vec<u8> {
    let mut w = Writer::with_capacity(capacity);
    value.encode(&mut w);
    w.into_vec()
}

/// Appends the encoding of `value` to `buf`, reusing its capacity.
pub fn encode_into<T: Encode + ?Sized>(value: &T, buf: &mut Vec<u8>) {
    let mut w = Writer::from(core::mem::take(buf));
    value.encode(&mut w);
    *buf = w.into_vec();
}

pub fn from_slice<'de, T: Decode<'de>>(bytes: &'de [u8]) -> Result<T, Error> {
    let mut r = Reader::new(bytes);
    let value = T::decode(&mut r)?;
    if r.is_empty() { Ok(value) } else { Err(Error::TrailingBytes) }
}

#[doc(hidden)]
pub mod __private {
    pub use alloc::borrow::ToOwned;
    pub use alloc::vec;
    pub fn varint_len(value: u64) -> usize {
        crate::wire::varint_len(value)
    }
    #[cfg(feature = "export")]
    pub use crate::schema::Export;
    #[cfg(feature = "export")]
    pub use inventory;
}

#[cfg(feature = "export")]
#[doc(hidden)]
#[macro_export]
macro_rules! __export {
    ($describe:expr) => {
        $crate::__private::inventory::submit! { $crate::__private::Export($describe) }
    };
}

#[cfg(not(feature = "export"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __export {
    ($describe:expr) => {};
}
