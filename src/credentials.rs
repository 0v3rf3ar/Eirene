use std::io;
#[cfg(unix)]
use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

#[cfg(unix)]
pub fn provider(account: &str) -> io::Result<Option<String>> {
    credential(account, "get", None)
}

#[cfg(windows)]
pub fn provider(account: &str) -> io::Result<Option<String>> {
    use windows_sys::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
    };
    for target in ["eirene".to_owned(), format!("{account}@eirene")] {
        let target: Vec<u16> = target.encode_utf16().chain([0]).collect();
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(1168) {
                continue;
            }
            return Err(error);
        }
        let result = (|| {
            // CredReadW returns one buffer containing the record, account and password.
            let record = unsafe { &*credential };
            if record.UserName.is_null() || record.CredentialBlobSize == 0 {
                return Ok(None);
            }
            let name: Vec<u16> = account.encode_utf16().chain([0]).collect();
            for (index, unit) in name.into_iter().enumerate() {
                if unsafe { *record.UserName.add(index) } != unit {
                    return Ok(None);
                }
            }
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    record.CredentialBlob,
                    record.CredentialBlobSize as usize,
                )
            };
            if bytes.len() % 2 != 0 {
                return Err(io::Error::other("invalid Windows credential encoding"));
            }
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let key = String::from_utf16(&units).map_err(io::Error::other)?;
            let key = key.trim_end_matches('\0');
            Ok((!key.is_empty()).then(|| key.to_owned()))
        })();
        unsafe { CredFree(credential.cast()) };
        if let Some(key) = result? {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

#[cfg(unix)]
fn run_with_input(mut command: Command, input: &[u8]) -> io::Result<Output> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child.stdin.take().expect("stdin is piped").write_all(input);
    let output = child.wait_with_output()?;
    written?;
    Ok(output)
}

// Match the service and account used by eirene's Python keyring.
#[cfg(unix)]
pub fn credential(account: &str, action: &str, key: Option<&str>) -> io::Result<Option<String>> {
    if cfg!(target_os = "macos") {
        #[cfg(target_os = "macos")]
        {
            return mac_keychain::credential(account, action, key);
        }
    }
    let mut command = Command::new("secret-tool");
    match action {
        "get" => {
            command.arg("lookup");
        }
        "set" => {
            command.args(["store", "--label=eirene credential"]);
        }
        "delete" => {
            command.arg("clear");
        }
        _ => return Err(io::Error::other("unknown keyring operation")),
    }
    command.args(["service", "eirene", "username", account]);
    let output = run_with_input(command, key.unwrap_or_default().as_bytes())?;
    if !output.status.success() {
        if action != "set" && output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(None);
        }
        return Err(io::Error::other("could not access the OS credential store"));
    }
    let key = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    let key = key.trim_end_matches(['\r', '\n']);
    Ok((!key.is_empty()).then(|| key.to_owned()))
}

#[cfg(target_os = "macos")]
mod mac_keychain {
    use std::{ffi::c_void, io, ptr};
    type Item = *mut c_void;
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecKeychainFindGenericPassword(
            keychain: Item,
            service_len: u32,
            service: *const u8,
            account_len: u32,
            account: *const u8,
            len: *mut u32,
            data: *mut Item,
            item: *mut Item,
        ) -> i32;
        fn SecKeychainAddGenericPassword(
            keychain: Item,
            service_len: u32,
            service: *const u8,
            account_len: u32,
            account: *const u8,
            len: u32,
            data: *const u8,
            item: *mut Item,
        ) -> i32;
        fn SecKeychainItemModifyAttributesAndData(
            item: Item,
            attrs: Item,
            len: u32,
            data: *const u8,
        ) -> i32;
        fn SecKeychainItemFreeContent(attrs: Item, data: Item) -> i32;
        fn SecKeychainItemDelete(item: Item) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(item: Item);
    }
    pub fn credential(
        account: &str,
        action: &str,
        key: Option<&str>,
    ) -> io::Result<Option<String>> {
        let (service, account) = (b"eirene", account.as_bytes());
        let mut data = ptr::null_mut();
        let mut item = ptr::null_mut();
        let mut len = 0;
        let status = unsafe {
            SecKeychainFindGenericPassword(
                ptr::null_mut(),
                service.len() as u32,
                service.as_ptr(),
                account.len() as u32,
                account.as_ptr(),
                &mut len,
                &mut data,
                &mut item,
            )
        };
        let status_error =
            |status| io::Error::other(format!("could not access the macOS Keychain ({status})"));
        if status != 0 && status != -25300 {
            return Err(status_error(status));
        }
        let bytes = if data.is_null() {
            Vec::new()
        } else {
            let bytes =
                unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len as usize) }.to_vec();
            unsafe { SecKeychainItemFreeContent(ptr::null_mut(), data) };
            bytes
        };
        let key = key.unwrap_or_default();
        let result = match action {
            "get" => String::from_utf8(bytes)
                .map(|key| (!key.is_empty()).then_some(key))
                .map_err(io::Error::other),
            "set" => {
                let status = if item.is_null() {
                    unsafe {
                        SecKeychainAddGenericPassword(
                            ptr::null_mut(),
                            service.len() as u32,
                            service.as_ptr(),
                            account.len() as u32,
                            account.as_ptr(),
                            key.len() as u32,
                            key.as_ptr(),
                            ptr::null_mut(),
                        )
                    }
                } else {
                    unsafe {
                        SecKeychainItemModifyAttributesAndData(
                            item,
                            ptr::null_mut(),
                            key.len() as u32,
                            key.as_ptr(),
                        )
                    }
                };
                if status == 0 {
                    Ok(None)
                } else {
                    Err(status_error(status))
                }
            }
            "delete" => {
                let status = if item.is_null() {
                    0
                } else {
                    unsafe { SecKeychainItemDelete(item) }
                };
                if status == 0 {
                    Ok(None)
                } else {
                    Err(status_error(status))
                }
            }
            _ => Err(io::Error::other("unknown keyring operation")),
        };
        if !item.is_null() {
            unsafe { CFRelease(item) };
        }
        result
    }
}

#[cfg(windows)]
pub fn credential(account: &str, action: &str, key: Option<&str>) -> io::Result<Option<String>> {
    use windows_sys::Win32::Security::Credentials::*;
    if action == "get" {
        return provider(account);
    }
    let mut target: Vec<u16> = format!("{account}@eirene")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut user: Vec<u16> = account.encode_utf16().chain([0]).collect();
    let mut bytes: Vec<u8> = key
        .unwrap_or_default()
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let success = match action {
        "set" if !bytes.is_empty() => {
            let record = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: target.as_mut_ptr(),
                UserName: user.as_mut_ptr(),
                CredentialBlob: bytes.as_mut_ptr(),
                CredentialBlobSize: bytes.len().try_into().map_err(io::Error::other)?,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };
            unsafe { CredWriteW(&record, 0) }
        }
        "delete" => unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) },
        _ => return Err(io::Error::other("invalid credential operation")),
    };
    if success == 0 {
        let error = io::Error::last_os_error();
        if action != "delete" || error.raw_os_error() != Some(1168) {
            return Err(error);
        }
    }
    Ok(None)
}
