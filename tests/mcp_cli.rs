use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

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
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(root.join("work/sub")).unwrap();
        Self(root)
    }
    fn run(&self, args: &[&str], ok: bool) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_eirene"))
            .current_dir(self.0.join("work"))
            .env("EIRENE_HOME", self.0.join("data"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn add_preserves_options_and_server_arguments() {
    let f = Fixture::new();
    f.run(
        &[
            "mcp",
            "add",
            "--scope=project",
            "--env",
            "A=1",
            "B=x=y",
            "demo",
            "--env=C=",
            "--network",
            "--cwd=sub",
            "--read-path",
            "one two",
            "--read-path=three",
            "--write-path",
            "out",
            "--",
            "server",
            "--help",
            "--network",
        ],
        true,
    );
    f.run(
        &[
            "mcp",
            "add",
            "-s",
            "project",
            "-t",
            "http",
            "-H",
            "X-Key: abc",
            "remote",
            "https://example.org/mcp",
            "--header=X-Other: yes",
        ],
        true,
    );
    let data: Value =
        serde_json::from_slice(&fs::read(f.0.join("work/.mcp.json")).unwrap()).unwrap();
    assert_eq!(
        data["mcpServers"]["demo"],
        json!({"type":"stdio","command":"server","args":["--help","--network"],"env":{"A":"1","B":"x=y","C":""},"network":true,"cwd":"sub","read_paths":["one two","three"],"write_paths":["out"]})
    );
    assert_eq!(
        data["mcpServers"]["remote"]["headers"],
        json!({"X-Key":"abc","X-Other":"yes"})
    );
}
#[test]
fn add_rejects_missing_or_incompatible_options() {
    let f = Fixture::new();
    for options in [
        vec!["--read-path", "--"],
        vec!["--env", "bad-name=x"],
        vec!["--header", "X: y"],
        vec!["-t", "http", "--network"],
        vec!["--cwd="],
    ] {
        let mut args = vec!["mcp", "add", "-s", "project", "demo", "server"];
        args.extend(options);
        f.run(&args, false);
    }
    assert!(!f.0.join("work/.mcp.json").exists());
}

#[cfg(unix)]
#[test]
fn native_trust_requires_review_and_binds_workspace_and_script() {
    let f = Fixture::new();
    let root = f.0.canonicalize().unwrap();
    let link = root.join("current runtime");
    let runtime = root.join("runtime 1.0");
    let out = root.join("out");
    let writable = root.join("writable");
    fs::create_dir(&runtime).unwrap();
    fs::create_dir(&out).unwrap();
    std::os::unix::fs::symlink(&runtime, &link).unwrap();
    std::os::unix::fs::symlink(&out, &writable).unwrap();
    fs::write(
        runtime.join("server.sh"),
        r#"
set -eu
test "${PWD##*/}" = sub
test "$CHECK" = ok
test -n "$(readlink "$1")"
test "$(cat "$2")" = hidden
touch "$1/native"
printf ok > "$3/proof"
read -r init
echo '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{}}}}'
read -r initialized
read -r tools
echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}'
"#,
    )
    .unwrap();
    fs::write(root.join("private"), "hidden").unwrap();
    f.run(
        &[
            "mcp",
            "add",
            "-s",
            "user",
            "--env",
            "CHECK=ok",
            "--network",
            "demo",
            "--cwd",
            "sub",
            "--read-path",
            link.to_str().unwrap(),
            "--write-path",
            writable.to_str().unwrap(),
            "--",
            "/bin/sh",
            link.join("server.sh").to_str().unwrap(),
            link.to_str().unwrap(),
            root.join("private").to_str().unwrap(),
            writable.to_str().unwrap(),
        ],
        true,
    );
    for workspace in ["work", "Desktop with spaces"] {
        if workspace != "work" {
            fs::rename(root.join("work"), root.join(workspace)).unwrap();
        }
        if workspace == "work" {
            assert!(
                f.run(&["mcp", "get", "demo"], true)
                    .contains("Needs native trust")
            );
            f.trust(workspace, "demo", "2");
            assert!(f.run(&["mcp", "get", "demo"], true).contains("Disabled"));
        }
        let probe = || {
            Command::new(env!("CARGO_BIN_EXE_eirene"))
                .current_dir(root.join(workspace))
                .env("EIRENE_HOME", f.0.join("data"))
                .args(["mcp", "get", "demo"])
                .output()
                .unwrap()
        };
        assert!(!String::from_utf8_lossy(&probe().stdout).contains("Connected"));
        assert!(!out.join("proof").exists());
        f.trust(workspace, "demo", "1");
        let result = Command::new(env!("CARGO_BIN_EXE_eirene"))
            .current_dir(root.join(workspace))
            .env("EIRENE_HOME", f.0.join("data"))
            .args(["mcp", "get", "demo"])
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&result.stdout).contains("✔ Connected"),
            "{result:?}"
        );
        assert_eq!(fs::read(out.join("proof")).unwrap(), b"ok");
        fs::remove_file(out.join("proof")).unwrap();
        assert!(runtime.join("native").exists());
        if workspace != "work" {
            fs::write(runtime.join("server.sh"), "exit 1").unwrap();
            assert!(String::from_utf8_lossy(&probe().stdout).contains("Needs native trust"));
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn mac_server_uses_custom_path_for_command_and_shebang() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let tools = f.0.canonicalize().unwrap().join("custom tools");
    fs::create_dir(&tools).unwrap();
    std::os::unix::fs::symlink("/bin/sh", tools.join("demo-interpreter")).unwrap();
    let script = tools.join("demo-server");
    fs::write(
        &script,
        r#"#!/usr/bin/env demo-interpreter
set -eu
read -r init
echo '{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{}}}}'
read -r initialized
read -r tools
echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}'
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    f.run(
        &[
            "mcp",
            "add",
            "demo",
            "--read-path",
            tools.to_str().unwrap(),
            "--env",
            &format!("PATH={}:/usr/bin:/bin", tools.display()),
            "--",
            "demo-server",
        ],
        true,
    );
    f.trust("work", "demo", "1");
    let output = f.run(&["mcp", "get", "demo"], true);
    assert!(output.contains("✔ Connected"), "{output}");
}

#[test]
#[cfg(unix)]
fn revoke_terminates_pending_native_probe() {
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let work = f.0.join("work");
    fs::write(
        work.join("stall.sh"),
        "sleep 30 &\necho started > proof\nwait\n",
    )
    .unwrap();
    fs::write(
        work.join(".mcp.json"),
        json!({"mcpServers":{"pending":{
            "command":"/bin/sh","args":["stall.sh"],"_native_trusted":true,"enabled":true
        }}})
        .to_string(),
    )
    .unwrap();
    assert!(
        f.run(&["mcp", "get", "pending"], true)
            .contains("Needs native trust")
    );
    assert!(!work.join("proof").exists());
    f.trust("work", "pending", "1");
    let mut probe = Command::new(env!("CARGO_BIN_EXE_eirene"))
        .current_dir(&work)
        .env("EIRENE_HOME", f.0.join("data"))
        .args(["mcp", "get", "pending"])
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !work.join("proof").exists() {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20))
    }
    f.run(&["mcp", "revoke", "pending"], true);
    while probe.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_secs(7));
        std::thread::sleep(Duration::from_millis(20))
    }
    assert!(
        f.run(&["mcp", "get", "pending"], true)
            .contains("Needs native trust")
    );
}

#[cfg(windows)]
#[test]
fn native_windows_server_requires_trust_across_profiles() {
    let f = Fixture::new();
    let server = f.0.join("work/server.js");
    let proof = f.0.join("native-proof");
    fs::write(&server, r#"
const fs = require('fs');
fs.appendFileSync('../native-proof', 'x');
require('readline').createInterface({input:process.stdin}).on('line', line => {
  const request = JSON.parse(line);
  if (request.id == null) return;
  const result = request.method === 'initialize' ?
    {capabilities:{tools:{}}, protocolVersion:request.params.protocolVersion, serverInfo:{name:'demo',version:'1'}} :
    {tools:[]};
  console.log(JSON.stringify({jsonrpc:'2.0',id:request.id,result}));
});
"#).unwrap();
    f.run(
        &[
            "mcp",
            "add",
            "-s",
            "user",
            "demo",
            "--",
            "node",
            "server.js",
        ],
        true,
    );
    let probe = || f.run(&["mcp", "get", "demo"], true);
    assert!(probe().contains("Needs native trust"));
    f.trust("work", "demo", "2");
    assert!(probe().contains("Disabled"));
    assert!(!proof.exists());
    f.trust("work", "demo", "1");
    for profile in ["strict", "developer"] {
        let config = f.0.join("data/config.json");
        let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        settings["sandbox_profile"] = json!(profile);
        fs::write(config, serde_json::to_vec(&settings).unwrap()).unwrap();
        let mut samples = Vec::new();
        for _ in 0..21 {
            let start = std::time::Instant::now();
            let result = probe();
            samples.push(start.elapsed());
            assert!(result.contains("Connected"), "{result}");
            assert!(proof.exists());
            fs::remove_file(&proof).unwrap();
        }
        samples.sort();
        eprintln!(
            "{profile} MCP CLI startup median={:?} p95={:?}",
            samples[10], samples[19]
        );
    }
    fs::write(server, "process.exit(1)").unwrap();
    assert!(probe().contains("Needs native trust"));
    assert!(!proof.exists());
}
