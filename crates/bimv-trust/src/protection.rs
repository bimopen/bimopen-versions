// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::{Error, Result};
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

pub fn create_directory(path: &Path) -> Result<PathBuf> {
    if path.exists() || fs::symlink_metadata(path).is_ok() {
        return Err(Error::Protection("creation requires an absent directory"));
    }
    let parent = path
        .parent()
        .ok_or(Error::Protection("missing parent directory"))?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let parent = if parent.is_absolute() {
        parent.to_path_buf()
    } else {
        std::env::current_dir()?.join(parent)
    };
    let parent = parent.as_path();
    // Validate the original selection before resolving aliases. Otherwise an
    // unsafe intermediate ancestor could redirect to an older protected store.
    #[cfg(unix)]
    let parent = platform::resolve_directory(parent, true)?;
    #[cfg(not(unix))]
    let parent = {
        platform::validate_ancestors(&parent.join(".bimv-parent-check"))?;
        fs::canonicalize(parent)?
    };
    let name = path
        .file_name()
        .ok_or(Error::Protection("invalid directory name"))?;
    let path = parent.join(name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&path)?;
    }
    #[cfg(windows)]
    platform::create_directory(&path)?;
    #[cfg(not(any(unix, windows)))]
    fs::create_dir(&path)?;
    platform::initialize_directory(&path)?;
    platform::validate_ancestors(&path)?;
    validate_directory(&path)
}
pub fn validate_directory(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    // Components preserve ParentDir but remove redundant separators/CurDir,
    // so a final alias cannot bypass the final-link rule with a trailing dot.
    let normalized: PathBuf = absolute.components().collect();
    let path = normalized.as_path();
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(Error::Protection(
            "store directory must be a real directory",
        ));
    }
    platform::validate(path, true)?;
    #[cfg(unix)]
    let canonical = platform::resolve_directory(path, false)?;
    #[cfg(not(unix))]
    let canonical = {
        platform::validate_ancestors(path)?;
        fs::canonicalize(path)?
    };
    platform::validate(&canonical, true)?;
    platform::validate_ancestors(&canonical)?;
    Ok(canonical)
}
pub fn create_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    platform::configure_new_file(&mut options);
    let file = options.open(path)?;
    platform::initialize_file(&file)?;
    platform::validate_file(&file)?;
    Ok(file)
}
pub fn open_file(path: &Path) -> Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(Error::Protection("store database must be a regular file"));
    }
    platform::validate(path, false)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    platform::configure(&mut options);
    let file = options.open(path)?;
    platform::validate_file(&file)?;
    Ok(file)
}
pub fn sync_directory(path: &Path) -> Result<()> {
    platform::sync_directory(path)
}
pub fn validate_temporary(path: &Path) -> Result<()> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    platform::configure_new_file(&mut options);
    let file = options.open(path)?;
    platform::initialize_file(&file)?;
    platform::validate_file(&file)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    pub fn configure(options: &mut OpenOptions) {
        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    pub fn configure_new_file(options: &mut OpenOptions) {
        configure(options);
    }
    pub fn initialize_directory(_: &Path) -> Result<()> {
        Ok(())
    }
    pub fn initialize_file(_: &File) -> Result<()> {
        Ok(())
    }
    fn check(metadata: &fs::Metadata, directory: bool) -> Result<()> {
        if metadata.uid() != rustix::process::getuid().as_raw()
            || metadata.mode() & 0o777 != if directory { 0o700 } else { 0o600 }
            || (!directory && metadata.nlink() != 1)
        {
            return Err(Error::Protection(
                "wrong owner, permissions, or hard-link count",
            ));
        }
        Ok(())
    }
    pub fn validate(path: &Path, directory: bool) -> Result<()> {
        check(&fs::symlink_metadata(path)?, directory)
    }
    /// Resolve protected ancestor aliases in actual filesystem order. Expanding
    /// targets before processing the remaining queue preserves symlink/.. semantics.
    pub fn resolve_directory(path: &Path, allow_final_alias: bool) -> Result<PathBuf> {
        use std::{collections::VecDeque, ffi::OsString, path::Component};
        #[derive(Clone)]
        enum Part {
            Root,
            Parent,
            Name(OsString),
        }
        fn parts(path: &Path) -> Result<VecDeque<Part>> {
            let mut output = VecDeque::new();
            for part in path.components() {
                output.push_back(match part {
                    Component::RootDir => Part::Root,
                    Component::CurDir => continue,
                    Component::ParentDir => Part::Parent,
                    Component::Normal(name) => Part::Name(name.to_owned()),
                    Component::Prefix(_) => {
                        return Err(Error::Protection("unsupported path prefix"));
                    }
                });
                if output.len() > 256 {
                    return Err(Error::Protection("path component limit exceeded"));
                }
            }
            Ok(output)
        }
        fn ancestor(metadata: &fs::Metadata) -> Result<()> {
            if !metadata.is_dir() {
                return Err(Error::Protection("non-directory ancestor"));
            }
            let uid = metadata.uid();
            let mode = metadata.mode();
            let trusted = uid == 0 || uid == rustix::process::getuid().as_raw();
            let root_sticky = uid == 0 && mode & 0o1000 != 0;
            if !trusted || mode & 0o022 != 0 && !root_sticky {
                return Err(Error::Protection(
                    "ancestor permits another account to replace trust state",
                ));
            }
            Ok(())
        }
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };
        let mut queue = parts(&absolute)?;
        let mut resolved = PathBuf::from("/");
        ancestor(&fs::symlink_metadata(&resolved)?)?;
        let mut links = 0usize;
        let mut expanded = queue.len();
        while let Some(part) = queue.pop_front() {
            match part {
                Part::Root => {
                    resolved = PathBuf::from("/");
                    ancestor(&fs::symlink_metadata(&resolved)?)?;
                }
                Part::Parent => {
                    resolved.pop();
                    if resolved.as_os_str().is_empty() {
                        resolved.push("/");
                    }
                    ancestor(&fs::symlink_metadata(&resolved)?)?;
                }
                Part::Name(name) => {
                    let next = resolved.join(name);
                    let metadata = fs::symlink_metadata(&next)?;
                    if metadata.file_type().is_symlink() {
                        if queue.is_empty() && !allow_final_alias {
                            return Err(Error::Protection(
                                "store directory must be a real directory",
                            ));
                        }
                        if metadata.uid() != 0
                            && metadata.uid() != rustix::process::getuid().as_raw()
                        {
                            return Err(Error::Protection(
                                "symbolic ancestor has an untrusted owner",
                            ));
                        }
                        links += 1;
                        if links > 40 {
                            return Err(Error::Protection("symbolic ancestor limit exceeded"));
                        }
                        let target = fs::read_link(&next)?;
                        let target_parts = parts(&target)?;
                        expanded = expanded
                            .checked_add(target_parts.len())
                            .ok_or(Error::Protection("path component limit exceeded"))?;
                        if expanded > 256 {
                            return Err(Error::Protection("path component limit exceeded"));
                        }
                        for part in target_parts.into_iter().rev() {
                            queue.push_front(part);
                        }
                    } else {
                        ancestor(&metadata)?;
                        resolved = next;
                    }
                }
            }
        }
        Ok(resolved)
    }
    pub fn validate_ancestors(path: &Path) -> Result<()> {
        for ancestor in path
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
        {
            let metadata = fs::symlink_metadata(ancestor)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::Protection("non-directory or symbolic ancestor"));
            }
            let uid = metadata.uid();
            let mode = metadata.mode();
            let trusted_owner = uid == 0 || uid == rustix::process::getuid().as_raw();
            let root_sticky = uid == 0 && mode & 0o1000 != 0;
            if !trusted_owner || (mode & 0o022 != 0 && !root_sticky) {
                return Err(Error::Protection(
                    "ancestor permits another account to replace trust state",
                ));
            }
        }
        Ok(())
    }
    pub fn validate_file(file: &File) -> Result<()> {
        check(&file.metadata()?, false)
    }
    pub fn sync_directory(path: &Path) -> Result<()> {
        File::open(path)?.sync_all()?;
        Ok(())
    }
}
#[cfg(windows)]
mod platform {
    use super::*;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_permissions::constants::{SeObjectType, SecurityInformation};
    use windows_permissions::wrappers as wp;
    use windows_permissions::{LocalBox, SecurityDescriptor};
    use winsafe::{self as w, co};
    fn sid() -> Result<String> {
        let token = w::HPROCESS::GetCurrentProcess()
            .OpenProcessToken(co::TOKEN::QUERY)
            .map_err(|_| Error::Protection("cannot inspect account token"))?;
        let info = token
            .GetTokenInformation(co::TOKEN_INFORMATION_CLASS::User)
            .map_err(|_| Error::Protection("cannot inspect token user"))?;
        let w::TokenInfo::User(user) = info else {
            return Err(Error::Protection("missing token user"));
        };
        Ok(user
            .User
            .Sid()
            .ok_or(Error::Protection("missing account SID"))?
            .to_string())
    }
    fn descriptor(directory: bool) -> Result<String> {
        let sid = sid()?;
        let flags = if directory { "OICI" } else { "" };
        Ok(format!("O:{sid}D:P(A;{flags};FA;;;{sid})"))
    }
    pub fn create_directory(path: &Path) -> Result<()> {
        let desired: LocalBox<SecurityDescriptor> = descriptor(true)?
            .parse()
            .map_err(|_| Error::Protection("invalid security descriptor"))?;
        let mut sd = w::InitializeSecurityDescriptor()
            .map_err(|_| Error::Protection("cannot initialize directory security"))?;
        // These pointers borrow live, validated Win32 SID/ACL allocations for
        // the synchronous CreateDirectory call. No pointer is dereferenced here.
        sd.Owner = desired
            .owner()
            .ok_or(Error::Protection("missing descriptor owner"))? as *const _
            as *mut _;
        sd.Dacl = desired
            .dacl()
            .ok_or(Error::Protection("missing descriptor ACL"))? as *const _
            as *mut _;
        sd.Control = co::SE::DACL_PRESENT | co::SE::DACL_PROTECTED;
        let mut attributes = w::SECURITY_ATTRIBUTES::default();
        attributes.set_lpSecurityDescriptor(Some(&mut sd));
        w::CreateDirectory(
            path.to_str()
                .ok_or(Error::Protection("invalid Windows path"))?,
            Some(&attributes),
        )
        .map_err(|_| Error::Protection("cannot create protected directory"))?;
        Ok(())
    }
    pub fn configure(options: &mut OpenOptions) {
        options.custom_flags(0x0020_0000).access_mode(0xc006_0000);
    }
    pub fn configure_new_file(options: &mut OpenOptions) {
        // New database and witness files may default to a group token owner.
        // Explicit self-ownership needs WRITE_OWNER in addition to WRITE_DAC.
        options.custom_flags(0x0020_0000).access_mode(0xc00e_0000);
    }
    pub fn initialize_directory(_: &Path) -> Result<()> {
        Ok(())
    }
    // Only newly created database files and witness temporaries reach this
    // initializer. Existing files are validated without owner or ACL repair.
    pub fn initialize_file(file: &File) -> Result<()> {
        let desired: LocalBox<SecurityDescriptor> = descriptor(false)?
            .parse()
            .map_err(|_| Error::Protection("invalid security descriptor"))?;
        let mut file = file.try_clone()?;
        wp::SetSecurityInfo(
            &mut file,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner
                | SecurityInformation::Dacl
                | SecurityInformation::ProtectedDacl,
            desired.owner(),
            None,
            desired.dacl(),
            None,
        )
        .map_err(|_| Error::Protection("cannot protect account-local database"))?;
        Ok(())
    }
    // AI records use of Windows' automatic-inheritance model. Protection is
    // still mandatory and every owner/ACE byte must match the explicit policy.
    // Never strip inheritance flags from an ACE or accept an unprotected ACL.
    pub(super) fn descriptor_matches(actual: &std::ffi::OsStr, expected: &std::ffi::OsStr) -> bool {
        fn parts(value: &std::ffi::OsStr) -> Option<(&str, &str)> {
            let (owner, dacl) = value.to_str()?.split_once("D:")?;
            let (control, entries) = dacl.split_once('(')?;
            if control != "P" && control != "PAI" {
                return None;
            }
            Some((owner, entries))
        }
        matches!((parts(actual), parts(expected)), (Some(actual), Some(expected)) if actual == expected)
    }
    fn check(actual: &SecurityDescriptor, directory: bool) -> Result<()> {
        let info = SecurityInformation::Owner | SecurityInformation::Dacl;

        let expected: LocalBox<SecurityDescriptor> = descriptor(directory)?
            .parse()
            .map_err(|_| Error::Protection("invalid security descriptor"))?;
        let actual =
            windows_permissions::wrappers::ConvertSecurityDescriptorToStringSecurityDescriptor(
                actual, info,
            )
            .map_err(|_| Error::Protection("cannot inspect account-local descriptor"))?;
        let expected =
            windows_permissions::wrappers::ConvertSecurityDescriptorToStringSecurityDescriptor(
                &expected, info,
            )
            .map_err(|_| Error::Protection("cannot inspect expected descriptor"))?;
        if !descriptor_matches(&actual, &expected) {
            return Err(Error::Protection(
                "account-local ACL differs from protected owner-only policy",
            ));
        }
        Ok(())
    }
    pub fn validate(path: &Path, directory: bool) -> Result<()> {
        if fs::symlink_metadata(path)?.file_attributes() & 0x400 != 0 {
            return Err(Error::Protection("reparse point is forbidden"));
        }
        let actual = wp::GetNamedSecurityInfo(
            path.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner | SecurityInformation::Dacl,
        )
        .map_err(|_| Error::Protection("cannot inspect account-local ACL"))?;
        check(&actual, directory)
    }
    pub fn validate_file(file: &File) -> Result<()> {
        if file.metadata()?.file_attributes() & 0x400 != 0 {
            return Err(Error::Protection("reparse point is forbidden"));
        }
        let actual = wp::GetSecurityInfo(
            file,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner | SecurityInformation::Dacl,
        )
        .map_err(|_| Error::Protection("cannot inspect database ACL"))?;
        check(&actual, false)
    }
    pub fn validate_ancestors(path: &Path) -> Result<()> {
        let account = sid()?;
        let trusted = |sid: &str| {
            sid == account
                || sid == "S-1-5-18"
                || sid == "S-1-5-32-544"
                || sid == "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
        };
        for ancestor in path.ancestors().skip(1) {
            let metadata = fs::symlink_metadata(ancestor)?;
            if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
                return Err(Error::Protection("reparse or non-directory ancestor"));
            }
            let sd = wp::GetNamedSecurityInfo(
                ancestor.as_os_str(),
                SeObjectType::SE_FILE_OBJECT,
                SecurityInformation::Owner | SecurityInformation::Dacl,
            )
            .map_err(|_| Error::Protection("cannot inspect ancestor security"))?;
            if !sd.owner().is_some_and(|owner| trusted(&owner.to_string())) {
                return Err(Error::Protection("untrusted ancestor owner"));
            }
            let acl = sd
                .dacl()
                .ok_or(Error::Protection("unrestricted ancestor ACL"))?;
            for index in 0..acl.len() {
                let ace = acl
                    .get_ace(index)
                    .ok_or(Error::Protection("invalid ancestor ACL"))?;
                // INHERIT_ONLY grants do not authorize this existing ancestor.
                if ace.flags().bits() & 0x08 != 0 {
                    continue;
                }
                match ace.ace_type() {
                    windows_permissions::constants::AceType::ACCESS_DENIED_ACE_TYPE => continue,
                    windows_permissions::constants::AceType::ACCESS_ALLOWED_ACE_TYPE => {}
                    _ => return Err(Error::Protection("unsupported ancestor access condition")),
                }
                // DELETE_CHILD, DELETE, WRITE_DAC, WRITE_OWNER, GENERIC_ALL.
                if ace.mask().bits() & 0x100d_0040 != 0
                    && !ace.sid().is_some_and(|sid| trusted(&sid.to_string()))
                {
                    return Err(Error::Protection(
                        "ancestor grants another account replacement rights",
                    ));
                }
            }
        }
        Ok(())
    }
    pub fn sync_directory(_: &Path) -> Result<()> {
        Ok(())
    }
}
#[cfg(not(any(unix, windows)))]
mod platform {
    use super::*;
    pub fn validate_ancestors(_: &Path) -> Result<()> {
        Err(Error::Protection(
            "native account filesystem policy unavailable",
        ))
    }
    pub fn configure(_: &mut OpenOptions) {}
    pub fn configure_new_file(_: &mut OpenOptions) {}
    pub fn initialize_directory(_: &Path) -> Result<()> {
        Err(Error::Protection(
            "native account filesystem policy unavailable",
        ))
    }
    pub fn initialize_file(_: &File) -> Result<()> {
        Err(Error::Protection(
            "native account filesystem policy unavailable",
        ))
    }
    pub fn validate(_: &Path, _: bool) -> Result<()> {
        Err(Error::Protection(
            "native account filesystem policy unavailable",
        ))
    }
    pub fn validate_file(_: &File) -> Result<()> {
        Err(Error::Protection(
            "native account filesystem policy unavailable",
        ))
    }
    pub fn sync_directory(_: &Path) -> Result<()> {
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use windows_permissions::{
        LocalBox, SecurityDescriptor,
        constants::{SeObjectType, SecurityInformation},
        wrappers,
    };
    fn token_owners() -> (String, String) {
        use winsafe::{self as w, co};
        let token = w::HPROCESS::GetCurrentProcess()
            .OpenProcessToken(co::TOKEN::QUERY)
            .unwrap();
        let w::TokenInfo::User(user) = token
            .GetTokenInformation(co::TOKEN_INFORMATION_CLASS::User)
            .unwrap()
        else {
            panic!("missing token user");
        };
        let w::TokenInfo::Owner(owner) = token
            .GetTokenInformation(co::TOKEN_INFORMATION_CLASS::Owner)
            .unwrap()
        else {
            panic!("missing default token owner");
        };
        (
            user.User.Sid().unwrap().to_string(),
            owner.Owner().unwrap().to_string(),
        )
    }
    fn file_owner(file: &std::fs::File) -> String {
        wrappers::GetSecurityInfo(
            file,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner,
        )
        .unwrap()
        .owner()
        .unwrap()
        .to_string()
    }
    fn describe_security(path: &std::path::Path) -> String {
        match wrappers::GetNamedSecurityInfo(
            path.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Owner | SecurityInformation::Dacl,
        ) {
            Ok(sd) => {
                let owner = sd.owner().map(ToString::to_string);
                let text = wrappers::ConvertSecurityDescriptorToStringSecurityDescriptor(
                    &sd,
                    SecurityInformation::Owner | SecurityInformation::Dacl,
                );
                let text = text.map(|value| value.to_string_lossy().into_owned());
                let control = text
                    .as_ref()
                    .ok()
                    .and_then(|value| value.split_once("D:"))
                    .map(|(_, dacl)| dacl.split('(').next().unwrap_or(""));
                format!("owner={owner:?}, dacl_control={control:?}, owner_and_dacl={text:?}")
            }
            Err(error) => format!("security query failed: {error}"),
        }
    }
    fn create_store_or_diagnose(path: &std::path::Path) -> crate::TrustStore {
        crate::TrustStore::create_new(path).unwrap_or_else(|error| {
            panic!(
                "store creation failed: {error}; directory: {}; database: {}; witness: {}",
                describe_security(path),
                describe_security(&path.join(crate::FILE_NAME)),
                describe_security(&path.join(crate::WITNESS_NAME))
            )
        })
    }
    #[test]
    fn protected_auto_inherited_metadata_preserves_only_exact_explicit_policy() {
        use std::ffi::OsStr;
        let owner = "S-1-5-21-1-2-3-1000";
        for flags in ["", "OICI"] {
            let expected = format!("O:{owner}D:P(A;{flags};FA;;;{owner})");
            let actual = format!("O:{owner}D:PAI(A;{flags};FA;;;{owner})");
            assert!(
                super::platform::descriptor_matches(OsStr::new(&actual), OsStr::new(&expected)),
                "actual={actual}; expected={expected}"
            );
            for rejected in [
                format!("O:{owner}D:AI(A;{flags};FA;;;{owner})"),
                format!("O:{owner}D:P(A;{flags}ID;FA;;;{owner})"),
                format!("O:{owner}D:PAI(A;{flags};FA;;;WD)"),
                format!("O:{owner}D:PAI(A;{flags};FR;;;{owner})"),
                format!("O:BAD:PAI(A;{flags};FA;;;{owner})"),
                format!("O:{owner}D:PARAI(A;{flags};FA;;;{owner})"),
                format!("O:{owner}D:PAI(A;{flags};FA;;;{owner})(A;;FA;;;WD)"),
            ] {
                assert!(
                    !super::platform::descriptor_matches(
                        OsStr::new(&rejected),
                        OsStr::new(&expected)
                    ),
                    "actual={rejected}; expected={expected}"
                );
            }
        }
    }
    #[test]
    fn new_database_and_replaced_witness_are_owned_by_token_user() {
        use bimv_core::identity::{
            crypto::{MemorySigner, Signer},
            trust::{TRUST_PROFILE, TrustEnrollment},
        };
        let (account, default_owner) = token_owners();
        // This records which real token path was exercised without printing
        // account identifiers or requiring administrator-only token mutation.
        eprintln!(
            "default_owner_matches_token_user={}",
            default_owner == account
        );
        let dir = tempfile::tempdir().unwrap();
        let store = create_store_or_diagnose(&dir.path().join("trust"));
        for name in [crate::FILE_NAME, crate::WITNESS_NAME] {
            assert_eq!(
                file_owner(&std::fs::File::open(store.path().join(name)).unwrap()),
                account,
                "{}",
                describe_security(&store.path().join(name))
            );
        }
        let key = MemorySigner::from_seed([113; 32]);
        let enrollment = TrustEnrollment {
            profile: TRUST_PROFILE,
            project: bimv_core::ProjectId::from_bytes([114; 16]),
            domain: bimv_core::DomainId::from_bytes([115; 16]),
            root: key.public_key(),
        };
        store
            .bootstrap(
                &enrollment,
                enrollment.fingerprint(),
                enrollment.digest().unwrap(),
            )
            .unwrap();
        assert_eq!(
            file_owner(&std::fs::File::open(store.path().join(crate::WITNESS_NAME)).unwrap()),
            account,
            "{}",
            describe_security(&store.path().join(crate::WITNESS_NAME))
        );
        assert!(store.guard().is_ok());
    }
    #[test]
    fn fresh_temporary_normalization_does_not_repair_an_existing_wrong_owner() {
        let (account, default_owner) = token_owners();
        let dir = tempfile::tempdir().unwrap();
        let store = create_store_or_diagnose(&dir.path().join("trust"));
        let temporary = tempfile::NamedTempFile::new_in(store.path()).unwrap();
        assert_eq!(file_owner(temporary.as_file()), default_owner);
        super::validate_temporary(temporary.path()).unwrap();
        assert_eq!(file_owner(temporary.as_file()), account);
        if default_owner != account {
            // An elevated/group-default token supplies a genuine wrong-owner
            // file without changing token defaults or assigning arbitrary SIDs.
            let existing = tempfile::NamedTempFile::new_in(store.path()).unwrap();
            let mut options = std::fs::OpenOptions::new();
            options.read(true).write(true);
            super::platform::configure(&mut options);
            let mut file = options.open(existing.path()).unwrap();
            let descriptor: LocalBox<SecurityDescriptor> =
                format!("O:{account}D:P(A;;FA;;;{account})")
                    .parse()
                    .unwrap();
            wrappers::SetSecurityInfo(
                &mut file,
                SeObjectType::SE_FILE_OBJECT,
                SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
                None,
                None,
                descriptor.dacl(),
                None,
            )
            .unwrap();
            assert_eq!(file_owner(&file), default_owner);
            assert!(super::open_file(existing.path()).is_err());
            assert_eq!(file_owner(&file), default_owner);
        }
    }
    #[test]
    fn broad_windows_dacl_is_rejected_before_opening_host_database() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::TrustStore::create_new(dir.path().join("trust")).unwrap();
        let path = store.path().join(crate::FILE_NAME);
        let original = wrappers::GetNamedSecurityInfo(
            path.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl,
        )
        .unwrap();
        let broad: LocalBox<SecurityDescriptor> = "D:P(A;;FA;;;WD)".parse().unwrap();
        wrappers::SetNamedSecurityInfo(
            path.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            broad.dacl(),
            None,
        )
        .unwrap();
        assert!(store.guard().is_err());
        wrappers::SetNamedSecurityInfo(
            path.as_os_str(),
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            original.dacl(),
            None,
        )
        .unwrap();
        assert!(store.guard().is_ok());
    }
}
