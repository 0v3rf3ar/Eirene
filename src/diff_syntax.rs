use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use crate::syntax::{SYNTAX, grammar, is_config};
use regex::Regex;
use syntect::easy::HighlightLines;

use crate::chat_markdown::syntax_theme;

const BLUE: u32 = 0x5555ff;
const GREEN: u32 = 0x55ff55;
const CYAN: u32 = 0x55ffff;
const YELLOW: u32 = 0xffff55;
const MAGENTA: u32 = 0xff55ff;
const GREY: u32 = 0x8a8a8a;

pub struct DiffHighlighter {
    language: String,
    old: Option<HighlightLines<'static>>,
    new: Option<HighlightLines<'static>>,
    config: bool,
    old_started: bool,
    new_started: bool,
}

impl DiffHighlighter {
    pub fn new(path: &str) -> Self {
        let path = Path::new(path);
        let language = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let config = is_config(path, filename, &language);
        let syntax = match (config, language.as_str()) {
            (true, _) | (_, "py" | "pyi" | "json" | "jsonc") => None,
            _ => grammar(path, filename, &language),
        };
        let highlighter = || syntax.map(|syntax| HighlightLines::new(syntax, syntax_theme()));
        Self {
            language,
            old: highlighter(),
            new: highlighter(),
            config,
            old_started: false,
            new_started: false,
        }
    }

    pub fn spans(&mut self, sign: char, code: &str) -> Vec<(Range<usize>, u32)> {
        if self.config {
            return config_spans(code);
        }
        match self.language.as_str() {
            "py" | "pyi" => return python_spans(code),
            "json" | "jsonc" => return json_spans(code),
            _ => {}
        }
        let line = format!("{code}\n");
        let highlight = |highlighter: &mut Option<HighlightLines<'static>>, started: &mut bool| {
            let was_started = *started;
            if !*started && highlighter.is_none() && code.starts_with("#!") {
                *highlighter = SYNTAX
                    .find_syntax_by_first_line(code)
                    .map(|syntax| HighlightLines::new(syntax, syntax_theme()));
            }
            *started = true;
            let Some(highlighter) = highlighter else {
                return Vec::new();
            };
            if self.language == "php" && !was_started && !code.trim_start().starts_with('<') {
                // A hunk can start inside a PHP block, past its opening tag.
                let _ = highlighter.highlight_line("<?php\n", &SYNTAX);
            }
            grammar_spans(highlighter, &line, code.len())
        };
        let old = if sign != '+' {
            highlight(&mut self.old, &mut self.old_started)
        } else {
            Vec::new()
        };
        if sign == '-' {
            old
        } else {
            highlight(&mut self.new, &mut self.new_started)
        }
    }
}

fn config_spans(code: &str) -> Vec<(Range<usize>, u32)> {
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?x)
            (?P<comment>\#.*|^[\t\x20]*[;!].*)
            | (?P<section>^[\t\x20]*\[\[?[^\]\n]+\]\]?)
            | (?P<quoted>"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')
            | (?P<operator>[=,:{};|&]+)
            | (?P<word>(?:\\.|[^\s=,:{};|&"'\#\\])+)
            "#,
        )
        .expect("config tokens")
    });
    let mut first_word = true;
    TOKENS
        .captures_iter(code)
        .filter_map(|token| {
            let matched = token.get(0)?;
            let color = if token.name("comment").is_some() {
                GREY
            } else if token.name("section").is_some() {
                CYAN
            } else if token.name("quoted").is_some() {
                YELLOW
            } else if token.name("operator").is_some() {
                return None;
            } else {
                let word = matched.as_str();
                let directive = std::mem::take(&mut first_word);
                if code[matched.end()..].trim_start().starts_with('=') || directive {
                    CYAN
                } else if word.parse::<f64>().is_ok()
                    || matches!(
                        word.to_ascii_lowercase().as_str(),
                        "true" | "false" | "yes" | "no" | "on" | "off"
                    )
                {
                    MAGENTA
                } else {
                    GREEN
                }
            };
            Some((matched.range(), color))
        })
        .collect()
}

fn grammar_spans(
    highlighter: &mut HighlightLines<'_>,
    line: &str,
    code_len: usize,
) -> Vec<(Range<usize>, u32)> {
    let Ok(parts) = highlighter.highlight_line(line, &SYNTAX) else {
        return Vec::new();
    };
    let default = syntax_theme().settings.foreground;
    let mut offset = 0;
    let mut spans = Vec::new();
    for (style, part) in parts {
        let end = (offset + part.len()).min(code_len);
        let color = style.foreground;
        if offset < end && Some(color) != default {
            let rgb = u32::from_be_bytes([0, color.r, color.g, color.b]);
            spans.push((offset..end, rgb));
        }
        offset += part.len();
    }
    spans
}

pub fn display_code(code: &str) -> String {
    let mut text = String::new();
    let mut column = 0;
    for ch in code.chars() {
        if ch == '\t' {
            let spaces = 4 - column % 4;
            text.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else if !ch.is_control() {
            text.push(ch);
            column += crate::terminal_cells::width(ch);
        }
    }
    text
}

fn json_spans(code: &str) -> Vec<(Range<usize>, u32)> {
    let mut spans = Vec::new();
    let mut start = 0;
    while let Some(ch) = code[start..].chars().next() {
        let rest = &code[start..];
        let (length, color) = match ch {
            '"' => {
                let length = quoted_length(rest, '"', false);
                let mut tail = rest[length..].trim_start();
                while let Some((_, after)) =
                    tail.strip_prefix("/*").and_then(|s| s.split_once("*/"))
                {
                    tail = after.trim_start();
                }
                (
                    length,
                    Some(if tail.starts_with(':') { BLUE } else { YELLOW }),
                )
            }
            '/' if rest.starts_with("//") => (rest.len(), Some(GREY)),
            '/' if rest.starts_with("/*") => (
                rest[2..].find("*/").map_or(rest.len(), |index| index + 4),
                Some(GREY),
            ),
            '-' | '0'..='9' => (
                rest.bytes()
                    .take_while(|byte| {
                        matches!(byte, b'0'..=b'9' | b'-' | b'.' | b'e' | b'E' | b'+')
                    })
                    .count(),
                Some(MAGENTA),
            ),
            'f' | 'n' | 't' => (
                rest.bytes()
                    .take_while(|byte| b"truefalsenull".contains(byte))
                    .count(),
                Some(BLUE),
            ),
            ' ' | '\t' | '\r' | '\n' | '{' | '}' | '[' | ']' | ',' | ':' => (1, None),
            _ => (ch.len_utf8(), Some(0xff5555)),
        };
        let end = start + length;
        if let Some(color) = color {
            spans.push((start..end, color));
        }
        start = end;
    }
    spans
}

fn python_spans(code: &str) -> Vec<(Range<usize>, u32)> {
    let mut spans = Vec::new();
    let mut start = 0;
    let mut declaration = false;
    while let Some(ch) = code[start..].chars().next() {
        let rest = &code[start..];
        let (length, color) = match ch {
            '#' => (rest.len(), Some(GREY)),
            '\'' | '"' => (quoted_length(rest, ch, true), Some(YELLOW)),
            ch if ch.is_ascii_digit()
                || ch == '.' && rest.as_bytes().get(1).is_some_and(u8::is_ascii_digit) =>
            {
                (number_length(rest), Some(MAGENTA))
            }
            ch if ch == '_' || ch.is_alphabetic() => {
                let length = rest
                    .find(|c: char| c != '_' && !c.is_alphanumeric())
                    .unwrap_or(rest.len());
                let word = &rest[..length];
                let attribute = code[..start].ends_with('.');
                let color = if declaration {
                    Some(GREEN)
                } else {
                    python_name_color(word, attribute)
                };
                declaration = matches!(word, "def" | "class");
                (length, color)
            }
            _ => (ch.len_utf8(), None),
        };
        let end = start + length;
        if let Some(color) = color {
            spans.push((start..end, color));
        }
        start = end;
    }
    spans
}

fn quoted_length(code: &str, quote: char, allow_triple: bool) -> usize {
    let triple = allow_triple && code.as_bytes().get(0..3) == Some(&[quote as u8; 3]);
    let delimiter = if triple { 3 } else { 1 };
    let mut escaped = false;
    for (offset, ch) in code[delimiter..].char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == quote {
            let at = offset + delimiter;
            if !triple || code.as_bytes().get(at..at + 3) == Some(&[quote as u8; 3]) {
                return at + delimiter;
            }
        }
    }
    code.len()
}

fn number_length(code: &str) -> usize {
    let bytes = code.as_bytes();
    if let Some(radix) = bytes
        .get(1)
        .filter(|_| bytes[0] == b'0')
        .map(u8::to_ascii_lowercase)
    {
        let base = match radix {
            b'x' => 16,
            b'o' => 8,
            b'b' => 2,
            _ => 0,
        };
        if base != 0
            && bytes
                .get(2)
                .is_some_and(|byte| *byte == b'_' || char::from(*byte).is_digit(base))
        {
            return 2 + bytes[2..]
                .iter()
                .take_while(|&&byte| byte == b'_' || char::from(byte).is_digit(base))
                .count();
        }
    }
    let digits = |part: &[u8]| {
        part.iter()
            .take_while(|b| b.is_ascii_digit() || **b == b'_')
            .count()
    };
    let mut end = digits(bytes);
    if bytes.get(end) == Some(&b'.') {
        end += 1 + digits(&bytes[end + 1..]);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let exponent = end + 1;
        let first = exponent + usize::from(matches!(bytes.get(exponent), Some(b'+' | b'-')));
        if bytes.get(first).is_some_and(u8::is_ascii_digit) {
            end = first + digits(&bytes[first..]);
        }
    }
    end + usize::from(matches!(bytes.get(end), Some(b'j' | b'J')))
}

fn python_name_color(word: &str, attribute: bool) -> Option<u32> {
    match word {
        "and" | "as" | "assert" | "async" | "await" | "break" | "class" | "continue" | "def"
        | "del" | "elif" | "else" | "except" | "finally" | "for" | "from" | "global" | "if"
        | "import" | "in" | "is" | "lambda" | "nonlocal" | "not" | "or" | "pass" | "raise"
        | "return" | "try" | "while" | "with" | "yield" | "True" | "False" | "None" => Some(BLUE),
        _ if attribute => None,
        "__import__" | "abs" | "aiter" | "all" | "anext" | "any" | "ascii" | "bin" | "bool"
        | "breakpoint" | "bytearray" | "bytes" | "callable" | "chr" | "classmethod" | "compile"
        | "complex" | "delattr" | "dict" | "dir" | "divmod" | "enumerate" | "eval" | "exec"
        | "filter" | "float" | "format" | "frozendict" | "frozenset" | "getattr" | "globals"
        | "hasattr" | "hash" | "hex" | "id" | "input" | "int" | "isinstance" | "issubclass"
        | "iter" | "len" | "list" | "locals" | "map" | "max" | "memoryview" | "min" | "next"
        | "object" | "oct" | "open" | "ord" | "pow" | "print" | "property" | "range" | "repr"
        | "reversed" | "round" | "sentinel" | "set" | "setattr" | "slice" | "sorted"
        | "staticmethod" | "str" | "sum" | "super" | "tuple" | "type" | "vars" | "zip" | "self"
        | "cls" | "Ellipsis" | "NotImplemented" => Some(CYAN),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_config_diffs_color_directives_and_values_separately() {
        let cases = [
            (".htaccess", "RewriteEngine On", "On", MAGENTA),
            (
                "public/.HTACCESS",
                "RewriteRule ^old$ /new [L]",
                "/new",
                GREEN,
            ),
            (
                "/etc/apache2/mods-enabled/alias.load",
                "LoadModule alias_module modules/mod_alias.so",
                "alias_module",
                GREEN,
            ),
            (
                "/etc/nginx/fastcgi_params",
                "fastcgi_param QUERY_STRING $query_string;",
                "$query_string",
                GREEN,
            ),
            ("/etc/logrotate.d/nginx", "rotate 14", "14", MAGENTA),
            (
                "/etc/apt/apt.conf.d/20auto-upgrades",
                "APT::Periodic \"1\";",
                "\"1\"",
                YELLOW,
            ),
            ("/etc/hosts.allow", "sshd: LOCAL", "LOCAL", GREEN),
            ("/etc/default/grub", "GRUB_TIMEOUT=5", "5", MAGENTA),
            ("~/.ssh/config", "Port 2222", "2222", MAGENTA),
            (
                "~/.config/systemd/user/test.nspawn",
                "Boot=yes",
                "yes",
                MAGENTA,
            ),
            ("~/.config/hypr/hyprland.conf", "gaps_in = 5", "5", MAGENTA),
            ("/etc/fstab", "UUID=abc / ext4 defaults 0 1", "ext4", GREEN),
            ("/etc/hosts", "127.0.0.1 localhost", "localhost", GREEN),
            (
                "/etc/ssh/sshd_config",
                "PasswordAuthentication no",
                "no",
                MAGENTA,
            ),
            (
                "/etc/systemd/system/app.service",
                "Restart=always",
                "always",
                GREEN,
            ),
            (
                "/etc/sysctl.d/99-local.conf",
                "net.ipv4.ip_forward = 1",
                "1",
                MAGENTA,
            ),
            (
                "/etc/nginx/sites-enabled/site",
                "listen 443 ssl;",
                "443",
                MAGENTA,
            ),
            (
                "/etc/pam.d/login",
                "auth required pam_unix.so",
                "pam_unix.so",
                GREEN,
            ),
            (
                ".env.local",
                "DISPLAY_NAME=\"café #1\" # label",
                "\"café #1\"",
                YELLOW,
            ),
            ("Cargo.toml", "edition = \"2024\"", "\"2024\"", YELLOW),
            ("Containerfile", "FROM debian:stable", "debian", GREEN),
        ];
        for (path, code, value, color) in cases {
            let mut highlighter = DiffHighlighter::new(path);
            for sign in ['-', '+'] {
                let spans = highlighter.spans(sign, code);
                assert_eq!(spans.first().map(|(_, color)| *color), Some(CYAN), "{path}");
                assert!(
                    spans
                        .iter()
                        .any(|(range, found)| { &code[range.clone()] == value && *found == color }),
                    "missing value highlight for {path}"
                );
            }
        }
    }
}
