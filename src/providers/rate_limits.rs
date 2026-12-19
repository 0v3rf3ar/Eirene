//! Decode rate limit headers for the usage display.

pub(super) const RATE_LIMIT_KINDS: [(&str, &str); 5] = [
    ("requests", "Requests"),
    ("tokens", "Tokens"),
    ("input-tokens", "Input tokens"),
    ("output-tokens", "Output tokens"),
    ("project-tokens", "Project tokens"),
];

pub(super) fn rate_header_pairs(kind: &str) -> [(String, String); 2] {
    [
        (
            format!("x-ratelimit-remaining-{kind}"),
            format!("x-ratelimit-limit-{kind}"),
        ),
        (
            format!("anthropic-ratelimit-{kind}-remaining"),
            format!("anthropic-ratelimit-{kind}-limit"),
        ),
    ]
}

pub(super) fn rate_limit_rows(headers: &std::collections::HashMap<String, u64>) -> Vec<String> {
    let group = |value: u64| {
        value
            .to_string()
            .as_bytes()
            .rchunks(3)
            .rev()
            .map(|part| std::str::from_utf8(part).expect("decimal digits"))
            .collect::<Vec<_>>()
            .join(",")
    };
    RATE_LIMIT_KINDS
        .iter()
        .filter_map(|&(kind, label)| {
            rate_header_pairs(kind)
                .into_iter()
                .find_map(|(remaining, limit)| {
                    let remaining = group(*headers.get(&remaining)?);
                    let total = headers
                        .get(&limit)
                        .map_or_else(String::new, |&value| format!(" / {}", group(value)));
                    Some(format!("{label} · {remaining}{total} left"))
                })
        })
        .collect()
}
