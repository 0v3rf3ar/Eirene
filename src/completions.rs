//! Shell adapters pass completed words only. The shell filters the current prefix.
use crate::{providers::Protocol, sessions};
use serde_json::Value;
use std::{env, fs, path::Path, process::ExitCode};

const SHELLS: &str = "bash zsh fish powershell";
const OPTIONS: &str = "--help -h --version -v --doctor --list-providers --configured-providers --list-models --provider --model --prompt -p --resume --continue --directory -C --json --stream-json --quiet -q --timeout --max-tokens --choice --command-input --reduce-motion --mode --sandbox --access --tools --mcp --skills --max-steps";

pub fn dispatch() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    match args.next()?.to_str()? {
        "completions" => {
            let shell = args.next();
            let script = match (shell.as_deref().and_then(|s| s.to_str()), args.next()) {
                (Some("bash"), None) => include_str!("completions/eirene.bash"),
                (Some("zsh"), None) => include_str!("completions/eirene.zsh"),
                (Some("fish"), None) => include_str!("completions/eirene.fish"),
                (Some("powershell" | "pwsh"), None) => include_str!("completions/eirene.ps1"),
                (Some("--help" | "-h"), None) => {
                    "Usage: eirene completions <bash|zsh|fish|powershell>\n"
                }
                _ => {
                    eprintln!("Expected one shell from {SHELLS}");
                    return Some(ExitCode::from(2));
                }
            };
            print!("{script}");
        }
        "__complete" => {
            let args = args
                .map(|s| s.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            let words = args.iter().map(String::as_str).collect::<Vec<_>>();
            for item in candidates(&words) {
                println!("{item}")
            }
        }
        _ => return None,
    }
    Some(ExitCode::SUCCESS)
}

fn list(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

fn candidates(words: &[&str]) -> Vec<String> {
    if words.contains(&"--") {
        return vec![];
    }
    let last = words.last().copied().unwrap_or_default();
    match last {
        "--directory" | "-C" => return list("@dirs"),
        "--provider" | "--list-models" => {
            return Protocol::SUPPORTED
                .iter()
                .map(|p| p.key().to_owned())
                .collect();
        }
        "--model" => return local("models"),
        "--resume" => {
            let mut ids = local("sessions");
            for id in &mut ids {
                *id = sessions::short_id(id);
            }
            ids.dedup();
            return ids;
        }
        "--mcp" => return local("servers"),
        "--skills" => return local("skills"),
        "--sandbox" => {
            return list("strict developer read-only workspace-write danger-full-access");
        }
        "--mode" => return list("auto manual accept plan"),
        "--access" => return list("sandboxed full-access"),
        "--tools" => return list("all none read edit commands web mcp agents"),
        "--scope" | "-s" => return list("local project user"),
        "--transport" | "-t" => return list("stdio http sse streamable-http"),
        "--prompt" | "-p" | "--timeout" | "--max-tokens" | "--max-steps" | "--choice"
        | "--command-input" | "--env" | "-e" | "--header" | "-H" | "--client-id" | "--cwd"
        | "--read-path" | "--write-path" => return vec![],
        _ => {}
    }
    match words {
        [] => {
            let mut out = list("sessions ls completions doctor");
            #[cfg(windows)]
            {
                out.retain(|name| name != "ls");
                out.extend(list("update uninstall"));
            }
            out.extend(list("mcp plugin plugins skill skills"));
            #[cfg(unix)]
            out.push("--task".into());
            out.extend(list(OPTIONS));
            out
        }
        #[cfg(windows)]
        ["update"] => list("edge check"),
        ["completions"] => list(SHELLS),
        ["sessions" | "ls"] => list("show usage export import search --directory -C --json --help"),
        ["sessions" | "ls", "usage" | "show" | "export"] => local("sessions"),
        ["sessions" | "ls", "import"] => list("@files"),
        ["sessions" | "ls", "usage" | "show" | "export", _] => list("--json"),
        ["sessions" | "ls", "import", ..] => vec![],
        ["sessions" | "ls", ..] => list("--directory -C --json"),
        ["mcp"] => list("add add-json list get remove login logout help"),
        ["mcp", cmd @ ("get" | "remove" | "login" | "logout")] => {
            let mut names = local("servers");
            match *cmd {
                "remove" => names.extend(list("--scope -s")),
                "login" => names.push("--no-browser".into()),
                _ => {}
            }
            names
        }
        ["mcp", "add", ..] => list(
            "--scope -s --transport -t --env -e --header -H --client-id --cwd --network --read-path --write-path --",
        ),
        ["mcp", "add-json", ..] => list("--scope -s --client-secret"),
        ["mcp", "remove", ..] => list("--scope -s"),
        ["mcp", "login", ..] => list("--no-browser"),
        ["plugin" | "plugins"] => list(
            "init new install list details enable disable update uninstall remove validate marketplace help --json",
        ),
        ["plugin" | "plugins", "marketplace"] => list("add list remove update --json"),
        ["plugin" | "plugins", "marketplace", "add"] => list("@dirs"),
        ["plugin" | "plugins", "install" | "i" | "validate"] => list("@files"),
        ["plugin" | "plugins", "validate", ..] => list("--strict --json"),
        ["plugin" | "plugins", "list", ..] => list("--available --json"),
        ["plugin" | "plugins", "init" | "new", ..] => {
            list("--description --author --author-email --json")
        }
        [
            "plugin" | "plugins",
            cmd @ ("details" | "enable" | "disable" | "update" | "uninstall" | "remove"),
        ] => {
            let mut names = local("plugins");
            if *cmd == "disable" {
                names.push("--all".into())
            }
            names
        }
        ["plugin" | "plugins", ..] => list("--json"),
        ["doctor" | "--doctor", ..] => list("--json --live-mcp --help"),
        ["--configured-providers" | "--list-providers", ..] => list("--json"),
        [first, ..] if first.starts_with('-') => list(OPTIONS),
        _ => vec![],
    }
}

// Read only regular local files. A project's .mcp.json may be untrusted.
fn json(path: &Path) -> Value {
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() < 4 * 1024 * 1024) {
        return Value::Null;
    }
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn local(kind: &str) -> Vec<String> {
    let Ok(home) = sessions::data_dir() else {
        return vec![];
    };
    let mut out = Vec::new();
    if matches!(kind, "plugins" | "sessions" | "skills") {
        for entry in fs::read_dir(home.join(kind))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let Ok(ty) = entry.file_type() else { continue };
            let name = if kind == "sessions"
                && ty.is_file()
                && path.extension().is_some_and(|ext| ext == "jsonl")
            {
                path.file_stem()
            } else if kind != "sessions" && ty.is_dir() {
                path.file_name()
            } else {
                None
            };
            if let Some(name) = name.and_then(|n| n.to_str()) {
                out.push(name.to_owned())
            }
        }
    } else {
        let data = json(&home.join("config.json"));
        if kind == "models" {
            for connection in [&data, &data["connection"]] {
                for row in std::iter::once(connection).chain(
                    connection["providers"]
                        .as_object()
                        .into_iter()
                        .flat_map(|m| m.values()),
                ) {
                    if let Some(model) = row["model"].as_str() {
                        out.push(model.to_owned())
                    }
                }
            }
        } else {
            let mut keys = |map: &Value| {
                if let Some(obj) = map.as_object() {
                    out.extend(obj.keys().cloned())
                }
            };
            keys(&data["mcp_servers"]);
            keys(&data["extensions"]["mcp_servers"]);
            keys(&json(Path::new(".mcp.json"))["mcpServers"]);
            if let Ok(dir) = env::current_dir() {
                let key = crate::routines::extensions::workspace_key(&dir);
                for root in [&data, &data["extensions"]] {
                    keys(&root["workspace_mcp_servers"][&key])
                }
            }
        }
    }
    out.retain(|s| {
        !s.is_empty()
            && !s.starts_with(['-', '@', '.'])
            && s.chars()
                .all(|c| c.is_alphanumeric() || "_-./:@+".contains(c))
    });
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contexts() {
        assert!(candidates(&[]).contains(&"--resume".into()));
        assert!(candidates(&[]).contains(&"mcp".into()));
        assert!(candidates(&["mcp", "add", "-t"]).contains(&"stdio".into()));
        assert!(candidates(&["--provider"]).contains(&"chatgpt-plan".into()));
        assert_eq!(candidates(&["sessions", "import"]), ["@files"]);
        assert!(candidates(&["mcp", "add", "--"]).is_empty());
        assert_eq!(candidates(&["completions"]), list(SHELLS));
    }
}
