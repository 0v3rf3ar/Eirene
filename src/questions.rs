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

pub fn plan_ready(answer: &str) -> bool {
    if answer.trim().is_empty() {
        return false;
    }
    if !wants_an_answer(answer) {
        return true;
    }
    let question = title(answer).to_lowercase();
    [
        "implement this plan",
        "implement the plan",
        "start implementation",
        "proceed with implementation",
    ]
    .iter()
    .any(|phrase| question.contains(phrase))
}

#[test]
fn plan_handoff_preserves_clarifying_questions() {
    assert!(!plan_ready("   "));
    assert!(!plan_ready(
        "Which database should we use?\n1. SQLite\n2. Postgres"
    ));
    assert!(plan_ready("1. Add storage.\n2. Verify migrations."));
    assert!(plan_ready("Should I implement this plan?"));
}

pub const RECOMMENDED: &str = "(Recommended)";

pub fn spec() -> serde_json::Value {
    use serde_json::json;
    json!({"name":"ask_user",
                "description":"Ask one question at a time. Provide plain choices without recommendation labels.",
                "parameters":{"type":"object","properties":{
                    "question":{"type":"string"},
                    "options":{"type":"array","items":{"type":"string"},"minItems":2,"maxItems":5}},
                    "required":["question","options"]}})
}

pub fn call(
    args: &serde_json::Value,
    ask: Option<crate::providers::AskUser<'_>>,
) -> std::io::Result<crate::providers::ToolResult> {
    use crate::providers::ToolResult;
    use serde_json::Value;
    let failure = |output: &str| ToolResult {
        output: output.into(),
        error: true,
        image: None,
    };
    let question = args["question"].as_str().unwrap_or_default().trim();
    let choices = args["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|choice| !choice.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if question.is_empty() || !(2..=5).contains(&choices.len()) {
        return Ok(failure("A question and two to five options are required."));
    }
    match ask {
        Some(ask) => Ok(ToolResult {
            output: ask(question, choices, true)?.unwrap_or_else(|| "Question dismissed.".into()),
            error: false,
            image: None,
        }),
        None => Ok(failure("No interactive user is available.")),
    }
}

// Some models return a draft without calling ask_user. Fill only missing
// decisions and send those answers back before accepting a final plan.
pub fn complete_interview(
    ask: crate::providers::AskUser<'_>,
    asked: usize,
) -> std::io::Result<Option<String>> {
    let mut answers = String::new();
    for (question, choices) in [
        (
            "How should the work be scoped?",
            [
                "Deliver the requested scope in stages",
                "Start with a minimal prototype",
                "Plan the full release at once",
            ],
        ),
        (
            "How should we verify the result?",
            [
                "Automated checks and a manual walkthrough",
                "Automated checks only",
                "Manual acceptance checklist",
            ],
        ),
    ]
    .into_iter()
    .skip(asked)
    {
        if let Some(answer) = ask(
            question,
            choices.into_iter().map(String::from).collect(),
            true,
        )? {
            answers.push_str(&format!("\n{question}\n{answer}\n"));
        }
    }
    Ok((!answers.is_empty()).then(|| {
        format!(
            "Finalize the plan using these user answers. Do not repeat these questions.\n{answers}"
        )
    }))
}
