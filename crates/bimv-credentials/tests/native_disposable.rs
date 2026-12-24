// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Explicitly opt-in OS-vault mutation test. Ordinary workspace/CI tests never
//! access a real credential entry. The host must separately authorize vault
//! writes, which are outside a project-only filesystem authorization.
#![cfg(all(
    feature = "native-store",
    any(target_os = "linux", target_os = "windows", target_os = "macos")
))]
use bimv_core::{
    NodeId, ProjectId, UserId,
    identity::{crypto::Signer, policy::Subject},
};
use bimv_credentials::{
    CredentialManager, CredentialOwner, CredentialScope, PendingCredential, SecretStore,
    SystemEntropy, native::NativeStore,
};

struct Cleanup<'a> {
    manager: &'a CredentialManager<NativeStore>,
    pending: PendingCredential,
    enabled: bool,
}
impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        if self.enabled && self.manager.delete_local(&self.pending).is_err() {
            eprintln!("native disposable cleanup is uncertain; retain the public recovery locator");
        }
    }
}

#[test]
#[ignore = "requires explicit permission for disposable OS-vault writes and interactive unlock"]
fn disposable_native_roundtrip_requires_explicit_authorization() {
    assert_eq!(
        std::env::var("BIMV_ALLOW_DISPOSABLE_NATIVE_CREDENTIAL_TEST").as_deref(),
        Ok("I authorize disposable OS vault writes"),
        "explicit native-vault test authorization is required"
    );
    let manager = CredentialManager::new(
        NativeStore::new().expect("native provider unavailable"),
        SystemEntropy,
    );
    let scope = CredentialScope {
        project: ProjectId::from_bytes([0x45; 16]),
        owner: CredentialOwner::Subject(Subject::User(UserId::from_bytes([0x46; 16]))),
        node: NodeId::from_bytes([0x47; 16]),
    };
    let prepared = manager
        .prepare_creation(scope)
        .expect("secure entropy unavailable");
    // Keep the public recovery locator before the first native entry operation.
    // The caller selects a trusted local file outside versioned project data.
    let locator = std::path::PathBuf::from(
        std::env::var_os("BIMV_DISPOSABLE_NATIVE_HANDLE_PATH")
            .expect("a trusted public recovery locator path is required"),
    );
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut locator_file = options
        .open(&locator)
        .expect("public locator already exists or is unavailable");
    use std::io::Write;
    locator_file
        .write_all(&serde_json::to_vec(prepared.metadata()).unwrap())
        .unwrap();
    locator_file.sync_all().unwrap();
    #[cfg(unix)]
    std::fs::File::open(
        locator
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new(".")),
    )
    .unwrap()
    .sync_all()
    .unwrap();
    let mut cleanup = Cleanup {
        manager: &manager,
        pending: prepared.metadata().clone(),
        enabled: false,
    };
    let pending = match manager.persist_pending(&prepared) {
        Ok(pending) => {
            cleanup.enabled = true;
            pending
        }
        Err(
            bimv_credentials::CredentialError::Collision
            | bimv_credentials::CredentialError::Ambiguous,
        ) => panic!("native slot collision or ambiguity; observed entries preserved"),
        Err(error) => {
            cleanup.enabled = true;
            panic!("native create/read-back failed: {error}")
        }
    };
    drop(prepared);
    // Reopen the selected backend to avoid relying on the creation instance.
    let reader = CredentialManager::new(
        NativeStore::new().expect("native reopen failed"),
        SystemEntropy,
    );
    let mut signer = reader
        .unlock_prepared(reader.prepare_unlock(&pending).unwrap())
        .expect("native unlock failed");
    let signature = signer
        .sign(b"BIMopen Versions explicitly authorized disposable native-store test")
        .unwrap();
    pending
        .public_key()
        .verify(
            b"BIMopen Versions explicitly authorized disposable native-store test",
            &signature,
        )
        .unwrap();
    reader.lock().unwrap();
    assert!(signer.sign(b"locked").is_err());
    manager
        .delete_local(&pending)
        .expect("native cleanup failed");
    assert!(
        NativeStore::new()
            .unwrap()
            .read(pending.slot())
            .unwrap()
            .is_none(),
        "deleted disposable entry must be absent"
    );
    cleanup.enabled = false;
    drop(cleanup);
}
