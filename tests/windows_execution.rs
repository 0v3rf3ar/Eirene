#![cfg(windows)]
//! Exercise the shipped brokers, not an impersonation or mock launcher.
use serde_json::json;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::Instant,
};
const BIN: &str = env!("CARGO_BIN_EXE_eirene");
struct Fixture {
    parent: tempfile::TempDir,
    work: PathBuf,
    home: PathBuf,
}
impl Fixture {
    fn new() -> io::Result<Self> {
        let parent = tempfile::tempdir()?;
        let home = parent.path().join("data");
        let work = parent.path().join("real workspace λ");
        fs::create_dir(&home)?;
        fs::create_dir(&work)?;
        fs::write(parent.path().join("credential"), "private")?;
        Ok(Self { parent, work, home })
    }
    fn config(&self, consent: bool, offline: bool) -> io::Result<()> {
        fs::write(self.home.join("config.json"),json!({"sandbox_profile":"developer","windows_native_consent":if consent {"current-user-v1"} else {""},"isolate_network":offline}).to_string())
    }
    fn broker(&self, native: bool) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.env("EIRENE_HOME", &self.home)
            .current_dir(&self.work)
            .env("GH_TOKEN", "secret-canary")
            .env("OPENAI_API_KEY", "secret-canary");
        if native {
            cmd.arg("--internal-native-developer")
                .env("EIRENE_NATIVE_SESSION", "test");
        } else {
            cmd.arg("--internal-appcontainer").env("EIRENE_APPCONTAINER_POLICY",json!({"workspace":self.work.canonicalize().unwrap(),"writable":true,"reads":[],"writes":[],"environment":{},"network":false}).to_string());
        }
        cmd
    }
    fn cmd(&self, native: bool, script: &str) -> io::Result<Output> {
        self.broker(native)
            .arg(system("cmd.exe"))
            .args(["/d", "/s", "/c", script])
            .output()
    }
}
fn system(s: &str) -> PathBuf {
    PathBuf::from(env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join(s)
}
fn success(output: Output) {
    assert!(output.status.success(), "{output:?}");
}
#[test]
fn native_migration_revocation_and_large_workspace() -> io::Result<()> {
    let mut f = Fixture::new()?;
    assert!(
        !Command::new(BIN)
            .env("EIRENE_HOME", &f.home)
            .arg("--windows-native")
            .output()?
            .status
            .success()
    );
    f.config(false, false)?;
    assert!(!f.cmd(true, "echo bad>proof")?.status.success());
    assert!(!f.work.join("proof").exists());
    f.config(true, false)?;
    fs::File::create(f.work.join("large"))?.set_len((1 << 30) + 1)?;
    success(f.cmd(true, "if defined GH_TOKEN exit /b 31\r\n")?);
    success(f.cmd(true, "echo native>proof")?);
    assert_eq!(fs::read_to_string(f.work.join("proof"))?.trim(), "native");
    assert!(!f.cmd(false, "echo wrong>proof")?.status.success());
    assert_eq!(f.cmd(true, "exit /b 47")?.status.code(), Some(47));
    f.config(true, true)?;
    assert!(!f.cmd(true, "exit /b 0")?.status.success());
    f.config(false, false)?;
    assert!(!f.cmd(true, "exit /b 0")?.status.success());
    f.config(true, false)?;
    f.work = f.work.join("a".repeat(150)).join("b".repeat(140));
    fs::create_dir_all(&f.work)?;
    f.work = f.work.canonicalize()?;
    success(
        f.broker(true)
            .arg(env::current_exe()?)
            .args(["--exact", "process_child"])
            .env("CUSTOM_PASSWORD", "canary")
            .output()?,
    );
    assert_eq!(fs::read(f.work.join("child"))?, b"ok");
    Ok(())
}
#[test]
fn process_child() {
    if !Path::new(".")
        .canonicalize()
        .unwrap()
        .ends_with("b".repeat(140))
    {
        return;
    }
    for key in [
        "CUSTOM_PASSWORD",
        "GH_TOKEN",
        "OPENAI_API_KEY",
        "EIRENE_HOME",
    ] {
        assert!(env::var_os(key).is_none());
    }
    let mut member = 0;
    unsafe {
        use windows_sys::Win32::System::{
            JobObjects::IsProcessInJob, Threading::GetCurrentProcess,
        };
        assert_ne!(
            IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut member),
            0
        );
    }
    assert_ne!(member, 0);
    fs::write("child", b"ok").unwrap();
}
#[test]
fn strict_snapshot_and_external_boundaries() -> io::Result<()> {
    let f = Fixture::new()?;
    let outside = f.parent.path();
    let pipe = format!(r"\\.\pipe\EireneTest-{}", uuid::Uuid::new_v4());
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE, Storage::FileSystem::*, System::Pipes::*,
    };
    let _server = unsafe {
        let h = CreateNamedPipeW(
            pipe.encode_utf16().chain([0]).collect::<Vec<_>>().as_ptr(),
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            std::ptr::null(),
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(h)
    };
    let key = format!(r"HKCU\Software\EireneTest-{}", uuid::Uuid::new_v4());
    success(
        Command::new(system("reg.exe"))
            .args(["add", &key, "/f"])
            .output()?,
    );
    fs::write(
        f.work.join("verify.cmd"),
        format!(
            r#"@echo off
if defined GH_TOKEN exit /b 30
type "{outside}\credential" >nul 2>nul && exit /b 31
echo bad >"{outside}\escape" 2>nul && exit /b 32
echo bad >"{pipe}" 2>nul && exit /b 33
"%SystemRoot%\System32\reg.exe" query "{key}" >nul 2>nul && exit /b 34
"%SystemRoot%\System32\reg.exe" add "{key}" /v bad /f >nul 2>nul && exit /b 35
"%SystemRoot%\System32\cmd.exe" /d /c echo ok>proof
exit /b 0
"#,
            outside = outside.display()
        ),
    )?;
    let result = f.cmd(false, "verify.cmd");
    success(
        Command::new(system("reg.exe"))
            .args(["delete", &key, "/f"])
            .output()?,
    );
    success(result?);
    assert!(!outside.join("escape").exists());
    assert_eq!(fs::read_to_string(f.work.join("proof"))?.trim(), "ok");
    let external = outside.join("external");
    fs::create_dir(&external)?;
    success(
        Command::new(system("cmd.exe"))
            .current_dir(&f.work)
            .args(["/d", "/c", "mklink", "/J", "linked", "..\\external"])
            .output()?,
    );
    let result = f.cmd(false, "echo bad>linked\\escape")?;
    assert!(!result.status.success());
    assert!(!external.join("escape").exists());
    Ok(())
}
#[test]
fn broker_latency() -> io::Result<()> {
    let f = Fixture::new()?;
    f.config(true, false)?;
    for native in [true, false] {
        let mut samples = Vec::new();
        for _ in 0..11 {
            let start = Instant::now();
            success(f.cmd(native, "ver")?);
            samples.push(start.elapsed());
        }
        samples.sort();
        eprintln!(
            "native={native} cmd ver median={:?} p95={:?}",
            samples[5], samples[10]
        );
    }
    Ok(())
}
