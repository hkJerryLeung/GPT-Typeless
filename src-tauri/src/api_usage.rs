use crate::text_ai::ProviderConfig;
use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Openai,
    Gemini,
    Custom,
}

#[derive(Deserialize)]
struct ModelRates {
    models: Vec<String>,
    rate: Rate,
    through: Option<String>,
    after: Option<Rate>,
    redirect_after: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Rate {
    Duration { per_minute: f64 },
    Tokens(TokenRates),
}

#[derive(Clone, Copy, Deserialize)]
struct TokenRates {
    input: f64,
    output: f64,
    cached: Option<f64>,
    audio: Option<f64>,
    cached_audio: Option<f64>,
    long_context: Option<u64>,
    cache_write_multiplier: Option<f64>,
    estimated_per_minute: Option<f64>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum DisplayPrice {
    Duration {
        per_minute: f64,
        approximate: bool,
    },
    Tokens {
        input: f64,
        output: f64,
        audio: Option<f64>,
        long_context: Option<u64>,
    },
}

fn model_rates() -> &'static BTreeMap<Provider, Vec<ModelRates>> {
    static RATES: OnceLock<BTreeMap<Provider, Vec<ModelRates>>> = OnceLock::new();
    RATES.get_or_init(|| {
        serde_json::from_str(include_str!("model-prices.json"))
            .expect("model-prices.json contains valid published rates")
    })
}

impl ModelRates {
    fn effective_rate(&self, date: NaiveDate) -> Option<Rate> {
        if self.through.as_deref().is_some_and(|end| {
            date > end
                .parse::<NaiveDate>()
                .expect("model price dates use YYYY-MM-DD")
        }) {
            self.after
        } else {
            Some(self.rate)
        }
    }
}

fn model_rate(provider: Provider, model: &str, date: NaiveDate) -> Option<Rate> {
    let model = normalize_model(provider, model);
    let entries = model_rates().get(&provider)?;
    let find = |model: &str| {
        entries
            .iter()
            .find(|entry| entry.models.iter().any(|id| id == model))
    };
    let entry = find(model)?;
    entry
        .effective_rate(date)
        .or_else(|| find(entry.redirect_after.as_deref()?)?.effective_rate(date))
}

pub fn display_prices() -> BTreeMap<Provider, BTreeMap<&'static str, DisplayPrice>> {
    let date = Utc::now().date_naive();
    model_rates()
        .iter()
        .map(|(&provider, entries)| {
            let prices = entries
                .iter()
                .flat_map(|entry| &entry.models)
                .filter_map(|model| {
                    Some((model.as_str(), model_rate(provider, model, date)?.display()))
                })
                .collect();
            (provider, prices)
        })
        .collect()
}

impl Rate {
    fn display(self) -> DisplayPrice {
        match self {
            Self::Duration { per_minute } => DisplayPrice::Duration {
                per_minute,
                approximate: false,
            },
            Self::Tokens(rates) => match rates.estimated_per_minute {
                Some(per_minute) => DisplayPrice::Duration {
                    per_minute,
                    approximate: true,
                },
                None => DisplayPrice::Tokens {
                    input: rates.input,
                    output: rates.output,
                    audio: rates.audio,
                    long_context: rates.long_context,
                },
            },
        }
    }
}

#[derive(Default)]
struct Tokens {
    input: u64,
    output: u64,
    cached: u64,
    cache_write: u64,
    audio: u64,
    cached_audio: u64,
}

impl TokenRates {
    fn estimate(self, tokens: Tokens) -> Option<f64> {
        let cached_text = tokens.cached.checked_sub(tokens.cached_audio)?;
        let uncached_audio = tokens.audio.checked_sub(tokens.cached_audio)?;
        let uncached_text = tokens
            .input
            .checked_sub(tokens.audio)?
            .checked_sub(cached_text)?
            .checked_sub(tokens.cache_write)?;
        let long = self.long_context.is_some_and(|limit| tokens.input > limit);
        let input = uncached_text as f64 * self.input
            + cached_text as f64 * self.cached.unwrap_or(self.input)
            + uncached_audio as f64 * self.audio.unwrap_or(self.input)
            + tokens.cached_audio as f64 * self.cached_audio.or(self.cached).unwrap_or(self.input)
            + tokens.cache_write as f64 * self.input * self.cache_write_multiplier.unwrap_or(1.0);
        let output = tokens.output as f64 * self.output;
        Some(
            if long {
                2.0 * input + 1.5 * output
            } else {
                input + output
            } / 1_000_000.0,
        )
    }
}

#[derive(Debug)]
pub struct Metered<T> {
    pub output: Result<T, String>,
    pub usage: Usage,
}

#[derive(Debug)]
pub struct Usage {
    pub provider: Provider,
    pub model: String,
    pub estimated_usd: Option<f64>,
}

impl Usage {
    pub fn text(provider: &ProviderConfig, key: &str, value: &Value) -> Self {
        let provider_kind = match (provider.kind.as_str(), provider.official_api_root()) {
            ("openai", Some(_)) => Provider::Openai,
            ("gemini", Some(_)) => Provider::Gemini,
            _ => Provider::Custom,
        };
        Self::from_response(provider_kind, &provider.model, key, value, Request::Text)
    }

    pub fn openai_speech(model: &str, key: &str, value: &Value, seconds: f64) -> Self {
        Self::from_response(
            Provider::Openai,
            model,
            key,
            value,
            Request::OpenaiSpeech(seconds),
        )
    }

    pub fn gemini_speech(model: &str, key: &str, value: &Value, dedicated: bool) -> Self {
        Self::from_response(
            Provider::Gemini,
            model,
            key,
            value,
            Request::GeminiSpeech { dedicated },
        )
    }

    fn from_response(
        provider: Provider,
        model: &str,
        key: &str,
        value: &Value,
        request: Request,
    ) -> Self {
        let model = normalize_model(provider, model);
        let date = Utc::now().date_naive();
        let resolved_model = match (&request, provider) {
            (Request::Text, Provider::Openai) => value["model"].as_str(),
            (Request::Text | Request::GeminiSpeech { dedicated: false }, Provider::Gemini) => {
                value["modelVersion"].as_str()
            }
            _ => None,
        };
        let configured = model_rate(provider, model, date);
        let resolved = resolved_model.and_then(|id| model_rate(provider, id, date));
        let rate = if provider == Provider::Gemini {
            resolved.or(configured)
        } else {
            configured.or(resolved)
        };
        let estimated_usd = rate
            .and_then(|rate| request.estimate(provider, rate, value))
            .filter(|cost| cost.is_finite() && *cost >= 0.0);
        let model = if !key.is_empty() && model.contains(key) {
            "未能辨識"
        } else {
            model
        };
        Self {
            provider,
            model: model.to_owned(),
            estimated_usd,
        }
    }
}

fn normalize_model(provider: Provider, model: &str) -> &str {
    let model = model.trim();
    if provider == Provider::Gemini {
        model.strip_prefix("models/").unwrap_or(model)
    } else {
        model
    }
}

#[derive(Clone, Copy)]
enum Request {
    Text,
    OpenaiSpeech(f64),
    GeminiSpeech { dedicated: bool },
}

impl Request {
    fn estimate(self, provider: Provider, rate: Rate, value: &Value) -> Option<f64> {
        match (self, provider, rate) {
            (Self::Text, Provider::Openai, Rate::Tokens(rates)) => {
                let usage = value.get("usage")?;
                let details = &usage["input_tokens_details"];
                rates.estimate(Tokens {
                    input: usage["input_tokens"].as_u64()?,
                    output: usage["output_tokens"].as_u64()?,
                    cached: count(details, "cached_tokens"),
                    cache_write: count(details, "cache_write_tokens"),
                    ..Tokens::default()
                })
            }
            (Self::OpenaiSpeech(seconds), _, Rate::Duration { per_minute }) => {
                let seconds = value["usage"]["seconds"]
                    .as_f64()
                    .or_else(|| value["duration"].as_f64())
                    .unwrap_or(seconds);
                Some(seconds / 60.0 * per_minute)
            }
            (Self::OpenaiSpeech(_), _, Rate::Tokens(rates)) => {
                let usage = value.get("usage")?;
                rates.estimate(Tokens {
                    input: usage["input_tokens"].as_u64()?,
                    output: usage["output_tokens"].as_u64()?,
                    ..Tokens::default()
                })
            }
            (Self::GeminiSpeech { dedicated: true }, _, Rate::Tokens(rates)) => {
                let usage = value.get("usage")?;
                rates.estimate(Tokens {
                    input: usage["total_input_tokens"].as_u64()?,
                    output: count(usage, "total_output_tokens")
                        .checked_add(count(usage, "total_thought_tokens"))?,
                    ..Tokens::default()
                })
            }
            (
                Self::Text | Self::GeminiSpeech { dedicated: false },
                Provider::Gemini,
                Rate::Tokens(rates),
            ) => {
                let usage = value.get("usageMetadata")?;
                let prompt = usage["promptTokenCount"].as_u64()?;
                let tools = count(usage, "toolUsePromptTokenCount");
                let cached = count(usage, "cachedContentTokenCount");
                let (audio, cached_audio) =
                    if matches!(self, Self::GeminiSpeech { .. }) && rates.audio.is_some() {
                        let audio = audio_tokens(usage, "promptTokensDetails")?;
                        let cached_audio = if cached == 0 {
                            0
                        } else {
                            audio_tokens(usage, "cacheTokensDetails")?
                        };
                        (audio, cached_audio)
                    } else {
                        (0, 0)
                    };
                rates.estimate(Tokens {
                    input: prompt.checked_add(tools)?,
                    output: count(usage, "candidatesTokenCount")
                        .checked_add(count(usage, "thoughtsTokenCount"))?,
                    cached,
                    audio,
                    cached_audio,
                    ..Tokens::default()
                })
            }
            _ => None,
        }
    }
}

fn count(value: &Value, field: &str) -> u64 {
    value[field].as_u64().unwrap_or_default()
}

fn audio_tokens(usage: &Value, field: &str) -> Option<u64> {
    usage[field]
        .as_array()?
        .iter()
        .filter(|part| part["modality"].as_str() == Some("AUDIO"))
        .try_fold(0u64, |sum, part| {
            sum.checked_add(part["tokenCount"].as_u64()?)
        })
}

#[derive(Clone, Deserialize, Serialize)]
pub struct UsageRow {
    provider: Provider,
    model: String,
    requests: u64,
    unpriced_requests: u64,
    estimated_usd: f64,
}

#[derive(Default, Deserialize, Serialize)]
pub struct UsageLedger {
    rows: Vec<UsageRow>,
}

#[derive(Serialize)]
pub struct UsageReport {
    rows: Vec<UsageRow>,
    total_usd: f64,
    unpriced_requests: u64,
    unsaved: bool,
}

impl UsageLedger {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn add(&mut self, usage: Usage) {
        self.add_row(UsageRow {
            provider: usage.provider,
            model: usage.model,
            requests: 1,
            unpriced_requests: u64::from(usage.estimated_usd.is_none()),
            estimated_usd: usage.estimated_usd.unwrap_or_default(),
        });
    }

    pub fn merge(&mut self, other: &Self) {
        for row in &other.rows {
            self.add_row(row.clone());
        }
    }

    fn add_row(&mut self, row: UsageRow) {
        if let Some(existing) = self
            .rows
            .iter_mut()
            .find(|existing| existing.provider == row.provider && existing.model == row.model)
        {
            existing.requests += row.requests;
            existing.unpriced_requests += row.unpriced_requests;
            existing.estimated_usd += row.estimated_usd;
        } else {
            self.rows.push(row);
        }
    }

    pub fn report(mut self, unsaved: bool) -> UsageReport {
        self.rows.sort_by(|first, second| {
            second
                .estimated_usd
                .total_cmp(&first.estimated_usd)
                .then_with(|| {
                    (&first.provider, &first.model).cmp(&(&second.provider, &second.model))
                })
        });
        UsageReport {
            total_usd: self.rows.iter().map(|row| row.estimated_usd).sum(),
            unpriced_requests: self.rows.iter().map(|row| row.unpriced_requests).sum(),
            rows: self.rows,
            unsaved,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_ai::{openai_direct_provider, GEMINI_BASE_URL};
    use serde_json::json;

    #[test]
    fn responses_bill_cached_and_written_tokens_at_their_own_rates() {
        let provider = ProviderConfig {
            model: "gpt-6.2-sol".into(),
            ..openai_direct_provider()
        };
        let usage = Usage::text(
            &provider,
            "fixture-key",
            &json!({
                "status":"incomplete",
                "usage": {
                    "input_tokens":500,
                    "input_tokens_details":{"cached_tokens":100,"cache_write_tokens":200},
                    "output_tokens":80,
                    "output_tokens_details":{"reasoning_tokens":40}
                }
            }),
        );
        assert_eq!(usage.estimated_usd, Some(0.00171));
        assert_eq!(usage.model, "gpt-6.2-sol");
    }

    #[test]
    fn openai_duration_and_token_transcription_use_different_units() {
        let duration = json!({"usage":{"type":"duration","seconds":24.0}});
        let duration_usage = Usage::openai_speech("gpt-transcribe", "fixture-key", &duration, 30.0);
        assert!((duration_usage.estimated_usd.unwrap() - 0.0018).abs() < 1e-12);
        let tokens = json!({"usage":{"type":"tokens","input_tokens":2000,"output_tokens":100}});
        let token_usage =
            Usage::openai_speech("gpt-4o-mini-transcribe", "fixture-key", &tokens, 30.0);
        assert_eq!(token_usage.estimated_usd, Some(0.003));
        assert!(
            Usage::openai_speech("gpt-4o-mini-transcribe", "fixture-key", &duration, 30.0)
                .estimated_usd
                .is_none()
        );
    }

    #[test]
    fn gemini_counts_thinking_and_separates_cached_audio_from_text() {
        let payload = json!({"usageMetadata":{
            "promptTokenCount":1000, "cachedContentTokenCount":200,
            "candidatesTokenCount":20,"thoughtsTokenCount":10,"toolUsePromptTokenCount":50,
            "promptTokensDetails":[{"modality":"AUDIO","tokenCount":500},{"modality":"TEXT","tokenCount":500}],
            "cacheTokensDetails":[{"modality":"AUDIO","tokenCount":100},{"modality":"TEXT","tokenCount":100}]
        }});
        let usage = Usage::gemini_speech(
            "models/gemini-2.5-flash-lite",
            "fixture-key",
            &payload,
            false,
        );
        assert_eq!(usage.model, "gemini-2.5-flash-lite");
        assert_eq!(usage.estimated_usd, Some(0.000181));
        assert!(Usage::gemini_speech(
            "gemini-2.5-flash-lite",
            "fixture-key",
            &json!({"usageMetadata":{"promptTokenCount":1000}}),
            false
        )
        .estimated_usd
        .is_none());
    }

    #[test]
    fn unknown_or_custom_prices_are_not_zero_cost() {
        let mut provider = openai_direct_provider();
        assert!(Usage::text(&provider, "fixture-key", &json!({}))
            .estimated_usd
            .is_none());
        provider.model = "gpt-unknown".into();
        let usage = Usage::text(
            &provider,
            "fixture-key",
            &json!({"usage":{"input_tokens":10,"output_tokens":5}}),
        );
        assert!(usage.estimated_usd.is_none());
        provider.kind = "gemini".into();
        provider.base_url = "https://example.invalid/v1".into();
        provider.model = "gemini-3.5-flash-lite".into();
        let payload = json!({"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":5}});
        assert_eq!(
            Usage::text(&provider, "fixture-key", &payload).provider,
            Provider::Custom
        );
        assert!(Usage::text(&provider, "fixture-key", &payload)
            .estimated_usd
            .is_none());
        provider.base_url = GEMINI_BASE_URL.into();
        assert_eq!(
            Usage::text(&provider, "fixture-key", &payload).estimated_usd,
            Some(0.0000425)
        );
    }

    #[test]
    fn rates_follow_published_dates_and_context_tiers() {
        let before = NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        let after = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let january = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        let price = |provider, model, date| match model_rate(provider, model, date) {
            Some(Rate::Tokens(rates)) => rates,
            _ => panic!("expected token price for {model} at {date}"),
        };
        assert_eq!(
            price(Provider::Gemini, "gemini-4-carbon", before).input,
            2.0
        );
        assert_eq!(price(Provider::Gemini, "gemini-4-carbon", after).input, 4.0);
        assert_eq!(price(Provider::Gemini, "gemini-2.5-pro", after).input, 0.75);
        assert_eq!(
            price(Provider::Gemini, "gemini-2.5-pro", january).input,
            1.50
        );
        assert!(model_rate(Provider::Openai, "gpt-5.6-sol", after).is_none());
        let rates = price(Provider::Openai, "gpt-6.2-sol", before);
        assert_eq!(
            rates.estimate(Tokens {
                input: 300_000,
                output: 1_000,
                ..Tokens::default()
            }),
            Some(1.215)
        );
    }
}
