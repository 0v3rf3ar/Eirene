//! Account status and quota formatting for supported providers.

use super::{
    Cancellation, Protocol,
    http::{authenticated, buffered, curl, parse_response_for},
};
use serde_json::Value;
use std::time::Duration;

pub struct AccountEndpoint {
    url: &'static str,
    title: &'static str,
    rows: fn(&Value) -> Vec<String>,
}

impl AccountEndpoint {
    pub fn from_connection(protocol: Protocol, base_url: Option<&str>) -> Option<Self> {
        let base = protocol.url(base_url, "").ok()?;
        let authority = base
            .strip_prefix("https://")?
            .split(['/', '?', '#'])
            .next()?;
        let host = authority.strip_suffix(":443").unwrap_or(authority);
        let (url, title, rows): (_, _, fn(&Value) -> Vec<String>) =
            match host.to_ascii_lowercase().as_str() {
                "api.deepseek.com" => (
                    "https://api.deepseek.com/user/balance",
                    "DeepSeek account",
                    deepseek_account_rows,
                ),
                "api.moonshot.ai" => (
                    "https://api.moonshot.ai/v1/users/me/balance",
                    "Kimi account",
                    kimi_account_rows,
                ),
                "ollama.com" => (
                    "https://ollama.com/api/balance",
                    "Ollama Cloud account",
                    ollama_account_rows,
                ),
                "openrouter.ai" => (
                    "https://openrouter.ai/api/v1/key",
                    "OpenRouter account",
                    |body| openrouter_account_rows(&body["data"]),
                ),
                _ => return None,
            };
        Some(Self { url, title, rows })
    }

    pub fn fetch(self, api_key: &str, cancellation: &Cancellation) -> (&'static str, Vec<String>) {
        let mut command = curl(self.url, Some(Duration::from_secs(5)));
        let rows = (|| {
            let input =
                authenticated(&mut command, Protocol::CustomOpenAi, Some(api_key), None).ok()?;
            let stdout = buffered(command, input, Some(cancellation)).ok()?;
            let response = parse_response_for(&stdout, self.title).ok()?;
            let rows = (self.rows)(&response);
            (!rows.is_empty()).then_some(rows)
        })();
        (
            self.title,
            rows.unwrap_or_else(|| vec!["Account usage is unavailable".into()]),
        )
    }
}

fn kimi_account_rows(account: &Value) -> Vec<String> {
    if account["code"].as_i64() != Some(0) {
        return Vec::new();
    }
    account_money_rows(
        &account["data"],
        "USD",
        &[
            ("available_balance", "Available balance"),
            ("voucher_balance", "Voucher credits"),
            ("cash_balance", "Cash balance"),
        ],
    )
}

fn deepseek_account_rows(account: &Value) -> Vec<String> {
    let mut rows = Vec::new();
    for balance in account["balance_infos"].as_array().into_iter().flatten() {
        if let Some(currency @ ("USD" | "CNY")) = balance["currency"].as_str() {
            rows.extend(account_money_rows(
                balance,
                currency,
                &[
                    ("total_balance", "Available balance"),
                    ("granted_balance", "Granted credits"),
                    ("topped_up_balance", "Purchased credits"),
                ],
            ));
        }
    }
    if account["is_available"] == false {
        rows.push("Balance is insufficient for API requests".into());
    }
    rows
}

fn account_number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| {
            value
                .as_str()
                .filter(|value| value.len() <= 40)?
                .trim()
                .parse()
                .ok()
        })
        .filter(|amount| amount.is_finite() && amount.abs() < 1e18)
}

fn account_money(amount: f64) -> String {
    let formatted = format!("{:.2}", amount.abs());
    let (whole, fraction) = formatted.split_once('.').expect("fixed decimal");
    let grouped = whole
        .as_bytes()
        .rchunks(3)
        .rev()
        .map(|part| std::str::from_utf8(part).expect("decimal digits"))
        .collect::<Vec<_>>()
        .join(",");
    let sign = if amount.is_sign_negative() { "-" } else { "" };
    format!("{sign}{grouped}.{fraction}")
}

fn account_money_rows(account: &Value, currency: &str, labels: &[(&str, &str)]) -> Vec<String> {
    labels
        .iter()
        .filter_map(|&(field, label)| {
            let amount = account_number(&account[field])?;
            Some(format!("{label} · {} {currency}", account_money(amount)))
        })
        .collect()
}

fn append_account_reset(rows: &mut Vec<String>, value: &Value) {
    if let Some(value) = value.as_str().filter(|value| {
        (10..=40).contains(&value.len())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || b"T:+.Z-".contains(&byte))
    }) {
        rows.push(format!("Resets {value}"));
    }
}

fn ollama_account_rows(account: &Value) -> Vec<String> {
    let mut rows = Vec::new();
    let included = &account["included"];
    if let Some(balance) = account_number(&included["balance_usd"]) {
        let total = account_number(&included["allowance_usd"]).map_or_else(String::new, |amount| {
            format!(" / {}", account_money(amount))
        });
        rows.push(format!(
            "Included credits · {}{total} USD left",
            account_money(balance)
        ));
        append_account_reset(&mut rows, &included["period"]["until"]);
    }
    for (window, label) in [("session", "Session"), ("weekly", "Weekly")] {
        let quota = &included[window];
        if let Some(percent) = account_number(&quota["remaining_percent"])
            .filter(|percent| (0.0..=100.0).contains(percent))
        {
            rows.push(format!("{label} allowance · {percent:.1}% left"));
            append_account_reset(&mut rows, &quota["resets_at"]);
        }
    }
    rows.extend(account_money_rows(
        &account["purchased"],
        "USD",
        &[("balance_usd", "Purchased credits")],
    ));
    rows
}

fn openrouter_account_rows(account: &Value) -> Vec<String> {
    let mut rows = Vec::new();
    if let Some(free) = account["is_free_tier"].as_bool() {
        rows.push(format!(
            "Account tier · {}",
            if free { "Free" } else { "Paid" }
        ));
    }
    rows.extend(account_money_rows(
        account,
        "USD",
        &[
            ("usage", "Key spend"),
            ("limit", "Key spending limit"),
            ("limit_remaining", "Key budget left"),
        ],
    ));
    let budget = &account["effective_budget"];
    rows.extend(account_money_rows(
        budget,
        "USD",
        &[("remaining_usd", "Effective budget left")],
    ));
    append_account_reset(&mut rows, &budget["resets_at"]);
    let requests = &account["free_model_daily_requests"];
    if let (Some(remaining), Some(limit)) =
        (requests["remaining"].as_u64(), requests["limit"].as_u64())
        && remaining <= limit
    {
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
        rows.push(format!(
            "Free model requests today · {} / {} left",
            group(remaining),
            group(limit)
        ));
    }
    rows
}

#[cfg(test)]
mod tests {
    #[test]
    fn account_endpoint_uses_only_recognized_https_origins() {
        use super::{AccountEndpoint, Protocol};

        let endpoint = AccountEndpoint::from_connection(
            Protocol::CustomAnthropic,
            Some("https://OpenRouter.AI:443/api/v1"),
        )
        .unwrap();
        assert_eq!(endpoint.url, "https://openrouter.ai/api/v1/key");
        let endpoint = AccountEndpoint::from_connection(Protocol::Kimi, None).unwrap();
        assert_eq!(endpoint.url, "https://api.moonshot.ai/v1/users/me/balance");

        for invalid in [
            "http://openrouter.ai/api/v1",
            "https://openrouter.ai.example.invalid/api/v1",
            "https://openrouter.ai:444/api/v1",
            "https://openrouter.ai@other.invalid/api/v1",
            "https://name@openrouter.ai/api/v1",
            "https://openrouter.ai./api/v1",
        ] {
            assert!(
                AccountEndpoint::from_connection(Protocol::CustomOpenAi, Some(invalid)).is_none(),
                "{invalid}"
            );
        }
    }
}
