#![cfg(unix)]
use serde_json::Value;
use std::{fs, path::PathBuf, process::Command};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(dir.join("test market/.claude-plugin")).unwrap();
        fs::create_dir_all(dir.join("test market/sample/.claude-plugin")).unwrap();
        fs::write(
            dir.join("test market/.claude-plugin/marketplace.json"),
            r#"{"name":"demo","plugins":[{"name":"sample","source":"./sample"}]}"#,
        )
        .unwrap();
        let fixture = Self(dir);
        fixture.version("1.0.0");
        fixture
    }
    fn version(&self, v: &str) {
        fs::write(
            self.0.join("test market/sample/.claude-plugin/plugin.json"),
            serde_json::json!({"name":"sample","version":v,"description":"example"}).to_string(),
        )
        .unwrap();
    }
    fn run(&self, args: &[&str], ok: bool) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_eirene"))
            .current_dir(&self.0)
            .env("EIRENE_HOME", self.0.join("home"))
            .env("HOME", &self.0)
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(output.status.success(), ok, "{args:?} {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
}
#[test]
fn native_plugin_lifecycle() {
    let f = Fixture::new();
    let run = |args: &[&str]| f.run(args, true);
    assert_eq!(
        run(&["plugin", "validate", "test market/sample", "--strict"])["success"],
        true
    );
    assert_eq!(
        run(&["plugins", "marketplace", "add", "test market"])["marketplace"],
        "demo"
    );
    assert_eq!(run(&["plugin", "marketplace", "list"])[0]["name"], "demo");
    run(&["plugin", "marketplace", "update"]);
    assert!(
        run(&["plugin", "list", "--available"])["available"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["pluginId"] == "sample@demo")
    );
    assert_eq!(
        run(&["plugin", "i", "sample@demo", "-s", "user"])["pluginId"],
        "sample@demo"
    );
    let list = || run(&["plugin", "list"]);
    assert_eq!(list()[0]["enabled"], false);
    run(&["plugin", "enable", "sample"]);
    assert_eq!(list()[0]["enabled"], true);
    f.run(&["plugin", "disable", "sample@other"], false);
    run(&["plugin", "disable", "--all"]);
    assert_eq!(list()[0]["enabled"], false);
    run(&["plugin", "enable", "sample@demo"]);
    // A matching directory in the working tree must not override a qualified ID.
    fs::create_dir(f.0.join("sample@demo")).unwrap();
    f.version("2.0.0");
    run(&["plugin", "update", "sample"]);
    assert_eq!(list()[0]["version"], "2.0.0");
    assert_eq!(list()[0]["enabled"], false);
    run(&["plugin", "remove", "sample"]);
    assert_eq!(list(), serde_json::json!([]));
    run(&["plugin", "marketplace", "rm", "demo"]);
    run(&[
        "plugin",
        "install",
        "sample",
        "--marketplace",
        "test market",
    ]);
    run(&["plugin", "uninstall", "sample@demo"]);
}
#[test]
fn reject_bad_arguments_before_mutating() {
    let f = Fixture::new();
    for args in [
        &["plugin", "install"][..],
        &["plugin", "install", "test market/sample", "--scope", "bad"],
        &["plugin", "disable", "sample", "--all"],
        &["plugin", "list", "--bogus"],
        &["plugin", "marketplace", "remove"],
        &["plugin", "unknown"],
    ] {
        assert_eq!(f.run(args, false)["outcome"], "error");
    }
    assert_eq!(f.run(&["plugin", "list"], true), serde_json::json!([]));
}

#[test]
fn scaffold_and_validate() {
    let f = Fixture::new();
    let result = f.run(
        &[
            "plugin",
            "new",
            "example",
            "--description",
            "Example plugin",
            "--author",
            "Example",
        ],
        true,
    );
    let path = result["path"].as_str().unwrap();
    f.run(&["plugin", "init", "example"], false);
    f.run(&["plugin", "validate", path, "--strict"], true);
    assert_eq!(f.run(&["plugin", "list"], true)[0]["enabled"], false);
    fs::write(PathBuf::from(path).join(".claude-plugin/plugin.json"), "{}").unwrap();
    assert_eq!(
        f.run(&["plugin", "validate", path], false)["success"],
        false
    );
}
