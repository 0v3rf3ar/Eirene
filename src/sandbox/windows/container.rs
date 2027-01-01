//! A short-lived broker owns the AppContainer profile and kill-on-close job.
//! Only private copies of approved paths receive package ACLs.
use super::*;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, Isolation::*, *},
    System::{Console::*, Threading::*},
};
mod snapshot;

#[derive(serde::Serialize, serde::Deserialize)]
struct Policy {
    workspace: PathBuf,
    writable: bool,
    reads: Vec<PathBuf>,
    writes: Vec<PathBuf>,
    environment: BTreeMap<String, String>,
    network: bool,
}
const SPEC: &str = "EIRENE_APPCONTAINER_POLICY";

pub fn helper(
    workspace: &Path,
    working: &Path,
    writable: bool,
    reads: &[PathBuf],
    writes: &[PathBuf],
    environment: &[(&str, &str)],
    network: bool,
) -> io::Result<Command> {
    let policy = Policy {
        workspace: workspace.canonicalize()?,
        writable,
        reads: reads.to_vec(),
        writes: writes.to_vec(),
        environment: environment
            .iter()
            .map(|(k, v)| (k.to_uppercase(), v.to_string()))
            .collect(),
        network,
    };
    let mut cmd = Command::new(env::current_exe()?);
    cmd.arg("--internal-appcontainer")
        .current_dir(working)
        .env(SPEC, serde_json::to_string(&policy)?);
    Ok(cmd)
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct Profile {
    name: Vec<u16>,
    sid: PSID,
}
impl Drop for Profile {
    fn drop(&mut self) {
        // SAFETY: this profile and SID were created together by new().
        unsafe {
            DeleteAppContainerProfile(self.name.as_ptr());
            FreeSid(self.sid);
        }
    }
}
impl Profile {
    fn new() -> io::Result<Self> {
        let name = wide(format!("Eirene.{}", uuid::Uuid::new_v4().simple()));
        let mut sid = null_mut();
        // SAFETY: valid NUL-terminated strings and writable SID output.
        let hr = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        };
        if hr < 0 {
            return Err(io::Error::other(format!(
                "CreateAppContainerProfile: {hr:#x}"
            )));
        }
        Ok(Self { name, sid })
    }
    fn grant(&self, path: &Path, write: bool) -> io::Result<()> {
        let mut ptr = null_mut();
        // SAFETY: the SID is live and the API returns a LocalAlloc string.
        let sid = unsafe {
            check(ConvertSidToStringSidW(self.sid, &mut ptr))?;
            let s = ptr;
            let mut n = 0;
            while *s.add(n) != 0 {
                n += 1;
            }
            let result = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
            LocalFree(ptr.cast());
            result
        };
        let perms = if write { "M" } else { "RX" };
        let inherit = if path.is_dir() { "(OI)(CI)" } else { "" };
        let exe = PathBuf::from(env::var_os("SystemRoot").ok_or_else(denied)?)
            .join("System32/icacls.exe");
        let mut cmd = Command::new(&exe);
        cmd.arg(path)
            .arg("/grant")
            .arg(format!("*{sid}:{inherit}{perms}"));
        if write {
            // Allow deletion via the parent directory within writable copies.
            if path.is_dir() {
                cmd.arg(format!("*{sid}:(CI)(DC)"));
            }
            // The snapshot already contains files. Label existing entries as
            // well as setting inheritance for files the child creates.
            let label = Command::new(&exe)
                .arg(path)
                .arg("/setintegritylevel")
                .arg(format!("{inherit}L"))
                .args(["/T", "/Q"])
                .output()?;
            if !label.status.success() {
                return Err(io::Error::other(format!(
                    "Sandbox integrity label: {label:?}"
                )));
            }
        }
        let result = cmd.output()?;
        if !result.status.success() {
            return Err(io::Error::other(format!(
                "Sandbox ACL: {} {}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            )));
        }
        Ok(())
    }
}

fn quote(s: &str) -> String {
    // cmd.exe parses its own switches and treats quoted switches as commands.
    if !s.is_empty() && !s.contains([' ', '\t', '\n', '\r', '"']) {
        return s.to_owned();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for ch in s.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        if ch == '"' {
            slashes = 2 * slashes + 1
        }
        out.extend(std::iter::repeat_n('\\', slashes));
        slashes = 0;
        out.push(ch);
    }
    out.extend(std::iter::repeat_n('\\', 2 * slashes));
    out.push('"');
    out
}

struct Attributes(Vec<usize>);
impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: only constructed after successful initialization.
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) }
    }
}
fn duplicate(id: u32) -> io::Result<OwnedHandle> {
    let mut out = null_mut();
    // SAFETY: duplicate, never take ownership of the broker's own stdio.
    unsafe {
        let current = GetCurrentProcess();
        check(DuplicateHandle(
            current,
            GetStdHandle(id),
            current,
            &mut out,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        ))?;
        Ok(OwnedHandle::from_raw_handle(out))
    }
}
pub(super) fn launch_native(args: &[String], cwd: &Path, block: &[u16]) -> io::Result<i32> {
    launch(None, false, args, cwd, block)
}

fn launch(
    profile: Option<&Profile>,
    network: bool,
    args: &[String],
    cwd: &Path,
    env_block: &[u16],
) -> io::Result<i32> {
    let exe = wide(&args[0]);
    // cmd /s /c consumes a raw command tail, not CRT-escaped arguments.
    let raw_cmd = profile.is_none()
        && args.len() == 5
        && args[1..4] == ["/d", "/s", "/c"]
        && Path::new(&args[0])
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("cmd.exe"));
    let mut line = if raw_cmd {
        wide(format!("{} /d /s /c \"{}\"", quote(&args[0]), args[4]))
    } else {
        wide(args.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" "))
    };
    let dir = wide(cwd);
    let streams = [
        duplicate(STD_INPUT_HANDLE)?,
        duplicate(STD_OUTPUT_HANDLE)?,
        duplicate(STD_ERROR_HANDLE)?,
    ];
    let handles = streams.each_ref().map(AsRawHandle::as_raw_handle);
    // SAFETY: all attribute values, handles, and backing buffers stay live
    // through CreateProcessW. The process cannot execute before job assignment.
    unsafe {
        let mut sid = [0u32; 18];
        let mut len = size_of_val(&sid) as u32;
        check(CreateWellKnownSid(
            WinCapabilityInternetClientSid,
            null_mut(),
            sid.as_mut_ptr().cast(),
            &mut len,
        ))?;
        let mut cap = SID_AND_ATTRIBUTES {
            Sid: sid.as_mut_ptr().cast(),
            Attributes: 4,
        };
        let security = SECURITY_CAPABILITIES {
            AppContainerSid: profile.map_or(null_mut(), |p| p.sid),
            Capabilities: if network { &mut cap } else { null_mut() },
            CapabilityCount: network as u32,
            Reserved: 0,
        };
        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        check(InitializeProcThreadAttributeList(list, 2, 0, &mut size))?;
        let _attributes = Attributes(storage);
        if profile.is_some() {
            check(UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                (&raw const security).cast(),
                size_of_val(&security),
                null_mut(),
                null_mut(),
            ))?;
        }
        check(UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(&handles),
            null_mut(),
            null_mut(),
        ))?;
        let mut si = STARTUPINFOEXW::default();
        si.lpAttributeList = list;
        si.StartupInfo.cb = size_of_val(&si) as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        [
            si.StartupInfo.hStdInput,
            si.StartupInfo.hStdOutput,
            si.StartupInfo.hStdError,
        ] = handles;
        let mut pi = PROCESS_INFORMATION::default();
        check(CreateProcessW(
            exe.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT
                | CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ptr().cast(),
            dir.as_ptr(),
            &si.StartupInfo,
            &mut pi,
        ))?;
        let _process = OwnedHandle::from_raw_handle(pi.hProcess);
        let _thread = OwnedHandle::from_raw_handle(pi.hThread);
        let _job = job_handle(pi.hProcess).inspect_err(|_| {
            TerminateProcess(pi.hProcess, 125);
        })?;
        if ResumeThread(pi.hThread) == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        if WaitForSingleObject(pi.hProcess, INFINITE) != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let mut exit = 0;
        check(GetExitCodeProcess(pi.hProcess, &mut exit))?;
        Ok(exit as i32)
    }
}

pub(crate) fn run() -> io::Result<i32> {
    let policy: Policy = serde_json::from_str(&env::var(SPEC).map_err(|_| denied())?)?;
    let profile = Profile::new()?;
    let mut snapshot = snapshot::Snapshot::new()?;
    profile.grant(&snapshot.root, false)?;
    snapshot.add(&profile, &policy.workspace, policy.writable)?;
    for path in &policy.writes {
        snapshot.add(&profile, path, true)?;
    }
    for path in &policy.reads {
        snapshot.add(&profile, path, false)?;
    }
    let cwd = snapshot
        .map(&env::current_dir()?.canonicalize()?)
        .ok_or_else(denied)?;
    let mut args: Vec<_> = env::args()
        .skip(2)
        .map(|arg| snapshot.rewrite(&arg))
        .collect();
    if args.is_empty() || !Path::new(&args[0]).is_absolute() {
        return Err(denied());
    }
    // cmd.exe parses the raw command line, including argv[0]. A forward
    // slash in its executable path can be interpreted as a /c switch.
    args[0] = args[0].replace('/', r"\");
    let temp = snapshot.root.join("home");
    fs::create_dir(&temp)?;
    profile.grant(&temp, true)?;
    let root = env::var("SystemRoot").map_err(|_| denied())?;
    let mut vars = BTreeMap::new();
    for key in [
        "TEMP",
        "TMP",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        vars.insert(key.to_string(), temp.to_string_lossy().to_string());
    }
    for key in [
        "SYSTEMROOT",
        "WINDIR",
        "SYSTEMDRIVE",
        "COMSPEC",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PROCESSOR_ARCHITECTURE",
        "OS",
    ] {
        if let Ok(value) = env::var(key) {
            vars.insert(key.to_string(), value);
        }
    }
    vars.insert(
        "PATH".into(),
        format!(r"{root}\System32;{root};{root}\System32\WindowsPowerShell\v1.0"),
    );
    vars.insert(
        "PSMODULEPATH".into(),
        format!(r"{root}\System32\WindowsPowerShell\v1.0\Modules"),
    );
    // Node's default realpath traversal inspects the drive root, which
    // AppContainer cannot enumerate. Snapshots contain no symlinks.
    if Path::new(&args[0])
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("node.exe"))
    {
        vars.insert(
            "NODE_OPTIONS".into(),
            "--preserve-symlinks --preserve-symlinks-main".into(),
        );
    }
    for (key, value) in policy.environment {
        if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
            return Err(denied());
        }
        vars.insert(key, snapshot.rewrite(&value));
    }
    vars.insert(
        "EIRENE_SANDBOX_CWD".into(),
        cwd.to_str().ok_or_else(denied)?.to_owned(),
    );
    let block: Vec<_> = vars
        .into_iter()
        .flat_map(|(k, v)| wide(format!("{k}={v}")))
        .chain([0])
        .collect();
    let code = launch(Some(&profile), policy.network, &args, &cwd, &block)?;
    snapshot.sync()?;
    Ok(code)
}

#[cfg(not(test))]
pub(crate) fn probe() -> io::Result<()> {
    let fixture = snapshot::Snapshot::new()?;
    let dir = fixture.root.join("probe");
    fs::create_dir(&dir)?;
    fs::write(dir.join("marker"), "ok")?;
    let script = r#"if ((Get-Content -LiteralPath 'marker') -ne 'ok' -or $env:EIRENE_APPCONTAINER_POLICY) { exit 91 }
try { [IO.File]::WriteAllText('denied', 'bad'); exit 92 } catch [UnauthorizedAccessException] {}
[Console]::WriteLine('isolated')"#;
    let output = unix_shell(&dir, &dir, script, false, false, false)?.output()?;
    if !output.status.success() || !String::from_utf8_lossy(&output.stdout).contains("isolated") {
        return Err(io::Error::other(format!(
            "AppContainer probe {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

// Keep the restricted-token candidate out of model execution until the
// complete process, registry, IPC and filesystem suites pass on both CPUs.
#[cfg(test)]
mod restricted;
