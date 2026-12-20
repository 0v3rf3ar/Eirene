use crate::{mcp::valid_name, routines::scheduler, sessions, storage};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

type Registry = BTreeMap<String, Value>;

pub struct Catalog {
    pub name: String,
    pub root: PathBuf,
    pub plugin_root: PathBuf,
    pub entries: Vec<Value>,
}

fn error(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn directory() -> io::Result<PathBuf> {
    let dir = sessions::data_dir()?.join("marketplaces");
    fs::create_dir_all(&dir)?;
    dir.canonicalize()
}

fn registry(dir: &Path) -> io::Result<Registry> {
    match fs::read(dir.join("known.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Registry::new()),
        Err(err) => Err(err),
    }
}

fn save(dir: &Path, entries: &Registry) -> io::Result<()> {
    storage::replace(
        &dir.join("known.json"),
        &serde_json::to_vec_pretty(entries)?,
        || Ok(()),
    )
}

fn load(root: PathBuf, expected: Option<&str>) -> io::Result<Catalog> {
    let root = root.canonicalize()?;
    let manifest = [
        ".claude-plugin/marketplace.json",
        ".agents/plugins/marketplace.json",
        ".codex-plugin/marketplace.json",
        ".github/plugin/marketplace.json",
        "marketplace.json",
    ]
    .iter()
    .map(|name| root.join(name))
    .find(|path| path.is_file())
    .ok_or_else(|| error("marketplace.json not found"))?;
    let manifest = manifest.canonicalize()?;
    if !manifest.starts_with(&root) || manifest.metadata()?.len() > 2_000_000 {
        return Err(error("invalid marketplace manifest"));
    }
    let body: Value = serde_json::from_slice(&fs::read(manifest)?)?;
    let name = body["name"]
        .as_str()
        .filter(|name| valid_name(name) && !name.eq_ignore_ascii_case("known.json"))
        .ok_or_else(|| error("marketplace has an invalid name"))?;
    if expected.is_some_and(|expected| expected != name) {
        return Err(error("marketplace name changed"));
    }
    let mut seen = std::collections::HashSet::new();
    let entries = body["plugins"]
        .as_array()
        .ok_or_else(|| error("marketplace needs a plugins array"))?
        .iter()
        .filter(|entry| {
            entry["name"]
                .as_str()
                .is_some_and(|name| valid_name(name) && seen.insert(name))
                && !entry["source"].is_null()
        })
        .cloned()
        .collect();
    let plugin_root = PathBuf::from(body["metadata"]["pluginRoot"].as_str().unwrap_or("."));
    Ok(Catalog {
        name: name.into(),
        root,
        plugin_root,
        entries,
    })
}

fn root(dir: &Path, name: &str, value: &Value) -> io::Result<PathBuf> {
    if !valid_name(name) {
        return Err(error("invalid marketplace name"));
    }
    Ok(value["path"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join(name)))
}

pub fn list() -> io::Result<String> {
    let dir = directory()?;
    let mut rows = Vec::new();
    for (name, record) in registry(&dir)? {
        match load(root(&dir, &name, &record)?, Some(&name)) {
            Ok(catalog) => rows.push(format!("{name} · {} plugins", catalog.entries.len())),
            Err(err) => rows.push(format!("{name} · {err}")),
        }
    }
    Ok(if rows.is_empty() {
        "no marketplaces added".into()
    } else {
        rows.join("\n")
    })
}

pub fn entries() -> io::Result<Vec<(String, String)>> {
    let dir = directory()?;
    let mut rows = vec![(
        crate::bundled_skills::ID.into(),
        crate::bundled_skills::DESCRIPTION.into(),
    )];
    for (name, record) in registry(&dir)? {
        let catalog = load(root(&dir, &name, &record)?, Some(&name))?;
        for entry in catalog.entries {
            let plugin = entry["name"].as_str().unwrap_or_default();
            let description = entry["description"].as_str().unwrap_or_default();
            let id = format!("{plugin}@{name}");
            if id != crate::bundled_skills::ID {
                rows.push((id, description.to_owned()));
            }
        }
    }
    Ok(rows)
}

pub fn browse() -> io::Result<String> {
    Ok(entries()?
        .into_iter()
        .map(|(name, description)| format!("{name} · {description}"))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn git_url(address: &str) -> io::Result<String> {
    let parts = address.split('/').collect::<Vec<_>>();
    if parts.len() == 2 && parts.iter().all(|part| valid_name(part)) {
        return Ok(format!(
            "https://github.com/{}/{}.git",
            parts[0],
            parts[1].trim_end_matches(".git")
        ));
    }
    if let Some(rest) = address.strip_prefix("https://")
        && let Some((host, path)) = rest.split_once('/')
        && !host.is_empty()
        && !path.is_empty()
        && host
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b".-:".contains(&ch))
        && !address
            .bytes()
            .any(|ch| ch.is_ascii_control() || b" @\\?#".contains(&ch))
    {
        return Ok(address.into());
    }
    Err(error(
        "use a local folder, GitHub owner/repository, or HTTPS Git URL",
    ))
}

pub fn clone_source(
    address: &str,
    reference: &str,
    revision: &str,
    target: &Path,
) -> io::Result<()> {
    let url = git_url(address)?;
    if !reference.is_empty()
        && (reference.starts_with('-')
            || !reference
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._/-".contains(&byte)))
    {
        return Err(error("invalid Git branch or tag"));
    }
    if !revision.is_empty()
        && (!matches!(revision.len(), 40 | 64) || !revision.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(error("invalid pinned Git revision"));
    }
    let git = || {
        let mut command = Command::new("git");
        command
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.https.allow=always",
            ])
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        command
    };
    let mut command = git();
    command.args(["clone", "--depth", "1", "--no-local"]);
    if !reference.is_empty() {
        command.args(["--branch", reference]);
    }
    scheduler::checked(
        command.arg("--").arg(&url).arg(target),
        Duration::from_secs(120),
    )?;
    if !revision.is_empty() {
        let head = scheduler::checked(
            git().arg("-C").arg(target).args(["rev-parse", "HEAD"]),
            Duration::from_secs(15),
        )?;
        if !head.eq_ignore_ascii_case(revision) {
            scheduler::checked(
                git()
                    .arg("-C")
                    .arg(target)
                    .args(["fetch", "--depth", "1", "origin", revision]),
                Duration::from_secs(120),
            )?;
            scheduler::checked(
                git()
                    .arg("-C")
                    .arg(target)
                    .args(["checkout", "--detach", "FETCH_HEAD"]),
                Duration::from_secs(30),
            )?;
        }
    }
    Ok(())
}

pub fn add(value: &str) -> io::Result<(String, usize)> {
    let dir = directory()?;
    let lock = storage::private_file()
        .create(true)
        .open(dir.join("known.lock"))?;
    lock.try_lock()?;
    let mut records = registry(&dir)?;
    if value.is_empty() {
        return Err(error("supply a marketplace source"));
    }
    let path = sessions::expand_home(value.into())?;
    if path.is_dir() {
        let catalog = load(path, None)?;
        if records.contains_key(&catalog.name) {
            return Err(error("marketplace is already added"));
        }
        records.insert(
            catalog.name.clone(),
            json!({"source":catalog.root,"path":catalog.root}),
        );
        save(&dir, &records)?;
        return Ok((catalog.name, catalog.entries.len()));
    }
    let (address, reference) = value
        .split_once(" --ref ")
        .or_else(|| value.split_once('#'))
        .or_else(|| {
            (!value.contains("://"))
                .then(|| value.rsplit_once('@'))
                .flatten()
        })
        .unwrap_or((value, ""));
    let stage = dir.join(format!(".catalog-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        clone_source(address, reference, "", &stage)?;
        let catalog = load(stage.clone(), None)?;
        if records.contains_key(&catalog.name) {
            return Err(error("marketplace is already added"));
        }
        let target = dir.join(&catalog.name);
        if target.exists() {
            return Err(error("marketplace cache already exists"));
        }
        fs::rename(&stage, &target)?;
        records.insert(
            catalog.name.clone(),
            json!({"source":git_url(address)?,"ref":reference}),
        );
        if let Err(err) = save(&dir, &records) {
            let _ = fs::rename(&target, &stage);
            return Err(err);
        }
        Ok((catalog.name, catalog.entries.len()))
    })();
    let _ = fs::remove_dir_all(stage);
    result
}

pub fn manage(action: &str, value: &str) -> io::Result<String> {
    if action.is_empty() || action == "list" {
        return list();
    }
    if action == "add" {
        let (name, count) = add(value)?;
        return Ok(format!("added marketplace {name} · {count} plugins"));
    }
    let dir = directory()?;
    let lock = storage::private_file()
        .create(true)
        .open(dir.join("known.lock"))?;
    lock.try_lock()?;
    let mut records = registry(&dir)?;
    match action {
        "remove" | "rm" => {
            if !valid_name(value) {
                return Err(error("supply a marketplace name"));
            }
            let record = records
                .remove(value)
                .ok_or_else(|| error("marketplace not found"))?;
            if record["path"].is_null() && dir.join(value).exists() {
                let retired = dir.join(format!(".retired-{}", uuid::Uuid::new_v4()));
                fs::rename(dir.join(value), &retired)?;
                if let Err(err) = save(&dir, &records) {
                    let _ = fs::rename(&retired, dir.join(value));
                    return Err(err);
                }
                fs::remove_dir_all(retired)?;
            } else {
                save(&dir, &records)?;
            }
            Ok(format!("removed marketplace {value}"))
        }
        "update" | "upgrade" => {
            if !value.is_empty() && !records.contains_key(value) {
                return Err(error("marketplace not found"));
            }
            let mut result = Vec::new();
            for (name, record) in records
                .iter()
                .filter(|(key, _)| value.is_empty() || *key == value)
            {
                let target = root(&dir, name, record)?;
                if record["path"].is_string() {
                    load(target, Some(name))?;
                } else {
                    let stage = dir.join(format!(".catalog-{}", uuid::Uuid::new_v4()));
                    let updated = (|| {
                        clone_source(
                            record["source"]
                                .as_str()
                                .ok_or_else(|| error("marketplace has no source"))?,
                            record["ref"].as_str().unwrap_or_default(),
                            "",
                            &stage,
                        )?;
                        load(stage.clone(), Some(name))?;
                        replace_tree(&stage, &target, &dir, || Ok(()))
                    })();
                    let _ = fs::remove_dir_all(stage);
                    updated?;
                }
                result.push(format!("updated {name}"));
            }
            Ok(if result.is_empty() {
                "no marketplaces added".into()
            } else {
                result.join("\n")
            })
        }
        _ => Err(error(
            "use /plugins marketplace [list | add SOURCE | update [NAME] | remove NAME]",
        )),
    }
}

pub fn replace_tree(
    stage: &Path,
    target: &Path,
    dir: &Path,
    prepare: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let backup = dir.join(format!(".backup-{}", uuid::Uuid::new_v4()));
    let exists = target.exists();
    if exists {
        fs::rename(target, &backup)?;
    }
    let result = prepare().and_then(|()| fs::rename(stage, target));
    if let Err(err) = result {
        if exists {
            fs::rename(&backup, target).map_err(|restore| {
                error(format!(
                    "{err}; previous bundle kept at {}: {restore}",
                    backup.display()
                ))
            })?;
        }
        return Err(err);
    }
    if exists {
        fs::remove_dir_all(backup)?;
    }
    Ok(())
}

pub fn resolve(source: &str, stage: &Path) -> io::Result<Option<(PathBuf, Value, String)>> {
    let (wanted, market) = source
        .split_once('@')
        .map_or((source, None), |(name, market)| (name, Some(market)));
    if !valid_name(wanted) || market.is_some_and(|name| !valid_name(name)) {
        return Ok(None);
    }
    let dir = directory()?;
    let records = registry(&dir)?;
    if market.is_some_and(|market| !records.contains_key(market)) {
        return Err(error("marketplace not found"));
    }
    let mut matches = Vec::new();
    for (name, record) in records
        .iter()
        .filter(|(key, _)| market.is_none_or(|market| *key == market))
    {
        let catalog = load(root(&dir, name, record)?, Some(name));
        let catalog = match catalog {
            Ok(catalog) => catalog,
            Err(err) if market.is_some() => return Err(err),
            Err(_) => continue,
        };
        if let Some(entry) = catalog
            .entries
            .iter()
            .find(|entry| entry["name"] == wanted)
            .cloned()
        {
            matches.push((catalog, entry));
        }
    }
    if matches.len() > 1 {
        return Err(error(
            "plugin is in several marketplaces, use NAME@MARKETPLACE",
        ));
    }
    let Some((catalog, entry)) = matches.pop() else {
        return if market.is_some() {
            Err(error("plugin not found in marketplace"))
        } else {
            Ok(None)
        };
    };
    let def = &entry["source"];
    let (root, relative) = if let Some(path) = def.as_str().or_else(|| {
        (def["source"] == "local" || def["source"].is_null())
            .then(|| def["path"].as_str())
            .flatten()
    }) {
        (catalog.root.clone(), catalog.plugin_root.join(path))
    } else {
        let address = match def["source"].as_str() {
            Some("github") => def["repo"].as_str(),
            Some("url" | "git-subdir") => def["url"].as_str().or(def["repo"].as_str()),
            _ => None,
        }
        .ok_or_else(|| error("unsupported marketplace plugin source"))?;
        let clone = stage.join("source");
        clone_source(
            address,
            def["ref"].as_str().unwrap_or_default(),
            def["sha"].as_str().unwrap_or_default(),
            &clone,
        )?;
        (
            clone.canonicalize()?,
            PathBuf::from(def["path"].as_str().unwrap_or(".")),
        )
    };
    let path = root.join(relative).canonicalize()?;
    if !path.starts_with(&root) || !path.is_dir() {
        return Err(error("plugin directory leaves its source repository"));
    }
    Ok(Some((path, entry, format!("{wanted}@{}", catalog.name))))
}

pub fn same_tree(left: &Path, right: &Path) -> io::Result<bool> {
    use std::io::Read;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let first = fs::symlink_metadata(left)?;
    let second = match fs::symlink_metadata(right) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    if first.is_dir() && second.is_dir() {
        let names = |path| {
            fs::read_dir(path)?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<io::Result<std::collections::BTreeSet<_>>>()
        };
        let a = names(left)?;
        let b = names(right)?;
        if a != b {
            return Ok(false);
        }
        for name in a {
            if !same_tree(&left.join(&name), &right.join(&name))? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if !(first.is_file() && second.is_file()) || first.len() != second.len() || {
        #[cfg(unix)]
        {
            first.permissions().mode() & 0o111 != second.permissions().mode() & 0o111
        }
        #[cfg(windows)]
        {
            false
        }
    } {
        return Ok(false);
    }
    let mut a = fs::File::open(left)?;
    let mut b = fs::File::open(right)?;
    let mut remaining = first.len();
    let mut first_buffer = [0u8; 8192];
    let mut second_buffer = [0u8; 8192];
    while remaining > 0 {
        let count = remaining.min(8192) as usize;
        a.read_exact(&mut first_buffer[..count])?;
        b.read_exact(&mut second_buffer[..count])?;
        if first_buffer[..count] != second_buffer[..count] {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}

pub fn find_or_add(source: &str) -> io::Result<String> {
    let path = sessions::expand_home(source.into())?.canonicalize().ok();
    let url = git_url(source).ok();
    for (name, record) in registry(&directory()?)? {
        if name == source
            || path.as_ref().is_some_and(|p| record["path"] == json!(p))
            || url.as_ref().is_some_and(|u| record["source"] == *u)
        {
            return Ok(name);
        }
    }
    Ok(add(source)?.0)
}

pub fn list_json() -> io::Result<Value> {
    let dir = directory()?;
    let mut rows = Vec::new();
    for (name, record) in registry(&dir)? {
        let path = root(&dir, &name, &record)?;
        let mut row = json!({"name":name,"installLocation":path});
        if record["path"].is_string() {
            row["source"] = json!("directory");
            row["path"] = json!(path);
        } else {
            row["source"] = json!("git");
            row["url"] = record["source"].clone();
        }
        rows.push(row);
    }
    Ok(Value::Array(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_git_transports_that_can_launch_helpers() {
        assert_eq!(
            git_url("owner/repo").unwrap(),
            "https://github.com/owner/repo.git"
        );
        assert!(git_url("ext::helper").is_err());
        assert!(git_url("file:///tmp/checkout").is_err());
        assert!(git_url("https://user@host.example/repo").is_err());
    }
}
