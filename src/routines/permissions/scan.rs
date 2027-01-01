//! Literal command preflight, not a shell interpreter. Preserve opaque syntax
//! as an approval boundary rather than trying to evaluate user expressions.
use super::*;
#[derive(Clone, Copy, PartialEq)]
enum Shell {
    Ps,
    Cmd,
    Bash,
    Other,
}
fn shell(name: &str) -> Shell {
    match name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .trim_end_matches(".exe")
    {
        "powershell" | "pwsh" => Shell::Ps,
        "cmd" => Shell::Cmd,
        "bash" | "sh" => Shell::Bash,
        _ => Shell::Other,
    }
}
#[derive(Default)]
pub(super) struct Scan {
    pub commands: Vec<String>,
    pub paths: Vec<String>,
    pub opaque: bool,
    pub compound: bool,
}
impl Scan {
    fn parse(&mut self, kind: Shell, input: &str, depth: u8) {
        if depth > 3 || kind == Shell::Other {
            self.opaque = true;
            return;
        }
        let mut words = Vec::new();
        let mut word = String::new();
        let mut quote = None;
        let mut chars = input.chars().peekable();
        while let Some(c) = chars.next() {
            let single = quote == Some('\'');
            if !single
                && matches!(
                    (kind, c),
                    (Shell::Bash, '\\') | (Shell::Ps, '`') | (Shell::Cmd, '^')
                )
            {
                self.opaque = true;
                if let Some(next) = chars.next() {
                    word.push(next);
                }
                continue;
            }
            if !single
                && (c == '$'
                    || (kind == Shell::Cmd && matches!(c, '%' | '!'))
                    || (kind == Shell::Bash && c == '`'))
            {
                self.opaque = true;
            }
            if quote == Some(c) {
                quote = None;
                continue;
            }
            if quote.is_some() {
                word.push(c);
                continue;
            }
            if c == '"' || (c == '\'' && kind != Shell::Cmd) {
                quote = Some(c);
                continue;
            }
            if matches!(c, '(' | ')' | '{' | '}' | '*' | '?' | '#' | '~' | '@') {
                self.opaque = true;
            }
            let separator = matches!(c, ';' | '|' | '&' | '\n' | '(' | ')');
            let redirect = matches!(c, '<' | '>');
            if c.is_whitespace() || separator || redirect {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                if separator {
                    self.compound = true;
                    self.operation(&words, depth);
                    words.clear();
                }
                if redirect {
                    self.compound = true;
                    self.opaque = true;
                }
            } else {
                word.push(c);
            }
        }
        self.opaque |= quote.is_some();
        if !word.is_empty() {
            words.push(word);
        }
        self.operation(&words, depth);
    }
    fn operation(&mut self, mut words: &[String], depth: u8) {
        self.paths.extend(words.iter().cloned());
        while let Some(first) = words.first()
            && first.contains('=')
        {
            self.opaque = true;
            words = &words[1..];
        }
        let Some(program) = words.first() else { return };
        self.commands.push(words.join(" "));
        let lower = program.to_ascii_lowercase();
        let base = lower
            .rsplit(['/', '\\'])
            .next()
            .unwrap()
            .trim_end_matches(".exe");
        if base != lower {
            self.commands.push(
                std::iter::once(base)
                    .chain(words[1..].iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        if matches!(
            base,
            "cd" | "chdir"
                | "set-location"
                | "sl"
                | "pushd"
                | "popd"
                | "push-location"
                | "pop-location"
                | "invoke-expression"
                | "iex"
                | "start-process"
                | "start"
                | "call"
                | "eval"
                | "exec"
                | "env"
                | "source"
                | "."
                | "set"
                | "if"
                | "for"
                | "do"
                | "while"
                | "try"
                | "throw"
                | "return"
                | "function"
                | "invoke-command"
        ) {
            self.opaque = true;
        }
        let nested = shell(program);
        if nested != Shell::Other {
            self.opaque = true;
            if let Some(i) = words.iter().position(|w| {
                matches!(
                    w.to_ascii_lowercase().as_str(),
                    "/c" | "/k" | "-c" | "-command" | "-lc"
                )
            }) {
                self.parse(nested, &words[i + 1..].join(" "), depth + 1);
            }
        }
    }
}
pub(super) fn analyze(args: &Value, selected: &str) -> io::Result<Scan> {
    let mut scan = Scan::default();
    let command = args["command"].as_str().unwrap_or_default();
    if args["arguments"].is_null() {
        scan.parse(shell(selected), command, 0);
    } else {
        let mut words = vec![command.to_owned()];
        for v in args["arguments"]
            .as_array()
            .ok_or_else(|| error("Expected arguments array"))?
        {
            words.push(
                v.as_str()
                    .ok_or_else(|| error("Expected string argument"))?
                    .to_owned(),
            );
        }
        scan.operation(&words, 0);
    }
    scan.opaque |= scan.commands.is_empty();
    Ok(scan)
}

#[test]
fn quoted_chains_and_nested_shells() {
    for (selected, text) in [
        ("pwsh", "echo 'a;b' | git.exe 'push' origin"),
        ("cmd", "echo ok && git push origin"),
        ("bash", "A=b git push origin"),
        ("powershell", "bash -c 'git push origin'"),
    ] {
        let scan = analyze(&json!({"command":text}), selected).unwrap();
        assert!(
            scan.commands.iter().any(|c| c == "git push origin"),
            "{:?}",
            scan.commands
        );
        assert!(scan.opaque || scan.compound);
    }
    let direct = analyze(
        &json!({"command":"custom.exe","arguments":["a;b","C:\\work space λ"]}),
        "cmd",
    )
    .unwrap();
    assert!(!direct.compound);
    assert_eq!(direct.paths[2], "C:\\work space λ");
    for text in [
        "echo $env:TEMP",
        "cd ..; cat x",
        "echo hi >../x",
        "& $cmd",
        "'incomplete",
    ] {
        assert!(analyze(&json!({"command":text}), "pwsh").unwrap().opaque);
    }
}
