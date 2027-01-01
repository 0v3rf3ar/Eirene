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
            .env("GH_TOKEN", "secret-canary")
            .env("OPENAI_API_KEY", "secret-canary");
        if native {
            cmd.arg("--internal-native-developer")
                .env("EIRENE_NATIVE_CWD", &self.work)
                .env("EIRENE_NATIVE_SESSION", "test");
        } else {
            cmd.current_dir(&self.work);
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
    if Path::new(".").canonicalize()?.ends_with("b".repeat(140)) {
        process_child();
        return Ok(());
    }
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
            .args(["--exact", "native_migration_revocation_and_large_workspace"])
            .env("CUSTOM_PASSWORD", "canary")
            .output()?,
    );
    assert_eq!(fs::read(f.work.join("child"))?, b"ok");
    Ok(())
}
fn process_child() {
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
fn toolchains_and_persistent_venv() -> io::Result<()> {
    let f = Fixture::new()?;
    f.config(true, false)?;
    fs::write(
        f.work.join("validate.ps1"),
        include_bytes!("../scripts/windows-developer.ps1"),
    )?;
    let pwsh = env::split_paths(&env::var_os("PATH").unwrap())
        .map(|p| p.join("pwsh.exe"))
        .find(|p| p.is_file())
        .expect("PowerShell 7");
    let out = f
        .broker(true)
        .arg(pwsh)
        .args(["-NoProfile", "-NonInteractive", "-File", "validate.ps1"])
        .output()?;
    eprintln!("{}", String::from_utf8_lossy(&out.stdout));
    success(out);
    if f.work.join(".venv").exists() {
        measure("venv import", || {
            f.broker(true)
                .arg(f.work.join(".venv/Scripts/python.exe"))
                .args(["-c", "import sys,pip; assert sys.prefix != sys.base_prefix"])
                .output()
        })?;
        measure("loopback server bind and listen", || {
            f.broker(true)
                .arg(f.work.join(".venv/Scripts/python.exe"))
                .args([
                    "-c",
                    "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); s.listen()",
                ])
                .output()
        })?;
    }
    if f.work.join("fixture/target/debug/fixture.exe").exists() {
        measure("compiler invocation", || f.cmd(true, "rustc --version"))?;
    }
    Ok(())
}

#[test]
fn closing_broker_terminates_descendants() -> io::Result<()> {
    use std::{process::Stdio, time::Duration};
    let f = Fixture::new()?;
    f.config(true, false)?;
    let mut child=f.broker(true).arg(system("WindowsPowerShell/v1.0/powershell.exe"))
        .args(["-NoProfile","-NonInteractive","-Command",r#"$p=Start-Process -NoNewWindow -PassThru -FilePath $env:ComSpec -ArgumentList '/d /c ping -n 60 127.0.0.1 >nul'; [IO.File]::WriteAllText('pid', $p.Id.ToString()); $p.WaitForExit()"#])
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let started = Instant::now();
    let pid = loop {
        if let Some(pid) = fs::read_to_string(f.work.join("pid"))
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
        {
            break pid;
        }
        if started.elapsed() > Duration::from_secs(15) || child.try_wait()?.is_some() {
            let _ = child.kill();
            panic!(
                "descendant failed to start: {:?}",
                child.wait_with_output()?
            );
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading::*;
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!handle.is_null());
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    assert_ne!(unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) }, 0);
    let start = Instant::now();
    child.kill()?;
    child.wait()?;
    assert_eq!(
        unsafe { WaitForSingleObject(handle.as_raw_handle(), 5000) },
        0
    );
    eprintln!("Cancellation latency {:?}", start.elapsed());
    Ok(())
}

#[test]
fn broker_latency() -> io::Result<()> {
    let f = Fixture::new()?;
    f.config(true, false)?;
    for native in [true, false] {
        for script in ["exit /b 0", "ver"] {
            measure(&format!("native={native} {script}"), || {
                f.cmd(native, script)
            })?;
        }
    }
    fs::File::create(f.work.join("large"))?.set_len((1 << 30) + 1)?;
    for i in 0..1000 {
        fs::write(f.work.join(format!("file-{i}")), "test")?;
    }
    measure("native >1 GiB 1000 files ver", || f.cmd(true, "ver"))
}

fn measure(label: &str, mut run: impl FnMut() -> io::Result<Output>) -> io::Result<()> {
    let mut samples = Vec::new();
    for _ in 0..21 {
        let start = Instant::now();
        success(run()?);
        samples.push(start.elapsed());
    }
    samples.sort();
    eprintln!("{label} median={:?} p95={:?}", samples[10], samples[19]);
    Ok(())
}
