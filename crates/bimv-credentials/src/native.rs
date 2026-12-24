// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicit native-store adapters. Constructing one may connect to the account
//! store, but no secret entry is touched until a requested operation executes.
//! Mobile/browser hosts currently return Unavailable rather than silently
//! selecting an unqualified provider or filesystem fallback.
use crate::*;

#[cfg(all(
    feature = "native-store",
    any(target_os = "linux", target_os = "windows", target_os = "macos")
))]
mod supported {
    use super::*;
    use keyring_core::{Entry, api::CredentialStore};
    use std::{collections::HashMap, sync::Arc};
    static NATIVE_OPERATIONS: Mutex<()> = Mutex::new(());
    const SERVICE: &str = "it.bimopen.versions.sealed-software-ed25519.v1";
    /// Each instance owns an explicit selected backend. It never changes the
    /// process-global keyring default or searches other applications' namespaces.
    pub struct NativeStore {
        store: Arc<CredentialStore>,
    }
    impl fmt::Debug for NativeStore {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("NativeStore([REDACTED])")
        }
    }
    impl NativeStore {
        pub fn new() -> Result<Self> {
            #[cfg(target_os = "linux")]
            let store: Arc<CredentialStore> =
                zbus_secret_service_keyring_store::Store::new().map_err(redact)?;
            #[cfg(target_os = "windows")]
            let store: Arc<CredentialStore> =
                windows_native_keyring_store::Store::new().map_err(redact)?;
            #[cfg(target_os = "macos")]
            let store: Arc<CredentialStore> =
                apple_native_keyring_store::keychain::Store::new().map_err(redact)?;
            Ok(Self { store })
        }
        fn entry(&self, slot: LocalSlot) -> Result<Entry> {
            #[cfg(target_os = "windows")]
            let modifiers = HashMap::from([("persistence", "Local")]);
            #[cfg(not(target_os = "windows"))]
            let modifiers = HashMap::new();
            // Service and fixed lowercase slot have no ambiguous delimiters.
            self.store
                .build(SERVICE, &slot.to_hex(), Some(&modifiers))
                .map_err(redact)
        }
    }
    impl SecretStore for NativeStore {
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                protection: SecretProtection::NativeStoreSealedSoftwareEd25519,
                creation: CreationGuarantee::RandomSlotCheckedUpsert,
                persistent: true,
                nonextractable_signing: false,
                per_use_human_presence: false,
            }
        }
        fn read(&mut self, slot: LocalSlot) -> Result<Option<StoredSecret>> {
            let _guard = NATIVE_OPERATIONS
                .lock()
                .map_err(|_| CredentialError::Storage)?;
            match self.entry(slot)?.get_secret() {
                Ok(value) => StoredSecret::new(value).map(Some),
                Err(keyring_core::Error::NoEntry) => Ok(None),
                Err(error) => Err(redact(error)),
            }
        }
        fn create(&mut self, slot: LocalSlot, value: &StoredSecret) -> Result<()> {
            let _guard = NATIVE_OPERATIONS
                .lock()
                .map_err(|_| CredentialError::Storage)?;
            let entry = self.entry(slot)?;
            match entry.get_secret() {
                Ok(mut value) => {
                    value.zeroize();
                    return Err(CredentialError::Collision);
                }
                Err(keyring_core::Error::NoEntry) => {}
                Err(error) => return Err(redact(error)),
            }
            entry.set_secret(value.as_bytes()).map_err(redact)
        }
        fn delete(&mut self, slot: LocalSlot) -> Result<()> {
            let _guard = NATIVE_OPERATIONS
                .lock()
                .map_err(|_| CredentialError::Storage)?;
            self.entry(slot)?.delete_credential().map_err(redact)
        }
    }
    fn redact(error: keyring_core::Error) -> CredentialError {
        match error {
            keyring_core::Error::NoEntry => CredentialError::Missing,
            keyring_core::Error::Ambiguous(_) => CredentialError::Ambiguous,
            keyring_core::Error::BadEncoding(mut bytes)
            | keyring_core::Error::BadDataFormat(mut bytes, _) => {
                bytes.zeroize();
                CredentialError::InvalidRecord
            }
            _ => CredentialError::Storage,
        }
    }
}
#[cfg(all(
    feature = "native-store",
    any(target_os = "linux", target_os = "windows", target_os = "macos")
))]
pub use supported::NativeStore;

#[cfg(not(all(
    feature = "native-store",
    any(target_os = "linux", target_os = "windows", target_os = "macos")
)))]
#[derive(Debug)]
pub struct NativeStore;
#[cfg(not(all(
    feature = "native-store",
    any(target_os = "linux", target_os = "windows", target_os = "macos")
)))]
impl NativeStore {
    pub fn new() -> Result<Self> {
        Err(CredentialError::Unavailable)
    }
}

#[cfg(not(all(
    feature = "native-store",
    any(target_os = "linux", target_os = "windows", target_os = "macos")
)))]
impl SecretStore for NativeStore {
    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            protection: SecretProtection::Unavailable,
            creation: CreationGuarantee::Unavailable,
            persistent: false,
            nonextractable_signing: false,
            per_use_human_presence: false,
        }
    }
    fn read(&mut self, _: LocalSlot) -> Result<Option<StoredSecret>> {
        Err(CredentialError::Unavailable)
    }
    fn create(&mut self, _: LocalSlot, _: &StoredSecret) -> Result<()> {
        Err(CredentialError::Unavailable)
    }
    fn delete(&mut self, _: LocalSlot) -> Result<()> {
        Err(CredentialError::Unavailable)
    }
}
