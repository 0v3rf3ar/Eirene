use serde_json::Value;
#[cfg(unix)]
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Fixture(PathBuf);
impl Fixture {
    fn trust(&self, dir: &str, name: &str, answer: &str) {
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_eirene"))
            .current_dir(self.0.join(dir))
            .env("EIRENE_HOME", self.0.join("data"))
            .args(["mcp", "trust", name])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{answer}").unwrap();
        assert!(child.wait().unwrap().success());
    }
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("eirene-doctor-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(path.join("data")).unwrap();
        Self(path)
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_eirene"))
            .args(args)
            .current_dir(&self.0)
            .env("EIRENE_HOME", self.0.join("data"))
            .env("EIRENE_SANDBOX_EXECUTABLE", "invalid-relative-path")
            .output()
            .unwrap()
    }
    fn report(&self, args: &[&str]) -> Value {
        let result = self.run(args);
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(report["ok"], result.status.success());
        report
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn broken_config_keeps_reporting() {
    let fixture = Fixture::new();
    fs::write(fixture.0.join("data/config.json"), "{broken").unwrap();
    for command in ["doctor", "--doctor"] {
        let report = fixture.report(&[command, "--json"]);
        assert_eq!(report["ok"], false);
        for name in [
            "Config",
            "Command runner",
            "Sandbox",
            #[cfg(unix)]
            "Scheduled runner",
            "MCP",
            "Plugins",
        ] {
            assert!(
                report["checks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| c["name"] == name)
            );
        }
    }
}

#[test]
fn no_saved_config() {
    let fixture = Fixture::new();
    let report = fixture.report(&["doctor", "--json"]);
    assert!(
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "Config" && c["status"] == "ok")
    );
    assert!(report["sandbox_ready"].is_boolean());
    assert!(!fixture.run(&["doctor", "--bogus"]).status.success());
    #[cfg(windows)]
    {
        assert_eq!(report["execution_isolation"], "AppContainer");
        assert_eq!(report["appcontainer_available"], true);
    }
}

#[cfg(unix)]
#[test]
fn reports_extensions_without_executing_them_or_printing_secrets() {
    let fixture = Fixture::new();
    let data = fixture.0.join("data");
    fs::write(data.join("config.json"),json!({
        "version":6,"connection":{"provider":"deepseek","providers":{"deepseek":{"model":"example","api_key":"SECRET_VALUE"}}},
        "mcp_enabled":{"demo":true,"broken":true},"plugin_trust":{"sample":true}
    }).to_string()).unwrap();
    fs::create_dir_all(data.join("plugins/sample")).unwrap();
    fs::create_dir_all(data.join("plugins/bad")).unwrap();
    fs::write(
        data.join("plugins/sample/plugin.json"),
        r#"{"name":"sample"}"#,
    )
    .unwrap();
    fs::write(data.join("plugins/bad/plugin.json"), "{bad").unwrap();
    fs::write(
        fixture.0.join(".mcp.json"),
        json!({"mcpServers":{
            "demo":{"command":"/bin/sh","args":["-c","touch executed"]},
            "broken":{"command":"missing-eirene-doctor-binary"},
            "off":{"url":"https://example.invalid/SECRET_VALUE"}
        }})
        .to_string(),
    )
    .unwrap();
    let report = fixture.report(&["doctor", "--json"]);
    assert_eq!(report["ok"], true);
    assert_eq!(report["plugins"][0]["state"], "trusted");
    assert_eq!(report["plugins"][1]["valid"], false);
    assert_eq!(report["mcp_servers"][0]["status"], "command missing");
    assert_eq!(report["mcp_servers"][1]["status"], "needs native trust");
    assert_eq!(report["mcp_servers"][2]["status"], "needs native trust");
    assert!(!fixture.0.join("executed").exists());
    assert!(!report.to_string().contains("SECRET_VALUE"));
    let text = String::from_utf8(fixture.run(&["doctor"]).stdout).unwrap();
    assert!(text.contains("command missing") && !text.contains("SECRET_VALUE"));
}

#[cfg(unix)]
#[test]
fn live_mcp_uses_discovery_only_for_enabled_servers() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    fs::write(fixture.0.join("data/config.json"),json!({
        "mcp_servers":{"enabled":{"url":"https://enabled.invalid"},"disabled":{"url":"https://disabled.invalid"}},
        "mcp_enabled":{"enabled":true}
    }).to_string()).unwrap();
    fixture.trust(".", "enabled", "1");
    // Substitute HTTP transport only. Exercise the real MCP initialization and listing.
    let curl = fixture.0.join("curl");
    fs::write(
        &curl,
        r#"#!/bin/sh
request=$(cat)
echo call >> "$EIRENE_HOME/calls"
case "$request" in
  *disabled.invalid*) exit 1 ;;
  *notifications/initialized*) exit 0 ;;
  *initialize*) echo '{"id":1,"result":{"capabilities":{"tools":{}}}}' ;;
  *tools/list*) echo '{"id":2,"result":{"tools":[{"name":"example"}]}}' ;;
  *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o700)).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_eirene"))
        .args(["doctor", "--live-mcp", "--json"])
        .current_dir(&fixture.0)
        .env("EIRENE_HOME", fixture.0.join("data"))
        .env("EIRENE_SANDBOX_EXECUTABLE", "invalid-relative-path")
        .env(
            "PATH",
            std::env::join_paths([
                fixture.0.as_path(),
                std::path::Path::new("/bin"),
                std::path::Path::new("/usr/bin"),
            ])
            .unwrap(),
        )
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["mcp_servers"][0]["status"], "needs native trust");
    assert_eq!(report["mcp_servers"][1]["status"], "connected");
    assert_eq!(report["mcp_servers"][1]["tools"], 1);
    assert_eq!(
        fs::read_to_string(fixture.0.join("data/calls"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}

#[cfg(unix)]
#[test]
fn slash_doctor_uses_selected_workspace_and_cli_flags() {
    let fixture = Fixture::new();
    let workspace = fixture.0.join("project");
    fs::create_dir(&workspace).unwrap();
    let result = fixture.run(&["-C", "project", "-p", "/doctor --json --live-mcp"]);
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        report["workspace"],
        json!(workspace.canonicalize().unwrap())
    );
    assert_eq!(report["live_mcp"], true);
    assert!(report["checks"].is_array());

    let invalid = fixture.run(&["-p", "/doctor --json --json"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("unexpected argument"));
}

#[cfg(windows)]
#[test]
fn windows_appcontainer() {
    let f = Fixture::new();
    let result = f.run(&["--sandbox", "read-only", "-p", "/sandbox"]);
    assert!(result.status.success(), "{result:?}");
}

#[cfg(windows)]
#[test]
fn windows_writeback() {
    let f = Fixture::new();
    fs::write(f.0.join("original.txt"), "before").unwrap();
    fs::write(f.0.join("remove.txt"), "obsolete").unwrap();
    let policy = serde_json::json!({
        "workspace":f.0,"writable":true,"reads":[],"writes":[],"environment":{},"network":false
    });
    let result = Command::new(env!("CARGO_BIN_EXE_eirene"))
        .current_dir(&f.0)
        .env("EIRENE_HOME", f.0.join("data"))
        .env("EIRENE_APPCONTAINER_POLICY", policy.to_string())
        .arg("--internal-appcontainer")
        .arg(
            PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
        )
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"$ErrorActionPreference = 'Stop'
[IO.File]::WriteAllText('result.txt', 'written')
[IO.File]::WriteAllText('original.txt', 'changed')
[IO.File]::Delete('remove.txt')
$null = [IO.Directory]::CreateDirectory('empty')"#,
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert!(!f.0.join("remove.txt").exists());
    assert!(f.0.join("empty").is_dir());
    assert_eq!(
        fs::read_to_string(f.0.join("original.txt")).unwrap().trim(),
        "changed"
    );
    assert_eq!(
        fs::read_to_string(f.0.join("result.txt")).unwrap().trim(),
        "written"
    );
}

#[cfg(windows)]
#[test]
fn windows_stdio_mcp() {
    let f = Fixture::new();
    fs::create_dir(f.0.join("allowed")).unwrap();
    let script = r#"
const fs = require('fs');
if (process.env.EIRENE_HOME) { fs.writeFileSync('native','ok'); } else {
if (process.env.EIRENE_HOME || process.env.DEMO !== 'yes' || fs.existsSync('data/config.json')) process.exit(1);
try { fs.writeFileSync('blocked', 'bad'); process.exit(2); } catch (e) { if (e.code !== 'EACCES' && e.code !== 'EPERM') throw e; }
}
require('readline').createInterface({input:process.stdin}).on('line', line => {
  const {id,method}=JSON.parse(line);
  if (id == null) return;
  if (method === 'tools/list') fs.writeFileSync('allowed/proof','ok');
  const result=method==='initialize'?{protocolVersion:'2025-03-26',capabilities:{tools:{}},serverInfo:{name:'demo',version:'1'}}:{tools:[{name:'example',inputSchema:{type:'object'}}]};
  console.log(JSON.stringify({jsonrpc:'2.0',id,result}));
});
"#;
    fs::write(f.0.join("server.js"), script).unwrap();
    let config = serde_json::json!({
        "mcp_servers":{"demo":{"command":"node","args":["server.js"],
            "env":{"DEMO":"yes"},"write_paths":["allowed"]}},
        "mcp_enabled":{"demo":true}
    });
    fs::write(f.0.join("data/config.json"), config.to_string()).unwrap();
    let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("node.exe"))
        .find(|path| path.is_file())
        .unwrap()
        .canonicalize()
        .unwrap();
    let policy = serde_json::json!({"workspace":f.0,"writable":false,"reads":[node],"writes":[],"environment":{"DEMO":"yes"},"network":false});
    let direct = Command::new(env!("CARGO_BIN_EXE_eirene"))
        .current_dir(&f.0)
        .env("EIRENE_HOME", f.0.join("data"))
        .env("EIRENE_APPCONTAINER_POLICY", policy.to_string())
        .arg("--internal-appcontainer")
        .arg(node)
        .arg("server.js")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert!(direct.status.success(), "{direct:?}");
    f.trust(".", "demo", "1");
    let report = f.report(&["doctor", "--live-mcp", "--json"]);
    assert!(f.0.join("native").exists());
    assert_eq!(report["mcp_servers"][0]["status"], "connected", "{report}");
    assert_eq!(report["mcp_servers"][0]["tools"], 1);
    assert!(!f.0.join("blocked").exists());
    assert_eq!(fs::read_to_string(f.0.join("allowed/proof")).unwrap(), "ok");
}
