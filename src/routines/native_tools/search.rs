//! Deterministic workspace search with bounded output and streaming file scans.
#[cfg(windows)]
use super::files::FileType;
use super::{File, Path, Value, error, files, io};
use crate::sandbox::ReadPolicy;
use regex::{Regex, RegexBuilder};
#[cfg(unix)]
use rustix::fs::FileType;
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read},
};

const MAX_OUTPUT: usize = 50 * 1024;
const MAX_LINE: u64 = 2 * 1024 * 1024;

struct Glob {
    regex: Regex,
    basename: bool,
}

impl Glob {
    fn new(pattern: &str, sensitive: bool) -> io::Result<Self> {
        let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
        if pattern.is_empty() || pattern.len() > 4096 {
            return Err(error("Expected a non-empty glob of at most 4096 bytes"));
        }
        let mut regex = String::from("^");
        let mut chars = pattern.chars().peekable();
        let mut in_brace = false;
        while let Some(ch) = chars.next() {
            match ch {
                '*' if chars.peek() == Some(&'*') => {
                    chars.next();
                    if chars.peek() == Some(&'/') {
                        chars.next();
                        regex.push_str("(?:.*/)?");
                    } else {
                        regex.push_str(".*");
                    }
                }
                '*' => regex.push_str("[^/]*"),
                '?' => regex.push_str("[^/]"),
                '{' if !in_brace => {
                    in_brace = true;
                    regex.push_str("(?:");
                }
                ',' if in_brace => regex.push('|'),
                '}' if in_brace => {
                    in_brace = false;
                    regex.push(')');
                }
                '[' => {
                    regex.push('[');
                    let mut closed = false;
                    if chars.peek() == Some(&'!') {
                        chars.next();
                        regex.push('^');
                    }
                    for c in chars.by_ref() {
                        if c == ']' {
                            closed = true;
                            break;
                        }
                        if c == '-' {
                            regex.push('-');
                        } else {
                            regex.push_str(&regex::escape(&c.to_string()));
                        }
                    }
                    if !closed {
                        return Err(error("Unclosed [ character class in glob"));
                    }
                    regex.push(']');
                }
                '\\' => {
                    let literal = chars
                        .next()
                        .ok_or_else(|| error("Glob ends with an incomplete escape"))?;
                    regex.push_str(&regex::escape(&literal.to_string()));
                }
                c => regex.push_str(&regex::escape(&c.to_string())),
            }
        }
        regex.push('$');
        let regex = RegexBuilder::new(&regex)
            .case_insensitive(!sensitive)
            .build()
            .map_err(|err| error(format!("Invalid glob: {err}")))?;
        Ok(Self {
            regex,
            basename: !pattern.contains('/'),
        })
    }

    fn matches(&self, path: &Path) -> bool {
        let name = if self.basename {
            path.file_name().unwrap_or_default()
        } else {
            path.as_os_str()
        };
        #[cfg(windows)]
        let name = name.to_string_lossy().replace('\\', "/");
        #[cfg(unix)]
        let name = name.to_string_lossy();
        self.regex.is_match(&name)
    }
}

struct Search {
    text: Option<Regex>,
    include: Option<Glob>,
    context: usize,
    limit: usize,
    count: usize,
    skipped: usize,
    long_lines: usize,
    truncated: bool,
    output: String,
}

impl Search {
    fn new(name: &str, params: &Value) -> io::Result<Self> {
        let pattern = params["pattern"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .ok_or_else(|| error("Expected a non-empty search pattern of at most 4096 bytes"))?;
        let sensitive = params["caseSensitive"] != false;
        let (text, include) = if name == "glob" {
            (None, Some(Glob::new(pattern, sensitive)?))
        } else {
            let include = params["include"]
                .as_str()
                .map(|pat| Glob::new(pat, sensitive))
                .transpose()?;
            let pattern = if params["literal"] == true {
                regex::escape(pattern)
            } else {
                pattern.to_owned()
            };
            let regex = RegexBuilder::new(&pattern)
                .case_insensitive(!sensitive)
                .build()
                .map_err(|err| {
                    error(format!(
                        "Invalid regular expression: {err}. Use literal for exact text."
                    ))
                })?;
            (Some(regex), include)
        };
        let context = if name == "workspace_context" {
            params["context_lines"].as_u64().unwrap_or(2).min(8)
        } else {
            params["context"].as_u64().unwrap_or(0).min(12)
        } as usize;
        Ok(Self {
            text,
            include,
            context,
            limit: params["limit"].as_u64().unwrap_or(100).clamp(1, 100) as usize,
            count: 0,
            skipped: 0,
            long_lines: 0,
            truncated: false,
            output: String::new(),
        })
    }

    fn row(&mut self, line: &str) {
        if self.output.len() + line.len() + 1 > MAX_OUTPUT {
            self.truncated = true;
            return;
        }
        if !self.output.is_empty() {
            self.output.push('\n');
        }
        self.output.push_str(line);
    }

    fn file(
        &mut self,
        path: &Path,
        file: File,
        check: &impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        if !file.metadata()?.is_file() {
            return Ok(());
        }
        let mut reader = BufReader::new(file);
        if reader.fill_buf()?.contains(&0) {
            return Ok(());
        }
        let mut bytes = Vec::new();
        let mut previous = VecDeque::<String>::new();
        let mut through = 0;
        for number in 1usize.. {
            if self.truncated || (self.count >= self.limit && number > through) {
                if !reader.fill_buf()?.is_empty() {
                    self.truncated = true;
                }
                break;
            }
            if number.is_multiple_of(256) {
                check()?;
            }
            bytes.clear();
            let size = reader
                .by_ref()
                .take(MAX_LINE + 1)
                .read_until(b'\n', &mut bytes)?;
            if size == 0 || bytes.contains(&0) {
                break;
            }
            if size as u64 > MAX_LINE {
                self.long_lines += 1;
                while bytes.last() != Some(&b'\n') {
                    check()?;
                    bytes.clear();
                    if reader
                        .by_ref()
                        .take(MAX_LINE)
                        .read_until(b'\n', &mut bytes)?
                        == 0
                    {
                        break;
                    }
                }
                previous.clear();
                continue;
            }
            let line = String::from_utf8_lossy(&bytes);
            let line = line.trim_end_matches(['\r', '\n']);
            let found = self.text.as_ref().unwrap().find(line);
            if let Some(found) = found
                && self.count < self.limit
            {
                self.count += 1;
                let excerpt = preview(line, found.start());
                if self.context == 0 {
                    self.row(&format!("{}:{number}:{excerpt}", path.display()));
                } else {
                    if through < number {
                        self.row(&format!("{}:{number}", path.display()));
                        for line in previous.drain(..) {
                            self.row(&line);
                        }
                    }
                    self.row(&format!(">{number}  {excerpt}"));
                    through = number + self.context;
                }
            } else if number <= through {
                self.row(&format!(" {number}  {}", preview(line, 0)));
            } else if self.context != 0 {
                if previous.len() == self.context {
                    previous.pop_front();
                }
                previous.push_back(format!(" {number}  {}", preview(line, 0)));
            }
        }
        Ok(())
    }

    fn finish(mut self) -> String {
        if self.output.is_empty() {
            self.output.push_str(if self.text.is_none() {
                "No files found."
            } else {
                "No matches found."
            });
        }
        if self.truncated {
            self.output.push_str(
                "\n[Search output truncated. Narrow the path or pattern for more results.]",
            );
        }
        if self.skipped != 0 {
            self.output.push_str(&format!(
                "\n[Skipped {} inaccessible or protected paths.]",
                self.skipped
            ));
        }
        if self.long_lines != 0 {
            self.output.push_str(&format!(
                "\n[Skipped {} lines over 2 MiB.]",
                self.long_lines
            ));
        }
        self.output
    }
}

fn preview(line: &str, start: usize) -> String {
    let from = line.ceil_char_boundary(start.saturating_sub(100));
    let end = line.floor_char_boundary((from + 360).min(line.len()));
    format!(
        "{}{}{}",
        if from > 0 { "…" } else { "" },
        &line[from..end],
        if end < line.len() { "…" } else { "" }
    )
}

pub(super) fn query(
    workspace: &Path,
    base: &Path,
    full: bool,
    name: &str,
    params: &Value,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<String> {
    let mut search = Search::new(name, params)?;
    let policy = (!full).then(|| ReadPolicy::new(workspace));
    let mut directories = VecDeque::from([base.to_owned()]);
    'walk: while let Some(folder) = directories.pop_front() {
        check()?;
        let opened = match files::open_path(workspace, &folder, full) {
            Ok(dir) => dir,
            Err(err) if folder == base => return Err(err),
            Err(_) => {
                search.skipped += 1;
                continue;
            }
        };
        if !opened.metadata()?.is_dir() {
            if folder != base || search.text.is_none() || !opened.metadata()?.is_file() {
                return Err(error(
                    "Expected a directory for glob or a file or directory for grep",
                ));
            }
            if search.include.as_ref().is_none_or(|filter| {
                filter.matches(Path::new(base.file_name().unwrap_or_default()))
            }) {
                search.file(base.strip_prefix(workspace).unwrap_or(base), opened, &check)?;
            }
            break;
        }
        let entries = files::entries(&opened, &check)?;
        for (index, (file_name, kind)) in entries.into_iter().enumerate() {
            if search.count >= search.limit || search.truncated {
                search.truncated = true;
                break 'walk;
            }
            if index.is_multiple_of(128) {
                check()?;
            }
            let path = folder.join(&file_name);
            if policy.as_ref().is_some_and(|p| p.check(&path).is_err()) {
                search.skipped += 1;
                continue;
            }
            if kind == FileType::Directory {
                if params["includeIgnored"] != true
                    && matches!(
                        file_name.to_str(),
                        Some(
                            ".git" | "node_modules" | "target" | ".venv" | "__pycache__" | ".cache"
                        )
                    )
                {
                    continue;
                }
                directories.push_back(path);
                continue;
            }
            if kind != FileType::RegularFile
                || search
                    .include
                    .as_ref()
                    .is_some_and(|filter| !filter.matches(path.strip_prefix(base).unwrap_or(&path)))
            {
                continue;
            }
            let relative = path.strip_prefix(workspace).unwrap_or(&path);
            if search.text.is_none() {
                search.row(&relative.to_string_lossy());
                search.count += 1;
            } else {
                let file = match files::open_child(&opened, &file_name) {
                    Ok(file) => file,
                    Err(_) => {
                        search.skipped += 1;
                        continue;
                    }
                };
                if let Err(err) = search.file(relative, file, &check) {
                    if matches!(
                        err.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut
                    ) {
                        return Err(err);
                    }
                    search.skipped += 1;
                }
            }
        }
    }
    Ok(search.finish())
}
