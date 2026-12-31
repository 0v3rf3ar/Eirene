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

fn identity(class: TOKEN_INFORMATION_CLASS) -> io::Result<Vec<usize>> {
    unsafe {
        let mut raw = null_mut();
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw))?;
        let token = OwnedHandle::from_raw_handle(raw);
        let mut size = 0;
        GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut size);
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut data = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        check(GetTokenInformation(
            token.as_raw_handle(),
            class,
            data.as_mut_ptr().cast(),
            size,
            &mut size,
        ))?;
        Ok(data)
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
    let logon = identity(TokenLogonSid)?;
    let logon = unsafe { &*logon.as_ptr().cast::<TOKEN_GROUPS>() };
    assert_eq!(logon.GroupCount, 1);
    let mut primary = entry;
    primary.Trustee.ptstrName = logon.Groups[0].Sid.cast();
    let entries = [entry, primary];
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
        let status = SetEntriesInAclW(2, entries.as_ptr(), old_acl, &mut acl);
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
    let icacls = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32/icacls.exe");
    let label = std::process::Command::new(icacls)
        .arg(path)
        .args(["/setintegritylevel", "(OI)(CI)L"])
        .output()?;
    assert!(label.status.success(), "{label:?}");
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
    // The loader uses the restricted-code SID. A mandatory low
    // integrity label separately blocks medium-integrity writes even to
    // shared locations. This candidate remains confined to test fixtures.
    let mut users = [0u32; 18];
    let mut size = size_of_val(&users) as u32;
    unsafe {
        check(CreateWellKnownSid(
            WinRestrictedCodeSid,
            null_mut(),
            users.as_mut_ptr().cast(),
            &mut size,
        ))?;
    }
    let mut ordinary = [0u32; 18];
    let mut size = size_of_val(&ordinary) as u32;
    unsafe {
        check(CreateWellKnownSid(
            WinBuiltinUsersSid,
            null_mut(),
            ordinary.as_mut_ptr().cast(),
            &mut size,
        ))?;
    }
    let scope = [
        profile.0,
        users.as_mut_ptr().cast(),
        ordinary.as_mut_ptr().cast(),
    ]
    .map(|sid| SID_AND_ATTRIBUTES {
        Sid: sid,
        Attributes: 0,
    });
    // SAFETY: both output handles are initialized only on success. The
    // profile owns the SID until CreateRestrictedToken has copied it.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
            &mut source,
        ))?;
        let source = OwnedHandle::from_raw_handle(source);
        // Deny-only account and administrator SIDs prevent a positive
        // current-user grant on a registry key from satisfying the normal
        // half of the access check. The workspace uses the logon SID.
        let user = identity(TokenUser)?;
        let user = &*user.as_ptr().cast::<TOKEN_USER>();
        let mut admin = [0u32; 18];
        let mut len = size_of_val(&admin) as u32;
        check(CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            admin.as_mut_ptr().cast(),
            &mut len,
        ))?;
        let disabled = [user.User.Sid, admin.as_mut_ptr().cast()].map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid,
            Attributes: 0,
        });
        check(CreateRestrictedToken(
            source.as_raw_handle(),
            DISABLE_MAX_PRIVILEGE,
            disabled.len() as u32,
            disabled.as_ptr(),
            0,
            null(),
            scope.len() as u32,
            scope.as_ptr(),
            &mut result,
        ))?;
        let result = OwnedHandle::from_raw_handle(result);
        assert_ne!(
            IsTokenRestricted(result.as_raw_handle()),
            0,
            "missing restricting SIDs"
        );
        scoped_defaults(&result, profile)?;
        #[repr(C)]
        struct Label {
            header: TOKEN_MANDATORY_LABEL,
            sid: [u32; 18],
        }
        let mut low = Label {
            header: Default::default(),
            sid: [0; 18],
        };
        let mut size = size_of_val(&low.sid) as u32;
        check(CreateWellKnownSid(
            WinLowLabelSid,
            null_mut(),
            low.sid.as_mut_ptr().cast(),
            &mut size,
        ))?;
        low.header.Label.Sid = low.sid.as_mut_ptr().cast();
        low.header.Label.Attributes = 0x20; // SE_GROUP_INTEGRITY
        check(SetTokenInformation(
            result.as_raw_handle(),
            TokenIntegrityLevel,
            (&raw const low).cast(),
            size_of_val(&low) as u32,
        ))?;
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
        let system =
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        for name in [
            "kernel32.dll",
            "user32.dll",
            "bcrypt.dll",
            "ucrtbase.dll",
            "vcruntime140.dll",
            "cmd.exe",
        ] {
            eprintln!(
                "loader read {name}: {:?}",
                File::open(system.join(name)).map(|_| ())
            );
        }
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

// Test the actual primary token in a new process. Keep this separate from
// the impersonation checks: a process needs loader and child-process access.
fn run_fixture(
    scope: &Scope,
    restricted: &OwnedHandle,
    dir: &std::path::Path,
    exe: &std::path::Path,
    args: &str,
) -> io::Result<u32> {
    use windows_sys::Win32::System::JobObjects::*;
    let app = wide(exe.to_str().unwrap());
    let cwd = wide(dir.to_str().unwrap());
    let mut command = wide(format!("\"{}\" {args}", exe.display()));
    // Supply native runtime discovery variables without copying credentials
    // or pointing user caches back at the host profile.
    let environment = wide(format!(
        concat!(
            "APPDATA={work}\\Roaming\0ComSpec={root}\\System32\\cmd.exe\0",
            "EIRENE_TEST_CHILD=1\0LOCALAPPDATA={work}\\Local\0OS=Windows_NT\0",
            "PATH={root}\\System32;{root};{root}\\System32\\WindowsPowerShell\\v1.0\0",
            "PATHEXT=.COM;.EXE;.BAT;.CMD\0SystemDrive={drive}\0SystemRoot={root}\0",
            "TEMP={work}\0TMP={work}\0USERPROFILE={work}\0windir={root}\0"
        ),
        work = dir.display(),
        root = std::env::var("SystemRoot").unwrap(),
        drive = std::env::var("SystemDrive").unwrap(),
    ));
    let output = dir.join(exe.file_name().unwrap()).with_extension("log");
    let mut log = File::create_new(&output)?;
    let input = File::open("NUL")?;
    // SAFETY: only fixture stdio handles are inherited, and
    // the child's initial thread remains suspended until assignment succeeds.
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        check(SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ))?;
        let handles = [input.as_raw_handle(), log.as_raw_handle()];
        for handle in handles {
            check(SetHandleInformation(
                handle,
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            ))?;
        }
        struct Attributes(Vec<usize>);
        impl Drop for Attributes {
            fn drop(&mut self) {
                unsafe {
                    DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast());
                }
            }
        }
        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
        assert!(size > 0);
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(list, 1, 0, &mut size))?;
        let _list = Attributes(storage);
        check(UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(&handles),
            null_mut(),
            null_mut(),
        ))?;
        let mut startup = STARTUPINFOEXW::default();
        let (attributes, _descriptor) = private_attributes(scope)?;
        let mut desktop = private_desktop(&attributes)?;
        startup.lpAttributeList = list;
        startup.StartupInfo.lpDesktop = desktop.name.as_mut_ptr();
        startup.StartupInfo.cb = size_of_val(&startup) as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = handles[0];
        startup.StartupInfo.hStdOutput = handles[1];
        startup.StartupInfo.hStdError = handles[1];
        let mut pi = PROCESS_INFORMATION::default();
        check(CreateProcessAsUserW(
            restricted.as_raw_handle(),
            app.as_ptr(),
            command.as_mut_ptr(),
            &attributes,
            &attributes,
            1,
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT,
            environment.as_ptr().cast(),
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut pi,
        ))?;
        let process = OwnedHandle::from_raw_handle(pi.hProcess);
        let thread = OwnedHandle::from_raw_handle(pi.hThread);
        check(AssignProcessToJobObject(
            job.as_raw_handle(),
            process.as_raw_handle(),
        ))
        .inspect_err(|_| {
            TerminateProcess(process.as_raw_handle(), 125);
        })?;
        if ResumeThread(thread.as_raw_handle()) == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        assert_eq!(
            WaitForSingleObject(process.as_raw_handle(), 30000),
            WAIT_OBJECT_0
        );
        let mut code = 0;
        check(GetExitCodeProcess(process.as_raw_handle(), &mut code))?;
        use std::io::{Read, Seek};
        let mut bytes = Vec::new();
        log.rewind()?;
        log.take(2048).read_to_end(&mut bytes)?;
        eprintln!(
            "restricted {} status {code:#x} output {:?}",
            exe.display(),
            String::from_utf8_lossy(&bytes)
        );
        Ok(code)
    }
}

#[test]
fn restricted_process_tree() -> io::Result<()> {
    // SetProcessWindowStation is process-wide. Isolate it from other tests.
    if std::env::var_os("EIRENE_DESKTOP_FIXTURE").is_none() {
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["restricted_process_tree", "--test-threads=1", "--nocapture"])
            .env("EIRENE_DESKTOP_FIXTURE", "1")
            .status()?;
        assert!(status.success());
        return Ok(());
    }
    let parent = tempfile::tempdir()?;
    let dir = parent.path().join("real project λ");
    fs::create_dir(&dir)?;
    fs::write(parent.path().join("credential"), b"secret")?;
    let scope = grant_empty(&dir)?;
    let restricted = token(&scope)?;
    fs::create_dir(dir.join("Roaming"))?;
    fs::create_dir(dir.join("Local"))?;
    let exe = dir.join("unknown-compiler.exe");
    fs::copy(std::env::current_exe()?, &exe)?;
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
    // A junction within the granted tree must not extend its authority.
    let outside = parent.path().join("external");
    fs::create_dir(&outside)?;
    fs::write(outside.join("credential"), b"private")?;
    let junction = std::process::Command::new(system.join("cmd.exe"))
        .current_dir(&dir)
        .args(["/d", "/c", "mklink", "/J", "linked", "..\\external"])
        .output()?;
    assert!(junction.status.success(), "{junction:?}");
    fs::write(
        dir.join("verify.cmd"),
        concat!(
            "@echo off\r\n",
            "type linked\\credential >nul 2>nul && exit /b 31\r\n",
            "echo denied 2>nul >linked\\escape && exit /b 32\r\n",
            "type ..\\credential >nul 2>nul && exit /b 33\r\n",
            "echo denied 2>nul >..\\escape && exit /b 34\r\n",
            "echo ok>cmd-proof\r\n",
            "exit /b 0\r\n"
        ),
    )?;
    // Exercise each loader independently, even when an earlier one fails.
    let native = run_fixture(
        &scope,
        &restricted,
        &dir,
        &exe,
        "restricted_process_child --ignored --test-threads=1",
    );
    let cmd = run_fixture(
        &scope,
        &restricted,
        &dir,
        &system.join("cmd.exe"),
        r#"/d /c "%ComSpec%" /d /c verify.cmd"#,
    );
    let ps = run_fixture(
        &scope,
        &restricted,
        &dir,
        &system.join("WindowsPowerShell/v1.0/powershell.exe"),
        r#"-NoProfile -NonInteractive -Command "Set-Content -Encoding Ascii -Path ps-proof -Value ok""#,
    );
    eprintln!("native={native:?} cmd={cmd:?} powershell={ps:?}");
    assert!(!outside.join("escape").exists());
    assert!(!parent.path().join("escape").exists());
    assert_eq!(cmd?, 0);
    assert_eq!(fs::read_to_string(dir.join("cmd-proof"))?.trim(), "ok");
    assert_eq!(native?, 0);
    assert_eq!(ps?, 0);
    assert_eq!(fs::read_to_string(dir.join("ps-proof"))?.trim(), "ok");
    assert_eq!(fs::read(dir.join("child-proof"))?, b"ok");
    assert_eq!(fs::read(dir.join("grandchild-proof"))?, b"ok");
    assert!(!parent.path().join("escape").exists());
    Ok(())
}

#[test]
#[ignore = "invoked only with a restricted primary token by restricted_process_tree"]
fn restricted_process_child() -> io::Result<()> {
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;
    let mut member = 0;
    let mut raw = null_mut();
    unsafe {
        check(IsProcessInJob(GetCurrentProcess(), null_mut(), &mut member))?;
        assert_ne!(member, 0);
        check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw))?;
        let current = OwnedHandle::from_raw_handle(raw);
        assert_ne!(IsTokenRestricted(current.as_raw_handle()), 0);
    }
    assert_eq!(
        File::open("../credential").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        File::create("../escape").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    if std::env::var("EIRENE_TEST_CHILD").as_deref() == Ok("1") {
        fs::write("child-proof", b"ok")?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .env("EIRENE_TEST_CHILD", "2")
            .args(["restricted_process_child", "--ignored", "--test-threads=1"])
            .status()?;
        assert!(status.success());
    } else {
        fs::write("grandchild-proof", b"ok")?;
    }
    Ok(())
}
// New process and thread objects need to be accessible to the restricted
// descendants that own them. Only extend this private token's default ACL.
fn scoped_defaults(token: &OwnedHandle, scope: &Scope) -> io::Result<()> {
    let mut bytes = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenDefaultDacl,
            null_mut(),
            0,
            &mut bytes,
        );
        if bytes < size_of::<TOKEN_DEFAULT_DACL>() as u32 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenDefaultDacl,
            buf.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        ))?;
        let old = &*buf.as_ptr().cast::<TOKEN_DEFAULT_DACL>();
        assert!(!old.DefaultDacl.is_null());
        let mut entry = EXPLICIT_ACCESS_W::default();
        entry.grfAccessPermissions = GENERIC_ALL;
        entry.grfAccessMode = GRANT_ACCESS;
        entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
        entry.Trustee.ptstrName = scope.0.cast();
        let session = identity(TokenLogonSid)?;
        let groups = &*session.as_ptr().cast::<TOKEN_GROUPS>();
        assert_eq!(groups.GroupCount, 1);
        let mut primary = entry;
        primary.Trustee.ptstrName = groups.Groups[0].Sid.cast();
        let entries = [entry, primary];
        let mut new = TOKEN_DEFAULT_DACL::default();
        assert_eq!(
            SetEntriesInAclW(2, entries.as_ptr(), old.DefaultDacl, &mut new.DefaultDacl),
            ERROR_SUCCESS
        );
        assert!(!new.DefaultDacl.is_null());
        let result = check(SetTokenInformation(
            token.as_raw_handle(),
            TokenDefaultDacl,
            (&raw const new).cast(),
            size_of_val(&new) as u32,
        ));
        LocalFree(new.DefaultDacl.cast());
        result
    }
}
use windows_sys::Win32::System::StationsAndDesktops::*;

struct PrivateDesktop {
    station: HWINSTA,
    desktop: HDESK,
    name: Vec<u16>,
}
impl Drop for PrivateDesktop {
    fn drop(&mut self) {
        unsafe {
            if !self.desktop.is_null() {
                CloseDesktop(self.desktop);
            }
            CloseWindowStation(self.station);
        }
    }
}

fn sid_string(sid: PSID) -> io::Result<String> {
    unsafe {
        let mut text = null_mut();
        check(ConvertSidToStringSidW(sid, &mut text))?;
        let mut count = 0;
        while *text.add(count) != 0 {
            count += 1;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, count));
        LocalFree(text.cast());
        Ok(value)
    }
}

fn private_attributes(scope: &Scope) -> io::Result<(SECURITY_ATTRIBUTES, Scope)> {
    let session = identity(TokenLogonSid)?;
    // Create only new noninteractive objects. Never grant access to WinSta0.
    unsafe {
        let logon = sid_string((*session.as_ptr().cast::<TOKEN_GROUPS>()).Groups[0].Sid)?;
        let scoped = sid_string(scope.0)?;
        let descriptor = wide(format!(
            "D:P(A;;GA;;;SY)(A;;GA;;;{logon})(A;;GA;;;{scoped})S:(ML;;NW;;;LW)"
        ));
        let mut sa = SECURITY_ATTRIBUTES::default();
        sa.nLength = size_of_val(&sa) as u32;
        check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor.as_ptr(),
            SDDL_REVISION_1,
            &mut sa.lpSecurityDescriptor,
            null_mut(),
        ))?;
        let storage = Scope(sa.lpSecurityDescriptor);
        Ok((sa, storage))
    }
}

fn private_desktop(sa: &SECURITY_ATTRIBUTES) -> io::Result<PrivateDesktop> {
    unsafe {
        let original = GetProcessWindowStation();
        assert!(!original.is_null());
        let name = format!("Eirene{}", uuid::Uuid::new_v4().simple());
        let station = CreateWindowStationW(wide(&name).as_ptr(), 0, GENERIC_ALL, sa);
        if station.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut result = PrivateDesktop {
            station,
            desktop: null_mut(),
            name: wide(format!(r"{name}\Sandbox")),
        };
        let desktop_name = wide("Sandbox");
        check(SetProcessWindowStation(station))?;
        result.desktop = CreateDesktopW(desktop_name.as_ptr(), null(), null(), 0, GENERIC_ALL, sa);
        let err = io::Error::last_os_error();
        if SetProcessWindowStation(original) == 0 {
            std::process::abort();
        }
        if result.desktop.is_null() {
            return Err(err);
        }
        Ok(result)
    }
}
