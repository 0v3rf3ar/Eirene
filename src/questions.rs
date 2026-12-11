use regex::Regex;
use std::sync::LazyLock;

static ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[-*+]|\d+[.)]|[a-zA-Z][.)])\s+(\S.*)$").unwrap());

fn lines(text: &str) -> impl Iterator<Item = &str> {
    let mut fenced = false;
    text.lines().map(str::trim).filter(move |line| {
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            return false;
        }
        !fenced && !line.is_empty()
    })
}

fn asks(line: &str) -> bool {
    line.ends_with('?')
        || line.ends_with(':') && {
            let lower = line.to_lowercase();
            [
                "which",
                "what",
                "confirm",
                "choose",
                "prefer",
                "pick",
                "decide",
                "want",
                "should i",
                "shall i",
                "let me know",
                "tell me",
                "options",
            ]
            .iter()
            .any(|word| lower.contains(word))
        }
}

pub fn wants_an_answer(text: &str) -> bool {
    let lines: Vec<_> = lines(text).collect();
    lines.last().is_some_and(|line| asks(line))
        || lines
            .iter()
            .rev()
            .take(6)
            .find(|line| !ITEM.is_match(line))
            .is_some_and(|line| asks(line))
}

pub fn title(text: &str) -> String {
    lines(text)
        .filter(|line| !ITEM.is_match(line) && line.ends_with(['?', ':']))
        .last()
        .unwrap_or("what would you like?")
        .replace(['*', '_', '`', '~'], "")
        .trim_end_matches(':')
        .trim()
        .to_owned()
}

pub fn offered_options(text: &str) -> Vec<String> {
    let lines: Vec<_> = lines(text).collect();
    let Some(question) = lines
        .iter()
        .rposition(|line| !ITEM.is_match(line) && asks(line))
    else {
        return Vec::new();
    };
    let items = lines[question + 1..]
        .iter()
        .copied()
        .skip_while(|line| !ITEM.is_match(line))
        .map_while(|line| {
            ITEM.captures(line)
                .and_then(|item| item.get(1))
                .map(|item| item.as_str())
        });
    clean_options(items)
}

pub fn generated_options(text: &str) -> Vec<String> {
    clean_options(text.lines().map(str::trim).map(|line| {
        ITEM.captures(line)
            .and_then(|item| item.get(1))
            .map_or(line, |item| item.as_str())
    }))
}

fn clean_options<'a>(items: impl Iterator<Item = &'a str>) -> Vec<String> {
    static LEAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^option\s*\d*[:.\-]?\s*").unwrap());
    items
        .map(|line| {
            let body = line.replace(['*', '_', '`', '~'], "");
            let body = body.trim();
            let stripped = LEAD.replace(body, "");
            let mut option = if stripped.trim().is_empty() {
                body
            } else {
                stripped.trim()
            };
            for separator in [" — ", " – ", ": ", " - "] {
                if let Some((head, _)) = option.split_once(separator)
                    && head.trim().chars().count() >= 3
                {
                    option = head.trim();
                    break;
                }
            }
            let option = option.trim_end_matches(['.', ';', ',']);
            let clipped: String = option.chars().take(70).collect();
            if clipped.len() < option.len() {
                format!(
                    "{}…",
                    clipped
                        .rsplit_once(' ')
                        .map_or(clipped.as_str(), |(head, _)| head)
                )
            } else {
                clipped
            }
        })
        .filter(|option| !option.is_empty())
        .take(6)
        .collect()
}
