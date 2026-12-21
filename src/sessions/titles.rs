//! Local titles for new chats. No model calls, transcript changes, or separate
//! prompt history. The session files themselves are the duplicate index.
use super::{normalized, prompt_title, read_summary, session_files, strip_prompt_opener};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufRead, BufReader},
    path::Path,
    sync::LazyLock,
};

macro_rules! pattern {
    ($expression:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($expression).unwrap());
        &*RE
    }};
}

fn lock_directory(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    let file = File::open(dir)?;
    #[cfg(not(unix))]
    let file = crate::storage::private_file()
        .create(true)
        .open(dir.join(".titles.lock"))?;
    file.lock()?;
    Ok(file)
}

fn existing(path: &Path) -> Option<String> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    // Normal Rust sessions store their name in the header. Older files may
    // have a separate rename event or just an unnamed first message.
    if let Ok(meta) = serde_json::from_str::<Value>(&line)
        && meta["t"] == "meta"
        && meta["local_title"] == true
        && let Some(name) = meta["name"].as_str()
    {
        return Some(name.to_string());
    }
    use std::io::Read;
    read_summary("", io::Cursor::new(line).chain(reader))
        .ok()
        .flatten()
        .map(|session| session.name)
}

fn key(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

pub(super) fn choose(dir: &Path, input: &str, files: &[Value]) -> (String, Option<File>) {
    let cleaned = clean(input);
    let filename = files
        .iter()
        .find_map(|file| file["name"].as_str())
        .map(clean);
    let mut options = candidates(&cleaned);
    // Don't lose a distinguishing detail at the far end of a long request.
    if let Some(full) = options.first()
        && full.chars().count() > 68
    {
        let words: Vec<_> = full.split_whitespace().collect();
        if words.len() > 8 {
            let end = words[words.len() - 4..].join(" ");
            options.insert(1, format!("{end} — {}", words[..4].join(" ")));
        }
    }
    if let Some(name) = filename.filter(|s| !s.is_empty()) {
        if cleaned.trim().is_empty() {
            options.insert(0, name.clone())
        }
        options.push(format!("Attachment — {name}"));
    }
    // A readable first-message preview is always preferable to a guessed topic.
    if let Some(preview) = prompt_title(&cleaned) {
        options.push(preview)
    }
    options.push(short(&cleaned));
    let lock = lock_directory(dir).ok();
    let taken: HashSet<_> = session_files(dir)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, path)| existing(&path))
        .map(|s| key(&s))
        .collect();
    let mut names = options.iter().map(|s| short(s)).filter(|s| !s.is_empty());
    let first = names.next().unwrap_or_else(|| "Untitled".into());
    let chosen = std::iter::once(first.clone())
        .chain(names)
        .find(|name| !taken.contains(&key(name)))
        .unwrap_or_else(|| disambiguate(&first, &taken));
    (chosen, lock)
}

// Once phrasing and preview options run out, keep the subject intact and
// separate the session label visually. Never invent a new cause or action.
fn disambiguate(subject: &str, taken: &HashSet<String>) -> String {
    const COLORS: [&str; 8] = [
        "Amber", "Blue", "Coral", "Gold", "Indigo", "Jade", "Silver", "Violet",
    ];
    const BIRDS: [&str; 8] = [
        "Finch", "Swift", "Robin", "Kite", "Owl", "Heron", "Lark", "Wren",
    ];
    let mut label = String::new();
    loop {
        for bird in BIRDS {
            for color in COLORS {
                let tag = format!("{color} {bird}{label}");
                let title = format!(
                    "{} · {tag}",
                    bounded(subject, 68usize.saturating_sub(tag.len() + 3).max(12))
                );
                if !taken.contains(&key(&title)) {
                    return title;
                }
            }
        }
        // Even a long series of identical minimal prompts can be distinguished.
        label = format!(" {0}{label}", BIRDS[label.len() % BIRDS.len()]);
    }
}

fn clean(input: &str) -> String {
    let noisy = pattern!(
        r"(?i)\x1b\[[0-9;?]*[a-z]|\[pasted [^\]\n]*\]|\b(?:sk-|ghp_|github_pat_)[\w-]+|[\w.+-]+@[\w.-]+\.[a-z]+|\b[\w-]{32,}\b"
    );
    let safe = noisy.replace_all(input, " ");
    let credential = pattern!(
        r#"(?i)\b(?:(?:authorization|password|passwd|secret|token|api[_-]?key)["' \t]*[:=]["' \t]*(?:bearer +)?|bearer +)[^\s,;]+"#
    );
    let safe = credential.replace_all(&safe, " ");
    safe.chars()
        .filter(|c| {
            (!c.is_control() || c.is_whitespace())
                && !matches!(*c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .collect::<String>()
        .replace('’', "'")
}

fn short(s: &str) -> String {
    let plain = crate::plain(s);
    let plain =
        pattern!(r"(?i)\b(chatgpt|codex|wifi)\b").replace_all(&plain, |c: &regex::Captures<'_>| {
            match c[1].to_ascii_lowercase().as_str() {
                "chatgpt" => "ChatGPT",
                "codex" => "Codex",
                _ => "Wi-Fi",
            }
        });
    let text = plain.trim_matches([' ', '.', ',', ';', ':', '!', '?', '—']);
    let mut chars = text.chars();
    let Some(c) = chars.next() else {
        return String::new();
    };
    let title: String = c.to_uppercase().chain(chars).collect();
    bounded(&title, 68)
}

fn bounded(title: &str, limit: usize) -> String {
    if title.chars().count() <= limit {
        return title.to_string();
    }
    let prefix: String = title.chars().take(limit - 1).collect();
    let end = prefix.rsplit_once(' ').map_or(prefix.as_str(), |(s, _)| s);
    format!("{}…", end.trim_end_matches([' ', '—', ',']))
}

fn log_subject(text: &str) -> Option<Vec<String>> {
    let mut best = None;
    let mut event = "";
    let mut frame = None;
    for line in text.lines() {
        if let Some(c) = pattern!(r#"File "([^"]+)", line (\d+)"#).captures(line) {
            frame = Some(format!("{}:{}", c[1].rsplit(['/', '\\']).next()?, &c[2]));
        }
        let severity = pattern!(
            r"^(?:\s*|.{0,80}?\d\s+|.{0,60}?\[)(ERROR|FATAL|WARN(?:ING)?|PANIC|CRITICAL)\b[\] :\-]*(.+)"
        );
        let candidate = if let Some(c) =
            pattern!(r"\b(GET|POST|DELETE|PUT|PATCH)\s+([^?\s]+).*?\b([45]\d\d)\b").captures(line)
        {
            (5, format!("HTTP {} on {} {}", &c[3], &c[1], &c[2]))
        } else if let Some(c) =
            pattern!(r"^\s*([\w.]+(?:Error|Exception|Failure)):\s*(.+)").captures(line)
        {
            (4, format!("{} — {}", &c[1], &c[2]))
        } else if let Ok(value) = serde_json::from_str::<Value>(line.trim_start())
            && value.is_object()
            && (value.get("level").is_some() || value.get("severity").is_some())
        {
            (
                3,
                value["message"]
                    .as_str()
                    .or(value["msg"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
            )
        } else if let Some(c) = severity.captures(line) {
            (
                if c[1].starts_with("WARN") { 1 } else { 3 },
                c[2].to_owned(),
            )
        } else {
            continue;
        };
        if !candidate.1.is_empty() && best.as_ref().is_none_or(|(rank, _)| *rank <= candidate.0) {
            event = line;
            best = Some(candidate)
        }
    }
    let (_, msg) = best?;
    let mut names = vec![];
    if let Some(site) = frame {
        names.push(format!("{msg} — {site}"));
        names.push(format!("{site} — {msg}"));
    }
    names.push(msg.clone());
    if let Some(target) = msg.strip_suffix(" timed out") {
        names.extend([
            format!("{target} timeout"),
            format!("Timeout — {target}"),
            format!("Investigating {target} timeout"),
        ]);
    }
    if let Some(c) = pattern!(r"^(\w+) (.+) refused(.*)$").captures(&msg) {
        names.push(format!("Refused {} {}{}", &c[1], &c[2], &c[3]));
        names.push(format!("{} {} refusal{}", &c[1], &c[2], &c[3]));
    }
    if let Some(c) = pattern!(r"^(HTTP \d+) on (.+)$").captures(&msg) {
        names.extend([
            format!("{} returned {}", &c[2], &c[1]),
            format!("{} — {}", &c[2], &c[1]),
        ]);
    }
    if msg.eq_ignore_ascii_case("connection refused") {
        names.extend(
            [
                "Refused connection",
                "Connection refusal",
                "Troubleshooting a refused connection",
            ]
            .map(String::from),
        );
    }
    if let Some(time) = pattern!(r"\b\d\d:\d\d:\d\d\b").find(event) {
        names.insert(1, format!("{} — {msg}", time.as_str()));
        names.push(format!("{msg} at {}", time.as_str()));
    }
    names.push(format!("Log analysis — {msg}"));
    Some(names)
}

// Rank requests across the entire message. Explicit corrections supersede
// earlier tasks. A trailing “can you help?” carries little subject information.
fn subject(text: &str) -> String {
    let reset = pattern!(
        r"(?i)\b(?:forget that|scratch that|never mind that|ignore my previous request|i changed my mind|on second thought|what i meant was)\b"
    );
    let text = reset
        .find_iter(text)
        .last()
        .map_or(text, |m| &text[m.end()..]);
    let split = pattern!(r"(?i)[.!?;]\s+|\n+|\s+(?:but|however|anyway)\s+");
    let focus = pattern!(
        r"(?i)\b(?:what (?:i|we) (?:actually |really )?(?:want|need|care about)(?: to know)?(?: is)?|(?:actual|real|main|only|final|current) (?:problem|question|issue|goal|request|concern|task|subject)(?: is)?|instead,|it turns out|actually,|i (?:just |only )?want to talk about)\b[ :,]*"
    );
    let ask = pattern!(
        r"(?i)\b(?:(?:can|could|would|will) you(?: please)?(?: help me)?|please|help me|i (?:just |only )?(?:need|want|would like)(?: you)?(?: to)?|i'd like to)\s+"
    );
    let mut best = (i32::MIN, "");
    for piece in split.split(text) {
        let mut part = piece.trim_matches([' ', '.', ',', ':', ';', '!', '?']);
        if part.is_empty() {
            continue;
        }
        let mut score = 0;
        if let Some(m) = focus.find_iter(part).last()
            && !part[m.end()..].is_empty()
        {
            part = &part[m.end()..];
            score += 20;
        }
        if let Some(m) = ask.find_iter(part).last()
            && !part[m.end()..].is_empty()
        {
            part = &part[m.end()..];
            score += 7;
        }
        part = pattern!(r"(?i)^(?:instead|actually),\s+")
            .find(part)
            .map_or(part, |m| &part[m.end()..]);
        while let Some(rest) = strip_prompt_opener(part) {
            part = rest.trim()
        }
        let intent = pattern!(
            r"(?i)^(why|how|where|when|who|which|what|should|can|does|do|is|are|will|could|fix|debug|build|create|make|design|write|draft|rewrite|translate|summari[sz]e|compare|explain|recommend|plan|install|configure|add|implement|remove|test|review|improve|learn|calculate|investigate|discuss)\b"
        );
        if intent.is_match(part) {
            score += 7
        }
        if pattern!(r"(?i)\b(fails?|crash\w*|broken|error|anxious|worried|miss|hurts?|feel)\b")
            .is_match(part)
        {
            score += 4
        }
        let filler = pattern!(
            r"(?i)^(?:don't|do not|ignore|no need|i don't need|i tried|for context|previously|thanks|thank you)\b|^(?:fix it|fix this|help|explain|tell me why|why is that|what should i do|how do i fix (?:it|this)|any ideas|what went wrong)$"
        );
        if filler.is_match(part) {
            score -= 24
        }
        score += part.split_whitespace().take(6).count() as i32;
        if score >= best.0 {
            best = (score, part)
        }
    }
    normalized(best.1)
}

fn pain_subject(text: &str) -> Option<Vec<String>> {
    let qualified = pattern!(
        r"(?i)\b(no pain|never|doesn't|doesnt|don't hurt|not|stopped|no longer|without|pretend|translate|write|story|lyrics|code|song|after|since|while|when|during|before|for|from|because|yesterday|every|severe|sharp|mild)\b"
    );
    if qualified.is_match(text) {
        return None;
    }
    let body = pattern!(
        r"(?i)\b(?:(?:left|right|lower|upper|both) )?(?:legs?|arms?|knees?|elbows?|hands?|wrists?|feet|foot|ankles?|shoulders?|neck|back|head|stomach|ears?|eyes?|hips?|chest|throat|teeth|tooth|fingers?|toes?|heels?|jaw|ribs?|calves|calf|thighs?|abdomen)\b"
    );
    let mut parts = body.find_iter(text);
    let part = parts.next()?;
    if parts.next().is_some()
        || pattern!(r"(?i)\b(?:his|her|their|your|\w+'s)\s*$").is_match(&text[..part.start()])
    {
        return None;
    }
    let pain_after = pattern!(
        r"(?i)^\W*(?:(?:and|but|it|they|just|really|is|are|keeps?|still|so)\W+)*(?:hurts?|aches?|aching|hurting|painful|pain|sore)\b"
    );
    let pain_before =
        pattern!(r"(?i)(?:pain|ache|aching|sore|hurting)(?: in| around)?(?: my| the)?\s*$");
    if !pain_after.is_match(&text[part.end()..]) && !pain_before.is_match(&text[..part.start()]) {
        return None;
    }
    let part = part.as_str().to_lowercase();
    let plural = part.ends_with('s') || part.ends_with("feet") || part.ends_with("teeth");
    let noun = if part.starts_with("both ") {
        part.clone()
    } else {
        format!("my {part}")
    };
    let (verb, aux) = if plural {
        ("hurt", "do")
    } else {
        ("hurts", "does")
    };
    let mut result = vec![];
    if pattern!(r"(?i)don.?t know|wrong with|no idea|unclear|why|unknown|unexplained")
        .is_match(text)
    {
        result.extend([
            format!("Unexplained {part} pain"),
            format!("{part} pain of unknown origin"),
            format!("Why {aux} {noun} hurt?"),
            format!("Unexplained pain in {noun}"),
            format!("What could be causing {part} pain?"),
            format!("{noun} {verb} and I don’t know why"),
            format!("Possible reasons for pain in {noun}"),
            format!("{part} pain without a clear cause"),
            format!("What might make {noun} hurt?"),
            format!("Trying to understand why {noun} {verb}"),
            format!("Pain in {noun} — what could explain it?"),
            format!("Looking for the cause of {part} pain"),
            format!("Why am I feeling pain in {noun}?"),
        ]);
    }
    result.extend([
        format!("{part} pain"),
        format!("Pain in {noun}"),
        format!("{noun} {verb}"),
        format!("Feeling pain in {noun}"),
        format!("{part} discomfort"),
    ]);
    Some(result)
}

// Keep context that would be lost if the selected question were read alone.
fn contextual(t: &str, text: &str) -> Option<Vec<String>> {
    if let Some(c) = pattern!(r"(?i)^can i (.+?) without (.+)").captures(t) {
        let (goal, exclude) = (&c[1], &c[2]);
        return Some(vec![
            format!("Can I {goal} without {exclude}?"),
            format!("How to {goal} without {exclude}"),
            format!("Is it possible to {goal} without {exclude}?"),
            format!("Without {exclude} — can I {goal}?"),
        ]);
    }
    if let Some(c) = pattern!(
        r"(?i)^rewrite (?:this|the following) (?:to |so it )(?:sounds? |be )?([^:]+):\s*(.+)"
    )
    .captures(t)
    {
        return Some(vec![
            format!("Make the message sound {}", &c[1]),
            format!("A {} version of the message", &c[1]),
            format!("Rewrite in a {} tone", &c[1]),
            format!("{} wording for the message", &c[1]),
        ]);
    }
    if let Some(c) =
        pattern!(r"(?i)^if (?:a |an )?(.+?) travels (.+?) in (.+?),? (?:what|how).*(?:speed|fast)")
            .captures(t)
    {
        return Some(vec![
            format!("Average {} speed over {}", &c[1], &c[2]),
            format!("{} in {} — average speed", &c[2], &c[3]),
            format!("Calculating the speed of a {}", &c[1]),
            format!("{} speed for a {} journey", &c[1], &c[2]),
        ]);
    }
    if let Some(c) = pattern!(
        r"(?i)^select\s+.+?\s+from\s+(\w+)\s+group by\s+(\w+)\s+having count\(\*\)\s*>\s*(\d+)"
    )
    .captures(t)
    {
        let (table, column, n) = (&c[1], &c[2], &c[3]);
        return Some(vec![
            format!("More than {n} {table} per {column}"),
            format!("Grouping {table} by {column} — count above {n}"),
            format!("SQL counts above {n} for {table} by {column}"),
            format!("Filter {column} groups with over {n} {table}"),
        ]);
    }
    let recurring = pattern!(
        r"(?i)^(?:ugh |hey )?(?:my )?(.+?) keeps (.+?) (?:every time|when) (.+?)(?: lol)?(?: any ideas)?$"
    );
    if let Some(c) = recurring.captures(t) {
        let (thing, event, trigger) = (&c[1], &c[2], &c[3]);
        return Some(vec![
            format!("{thing} {event} when {trigger}"),
            format!("When {trigger} — {thing} keeps {event}"),
            format!("Why {thing} keeps {event} when {trigger}"),
            format!("{thing} keeps {event} every time {trigger}"),
        ]);
    }
    if pattern!(r"(?i)\b(cook|recipe|meal|dinner|lunch|breakfast)\b").is_match(t)
        && let Some(food) =
            pattern!(r"(?i)\b(?:i have|i've got|i only have|ingredients:)\s+([^.;!?\n]+)")
                .captures(text)
    {
        let ingredients = food[1].split(" in ").next()?;
        let time = pattern!(r"(?i)\b(\d+)\s*min(?:ute)?s?\b")
            .captures(t)
            .map(|c| format!("{}-minute ", &c[1]))
            .unwrap_or_default();
        return Some(vec![
            format!("{time}meal ideas with {ingredients}"),
            format!("{ingredients} — {time}recipes"),
            format!("{time}recipes using {ingredients}"),
            format!("Cooking with {ingredients}"),
        ]);
    }
    let savings = pattern!(
        r"(?i)\bsave ([$€£][\d,.]+) (?:every |a |per )(month|week|year) for (\w+) (years?|months?|weeks?)"
    );
    if let Some(c) = savings.captures(t) {
        let (amount, period, n, unit) = (&c[1], &c[2], &c[3], c[4].trim_end_matches('s'));
        return Some(vec![
            format!("{n}-{unit} savings at {amount}/{period}"),
            format!("Saving {amount} per {period} for {n} {}", &c[4]),
            format!("{amount} every {period} — {n}-{unit} savings"),
            format!("Projected savings over {n} {} at {amount}/{period}", &c[4]),
        ]);
    }
    let comparison = pattern!(
        r"(?i)\b([\w.-]+)(?: provider)? (?:has|uses|consumes|takes|spends) (?:so |much |far |a lot )*(?:more|less|higher|lower) ([\w -]{1,40}?) than ([\w.-]+)"
    );
    if let Some(c) = comparison.captures(text)
        && pattern!(r"(?i)\b(why|compare|explain)\b").is_match(t)
    {
        let (a, what, b) = (&c[1], &c[2], &c[3]);
        return Some(vec![
            format!("{a} vs. {b} — {what}"),
            format!("Comparing {what} in {a} and {b}"),
            format!("{what} differences between {a} and {b}"),
            format!("{b} and {a} — {what} comparison"),
        ]);
    }
    let why = pattern!(
        r"(?i)^why (does|do) (.+?) (collapse|redirect|fail|crash|freeze|hurt|stop|keep|break|look|run|take|turn|work|happen|change|start|lose|disappear|use|cost|shake)\b(.*)"
    );
    if let Some(c) = why.captures(t) {
        let (subj, verb, tail) = (&c[2], &c[3], &c[4]);
        let suffix = if c[1].eq_ignore_ascii_case("do") {
            ""
        } else if verb.ends_with("sh") {
            "es"
        } else {
            "s"
        };
        let clause = format!("{subj} {verb}{suffix}{tail}");
        return Some(vec![
            format!("Why {clause}"),
            t.into(),
            format!("Explaining why {clause}"),
            format!("Understanding why {clause}"),
        ]);
    }
    if let Some(c) = pattern!(r"(?i)^how (?:to|do i|can i|should i) (.+)").captures(t) {
        let goal = &c[1];
        return Some(vec![
            format!("How to {goal}"),
            format!("Steps to {goal}"),
            format!("How can I {goal}?"),
            format!("How do I {goal}?"),
        ]);
    }
    if let Some(c) = pattern!(r"(?i)^(.+?) fails after (.+)").captures(t) {
        let (task, change) = (c[1].trim_start_matches("Our "), &c[2]);
        return Some(vec![
            format!("{task} fails after {change}"),
            format!("{task} failure after {change}"),
            format!("After {change} — {task} failure"),
            format!("Troubleshooting {task} after {change}"),
        ]);
    }
    if let Some(c) = pattern!(r"(?i)^(.+?) expired (.+)").captures(t) {
        let (thing, time) = (c[1].trim_start_matches("our "), &c[2]);
        return Some(vec![
            format!("{thing} expired {time}"),
            format!("{thing} expiration — {time}"),
            format!("Expired {thing} — {time}"),
            format!("{time}’s {thing} expiration"),
        ]);
    }
    for (noun, alternatives) in [
        (
            "packing list",
            [
                "Packing checklist",
                "List of things to pack",
                "Packing essentials",
            ],
        ),
        (
            "migration plan",
            [
                "Migration roadmap",
                "Migration planning",
                "Plan for migrating",
            ],
        ),
        (
            "checklist",
            ["Checklist items", "Task list", "List of steps"],
        ),
    ] {
        let phrase = pattern!(r"(?i)^(a|an|the) ").replace(t, "");
        if let Some(rest) = phrase.strip_prefix(noun).filter(|s| s.starts_with(' ')) {
            let mut names = vec![phrase.to_string()];
            names.extend(alternatives.map(|alt| format!("{alt}{rest}")));
            return Some(names);
        }
    }
    None
}

fn candidates(text: &str) -> Vec<String> {
    let subject = subject(text);
    let t = subject.as_str();
    if let Some(log) = log_subject(text)
        && !pattern!(
            r"(?i)^(?:please |can you |could you |i need |my (?:real|actual) |instead |focus on )"
        )
        .is_match(text.trim())
    {
        return log;
    }
    if let Some(names) = contextual(t, text) {
        return names;
    }
    if let Some(names) = pain_subject(t) {
        return names;
    }
    if pattern!(r"(?i)^(?:hi|hello|hey|good morning|how are you|hey there)(?:,? how are you)?$")
        .is_match(t)
    {
        return [
            "Checking in",
            "Saying hello",
            "Opening greetings",
            "A friendly check-in",
            "Starting a conversation",
        ]
        .map(String::from)
        .to_vec();
    }
    if pattern!(r"(?i)\bfix (?:this |the |a )?(?:bug|issue|problem)(?: and|$)").is_match(text) {
        return [
            "Troubleshooting a persistent bug",
            "Debugging an unresolved issue",
            "Tracking down a stubborn bug",
            "A bug that persists after attempted fixes",
        ]
        .map(String::from)
        .to_vec();
    }
    if let Some(c) = pattern!(r"(?i)^(?:how much )?i miss (?:my )?(.+)").captures(t) {
        let item = &c[1];
        return vec![
            format!("Missing {item}"),
            format!("Longing for {item}"),
            format!("Thoughts of {item}"),
            format!("Thinking about {item}"),
        ];
    }
    if let Some(c) = pattern!(r"(?i)^how (does|do) (.+) work$").captures(t) {
        let item = &c[2];
        let (verb, pronoun) = if c[1].eq_ignore_ascii_case("does") {
            ("works", "it")
        } else {
            ("work", "they")
        };
        return vec![
            format!("How {item} {verb}"),
            t.into(),
            format!("{item} — how {pronoun} {verb}"),
            format!("Understanding how {item} {verb}"),
        ];
    }
    if let Some(c) = pattern!(r"(?i)^why (is|are) ((?:the |a |an |my |our )?\S+) (.+)").captures(t)
    {
        let statement = format!("{} {} {}", &c[2], &c[1], &c[3]);
        return vec![
            t.into(),
            format!("Explaining why {statement}"),
            format!("Why {statement}"),
            format!("What explains why {statement}?"),
        ];
    }
    if let Some(c) = pattern!(r"(?i)^why do i feel tired after sleeping for (.+)").captures(t) {
        let duration = &c[1];
        return vec![
            format!("Fatigue after {duration} of sleep"),
            format!("Feeling tired despite {duration} of sleep"),
            format!("Tiredness after sleeping for {duration}"),
            t.into(),
        ];
    }
    if let Some(c) = pattern!(
        r"(?i)^(?:plan |organize |write |create )?(?:a |an )?(.+?) with (?:a )?focus on (.+)"
    )
    .captures(t)
    {
        let (task, focus) = (&c[1], &c[2]);
        return vec![
            format!("{focus} — {task}"),
            format!("{task} focused on {focus}"),
            format!("Planning a {task} around {focus}"),
            format!("{focus} for a {task}"),
        ];
    }
    if let Some(c) = pattern!(r"(?i)^plan (?:a |an )?(.+?) trip to (.+)").captures(t) {
        let (kind, place) = (&c[1], &c[2]);
        return vec![
            format!("Planning {kind} trip to {place}"),
            format!("{place} — {kind} trip planning"),
            format!("{kind} travel plans for {place}"),
            format!("Planning a {kind} visit to {place}"),
        ];
    }
    let compare = pattern!(
        r"(?i)^(?:(?:explain )?(?:the )?difference between |compare |contrast )(.+?) (?:and|vs\.?|with|versus) (.+)"
    );
    if let Some(c) = compare.captures(t) {
        let (a, b) = (
            &c[1],
            pattern!(r"(?i) to (?:a |an )?(?:child|kid|\w+-year-old)$").replace(&c[2], ""),
        );
        return vec![
            format!("{a} vs. {b}"),
            format!("Comparing {a} and {b}"),
            format!("{b} versus {a}"),
            format!("{a} and {b} compared"),
        ];
    }
    if let Some(c) = pattern!(r"(?i)^translate.*?\b(?:to|into) ([\w-]+)[: ]+(.+)").captures(t) {
        let (lang, quote) = (&c[1], c[2].trim_matches('"'));
        return vec![
            format!("{lang} translation — “{quote}”"),
            format!("Translate “{quote}” into {lang}"),
            format!("“{quote}” in {lang}"),
            format!("How to say “{quote}” in {lang}"),
        ];
    }
    let creative = pattern!(
        r"(?i)^(?:write|create|tell me) (?:a |an )?(?:short )?([\w ]*?(?:story|poem|haiku|song|essay)) (?:about|on) (.+)"
    );
    if let Some(c) = creative.captures(t) {
        let (form, item) = (&c[1], c[2].replace("who is ", ""));
        return vec![
            format!("{form} about {item}"),
            format!("{item} — a {form}"),
            format!("Writing a {form} about {item}"),
            format!("A {form} on {item}"),
        ];
    }
    let message = pattern!(
        r"(?i)^(?:write|draft|compose) (?:a |an )?(?:short |formal |professional )?(email|letter|message|note) (?:asking |to )(?:my )?(.+?) (?:asking them to |to |about |requesting )(.+)"
    );
    if let Some(c) = message.captures(t) {
        let (form, to, task) = (&c[1], &c[2], &c[3]);
        return vec![
            format!("{form} to {to} — {task}"),
            format!("Asking {to} to {task}"),
            format!("{task} — {form} to {to}"),
            format!("Drafting a request to {to} to {task}"),
        ];
    }
    let feeling = pattern!(
        r"(?i)^(?:i'm|i am|i feel|feeling) (anxious|worried|excited|nervous|sad|happy|overwhelmed|confused|scared|frustrated|lonely) (.+)"
    );
    if let Some(c) = feeling.captures(t) {
        let feeling = format!("{} {}", &c[1], &c[2]);
        return vec![
            feeling.clone(),
            format!("Feeling {feeling}"),
            format!("Talking about feeling {feeling}"),
            format!("Reflections on feeling {feeling}"),
        ];
    }
    let feature = pattern!(
        r"(?i)^add (.+?) to (.+?) without (?:changing|altering|modifying|touching) (?:the )?(?:existing |current )?(.+)"
    );
    if let Some(c) = feature.captures(t) {
        let (item, target, keep) = (&c[1], &c[2], &c[3]);
        let mut names = vec![
            format!("Adding {item} to {target} — keep {keep}"),
            format!("Keep {keep} while adding {item} to {target}"),
            format!("Adding {item} to {target} without changing {keep}"),
        ];
        for verb in ["Add", "Introduce"] {
            for constraint in ["preserve the", "keep the same", "retain the"] {
                names.push(format!("{verb} {item} to {target} and {constraint} {keep}"));
            }
        }
        return names;
    }
    let mut options = vec![];
    if let Some((verb, item)) = t.split_once(' ') {
        let templates: &[&str] = match verb.to_ascii_lowercase().as_str() {
            "fix" | "debug" | "troubleshoot" | "resolve" => &[
                "Fixing {}",
                "Fix {}",
                "Troubleshooting {}",
                "{} — finding a fix",
                "Debugging {}",
            ],
            "explain" | "understand" => &[
                "Understanding {}",
                "Explaining {}",
                "{} explained",
                "Making sense of {}",
            ],
            "add" | "implement" | "enable" => {
                &["Adding {}", "Add {}", "Implementing {}", "Support for {}"]
            }
            "write" | "draft" | "compose" => &[
                "Writing {}",
                "Drafting {}",
                "Write {}",
                "{} — writing request",
            ],
            "make" | "create" | "build" => &[
                "Creating {}",
                "Building {}",
                "Create {}",
                "Putting together {}",
            ],
            "review" | "check" | "analyze" => {
                &["Reviewing {}", "Review {}", "Examining {}", "{} — review"]
            }
            "install" | "configure" => {
                &["Setting up {}", "Configuring {}", "{} setup", "Set up {}"]
            }
            "improve" | "optimize" => &[
                "Improving {}",
                "Improve {}",
                "Enhancing {}",
                "Improvements to {}",
            ],
            "plan" => &["Planning {}", "Plan {}", "Plans for {}", "Organizing {}"],
            "learn" => &["Learning {}", "Learn {}", "Studying {}", "A guide to {}"],
            _ => &[],
        };
        let item = pattern!(r"(?i)^(a|an|the|my) ").replace(item, "");
        options.extend(templates.iter().map(|fmt| fmt.replace("{}", &item)));
    }
    options.push(t.to_owned());
    let platform = pattern!(
        r"(?i)\b(?:using|use|running|on|in) (?:the )?(Chrome|Firefox|Safari|Edge|Linux|Windows|macOS|Android|iOS|Ubuntu|Debian)\b"
    );
    if let Some(c) = platform.captures(text)
        && !t.contains(&c[1])
        && pattern!(r"(?i)\b(?:fix|debug|fail\w*|crash\w*|broken|redirect|bug|error|freeze\w*)\b")
            .is_match(t)
    {
        for name in &mut options {
            *name = format!("{} — {name}", &c[1]);
        }
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{PromptSession, SavedReply, session_name, transcript};
    use serde_json::json;
    use std::time::SystemTime;

    fn save(session: PromptSession, prompt: &str) {
        session
            .save(
                "fixture",
                "model",
                SavedReply {
                    reasoning_effort: "default",
                    fast_mode: false,
                    input: prompt,
                    response: "Answer",
                    records: vec![],
                    status: "completed",
                    files: &[],
                    verification: Value::Null,
                },
                &Default::default(),
                0.,
                SystemTime::now(),
            )
            .unwrap();
    }

    #[test]
    fn subjects_and_constraints() {
        for (request, expected) in [
            (
                "... i dont know what is wrong with my leg, it just hurts.",
                "Unexplained leg pain",
            ),
            (
                "Please plan a trip. Forget that. What I actually need is a checklist for photographing a wedding in the rain.",
                "Checklist for photographing a wedding in the rain",
            ),
            (
                "Can you add dark mode to the dashboard without changing the existing layout?",
                "Adding dark mode to the dashboard — keep layout",
            ),
            (
                "Help me plan a three-day trip to Kyoto with a focus on gardens.",
                "Gardens — three-day trip to Kyoto",
            ),
            (
                "Why does my washing machine shake during the spin cycle?",
                "Why my washing machine shakes during the spin cycle",
            ),
            (
                "I have rice, eggs, and spinach in the fridge. What can I cook in 20 minutes?",
                "20-minute meal ideas with rice, eggs, and spinach",
            ),
            (
                "SELECT customer_id, COUNT(*) FROM orders GROUP BY customer_id HAVING COUNT(*) > 5;",
                "More than 5 orders per customer_id",
            ),
            (
                "Traceback (most recent call last):\n File \"/app/orders.py\", line 87, in checkout\nKeyError: 'total'",
                "KeyError — 'total' — orders.py:87",
            ),
            (
                "INFO connecting\nERROR Database connection timed out\nINFO retrying",
                "Database connection timed out",
            ),
            ("سلام دنیا", "سلام دنیا"),
        ] {
            assert_eq!(
                short(&candidates(&clean(request))[0]),
                expected,
                "{request}"
            );
        }
        let hidden = clean("Authorization: Bearer topsecret\npassword=hunter2\nAPI_KEY=hidden");
        assert!(
            !hidden.contains("topsecret")
                && !hidden.contains("hunter2")
                && !hidden.contains("hidden")
        );
        assert!(short(&"猫".repeat(90)).chars().count() <= 68);
    }

    #[test]
    fn minimal_prompts_stay_distinct_after_paraphrases_run_out() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        for _ in 0..8 {
            save(PromptSession::open(&dir, None, None).unwrap(), "hello");
        }
        let rows = crate::sessions::list(&dir, None).unwrap();
        assert_eq!(
            rows.iter()
                .map(|s| key(&s.name))
                .collect::<HashSet<_>>()
                .len(),
            8
        );
        assert!(rows.iter().all(|s| !s.name.contains(char::is_numeric)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn same_prompt_has_distinct_titles_across_concurrent_sessions() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let prompt = "... i dont know what is wrong with my leg, it just hurts.";
        std::thread::scope(|scope| {
            for _ in 0..12 {
                scope.spawn(|| save(PromptSession::open(&dir, None, None).unwrap(), prompt));
            }
        });
        let rows = crate::sessions::list(&dir, None).unwrap();
        assert_eq!(rows.len(), 12);
        assert!(
            rows.iter()
                .all(|row| row.name.to_lowercase().contains("leg") && !row.name.starts_with('#'))
        );
        assert_eq!(
            rows.iter()
                .map(|r| key(&r.name))
                .collect::<HashSet<_>>()
                .len(),
            12
        );
        let id = &rows[0].id;
        save(
            PromptSession::open(&dir, Some(id), None).unwrap(),
            "An unrelated follow-up",
        );
        assert_eq!(session_name(&dir, id).unwrap(), rows[0].name);
        assert_eq!(transcript(&dir, id).unwrap().messages.len(), 4);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn first_snapshot_preserves_explicit_names_and_releases_recalled_titles() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut first = PromptSession::open_reserved(&dir, "first", None).unwrap();
        first.start("Explain Rust ownership", &[]).unwrap();
        assert_eq!(
            session_name(&dir, "first").unwrap(),
            "Understanding Rust ownership"
        );
        first.retract_prompt().unwrap();
        drop(first);
        let mut next = PromptSession::open_reserved(&dir, "next", None).unwrap();
        next.start("Explain Rust ownership", &[]).unwrap();
        save(next, "Explain Rust ownership");
        assert_eq!(
            session_name(&dir, "next").unwrap(),
            "Understanding Rust ownership"
        );
        let mut named = PromptSession::open_reserved(&dir, "agent", None).unwrap();
        named
            .set_initial_name("Workspace specialist", false)
            .unwrap();
        save(named, "Explain Rust ownership");
        assert_eq!(session_name(&dir, "agent").unwrap(), "Workspace specialist");
        let mut file = PromptSession::open_reserved(&dir, "file", None).unwrap();
        file.start("", &[json!({"name":"example.log"})]).unwrap();
        assert_eq!(session_name(&dir, "file").unwrap(), "Example.log");
        drop(file);
        fs::remove_dir_all(dir).unwrap();
    }
}
