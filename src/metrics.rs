use crate::Result;
use crate::store::WaitRule;
use crate::util::round;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_output_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostEstimate {
    pub available: bool,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rates: Option<CostRates>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostRates {
    pub input: f64,
    pub cache_read: f64,
    pub output: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolMetrics {
    pub calls: u64,
    pub errors: u64,
    pub reasoning_items: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParserMetrics {
    pub exec_skipped: u64,
    pub rollout_skipped: u64,
    pub session_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitEvent {
    pub name: String,
    pub tool: String,
    pub command: String,
    pub duration_ms: f64,
    pub call_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyResult {
    pub command: String,
    pub exit_code: i32,
    pub duration_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verification {
    pub passed: bool,
    pub commands: Vec<VerifyResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metrics {
    pub wall_ms: f64,
    pub active_ms: f64,
    pub external_wait_ms: f64,
    pub external_wait: Vec<WaitEvent>,
    pub agent_ms: Option<f64>,
    pub time_to_first_token_ms: Option<f64>,
    pub tokens: Option<Usage>,
    pub cache_hit_ratio: Option<f64>,
    pub cost: Option<CostEstimate>,
    pub tools: ToolMetrics,
    pub parser: ParserMetrics,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
}

struct ExecStats {
    usage: Option<Usage>,
    tool_calls: u64,
    errors: u64,
    reasoning_items: u64,
    skipped: u64,
}

struct RolloutStats {
    usage: Option<Usage>,
    agent_ms: Option<f64>,
    ttft_ms: Option<f64>,
    tool_calls: u64,
    tool_errors: u64,
    reasoning_items: u64,
    waits: Vec<WaitEvent>,
    skipped: u64,
}

struct PendingCall {
    name: String,
    command: String,
    timestamp_ms: Option<i64>,
}

pub fn collect_metrics(
    events_path: &Path,
    session_path: Option<&Path>,
    wall_ms: f64,
    wait_rules: &[WaitRule],
    price_data: Option<&Value>,
    model: &str,
) -> Result<Metrics> {
    let exec = parse_exec_events(events_path)?;
    let rollout = match session_path {
        Some(path) => parse_rollout(path, wait_rules)?,
        None => RolloutStats {
            usage: None,
            agent_ms: None,
            ttft_ms: None,
            tool_calls: 0,
            tool_errors: 0,
            reasoning_items: 0,
            waits: Vec::new(),
            skipped: 0,
        },
    };
    let usage = exec.usage.or(rollout.usage);
    let external_wait_ms = rollout
        .waits
        .iter()
        .map(|wait| wait.duration_ms)
        .sum::<f64>();
    let cache_hit_ratio = usage.as_ref().and_then(|usage| {
        (usage.input_tokens > 0).then(|| {
            round(
                usage.cached_input_tokens as f64 / usage.input_tokens as f64,
                4,
            )
        })
    });
    let cost = match (&usage, price_data) {
        (Some(usage), Some(prices)) => Some(estimate_cost(usage, prices, model)),
        _ => None,
    };
    Ok(Metrics {
        wall_ms: round(wall_ms, 1),
        active_ms: round((wall_ms - external_wait_ms).max(0.0), 1),
        external_wait_ms: round(external_wait_ms, 1),
        external_wait: rollout.waits,
        agent_ms: rollout.agent_ms,
        time_to_first_token_ms: rollout.ttft_ms,
        tokens: usage,
        cache_hit_ratio,
        cost,
        tools: ToolMetrics {
            calls: rollout.tool_calls.max(exec.tool_calls),
            errors: rollout.tool_errors.max(exec.errors),
            reasoning_items: rollout.reasoning_items.max(exec.reasoning_items),
        },
        parser: ParserMetrics {
            exec_skipped: exec.skipped,
            rollout_skipped: rollout.skipped,
            session_available: session_path.is_some(),
        },
        verification: None,
    })
}

pub fn read_thread_id(path: &Path) -> Result<Option<String>> {
    let (events, _) = read_jsonl(path)?;
    Ok(events.into_iter().find_map(|event| {
        (event.get("type").and_then(Value::as_str) == Some("thread.started"))
            .then(|| {
                event
                    .get("thread_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .flatten()
    }))
}

pub fn estimate_cost(usage: &Usage, prices: &Value, model: &str) -> CostEstimate {
    let candidate = prices
        .get(model)
        .map(|price| (model.to_string(), price))
        .or_else(|| {
            let key = format!("openai/{model}");
            prices.get(&key).map(|price| (key, price))
        });
    let Some((matched_model, price)) = candidate else {
        return unavailable(model, "model not found in price snapshot");
    };
    let above = usage.input_tokens > 272_000;
    let input_rate = price_rate(price, "input_cost_per_token", above);
    let cache_rate = price_rate(price, "cache_read_input_token_cost", above).or(input_rate);
    let output_rate = price_rate(price, "output_cost_per_token", above);
    let (Some(input_rate), Some(cache_rate), Some(output_rate)) =
        (input_rate, cache_rate, output_rate)
    else {
        return unavailable(&matched_model, "price fields are incomplete");
    };
    let cached = usage.cached_input_tokens.min(usage.input_tokens);
    let uncached = usage.input_tokens - cached;
    let input_cost = uncached as f64 * input_rate;
    let cache_cost = cached as f64 * cache_rate;
    let output_cost = usage.output_tokens as f64 * output_rate;
    CostEstimate {
        available: true,
        model: matched_model,
        reason: None,
        currency: Some("USD".into()),
        input: Some(round(input_cost, 8)),
        cache_read: Some(round(cache_cost, 8)),
        output: Some(round(output_cost, 8)),
        total: Some(round(input_cost + cache_cost + output_cost, 8)),
        rates: Some(CostRates {
            input: input_rate,
            cache_read: cache_rate,
            output: output_rate,
        }),
    }
}

fn parse_exec_events(path: &Path) -> Result<ExecStats> {
    let (events, skipped) = read_jsonl(path)?;
    let mut usage = None;
    let mut tool_calls = 0;
    let mut errors = 0;
    let mut reasoning_items = 0;
    for event in events {
        match event.get("type").and_then(Value::as_str) {
            Some("turn.completed") => {
                if let Some(value) = event.get("usage") {
                    usage = Some(normalize_usage(value));
                }
            }
            Some("turn.failed" | "error") => errors += 1,
            Some("item.started") => match event.pointer("/item/type").and_then(Value::as_str) {
                Some("reasoning") => reasoning_items += 1,
                Some("agent_message" | "plan") | None => {}
                Some(_) => tool_calls += 1,
            },
            Some("item.completed") => {
                let item = event.get("item").unwrap_or(&Value::Null);
                let item_type = item.get("type").and_then(Value::as_str);
                if !matches!(
                    item_type,
                    Some("reasoning" | "agent_message" | "plan") | None
                ) && item_failed(item)
                {
                    errors += 1;
                }
            }
            _ => {}
        }
    }
    Ok(ExecStats {
        usage,
        tool_calls,
        errors,
        reasoning_items,
        skipped,
    })
}

fn item_failed(item: &Value) -> bool {
    item.get("exit_code")
        .and_then(Value::as_i64)
        .is_some_and(|code| code != 0)
        || matches!(
            item.get("status").and_then(Value::as_str),
            Some("failed" | "error")
        )
        || item.get("error").is_some_and(|error| !error.is_null())
}

fn parse_rollout(path: &Path, wait_rules: &[WaitRule]) -> Result<RolloutStats> {
    let (events, skipped) = read_jsonl(path)?;
    let compiled = compile_wait_rules(wait_rules)?;
    let mut pending: HashMap<String, PendingCall> = HashMap::new();
    let mut usage = None;
    let mut agent_ms = None;
    let mut ttft_ms = None;
    let mut tool_calls = 0;
    let mut tool_errors = 0;
    let mut reasoning_items = 0;
    let mut waits = Vec::new();
    for event in events {
        let event_type = event.get("type").and_then(Value::as_str);
        let payload = event.get("payload").unwrap_or(&Value::Null);
        if event_type == Some("event_msg") {
            match payload.get("type").and_then(Value::as_str) {
                Some("token_count") => {
                    if let Some(value) = payload.pointer("/info/total_token_usage") {
                        usage = Some(normalize_usage(value));
                    }
                }
                Some("task_complete") => {
                    agent_ms = payload
                        .get("duration_ms")
                        .and_then(Value::as_f64)
                        .or(agent_ms);
                    ttft_ms = payload
                        .get("time_to_first_token_ms")
                        .and_then(Value::as_f64)
                        .or(ttft_ms);
                }
                _ => {}
            }
            continue;
        }
        if event_type != Some("response_item") {
            continue;
        }
        let payload_type = payload
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if payload_type == "reasoning" {
            reasoning_items += 1;
        }
        if matches!(
            payload_type,
            "function_call" | "custom_tool_call" | "local_shell_call"
        ) {
            tool_calls += 1;
            let call_id = payload
                .get("call_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("anonymous-{tool_calls}"));
            pending.insert(
                call_id,
                PendingCall {
                    name: payload
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(payload_type)
                        .to_string(),
                    command: extract_command(payload),
                    timestamp_ms: event
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(parse_timestamp_ms),
                },
            );
        } else if matches!(
            payload_type,
            "function_call_output" | "custom_tool_call_output"
        ) {
            let Some(call_id) = payload.get("call_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(call) = pending.remove(call_id) else {
                continue;
            };
            let ended = event
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_timestamp_ms);
            let duration_ms = match (call.timestamp_ms, ended) {
                (Some(started), Some(ended)) if ended >= started => (ended - started) as f64,
                _ => 0.0,
            };
            let output = payload
                .get("output")
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| value.to_string())
                })
                .unwrap_or_default();
            if looks_like_error(&output) {
                tool_errors += 1;
            }
            if let Some(rule) = match_wait_rule(&call, duration_ms, &compiled) {
                waits.push(WaitEvent {
                    name: rule.name.clone(),
                    tool: call.name,
                    command: call.command,
                    duration_ms,
                    call_id: call_id.to_string(),
                });
            }
        }
    }
    Ok(RolloutStats {
        usage,
        agent_ms,
        ttft_ms,
        tool_calls,
        tool_errors,
        reasoning_items,
        waits,
        skipped,
    })
}

struct CompiledWaitRule {
    name: String,
    tool: Option<Regex>,
    command: Option<Regex>,
    min_duration_ms: f64,
}

fn compile_wait_rules(rules: &[WaitRule]) -> Result<Vec<CompiledWaitRule>> {
    rules
        .iter()
        .map(|rule| {
            Ok(CompiledWaitRule {
                name: rule.name.clone(),
                tool: rule.tool_regex.as_deref().map(Regex::new).transpose()?,
                command: rule.command_regex.as_deref().map(Regex::new).transpose()?,
                min_duration_ms: rule.min_duration_ms,
            })
        })
        .collect()
}

fn match_wait_rule<'a>(
    call: &PendingCall,
    duration_ms: f64,
    rules: &'a [CompiledWaitRule],
) -> Option<&'a CompiledWaitRule> {
    rules.iter().find(|rule| {
        duration_ms >= rule.min_duration_ms
            && rule
                .tool
                .as_ref()
                .is_none_or(|regex| regex.is_match(&call.name))
            && rule
                .command
                .as_ref()
                .is_none_or(|regex| regex.is_match(&call.command))
    })
}

fn read_jsonl(path: &Path) -> Result<(Vec<Value>, u64)> {
    let reader = BufReader::new(File::open(path)?);
    let mut output = Vec::new();
    let mut skipped = 0;
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str(&line) {
            Ok(value) => output.push(value),
            Err(_) => skipped += 1,
        }
    }
    Ok((output, skipped))
}

fn normalize_usage(value: &Value) -> Usage {
    Usage {
        input_tokens: number(value.get("input_tokens")),
        cached_input_tokens: number(value.get("cached_input_tokens")),
        output_tokens: number(value.get("output_tokens")),
        reasoning_output_tokens: number(value.get("reasoning_output_tokens")),
    }
}

fn number(value: Option<&Value>) -> u64 {
    value
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_f64().map(|value| value as u64))
        })
        .unwrap_or_default()
}

fn extract_command(payload: &Value) -> String {
    let value = payload
        .get("arguments")
        .or_else(|| payload.get("input"))
        .or_else(|| payload.get("command"));
    match value {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|parsed| {
                parsed
                    .get("cmd")
                    .or_else(|| parsed.get("command"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| text.clone()),
        Some(value) => value
            .get("cmd")
            .or_else(|| value.get("command"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        None => String::new(),
    }
}

fn unavailable(model: &str, reason: &str) -> CostEstimate {
    CostEstimate {
        available: false,
        model: model.into(),
        reason: Some(reason.into()),
        currency: None,
        input: None,
        cache_read: None,
        output: None,
        total: None,
        rates: None,
    }
}

fn price_rate(price: &Value, field: &str, above: bool) -> Option<f64> {
    if above
        && let Some(value) = price
            .get(format!("{field}_above_272k_tokens"))
            .and_then(Value::as_f64)
    {
        return Some(value);
    }
    price.get(field).and_then(Value::as_f64)
}

fn looks_like_error(output: &str) -> bool {
    let trimmed = output.trim_start().to_ascii_lowercase();
    trimmed.starts_with("error:")
        || trimmed.starts_with("failed:")
        || Regex::new(r"Process exited with code [1-9]")
            .expect("static regex")
            .is_match(output)
}

fn parse_timestamp_ms(value: &str) -> Option<i64> {
    if value.len() < 19 {
        return None;
    }
    let year = value.get(0..4)?.parse::<i64>().ok()?;
    let month = value.get(5..7)?.parse::<i64>().ok()?;
    let day = value.get(8..10)?.parse::<i64>().ok()?;
    let hour = value.get(11..13)?.parse::<i64>().ok()?;
    let minute = value.get(14..16)?.parse::<i64>().ok()?;
    let second = value.get(17..19)?.parse::<i64>().ok()?;
    let fraction = value
        .get(19..)
        .and_then(|tail| tail.strip_prefix('.'))
        .map(|tail| {
            tail.chars()
                .take_while(char::is_ascii_digit)
                .take(3)
                .collect::<String>()
        })
        .filter(|digits| !digits.is_empty())
        .map(|mut digits| {
            while digits.len() < 3 {
                digits.push('0');
            }
            digits.parse::<i64>().unwrap_or_default()
        })
        .unwrap_or_default();
    let days = days_from_civil(year, month, day);
    Some((days * 86_400 + hour * 3600 + minute * 60 + second) * 1000 + fraction)
}

fn days_from_civil(mut year: i64, month: i64, day: i64) -> i64 {
    year -= i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::new_id;
    use std::fs;

    #[test]
    fn removes_declared_wait_and_prices_cached_tokens() {
        let dir = std::env::temp_dir().join(new_id("metrics"));
        fs::create_dir_all(&dir).unwrap();
        let events = dir.join("events.jsonl");
        let session = dir.join("session.jsonl");
        fs::write(
            &events,
            concat!(
                "{\"type\":\"thread.started\",\"thread_id\":\"thread-1\"}\n",
                "{\"type\":\"item.started\",\"item\":{\"type\":\"reasoning\"}}\n",
                "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":100,\"cached_input_tokens\":80,\"output_tokens\":10,\"reasoning_output_tokens\":4}}\n"
            ),
        )
        .unwrap();
        fs::write(
            &session,
            concat!(
                "{\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"exec_command\",\"arguments\":\"{\\\"cmd\\\":\\\"curl https://example.com/deploy\\\"}\"}}\n",
                "{\"timestamp\":\"2026-01-01T00:00:05.000Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call_output\",\"call_id\":\"c1\",\"output\":\"HTTP 200\"}}\n",
                "{\"timestamp\":\"2026-01-01T00:00:06.000Z\",\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"duration_ms\":6000,\"time_to_first_token_ms\":700}}\n"
            ),
        )
        .unwrap();
        let prices: Value = serde_json::from_str(
            r#"{"gpt-5.6-sol":{"input_cost_per_token":0.000005,"cache_read_input_token_cost":0.0000005,"output_cost_per_token":0.00003}}"#,
        )
        .unwrap();
        let rules = vec![WaitRule {
            name: "deployment".into(),
            tool_regex: None,
            command_regex: Some("curl .*deploy".into()),
            min_duration_ms: 1000.0,
        }];
        let metrics = collect_metrics(
            &events,
            Some(&session),
            10_000.0,
            &rules,
            Some(&prices),
            "gpt-5.6-sol",
        )
        .unwrap();
        assert_eq!(metrics.external_wait_ms, 5000.0);
        assert_eq!(metrics.active_ms, 5000.0);
        assert_eq!(metrics.cache_hit_ratio, Some(0.8));
        assert_eq!(metrics.cost.unwrap().total, Some(0.00044));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn counts_nonzero_tool_exit_once_across_event_sources() {
        let dir = std::env::temp_dir().join(new_id("tool-error"));
        fs::create_dir_all(&dir).unwrap();
        let events = dir.join("events.jsonl");
        let session = dir.join("session.jsonl");
        fs::write(
            &events,
            concat!(
                "{\"type\":\"item.started\",\"item\":{\"type\":\"command_execution\"}}\n",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"command_execution\",\"exit_code\":1,\"status\":\"failed\"}}\n",
                "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":10,\"cached_input_tokens\":0,\"output_tokens\":1,\"reasoning_output_tokens\":0}}\n"
            ),
        )
        .unwrap();
        fs::write(
            &session,
            concat!(
                "{\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"exec_command\",\"arguments\":\"{\\\"cmd\\\":\\\"false\\\"}\"}}\n",
                "{\"timestamp\":\"2026-01-01T00:00:01.000Z\",\"type\":\"response_item\",\"payload\":{\"type\":\"function_call_output\",\"call_id\":\"c1\",\"output\":\"Process exited with code 1\"}}\n"
            ),
        )
        .unwrap();

        let metrics = collect_metrics(&events, Some(&session), 1000.0, &[], None, "model").unwrap();
        assert_eq!(metrics.tools.calls, 1);
        assert_eq!(metrics.tools.errors, 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
