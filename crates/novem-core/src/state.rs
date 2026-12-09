// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Novem contributors

//! Saved machine states. Each part of the machine turns its own state into
//! bytes and reads it back into a machine built the same way, so a run can
//! stop and carry on later from the same instruction.

use std::fmt;

use serde::de::{DeserializeOwned, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StateError {
    #[error("{0} can't save its state")]
    Unsupported(String),
    #[error("bad saved state: {0}")]
    Format(String),
    #[error("the saved state doesn't fit this machine: {0}")]
    Mismatch(String),
}

pub type StateResult<T> = Result<T, StateError>;

pub fn encode<T: Serialize + ?Sized>(value: &T) -> StateResult<Vec<u8>> {
    postcard::to_allocvec(value).map_err(|err| StateError::Format(err.to_string()))
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> StateResult<T> {
    postcard::from_bytes(bytes).map_err(|err| StateError::Format(err.to_string()))
}

/// Saves the named fields of `self` as one tuple, for
/// [`crate::Device::save_state`].
#[macro_export]
macro_rules! save_fields {
    ($self:ident: $($field:ident),+ $(,)?) => {
        $crate::state::encode(&($(&$self.$field,)+))
    };
}

/// Reads back what [`save_fields!`] saved, in the same order.
#[macro_export]
macro_rules! load_fields {
    ($self:ident, $bytes:expr => $($field:ident),+ $(,)?) => {{
        ($($self.$field,)+) = $crate::state::decode($bytes)?;
        Ok(())
    }};
}

/// Bytes stored as one run instead of element by element.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Blob(pub Vec<u8>);

impl Serialize for Blob {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for Blob {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BlobVisitor;

        impl<'de> Visitor<'de> for BlobVisitor {
            type Value = Blob;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a byte string")
            }

            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Blob, E> {
                Ok(Blob(bytes.to_vec()))
            }

            fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<Blob, E> {
                Ok(Blob(bytes))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Blob, A::Error> {
                let mut bytes = Vec::new();
                while let Some(byte) = seq.next_element()? {
                    bytes.push(byte);
                }
                Ok(Blob(bytes))
            }
        }

        deserializer.deserialize_byte_buf(BlobVisitor)
    }
}

/// Saves and restores fixed-size arrays longer than serde's 32, as
/// sequences.
pub mod big_array {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer, T: Serialize, const N: usize>(
        array: &[T; N],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        array.as_slice().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>, const N: usize>(
        deserializer: D,
    ) -> Result<[T; N], D::Error> {
        let items = Vec::<T>::deserialize(deserializer)?;
        let len = items.len();
        items
            .try_into()
            .map_err(|_| serde::de::Error::invalid_length(len, &"an array of the saved length"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Sample {
        blob: Blob,
        #[serde(with = "big_array")]
        wide: [u32; 40],
        wide_reg: u128,
    }

    #[test]
    fn values_round_trip() {
        let mut wide = [0u32; 40];
        wide[39] = 7;
        let sample = Sample {
            blob: Blob(vec![1, 2, 3]),
            wide,
            wide_reg: u128::MAX - 5,
        };
        let bytes = encode(&sample).unwrap();
        assert_eq!(decode::<Sample>(&bytes).unwrap(), sample);
        assert!(decode::<Sample>(&bytes[..4]).is_err());
    }
}
