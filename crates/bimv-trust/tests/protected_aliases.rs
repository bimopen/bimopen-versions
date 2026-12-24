// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Public account-store path selection, without secret providers or global changes.
#![cfg(unix)]
use bimv_trust::TrustStore;
use std::{
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};
fn private(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}
fn directory(path: &Path) {
    std::fs::create_dir(path).unwrap();
    private(path);
}
fn fixture() -> tempfile::TempDir {
    let directory = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    private(directory.path());
    directory
}
#[test]
fn protected_parent_alias_supports_open_and_create_without_changing_store_identity() {
    let root = fixture();
    let real = root.path().join("real");
    directory(&real);
    let store = TrustStore::create_new(real.join("account")).unwrap();
    let alias = root.path().join("alias");
    symlink("real", &alias).unwrap();
    assert_eq!(
        TrustStore::open_existing(alias.join("account"))
            .unwrap()
            .path(),
        store.path()
    );
    let created = TrustStore::create_new(alias.join("new-account")).unwrap();
    assert_eq!(created.path(), real.join("new-account"));
}
#[test]
fn protected_alias_target_is_expanded_before_following_parent_components() {
    let root = fixture();
    let real = root.path().join("real");
    directory(&real);
    directory(&real.join("nested"));
    let store = TrustStore::create_new(real.join("account")).unwrap();
    let alias = root.path().join("alias");
    symlink("real/nested", &alias).unwrap();
    let opened = TrustStore::open_existing(alias.join("..").join("account")).unwrap();
    assert_eq!(opened.path(), store.path());
}
#[test]
fn unsafe_original_or_expanded_target_parent_cannot_redirect_to_a_protected_store() {
    let root = fixture();
    let real = root.path().join("real");
    directory(&real);
    let store = TrustStore::create_new(real.join("account")).unwrap();
    let shared = root.path().join("unsafe-shared");
    directory(&shared);
    let inner = shared.join("inner");
    symlink(&real, &inner).unwrap();
    let outer = root.path().join("protected-outer");
    symlink("unsafe-shared/inner", &outer).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(TrustStore::open_existing(inner.join("account")).is_err());
    assert!(TrustStore::open_existing(outer.join("account")).is_err());
    assert!(TrustStore::create_new(outer.join("must-not-create")).is_err());
    assert!(!real.join("must-not-create").exists());
    assert!(TrustStore::open_existing(store.path()).is_ok());
}
#[test]
fn final_store_alias_is_rejected_even_with_a_trailing_current_directory_component() {
    let root = fixture();
    let store = TrustStore::create_new(root.path().join("account")).unwrap();
    let alias = root.path().join("final-alias");
    symlink(store.path(), &alias).unwrap();
    assert!(TrustStore::open_existing(&alias).is_err());
    assert!(TrustStore::open_existing(alias.join(".")).is_err());
}
#[test]
fn system_default_temporary_path_can_reopen_its_new_store_directly() {
    // Standard system temporary roots may contain protected OS-owned aliases.
    let directory = tempfile::tempdir().unwrap();
    private(directory.path());
    let path = directory.path().join("account");
    let created = TrustStore::create_new(&path).unwrap();
    assert_eq!(
        TrustStore::open_existing(&path).unwrap().path(),
        created.path()
    );
}
#[test]
fn alias_cycles_are_rejected_without_unbounded_resolution() {
    let root = fixture();
    let a = root.path().join("a");
    let b = root.path().join("b");
    symlink("b", &a).unwrap();
    symlink("a", &b).unwrap();
    assert!(TrustStore::open_existing(a.join("account")).is_err());
    assert!(TrustStore::create_new(b.join("new-account")).is_err());
}
