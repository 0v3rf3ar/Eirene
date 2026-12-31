//! Only exact, single read requests can cross this boundary. Never invoke a shell.
use super::*;

fn arguments(script: &str) -> Option<Vec<&str>> {
    if script.contains(['\r', '\n']) {
        return None;
    }
    let words = script.split_ascii_whitespace().collect::<Vec<_>>();
    let repo = |s: &str| {
        s.split('/').count() == 2
            && s.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with(['-', '.'])
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
    };
    let number =
        |s: &str| s.parse::<u64>().is_ok_and(|n| n > 0) && s.bytes().all(|b| b.is_ascii_digit());
    match words.as_slice() {
        ["gh", "repo", "view", slug] if repo(slug) => {}
        ["gh", "pr" | "issue" | "run", "list", "-R" | "--repo", slug] if repo(slug) => {}
        [
            "gh",
            "pr" | "issue" | "run",
            "view",
            id,
            "-R" | "--repo",
            slug,
        ] if repo(slug) && number(id) => {}
        [
            "gh",
            "run",
            "view",
            id,
            "-R" | "--repo",
            slug,
            "--log" | "--log-failed",
        ] if repo(slug) && number(id) => {}
        ["gh", "api", path] => {
            let parts = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
            let ["repos", owner, name, rest @ ..] = parts.as_slice() else {
                return None;
            };
            if path.starts_with("//") || !repo(&format!("{owner}/{name}")) {
                return None;
            }
            match rest {
                [] | ["pulls" | "issues" | "commits"] | ["actions", "runs" | "workflows"] => {}
                ["pulls" | "issues", id]
                | ["actions", "runs", id]
                | ["actions", "runs", id, "jobs"]
                    if number(id) => {}
                _ => return None,
            }
        }
        _ => return None,
    }
    Some(words[1..].to_vec())
}

pub(super) fn executable() -> Option<PathBuf> {
    #[cfg(unix)]
    let paths = ["/usr/bin/gh", "/opt/homebrew/bin/gh", "/usr/local/bin/gh"];
    #[cfg(windows)]
    let paths = [r"C:\Program Files\GitHub CLI\gh.exe"];
    paths.into_iter().map(PathBuf::from).find(|p| p.is_file())
}

pub(super) fn read(script: &str, workspace: &Path) -> Option<Command> {
    let args = arguments(script)?;
    let exe = executable()?.canonicalize().ok()?;
    if exe.starts_with(workspace) {
        return None;
    }
    let mut cmd = Command::new(&exe);
    cmd.current_dir(exe.parent()?).env_clear();
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "SystemRoot",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_CONFIG_DIR",
        "XDG_CONFIG_HOME",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd.env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_PAGER", "cat")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .args(args);
    Some(cmd)
}

#[test]
fn only_fixed_reads() {
    for s in [
        "gh repo view org/repo",
        "gh api repos/org/repo/actions/runs",
        "gh run view 32 -R org/repo --log-failed",
    ] {
        assert!(arguments(s).is_some())
    }
    for s in [
        "gh auth token",
        "gh api //repos/a/b",
        "gh api repos/org/repo -X DELETE",
        "gh pr view 1 -R a/b;id",
        "gh api repos/../x",
        "gh api repos/a/b/secrets",
        "gh repo view a/b --web",
    ] {
        assert!(arguments(s).is_none())
    }
}
