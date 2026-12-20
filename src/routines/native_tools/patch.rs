//! Accept Git unified diffs and Codex-style context patches through the same
//! checked Git executor. The latter are converted in memory, then both forward
//! and reverse path listings are revalidated before any file is modified.
use super::{
    Command, Duration, Instant, Path, PathBuf, error, extensions, files, fs, io, scheduler,
};
use std::collections::BTreeSet;
use std::fmt::Write as _;

// 'git apply' runs as an internal file operation even when shell tools are
// disabled. Do not select an executable supplied by the workspace.
pub(super) fn git(workspace: &Path) -> io::Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .chain(["/usr/bin".into(), "/bin".into()])
        .filter_map(|dir| {
            dir.join(if cfg!(windows) { "git.exe" } else { "git" })
                .canonicalize()
                .ok()
        })
        .find(|path| path.is_file() && !path.starts_with(workspace))
        .ok_or_else(|| error("A Git executable outside the workspace is required"))
}

fn patch_command(
    workspace: &Path,
    patch: &str,
    args: &[&str],
    remaining: Duration,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    if patch.is_empty() || patch.len() > 4 * 1024 * 1024 {
        return Err(error("patch must contain up to 4 MiB of unified diff text"));
    }
    let git = git(workspace)?;
    // Treat the workspace as the root even when it sits inside another repository.
    let mut command = Command::new(git);
    command
        .current_dir(workspace)
        .env_clear()
        .env("GIT_DIR", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["apply", "--whitespace=nowarn"])
        .args(args)
        .arg("-");
    let input = extensions::private_input(patch.as_bytes())?;
    let output =
        scheduler::capture_limited(&mut command, remaining, input, 256 * 1024, cancel, None)?;
    if !output.status.success() {
        return Err(error(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    if output.stdout.len() == 256 * 1024 {
        return Err(error("patch path listing exceeds the output limit"));
    }
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

pub(crate) fn patch_paths(
    workspace: &Path,
    patch: &str,
    remaining: Duration,
) -> io::Result<Vec<String>> {
    if custom(patch) {
        return parse(workspace, patch).map(|p| p.paths.into_iter().collect());
    }
    for line in patch.lines() {
        if line.starts_with("old mode ")
            || line.starts_with("new mode ")
            || line
                .strip_prefix("new file mode ")
                .is_some_and(|mode| mode != "100644")
            || line
                .strip_prefix("deleted file mode ")
                .is_some_and(|mode| mode != "100644")
            || line == "GIT binary patch"
        {
            return Err(error("apply_patch accepts text changes to regular files"));
        }
    }
    let deadline = Instant::now() + remaining;
    let mut paths = std::collections::BTreeSet::new();
    for args in [
        &["--numstat", "-z"][..],
        &["--numstat", "-z", "--reverse"][..],
    ] {
        let stats = patch_command(
            workspace,
            patch,
            args,
            deadline.saturating_duration_since(Instant::now()),
            None,
        )?;
        for row in stats.split_terminator('\0') {
            let path = row
                .splitn(3, '\t')
                .nth(2)
                .ok_or_else(|| error("invalid patch path"))?;
            let relative = Path::new(path);
            if relative
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
                || crate::workspace_path::resolve(workspace, path, true)?
                    != workspace.join(relative)
            {
                return Err(error(format!("invalid or indirect patch path: {path}")));
            }
            match fs::symlink_metadata(workspace.join(relative)) {
                Ok(metadata) if !metadata.is_file() => {
                    return Err(error(format!(
                        "patch path must name a regular file: {path}"
                    )));
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
            paths.insert(path.to_owned());
        }
    }
    if paths.is_empty() || paths.len() > 50 {
        return Err(error("patch must affect one to 50 workspace paths"));
    }
    Ok(paths.into_iter().collect())
}

pub(crate) fn preview_patch(
    workspace: &Path,
    patch: &str,
    deadline: Instant,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    if custom(patch) {
        parse(workspace, patch)?.unified(workspace, deadline, cancel)
    } else {
        Ok(patch.to_owned())
    }
}

pub(super) fn apply(
    workspace: &Path,
    patch: &str,
    remaining: Duration,
    cancel: Option<&crate::cancellation::Cancellation>,
) -> io::Result<String> {
    let deadline = Instant::now() + remaining;
    let generated;
    let patch = if custom(patch) {
        generated = parse(workspace, patch)?.unified(workspace, deadline, cancel)?;
        generated.as_str()
    } else {
        patch
    };
    let paths = patch_paths(
        workspace,
        patch,
        deadline.saturating_duration_since(Instant::now()),
    )?;
    patch_command(
        workspace,
        patch,
        &[],
        deadline.saturating_duration_since(Instant::now()),
        cancel,
    )?;
    Ok(format!("Applied patch to {} paths", paths.len()))
}

fn custom(patch: &str) -> bool {
    patch.trim_start().starts_with("*** Begin Patch")
}

enum Operation {
    Add,
    Delete,
    Update,
}

struct FilePatch<'a> {
    path: String,
    operation: Operation,
    destination: Option<String>,
    lines: Vec<&'a str>,
}

struct Patch<'a> {
    files: Vec<FilePatch<'a>>,
    paths: BTreeSet<String>,
}

fn target(workspace: &Path, name: &str, paths: &mut BTreeSet<String>) -> io::Result<String> {
    let canonical = crate::workspace_path::resolve(workspace, name, true)?;
    // Applying a deletion or move to the target of an alias would leave
    // the requested name untouched and destroy a different file.
    if canonical != crate::workspace_path::candidate(workspace, name)? {
        return Err(error(format!(
            "{name}: patch requires a direct path. Use {} or edit the file through its alias.",
            canonical.display()
        )));
    }
    let relative = canonical
        .strip_prefix(workspace)
        .map_err(io::Error::other)?;
    let path = relative
        .to_str()
        .filter(|s| !s.chars().any(char::is_control))
        .ok_or_else(|| error("Patch paths must be printable UTF-8"))?;
    if !paths.insert(path.to_owned()) {
        return Err(error(format!(
            "{path}: give all changes for each file in one section"
        )));
    }
    if paths.len() > 50 {
        return Err(error("A patch can affect up to 50 paths"));
    }
    Ok(path.to_owned())
}

fn parse<'a>(workspace: &Path, text: &'a str) -> io::Result<Patch<'a>> {
    if text.len() > files::MAX_EDIT_BYTES || text.contains('\0') {
        return Err(error("Expected up to 4 MiB of text patch data"));
    }
    let mut lines = text.trim().lines().peekable();
    if lines.next() != Some("*** Begin Patch") || lines.next_back() != Some("*** End Patch") {
        return Err(error(
            "Expected *** Begin Patch and *** End Patch on their own lines",
        ));
    }
    let mut files = Vec::new();
    let mut paths = BTreeSet::new();
    while let Some(header) = lines.next() {
        let (operation, name) = if let Some(name) = header.strip_prefix("*** Add File: ") {
            (Operation::Add, name)
        } else if let Some(name) = header.strip_prefix("*** Update File: ") {
            (Operation::Update, name)
        } else if let Some(name) = header.strip_prefix("*** Delete File: ") {
            (Operation::Delete, name)
        } else {
            return Err(error(
                "Expected an Add File, Update File or Delete File patch header",
            ));
        };
        let path = target(workspace, name, &mut paths)?;
        let destination = if matches!(operation, Operation::Update)
            && let Some(name) = lines
                .peek()
                .and_then(|line| line.strip_prefix("*** Move to: "))
        {
            lines.next();
            Some(target(workspace, name, &mut paths)?)
        } else {
            None
        };
        let mut body = Vec::new();
        while let Some(line) =
            lines.next_if(|line| !line.starts_with("*** ") || *line == "*** End of File")
        {
            body.push(line);
        }
        files.push(FilePatch {
            path,
            operation,
            destination,
            lines: body,
        });
    }
    if files.is_empty() {
        return Err(error("Patch contains no file operations"));
    }
    Ok(Patch { files, paths })
}

impl Patch<'_> {
    fn unified(
        self,
        workspace: &Path,
        deadline: Instant,
        cancel: Option<&crate::cancellation::Cancellation>,
    ) -> io::Result<String> {
        let mut diff = String::new();
        let check = || {
            if let Some(cancel) = cancel {
                cancel.check()?;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Patch preparation timed out",
                ));
            }
            Ok(())
        };
        for file in self.files {
            check()?;
            let path = &file.path;
            let destination = file.destination.as_deref().unwrap_or(path);
            let from = serde_json::to_string(&format!("a/{path}"))?;
            let to = serde_json::to_string(&format!("b/{destination}"))?;
            writeln!(diff, "diff --git {from} {to}").unwrap();
            let old = if matches!(file.operation, Operation::Add) {
                String::new()
            } else {
                let target = workspace.join(path);
                let bytes = files::parent(workspace, &target, false, false)
                    .and_then(|dir| {
                        files::read_at(&dir, target.file_name().unwrap(), files::MAX_EDIT_BYTES)
                    })
                    .map_err(|err| error(format!("{path}: {err}")))?;
                if bytes.contains(&0) {
                    return Err(error(format!("{path}: expected text, found binary data")));
                }
                String::from_utf8(bytes).map_err(io::Error::other)?
            };
            let (after, from, to) = match file.operation {
                Operation::Add => {
                    let mut new = String::new();
                    for line in file.lines {
                        let text = line.strip_prefix('+').ok_or_else(|| {
                            error(format!("{path}: every added line must start with +"))
                        })?;
                        writeln!(new, "{text}").unwrap();
                    }
                    diff.push_str("new file mode 100644\n");
                    (new, "/dev/null".to_owned(), to)
                }
                Operation::Delete => {
                    if !file.lines.is_empty() {
                        return Err(error(format!("{path}: Delete File takes no content")));
                    }
                    diff.push_str("deleted file mode 100644\n");
                    (String::new(), from, "/dev/null".to_owned())
                }
                Operation::Update => {
                    let new = update(&old, &file.lines, check)
                        .map_err(|err| io::Error::new(err.kind(), format!("{path}: {err}")))?;
                    if let Some(destination) = &file.destination {
                        writeln!(
                            diff,
                            "rename from {}\nrename to {}",
                            serde_json::to_string(path)?,
                            serde_json::to_string(destination)?
                        )
                        .unwrap();
                    } else if new == old {
                        return Err(error(format!("{path}: patch leaves the file unchanged")));
                    }
                    (new, from, to)
                }
            };
            if old != after {
                writeln!(diff, "--- {from}\n+++ {to}").unwrap();
                hunk(&mut diff, &old, &after);
            }
            if diff.len() > files::MAX_EDIT_BYTES {
                return Err(error(
                    "Expanded diff exceeds 4 MiB. Split it into smaller changes.",
                ));
            }
        }
        Ok(diff)
    }
}

fn without_eol(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Search in linear time even when a long repeated block almost matches.
/// The prefix table includes overlapping occurrences, which are ambiguous.
fn locate(
    source: &[&str],
    needle: &[&str],
    cursor: usize,
    eof: bool,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<usize> {
    if needle.is_empty() {
        return Ok(source.len());
    }
    let mut prefix = vec![0; needle.len()];
    let advance = |table: &[usize], mut size: usize, line: &str| {
        while size > 0 && needle[size] != line {
            size = table[size - 1];
        }
        size + usize::from(needle[size] == line)
    };
    for (index, line) in needle.iter().enumerate().skip(1) {
        if index.is_multiple_of(1024) {
            check()?;
        }
        prefix[index] = advance(&prefix, prefix[index - 1], line);
    }
    let start = if eof {
        source.len().saturating_sub(needle.len()).max(cursor)
    } else {
        cursor
    };
    let mut first = None;
    let mut matched = 0;
    for (index, line) in source.iter().enumerate().skip(start) {
        if index.is_multiple_of(1024) {
            check()?;
        }
        matched = advance(&prefix, matched, without_eol(line));
        if matched == needle.len() {
            let offset = index + 1 - matched;
            if let Some(first) = first {
                return Err(error(format!(
                    "Ambiguous hunk at lines {} and {}. Include more unique context.",
                    first + 1,
                    offset + 1
                )));
            }
            first = Some(offset);
            matched = prefix[matched - 1];
        }
    }
    first.ok_or_else(|| {
        error(
            "Hunk did not match. Read the current lines and include exact indentation and context.",
        )
    })
}

/// Context in each hunk must identify a unique range in the remaining
/// source. A section heading can advance the search, never authorize a miss.
fn update(source: &str, body: &[&str], check: impl Fn() -> io::Result<()>) -> io::Result<String> {
    let original = source.split_inclusive('\n').collect::<Vec<_>>();
    let mut result = String::new();
    let mut cursor = 0;
    let mut body = body.iter().copied().peekable();
    let eol = if source.contains("\r\n") && !source.split("\r\n").any(|line| line.contains('\n')) {
        "\r\n"
    } else {
        "\n"
    };
    while body.peek().is_some() {
        check()?;
        while let Some(heading) = body.next_if(|s| s.starts_with("@@")) {
            let label = heading.trim_start_matches('@').trim();
            if label.is_empty() {
                continue;
            }
            let Some(index) = original[cursor..]
                .iter()
                .position(|line| line.trim() == label)
            else {
                return Err(error(
                    "Section heading was not found. Use an exact source line or a bare @@ with more context.",
                ));
            };
            let next = cursor + index + 1;
            result.extend(original[cursor..next].iter().copied());
            cursor = next;
        }
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut eof = false;
        while let Some(line) = body.next_if(|s| !s.starts_with("@@")) {
            if line == "*** End of File" {
                if body.peek().is_some() {
                    return Err(error("End of File must terminate an update section"));
                }
                eof = true;
                break;
            }
            if let Some(removed) = line.strip_prefix('-') {
                before.push(removed);
            } else if let Some(added) = line.strip_prefix('+') {
                after.push((added, None));
            } else if let Some(context) = line
                .strip_prefix(' ')
                .or_else(|| line.is_empty().then_some(""))
            {
                after.push((context, Some(before.len())));
                before.push(context);
            } else {
                return Err(error(
                    "Prefix each hunk line with a space for context, - to remove, or + to add",
                ));
            }
        }
        if before
            .iter()
            .copied()
            .eq(after.iter().map(|(line, _)| *line))
        {
            return Err(error("Each @@ hunk must contain a change"));
        }
        let start = locate(&original, &before, cursor, eof, &check)?;
        result.extend(original[cursor..start].iter().copied());
        cursor = start + before.len();
        let added_at_end = after.last().is_some_and(|(_, index)| index.is_none());
        for (text, index) in after {
            if !result.is_empty() && !result.ends_with('\n') {
                result.push_str(eol);
            }
            if let Some(index) = index {
                result.push_str(original[start + index]);
            } else {
                result.push_str(text);
                result.push_str(eol);
            }
        }
        if added_at_end && cursor == original.len() && !source.is_empty() && !source.ends_with('\n')
        {
            result.truncate(result.len() - eol.len());
        }
    }
    result.extend(original[cursor..].iter().copied());
    Ok(result)
}

fn hunk(diff: &mut String, before: &str, after: &str) {
    let left = before.split_inclusive('\n').collect::<Vec<_>>();
    let right = after.split_inclusive('\n').collect::<Vec<_>>();
    let prefix = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let suffix = left[prefix..]
        .iter()
        .rev()
        .zip(right[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let start = prefix.saturating_sub(3);
    let tail = suffix.saturating_sub(3);
    let old_count = left.len() - start - tail;
    let new_count = right.len() - start - tail;
    writeln!(
        diff,
        "@@ -{},{old_count} +{},{new_count} @@",
        start + usize::from(old_count != 0),
        start + usize::from(new_count != 0)
    )
    .unwrap();
    let mut push = |marker: char, lines: &[&str]| {
        for line in lines {
            diff.push(marker);
            diff.push_str(line);
            if !line.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
        }
    };
    push(' ', &left[start..prefix]);
    push('-', &left[prefix..left.len() - suffix]);
    push('+', &right[prefix..right.len() - suffix]);
    push(' ', &left[left.len() - suffix..left.len() - tail]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletion_and_insertion_preserve_untouched_lines() {
        let changed = update(
            "first\r\nsecond\nthird\r\nlast",
            &["@@", " first", "-second", "+replacement", " third", "-last"],
            || Ok(()),
        )
        .unwrap();
        assert_eq!(changed, "first\r\nreplacement\nthird\r\n");
        assert_eq!(
            update("first", &["@@", "+last"], || Ok(())).unwrap(),
            "first\nlast"
        );
        assert_eq!(
            update("first\nlast", &["@@", "-last"], || Ok(())).unwrap(),
            "first\n"
        );
    }

    #[test]
    fn overlapping_hunk_matches_are_ambiguous_unless_anchored() {
        let lines = ["x\n", "x\n", "x\n"];
        assert!(locate(&lines, &["x", "x"], 0, false, || Ok(())).is_err());
        assert_eq!(locate(&lines, &["x", "x"], 0, true, || Ok(())).unwrap(), 1);
        assert_eq!(locate(&lines, &["x", "x"], 1, false, || Ok(())).unwrap(), 1);
        let long = vec!["x"; 8192];
        assert!(locate(&long, &long, 0, false, || Err(error("cancelled"))).is_err());
    }

    #[test]
    fn exact_sections_preserve_endings_and_allow_explicit_eof() {
        let source = "start\r\none\r\nmiddle\r\none\r\nend";
        let result = update(
            source,
            &["@@ middle", "-one", "+two", " end", "*** End of File"],
            || Ok(()),
        )
        .unwrap();
        assert_eq!(result, "start\r\none\r\nmiddle\r\ntwo\r\nend");
        let mut diff = String::new();
        hunk(&mut diff, source, &result);
        assert!(diff.contains("-one\r\n+two\r\n end\n\\ No newline at end of file"));
    }

    #[test]
    fn missing_ambiguous_malformed_or_unchanged_hunks_fail_closed() {
        for hunk in [
            &["@@", "-x", "+y"][..],
            &["@@", "-X", "+y"][..],
            &["@@", "-x", "+x"][..],
            &["@@", "x", "+y"][..],
            &["@@ heading", "-x", "+y"][..],
        ] {
            assert!(update("x\nx\n", hunk, || Ok(())).is_err(), "{hunk:?}");
        }
    }

    #[test]
    fn hunk_indices_handle_add_delete_and_shared_context() {
        for (before, after, header) in [
            ("", "new\n", "@@ -0,0 +1,1 @@"),
            ("gone\n", "", "@@ -1,1 +0,0 @@"),
            (
                "a\nb\nc\nd\ne\nf\ng\nh\ni\n",
                "a\nb\nc\nd\nE\nf\ng\nh\ni\n",
                "@@ -2,7 +2,7 @@",
            ),
        ] {
            let mut diff = String::new();
            hunk(&mut diff, before, after);
            assert!(diff.starts_with(header), "{diff}");
        }
    }
}
