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
    let parent = fs::canonicalize(if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    })?;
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
    let path = absolute.as_path();
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(Error::Protection(
            "store directory must be a real directory",
        ));
    }
    platform::validate(path, true)?;
    platform::validate_ancestors(path)?;
    Ok(fs::canonicalize(path)?)
}
pub fn create_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    platform::configure(&mut options);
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
    platform::configure(&mut options);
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
    pub fn initialize_directory(_: &Path) -> Result<()> {
        Ok(())
    }
    pub fn initialize_file(file: &File) -> Result<()> {
        let desired: LocalBox<SecurityDescriptor> = descriptor(false)?
            .parse()
            .map_err(|_| Error::Protection("invalid security descriptor"))?;
        let mut file = file.try_clone()?;
        wp::SetSecurityInfo(
            &mut file,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl | SecurityInformation::ProtectedDacl,
            None,
            None,
            desired.dacl(),
            None,
        )
        .map_err(|_| Error::Protection("cannot protect account-local database"))?;
        Ok(())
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
        if actual != expected {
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
