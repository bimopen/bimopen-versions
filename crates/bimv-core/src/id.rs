// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt, str::FromStr};

macro_rules! identifier {
    ($name:ident, $size:expr) => {
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(pub(crate) [u8; $size]);

        impl $name {
            pub const fn from_bytes(bytes: [u8; $size]) -> Self {
                Self(bytes)
            }
            pub const fn as_bytes(&self) -> &[u8; $size] {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&hex::encode(self.0))
            }
        }
        impl FromStr for $name {
            type Err = Error;
            fn from_str(text: &str) -> Result<Self> {
                if text.len() != $size * 2
                    || !text
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                {
                    return Err(Error::Invalid(
                        concat!(stringify!($name), " requires lowercase hexadecimal").into(),
                    ));
                }
                let mut bytes = [0; $size];
                hex::decode_to_slice(text, &mut bytes)
                    .map_err(|e| Error::Invalid(e.to_string()))?;
                Ok(Self(bytes))
            }
        }
        impl TryFrom<String> for $name {
            type Error = Error;
            fn try_from(value: String) -> Result<Self> {
                value.parse()
            }
        }
        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.to_string()
            }
        }
    };
}

identifier!(ContentId, 32);
identifier!(ElementId, 16);
identifier!(ProjectId, 16);
identifier!(TransactionId, 16);
identifier!(DomainId, 16);
identifier!(BranchId, 16);
identifier!(UserId, 16);
identifier!(NodeId, 16);
identifier!(ServiceId, 16);
identifier!(SessionId, 16);
identifier!(ActionId, 16);
identifier!(CredentialId, 32);
identifier!(EnrollmentId, 16);
identifier!(RebaseOperationId, 16);
identifier!(WorkflowOperationId, 16);

impl ContentId {
    /// SHA-256 of exact canonical object bytes; this does not normalize input.
    pub fn hash(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sha256_known_answer() {
        assert_eq!(
            ContentId::hash(b"abc").to_string(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
    #[test]
    fn strict_id_roundtrip_and_boundaries() {
        let text = "ffffffffffffffffffffffffffffffff";
        assert_eq!(text.parse::<ElementId>().unwrap().to_string(), text);
        for invalid in [
            "",
            "../abc",
            "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF",
            "0000000000000000000000000000000g",
        ] {
            assert!(invalid.parse::<ElementId>().is_err());
        }
    }
}
