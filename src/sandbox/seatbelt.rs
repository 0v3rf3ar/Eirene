use super::*;

fn seatbelt_escape(path: &Path) -> io::Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::other("sandbox path must be UTF-8"))?;
    if text.chars().any(char::is_control) {
        return Err(io::Error::other("control character in sandbox path"));
    }
    Ok(text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn rule(out: &mut String, operation: &str, path: &Path) -> io::Result<()> {
    out.push_str(&format!(
        "({operation} (subpath \"{}\"))\n",
        seatbelt_escape(path)?
    ));
    Ok(())
}

// Protect the named entry even before it exists, and the destination of
// existing aliases. A dangling alias must not silently lose its protection.
fn protect(out: &mut String, operation: &str, path: &Path) -> io::Result<()> {
    rule(out, operation, path)?;
    match path.symlink_metadata() {
        Ok(_) => {
            let actual = path.canonicalize()?;
            if actual != path {
                rule(out, operation, &actual)?;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    Ok(())
}

pub(super) fn profile(
    workspace: &Path,
    data: &Path,
    home: Option<&Path>,
    writable: bool,
    network: bool,
    grants: Option<Grants<'_>>,
) -> io::Result<String> {
    let mut policy = String::from(
        "(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write-data (literal \"/dev/null\"))\n",
    );
    if !network {
        policy.push_str("(deny network*)\n");
    }
    if writable {
        rule(&mut policy, "allow file-write*", workspace)?;
    }
    if let Some(grants) = grants {
        // Helpers need their runtime and explicitly granted files, not
        // access to every user document readable by the host shell.
        // Restrict filesystem paths, not anonymous runtime objects (including
        // inherited pipes). dyld also reads shared caches outside /System.
        policy.push_str("(deny file-read-data (subpath \"/\"))\n");
        // macOS shell startup reads the root directory. Match only that
        // directory, leaving all descendants subject to the grants below.
        policy.push_str("(allow file-read-data (literal \"/\"))\n");
        for root in [
            "/System",
            "/usr",
            "/bin",
            "/sbin",
            "/Library",
            "/opt/homebrew",
            "/private/etc",
            "/private/var/db/dyld",
            "/private/preboot/Cryptexes/OS/System/Library/dyld",
            "/dev",
        ] {
            rule(&mut policy, "allow file-read-data", Path::new(root))?;
        }
        rule(&mut policy, "allow file-read-data", workspace)?;
        for (path, write) in grants
            .reads
            .iter()
            .map(|p| (p, false))
            .chain(grants.writes.iter().map(|p| (p, true)))
        {
            let path = path.canonicalize()?;
            if path.starts_with(data) || data.starts_with(&path) {
                return Err(io::Error::other("protected eirene data in helper grant"));
            }
            rule(&mut policy, "allow file-read-data", &path)?;
            if write {
                rule(&mut policy, "allow file-write*", &path)?;
            }
        }
    }
    // Place protected paths after all grants so they take precedence.
    if managed_worktree(workspace, data) {
        policy.push_str(&format!("(deny file-read* file-write* (require-all (subpath \"{}\") (require-not (subpath \"{}\"))))\n",
            seatbelt_escape(data)?, seatbelt_escape(workspace)?));
    } else {
        rule(&mut policy, "deny file-read* file-write*", data)?;
    }
    for name in WORKSPACE_METADATA {
        protect(&mut policy, "deny file-write*", &workspace.join(name))?;
    }
    if let Some(home) = home {
        for name in SENSITIVE_HOME {
            protect(&mut policy, "deny file-read* file-write*", &home.join(name))?;
        }
    }
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn boundaries() -> io::Result<()> {
        let root = env::temp_dir()
            .canonicalize()?
            .join(uuid::Uuid::new_v4().to_string());
        let work = root.join("quoted \"workspace\"");
        let data = root.join("data");
        let secret = root.join("private");
        for path in [&work, &data, &secret] {
            fs::create_dir_all(path)?;
        }
        symlink(&secret, root.join(".ssh"))?;
        let read = profile(&work, &data, Some(&root), false, false, None)?;
        assert!(read.contains("(deny network*)"));
        assert!(!read.contains("(allow file-write*"));
        assert!(read.contains(&seatbelt_escape(&secret)?));
        assert!(read.contains(&seatbelt_escape(&work.join(".git"))?));
        assert!(seatbelt_escape(Path::new("/bad\npath")).is_err());
        let write = profile(&work, &data, None, true, true, None)?;
        assert!(!write.contains("(deny network*)"));
        assert!(write.contains(&format!(
            "(allow file-write* (subpath \"{}\"))",
            seatbelt_escape(&work)?
        )));
        assert!(!write.contains("(subpath \"/private/tmp\")"));
        let helper = |paths: &[PathBuf]| {
            profile(
                &work,
                &data,
                None,
                false,
                false,
                Some(Grants {
                    reads: &[],
                    writes: paths,
                }),
            )
        };
        assert!(helper(std::slice::from_ref(&data)).is_err());
        let restricted = helper(std::slice::from_ref(&secret))?;
        assert!(restricted.contains(
            "(deny file-read-data (subpath \"/\"))\n(allow file-read-data (literal \"/\"))"
        ));
        assert!(!restricted.contains("(allow file-read-data (subpath \"/\"))"));
        assert!(!restricted.contains("(allow file-read-data (subpath \"/private\"))"));
        fs::remove_dir_all(root)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn helper_grants_are_enforced() -> io::Result<()> {
        let root = env::temp_dir()
            .canonicalize()?
            .join(uuid::Uuid::new_v4().to_string());
        let work = root.join("work");
        fs::create_dir_all(&work)?;
        let grant = root.join("granted");
        fs::write(&grant, "yes")?;
        fs::write(root.join("other"), "private")?;
        let output = helper(&work, &work, false, &[], &[grant.clone()], &[], false)?
            .args([
                "/bin/sh",
                "-ec",
                r#"
                test "$(cat ../granted)" = yes
                if cat ../other; then exit 1; fi
                if touch denied; then exit 1; fi
                printf done > ../granted
            "#,
            ])
            .output()?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(fs::read_to_string(grant)?, "done");
        fs::remove_dir_all(root)
    }
}
