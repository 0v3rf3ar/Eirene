use super::*;

// Restrict reads and writes. WRITE_RESTRICTED would leave secrets readable.
// The per-run SID is never a member of the unrestricted user token.
fn token(profile: &Profile) -> io::Result<OwnedHandle> {
    let mut source = null_mut();
    let mut result = null_mut();
    let scope = SID_AND_ATTRIBUTES {
        Sid: profile.sid,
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
        check(IsTokenRestricted(result.as_raw_handle()))?;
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
    let profile = Profile::new()?;
    // Only change the ACL on the empty fixture, never an existing tree.
    profile.grant(&work, true)?;
    let restricted = token(&profile)?;
    let allowed = work.join("allowed");
    let outside = parent.path().join("outside");
    // SAFETY: impersonation is confined to a dedicated synchronous thread.
    // Never continue executing under an indeterminate identity.
    let outcome = std::thread::spawn(move || -> io::Result<()> {
        unsafe { check(ImpersonateLoggedOnUser(restricted.as_raw_handle()))? };
        let written = fs::write(allowed, b"ok");
        let read = File::open(private);
        let escaped = File::create(outside);
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
        written?;
        for result in [read, escaped] {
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
