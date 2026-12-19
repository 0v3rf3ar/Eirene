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
    assert_eq!(report["execution_isolation"], "none");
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
    assert_eq!(report["ok"], false);
    assert_eq!(report["plugins"][0]["state"], "trusted");
    assert_eq!(report["plugins"][1]["valid"], false);
    assert_eq!(report["mcp_servers"][0]["status"], "command missing");
    assert_eq!(
        report["mcp_servers"][1]["status"],
        "configured, not contacted"
    );
    assert_eq!(report["mcp_servers"][2]["status"], "disabled");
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
    assert_eq!(report["mcp_servers"][0]["status"], "disabled");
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
