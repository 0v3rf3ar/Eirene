//! Hugging Face model pricing and cache cost estimates.

use super::{
    Cancellation, Protocol,
    catalog::{CatalogPage, catalog_page},
};
use serde_json::Value;
use std::time::Duration;

struct CatalogPrice {
    input: f64,
    output: f64,
    read: f64,
    write: f64,
    cost: f64,
}

fn hf_price(price: &Value, tokens: &crate::sessions::TokenTotals) -> Option<CatalogPrice> {
    if tokens.missing_counts {
        return None;
    }
    let rate = |key: &str| price[key].as_f64().filter(|n| n.is_finite() && *n >= 0.0);
    let input = rate("input")?;
    let output = rate("output")?;
    let read =
        rate("input_cache_read").or_else(|| (tokens.cached_input_tokens == 0).then_some(input))?;
    let write = rate("input_cache_write").or_else(|| (tokens.written == 0).then_some(input))?;
    if tokens.missing_cache && (read != input || write != input) {
        return None;
    }
    let fresh = tokens
        .input_tokens
        .checked_sub(tokens.cached_input_tokens)?
        .checked_sub(tokens.written)?;
    let cost = (fresh as f64 * input
        + tokens.cached_input_tokens as f64 * read
        + tokens.written as f64 * write
        + tokens.output_tokens as f64 * output)
        / 1_000_000.0;
    cost.is_finite().then_some(CatalogPrice {
        input,
        output,
        read,
        write,
        cost,
    })
}

pub fn huggingface_prices(
    models: &std::collections::BTreeMap<String, crate::sessions::TokenTotals>,
    cancellation: &Cancellation,
) -> Vec<String> {
    let Ok(CatalogPage::Data(catalog)) = catalog_page(
        Protocol::HuggingFace,
        None,
        "/models",
        None,
        Some(cancellation),
        false,
        Duration::from_secs(8),
    ) else {
        return vec!["Catalog unavailable. Set context.costs for offline estimates.".into()];
    };
    let mut rows = Vec::new();
    for (model, tokens) in models {
        let (id, route) = model.split_once(':').unwrap_or((model, ""));
        let entry = catalog["data"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id));
        let routes = entry.and_then(|entry| entry["providers"].as_array());
        let rates = routes
            .into_iter()
            .flatten()
            .filter(|item| {
                item["status"] == "live"
                    && (matches!(route, "" | "fastest" | "cheapest" | "preferred")
                        || item["provider"] == route)
            })
            // A dynamic route is uncertain. Only quote a range if all
            // possible routes provide the rates for the observed token mix.
            .map(|item| hf_price(&item["pricing"], tokens))
            .collect::<Option<Vec<_>>>();
        let Some(rates) = rates.filter(|rates| !rates.is_empty()) else {
            rows.push(format!("{model} · insufficient pricing or token data"));
            continue;
        };
        let bounds = |values: Vec<f64>| {
            let low = values.iter().copied().fold(f64::INFINITY, f64::min);
            let high = values.iter().copied().fold(0.0, f64::max);
            if low == high {
                format!("${low:.6}")
            } else {
                format!("${low:.6}–${high:.6}")
            }
        };
        let costs = rates.iter().map(|rate| rate.cost).collect();
        rows.push(format!("{model} · estimated {}", bounds(costs)));
        rows.push(format!(
            "Per million · {} in · {} out",
            bounds(rates.iter().map(|r| r.input).collect()),
            bounds(rates.iter().map(|r| r.output).collect())
        ));
        if tokens.cached_input_tokens > 0 {
            rows.push(format!(
                "Cached per million · {}",
                bounds(rates.iter().map(|r| r.read).collect())
            ));
        }
        if tokens.written > 0 {
            rows.push(format!(
                "Cache writes per million · {}",
                bounds(rates.iter().map(|r| r.write).collect())
            ));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_estimates_need_rates_for_each_observed_cache_class() {
        let mut totals = crate::sessions::TokenTotals {
            input_tokens: 1_000_000,
            cached_input_tokens: 500_000,
            written: 250_000,
            output_tokens: 250_000,
            ..Default::default()
        };
        let rates =
            serde_json::json!({"input":2,"output":4,"input_cache_read":0.5,"input_cache_write":3});
        assert_eq!(super::hf_price(&rates, &totals).unwrap().cost, 2.5);
        assert!(super::hf_price(&serde_json::json!({"input":2,"output":4}), &totals).is_none());
        totals.missing_cache = true;
        assert!(super::hf_price(&rates, &totals).is_none());
    }
}
