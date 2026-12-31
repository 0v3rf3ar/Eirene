#![cfg(all(windows, test))]
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::ffi::OsStrExt,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::Threading::*,
};

fn wide(value: impl AsRef<str>) -> Vec<u16> {
    value.as_ref().encode_utf16().chain([0]).collect()
}

#[track_caller]
fn check(success: i32) -> io::Result<()> {
    if success == 0 {
        let err = io::Error::last_os_error();
        return Err(io::Error::other(format!(
            "{}: {err}",
            std::panic::Location::caller()
        )));
    }
    Ok(())
}

struct Scope(PSID);

impl Drop for Scope {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0.cast());
        }
    }
}

fn grant_empty(path: &std::path::Path) -> io::Result<Scope> {
    assert!(fs::read_dir(path)?.next().is_none());
    let bytes = uuid::Uuid::new_v4().as_u128();
    let sid = format!(
        "S-1-5-21-{}-{}-{}-{}",
        bytes as u32,
        (bytes >> 32) as u32,
        (bytes >> 64) as u32,
        (bytes >> 96) as u32
    );
    let mut ptr = null_mut();
    // SAFETY: the returned SID is owned by Scope until token creation.
    unsafe {
        check(ConvertStringSidToSidW(wide(&sid).as_ptr(), &mut ptr))?;
    }
    let scope = Scope(ptr);
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut descriptor = null_mut();
    let mut old_acl = null_mut();
    let mut acl = null_mut();
    let mut entry = EXPLICIT_ACCESS_W::default();
    entry.grfAccessPermissions =
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE;
    entry.grfAccessMode = GRANT_ACCESS;
    entry.grfInheritance = SUB_CONTAINERS_AND_OBJECTS_INHERIT;
    entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
    entry.Trustee.ptstrName = ptr.cast();
    // Work directly with the SID. The ephemeral identity deliberately
    // cannot be looked up as a user account by icacls.
    unsafe {
        let status = GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut old_acl,
            null_mut(),
            &mut descriptor,
        );
        assert_eq!(status, ERROR_SUCCESS, "read fixture DACL");
        let status = SetEntriesInAclW(1, &entry, old_acl, &mut acl);
        LocalFree(descriptor);
        assert_eq!(status, ERROR_SUCCESS, "build fixture DACL");
        assert!(!acl.is_null());
        let status = SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            acl,
            null(),
        );
        LocalFree(acl.cast());
        assert_eq!(status, ERROR_SUCCESS, "grant fixture access");
    }
    Ok(scope)
}
use windows_sys::Win32::System::{Pipes::*, Registry::*};

struct RegistryFixture(Vec<u16>);

impl RegistryFixture {
    fn create() -> io::Result<Self> {
        let name = wide(format!(r"Software\EireneTest-{}", uuid::Uuid::new_v4()));
        let mut key = null_mut();
        let mut disposition = 0;
        // SAFETY: fresh volatile key, valid terminated name and output buffers.
        unsafe {
            let status = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                name.as_ptr(),
                0,
                null(),
                REG_OPTION_VOLATILE,
                KEY_READ | KEY_WRITE,
                null(),
                &mut key,
                &mut disposition,
            );
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            RegCloseKey(key);
        }
        if disposition != REG_CREATED_NEW_KEY {
            return Err(io::Error::other("Registry fixture already exists"));
        }
        Ok(Self(name))
    }

    fn open(&self, access: u32) -> u32 {
        let mut key = null_mut();
        // SAFETY: name is valid for this call. Close any unexpectedly opened handle.
        unsafe {
            let status = RegOpenKeyExW(HKEY_CURRENT_USER, self.0.as_ptr(), 0, access, &mut key);
            if status == ERROR_SUCCESS {
                RegCloseKey(key);
            }
            status
        }
    }
}

impl Drop for RegistryFixture {
    fn drop(&mut self) {
        unsafe {
            RegDeleteKeyW(HKEY_CURRENT_USER, self.0.as_ptr());
        }
    }
}

// Restrict reads and writes. WRITE_RESTRICTED would leave secrets readable.
// The per-run SID is never a member of the unrestricted user token.
fn token(profile: &Scope) -> io::Result<OwnedHandle> {
    let mut source = null_mut();
    let mut result = null_mut();
    let scope = SID_AND_ATTRIBUTES {
        Sid: profile.0,
        Attributes: 0,
    };
    // SAFETY: both output handles are initialized only on success. The
    // profile owns the SID until CreateRestrictedToken has copied it.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut source,
        ))?;
        let source = OwnedHandle::from_raw_handle(source);
        check(CreateRestrictedToken(
            source.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            0,
            null(),
            0,
            null(),
            1,
            &scope,
            &mut result,
        ))?;
        let result = OwnedHandle::from_raw_handle(result);
        assert_ne!(
            IsTokenRestricted(result.as_raw_handle()),
            0,
            "missing restricting SIDs"
        );
        Ok(result)
    }
}

#[test]
fn restricted_workspace_access() -> io::Result<()> {
    let parent = tempfile::tempdir()?;
    let work = parent.path().join("real workspace λ");
    let private = parent.path().join("credentials");
    fs::create_dir(&work)?;
    fs::write(&private, b"canary")?;

    // Only change the ACL on the empty fixture, never an existing tree.
    let profile = grant_empty(&work)?;
    let restricted = token(&profile)?;
    let registry = RegistryFixture::create()?;
    assert_eq!(
        registry.open(KEY_QUERY_VALUE | KEY_SET_VALUE),
        ERROR_SUCCESS
    );
    let pipe = format!(r"\\.\pipe\EireneTest-{}", uuid::Uuid::new_v4());
    // SAFETY: private, single-instance local pipe, owned until the probe ends.
    let _server = unsafe {
        let h = CreateNamedPipeW(
            wide(&pipe).as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            null(),
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(h)
    };
    let deep = work
        .join("nested-directory-".repeat(10))
        .join("x".repeat(120));
    fs::create_dir_all(&deep)?;
    let long_file = deep.canonicalize()?.join("output λ");
    let allowed = work.join("allowed");
    let outside = parent.path().join("outside");
    // SAFETY: impersonation is confined to a dedicated synchronous thread.
    // Never continue executing under an indeterminate identity.
    let outcome = std::thread::spawn(move || -> io::Result<()> {
        unsafe { check(ImpersonateLoggedOnUser(restricted.as_raw_handle()))? };
        let written = fs::write(allowed, b"ok");
        let long = fs::write(long_file, b"ok");
        let read = File::open(private);
        let pipe_access = OpenOptions::new().write(true).open(pipe);
        let registry_access = [registry.open(KEY_QUERY_VALUE), registry.open(KEY_SET_VALUE)];
        let escaped = File::create(outside);
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
        written.expect("restricted workspace write");
        long.expect("long path workspace write");
        assert_eq!(registry_access, [ERROR_ACCESS_DENIED; 2]);
        for result in [read, escaped, pipe_access] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        Ok(())
    })
    .join()
    .unwrap();
    outcome?;
    assert_eq!(fs::read(work.join("allowed"))?, b"ok");
    assert!(!parent.path().join("outside").exists());
    Ok(())
}
