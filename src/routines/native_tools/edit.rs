//! Exact text editing. A near match is a diagnostic only, never permission to
//! change a different range. Batch and single-file edits have identical rules.
use super::{File, Path, PathBuf, Value, error, files, io};
use files::MAX_EDIT_BYTES;
use std::collections::BTreeMap;

fn field<'a>(args: &'a Value, key: &str) -> io::Result<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| error(format!("Expected {key}")))
}

pub(crate) struct Review(BTreeMap<PathBuf, Option<Vec<u8>>>);

fn read_source(workspace: &Path, path: &Path, full: bool) -> io::Result<Option<Vec<u8>>> {
    match files::parent(workspace, path, full, false)
        .and_then(|dir| files::read_at(&dir, path.file_name().unwrap(), MAX_EDIT_BYTES))
    {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

impl Review {
    pub(crate) fn verify(&self, workspace: &Path, full: bool) -> io::Result<()> {
        for (path, before) in &self.0 {
            if read_source(workspace, path, full)? != *before {
                return Err(error(format!(
                    "{} changed during approval. Review the edit again.",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

pub(crate) fn preview_edit(
    workspace: &Path,
    tool: &str,
    args: &Value,
    full: bool,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<(Review, Vec<Value>)> {
    let mut sources = BTreeMap::new();
    let mut changes = Vec::new();
    let mut record = |path: PathBuf, before: Option<Vec<u8>>, after: &str| -> io::Result<()> {
        let label = path.strip_prefix(workspace).unwrap_or(&path);
        changes.push(
            crate::tool_cards::file_change(label, before.as_deref(), after.as_bytes())
                .ok_or_else(|| error("Cannot preview a non-UTF-8 file"))?,
        );
        sources.insert(path, before);
        Ok(())
    };
    if tool == "edit_files" {
        for (path, entry) in stage_batch(workspace, args, check)? {
            record(path, Some(entry.before), &entry.after)?;
        }
    } else {
        check()?;
        let input = field(args, "path")?;
        let path = crate::workspace_path::resolve_tool(workspace, input, true, full)?;
        let before = read_source(workspace, &path, full)?;
        if tool == "edit_file" {
            let bytes = before
                .as_deref()
                .ok_or_else(|| error(format!("{input} does not exist. Use write to create it.")))?;
            let (after, _) = replace(
                std::str::from_utf8(bytes).map_err(io::Error::other)?,
                args,
                false,
            )?;
            record(path, before, &after)?;
        } else {
            record(path, before, write_content(args)?)?;
        }
    }
    Ok((Review(sources), changes))
}

fn write_content(args: &Value) -> io::Result<&str> {
    let contents = field(args, "content")?;
    if contents.len() > MAX_EDIT_BYTES {
        return Err(error("File content exceeds the 4 MiB limit"));
    }
    Ok(contents)
}

pub(super) fn write(
    workspace: &Path,
    args: &Value,
    full: bool,
    editing: bool,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<String> {
    let input = field(args, "path")?;
    let path = crate::workspace_path::resolve_tool(workspace, input, true, full)?;
    let name = path
        .file_name()
        .ok_or_else(|| error("Expected a file path"))?;
    let label = path.strip_prefix(workspace).unwrap_or(&path).display();
    let content = if editing {
        None
    } else {
        Some(write_content(args)?.as_bytes())
    };
    check()?;
    let update = (|| {
        let dir = files::parent(workspace, &path, full, !editing)?;
        if let Some(content) = content {
            files::write_at(&dir, name, content)?;
            return Ok(format!("Updated {label} ({} bytes)", content.len()));
        }
        let bytes = files::read_at(&dir, name, MAX_EDIT_BYTES)?;
        let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        let (after, count) = replace(text, args, false)?;
        check()?;
        files::commit(&dir, name, after.as_bytes(), Some(&bytes))?;
        Ok(format!(
            "Updated {label} ({count} replacement{})",
            if count == 1 { "" } else { "s" }
        ))
    })();
    update.map_err(|err: io::Error| {
        if editing && err.kind() == io::ErrorKind::NotFound {
            error(format!("{label} does not exist. Use write to create it, or check the parent directory with read."))
        } else {
            io::Error::new(err.kind(), format!("{label}: {err}"))
        }
    })
}

fn replace(source: &str, request: &Value, batch: bool) -> io::Result<(String, usize)> {
    let old = field(request, "old_string")?;
    let new = field(request, "new_string")?;
    let all = request["replace_all"] == true;
    let (key, all_key) = if batch {
        ("old_string", "replace_all")
    } else {
        ("oldString", "replaceAll")
    };
    if old.is_empty() {
        return Err(error(format!(
            "{key} must not be empty. Use write to create a file."
        )));
    }
    if old == new {
        return Err(error(
            "No change. The old and replacement strings are identical.",
        ));
    }
    if source.contains('\0') {
        return Err(error("Expected a UTF-8 text file without binary data"));
    }
    // Read shows logical lines. Normalize only the requested strings, leaving
    // mixed-ending files byte-exact and allowing explicit CRLF-only changes.
    let old_lf = old.replace("\r\n", "\n");
    let new_lf = new.replace("\r\n", "\n");
    let (old, new) = if old_lf == new_lf {
        (old.to_owned(), new.to_owned())
    } else if source.contains("\r\n") {
        if source.split("\r\n").any(|part| part.contains('\n')) {
            (old.to_owned(), new.to_owned())
        } else {
            (old_lf.replace('\n', "\r\n"), new_lf.replace('\n', "\r\n"))
        }
    } else {
        (old_lf, new_lf)
    };
    let count = source.matches(&old).count();
    if count == 0 {
        return Err(error(format!(
            "{key} must match exactly. No match found. {}",
            miss_hint(source, &old, &new)
        )));
    }
    if count > 1 && !all {
        let lines = source
            .match_indices(&old)
            .take(4)
            .map(|(start, _)| {
                (1 + source.as_bytes()[..start]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count())
                .to_string()
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(error(format!(
            "{key} must match once. Found {count} matches starting on lines {lines}{}. Add surrounding text to isolate one, or use {all_key} for all matches.",
            if count > 4 { ", …" } else { "" }
        )));
    }
    let size = (source.len() - old.len() * count).saturating_add(new.len().saturating_mul(count));
    if size > MAX_EDIT_BYTES {
        return Err(error("Edited file would exceed the 4 MiB limit"));
    }
    Ok((source.replace(&old, &new), count))
}

fn miss_hint(source: &str, old: &str, new: &str) -> String {
    if !new.trim().is_empty() && source.contains(new) {
        return "Replacement text is already present. Check the current lines before retrying."
            .into();
    }
    if old.lines().next().is_some_and(|line| {
        line.split_once(": ")
            .is_some_and(|(n, _)| n.trim().parse::<usize>().is_ok())
    }) {
        return "Omit the line-number prefixes from read, keeping indentation after each prefix."
            .into();
    }
    let mut anchors = old
        .lines()
        .map(str::trim)
        .filter(|s| s.len() > 2)
        .take(64)
        .collect::<Vec<_>>();
    anchors.sort_unstable_by_key(|s| std::cmp::Reverse(s.len()));
    for anchor in anchors.into_iter().take(4) {
        if let Some(index) = source.lines().position(|line| line.trim() == anchor) {
            let start = index.saturating_sub(1);
            let mut hint =
                String::from("Nearby text (omit the line numbers and preserve indentation):");
            for (index, line) in source.lines().enumerate().skip(start).take(4) {
                hint.push_str(&format!(
                    "\n{}: {}",
                    index + 1,
                    line.chars().take(180).collect::<String>()
                ));
                if line.chars().nth(180).is_some() {
                    hint.push_str(" …");
                }
            }
            return hint;
        }
    }
    "Check the path and use grep with context for a short distinctive fragment, including exact indentation in the edit.".into()
}

struct BatchEdit {
    directory: File,
    before: Vec<u8>,
    after: String,
}

fn stage_batch(
    workspace: &Path,
    args: &Value,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<BTreeMap<PathBuf, BatchEdit>> {
    let edits = args["edits"]
        .as_array()
        .filter(|items| (1..=50).contains(&items.len()))
        .ok_or_else(|| error("edit_files needs one to 50 edits"))?;
    let mut staged = BTreeMap::<PathBuf, BatchEdit>::new();
    for edit in edits {
        check()?;
        let path = crate::workspace_path::resolve(workspace, field(edit, "path")?, false)?;
        crate::sandbox::check_write(workspace, &path)?;
        if !staged.contains_key(&path) {
            let directory = files::parent(workspace, &path, false, false)?;
            let before = files::read_at(&directory, path.file_name().unwrap(), MAX_EDIT_BYTES)?;
            let after = String::from_utf8(before.clone()).map_err(io::Error::other)?;
            staged.insert(
                path.clone(),
                BatchEdit {
                    directory,
                    before,
                    after,
                },
            );
        }
        let entry = staged.get_mut(&path).unwrap();
        entry.after = replace(&entry.after, edit, true)
            .map_err(|err| error(format!("{}: {err}", path.display())))?
            .0;
        if staged
            .values()
            .map(|edit| edit.before.len() + edit.after.len())
            .sum::<usize>()
            > 24 * 1024 * 1024
        {
            return Err(error("batch edits exceed the size limit"));
        }
    }
    Ok(staged)
}

pub(super) fn batch(
    workspace: &Path,
    args: &Value,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<String> {
    let staged = stage_batch(workspace, args, &check)?;
    let mut written: Vec<(&PathBuf, &BatchEdit)> = Vec::new();
    for (path, entry) in &staged {
        let name = path.file_name().unwrap();
        let apply = check().and_then(|_| {
            files::commit(
                &entry.directory,
                name,
                entry.after.as_bytes(),
                Some(&entry.before),
            )
        });
        if let Err(err) = apply {
            let mut failed = Vec::new();
            for (old_path, old) in written.into_iter().rev() {
                let name = old_path.file_name().unwrap();
                if files::commit(
                    &old.directory,
                    name,
                    &old.before,
                    Some(old.after.as_bytes()),
                )
                .is_err()
                {
                    failed.push(old_path.display().to_string());
                }
            }
            return if failed.is_empty() {
                Err(err)
            } else {
                Err(error(format!(
                    "{err}. Could not safely roll back {}",
                    failed.join(", ")
                )))
            };
        }
        written.push((path, entry));
    }
    Ok(format!("Updated {} files", staged.len()))
}
