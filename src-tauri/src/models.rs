use crate::text_ai::{
    api_headers, connection_error, read_provider_json, shared_client, ProviderConfig,
    OPENAI_BASE_URL,
};
use chrono::{NaiveDate, Utc};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::time::{Duration, Instant};

#[derive(Serialize)]
pub struct ModelCatalog {
    pub text: Vec<String>,
    pub speech: Vec<String>,
}

pub fn list(provider: &ProviderConfig, key: &str) -> Result<ModelCatalog, String> {
    let root = provider
        .official_api_root()
        .ok_or("請選擇 ChatGPT 或 Gemini 官方 API。")?;
    let url = Url::parse(&format!("{root}/models")).map_err(|_| "模型清單網址無效。")?;
    fetch(url, root == OPENAI_BASE_URL, key)
}

fn fetch(url: Url, openai: bool, key: &str) -> Result<ModelCatalog, String> {
    let headers = api_headers(if openai { "openai" } else { "gemini" }, key)?;
    let client = shared_client()?;
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut page_token = String::new();
    let mut seen_tokens = HashSet::new();
    let mut gemini_models = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("載入模型逾時，請重試。".into());
        }
        let mut request = client
            .get(url.clone())
            .headers(headers.clone())
            .timeout(remaining);
        if !openai {
            request = request.query(&[("pageSize", "1000")]);
            if !page_token.is_empty() {
                request = request.query(&[("pageToken", &page_token)]);
            }
        }
        let page = read_provider_json(request.send().map_err(connection_error)?)?;
        if openai {
            return populated(openai_catalog(page, key)?);
        }
        let page: GeminiPage =
            serde_json::from_value(page).map_err(|_| "無法讀取 Gemini 模型清單。")?;
        gemini_models.extend(page.models);
        page_token = page.next_page_token;
        if page_token.is_empty() {
            return populated(gemini_catalog(gemini_models, key));
        }
        if seen_tokens.len() >= 20 || !seen_tokens.insert(page_token.clone()) {
            return Err("Gemini 未能回傳完整模型清單，請重試。".into());
        }
    }
}

fn populated(mut catalog: ModelCatalog) -> Result<ModelCatalog, String> {
    for models in [&mut catalog.text, &mut catalog.speech] {
        let mut seen = HashSet::new();
        models.retain(|model| seen.insert(model.clone()));
    }
    if catalog.text.is_empty() && catalog.speech.is_empty() {
        return Err("呢條金鑰暫時冇可用嘅文字或語音模型。".into());
    }
    Ok(catalog)
}

#[derive(Deserialize)]
struct OpenAiPage {
    data: Vec<OpenAiModel>,
}

#[derive(Deserialize)]
struct OpenAiModel {
    id: String,
    #[serde(default)]
    created: u64,
    shutdown_date: Option<String>,
}

pub(crate) fn openai_speech_model(id: &str) -> bool {
    id == "whisper-1"
        || (id.starts_with("gpt-")
            && id.split('-').any(|part| part == "transcribe")
            && !id
                .split('-')
                .any(|part| matches!(part, "realtime" | "live" | "diarize")))
}

fn openai_text_model(id: &str) -> bool {
    let general = id
        .strip_prefix("gpt-")
        .or_else(|| id.strip_prefix("chatgpt-"))
        .or_else(|| id.strip_prefix('o'))
        .is_some_and(|suffix| suffix.starts_with(|character: char| character.is_ascii_digit()));
    (general || matches!(id, "chat-latest" | "chatgpt-latest"))
        && !id.split('-').any(|part| {
            matches!(
                part,
                "image"
                    | "audio"
                    | "speech"
                    | "tts"
                    | "transcribe"
                    | "realtime"
                    | "live"
                    | "moderation"
                    | "instruct"
                    | "embedding"
                    | "search"
                    | "codex"
                    | "oss"
                    | "cyber"
                    | "bio"
            )
        })
}

fn openai_catalog(page: Value, key: &str) -> Result<ModelCatalog, String> {
    let mut page: OpenAiPage =
        serde_json::from_value(page).map_err(|_| "無法讀取 OpenAI 模型清單。")?;
    page.data.sort_by(|left, right| {
        right
            .created
            .cmp(&left.created)
            .then_with(|| left.id.cmp(&right.id))
    });
    let mut catalog = ModelCatalog {
        text: Vec::new(),
        speech: Vec::new(),
    };
    let today = Utc::now().date_naive();
    for model in page.data.into_iter().filter(|model| {
        safe_id(&model.id, key)
            && model
                .shutdown_date
                .as_deref()
                .and_then(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
                .is_none_or(|date| date > today)
    }) {
        if openai_speech_model(&model.id) {
            catalog.speech.push(model.id);
        } else if openai_text_model(&model.id) {
            catalog.text.push(model.id);
        }
    }
    Ok(catalog)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiPage {
    #[serde(default)]
    models: Vec<GeminiModel>,
    #[serde(default)]
    next_page_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiModel {
    name: String,
    #[serde(default)]
    supported_generation_methods: Vec<String>,
}

pub(crate) fn gemini_transcribe_model(id: &str) -> bool {
    let id = id.strip_prefix("models/").unwrap_or(id);
    id.starts_with("gemini-")
        && id.split('-').any(|part| part == "transcribe")
        && !id.split('-').any(|part| part == "live")
}

fn gemini_catalog(models: Vec<GeminiModel>, key: &str) -> ModelCatalog {
    let mut ids: Vec<_> = models
        .into_iter()
        .filter_map(|model| {
            let id = model.name.strip_prefix("models/")?;
            let generates_content = model
                .supported_generation_methods
                .iter()
                .any(|method| method == "generateContent");
            (generates_content || gemini_transcribe_model(id)).then(|| id.to_owned())
        })
        .filter(|id| {
            safe_id(id, key)
                && id.starts_with("gemini-")
                && !id.split('-').any(|part| {
                    matches!(
                        part,
                        "tts"
                            | "live"
                            | "audio"
                            | "image"
                            | "embedding"
                            | "omni"
                            | "robotics"
                            | "banana"
                            | "computer"
                            | "research"
                    )
                })
        })
        .collect();
    ids.sort_by_cached_key(|id| {
        let version: Vec<u32> = id
            .split('-')
            .nth(1)
            .unwrap_or_default()
            .split('.')
            .filter_map(|part| part.parse().ok())
            .collect();
        (std::cmp::Reverse(version), id.clone())
    });
    ModelCatalog {
        text: ids
            .iter()
            .filter(|id| !gemini_transcribe_model(id))
            .cloned()
            .collect(),
        speech: ids,
    }
}

fn safe_id(id: &str, key: &str) -> bool {
    !id.is_empty()
        && id.len() <= 150
        && !id.contains(key)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn openai_catalog_separates_speech_models_and_sorts_text_by_creation() {
        let page = json!({"data": [
            {"id":"gpt-5.4-mini","created":1},
            {"id":"gpt-6.2-sol","created":2},
            {"id":"gpt-6.2-sol","created":2},
            {"id":"gpt-3.5-turbo","created":1,"shutdown_date":"2026-10-23"},
            {"id":"gpt-transcribe","created":3},
            {"id":"gpt-4o-mini-transcribe-2025-12-15","created":2,"shutdown_date":"2999-01-01"},
            {"id":"gpt-4o-transcribe-diarize"},
            {"id":"gpt-image-2"},
            {"id":"gpt-6-audio"},
            {"id":"gpt-7-fixture-key"},
            {"id":"text-embedding-3-large"}
        ]});
        let catalog = populated(openai_catalog(page, "fixture-key").unwrap()).unwrap();
        assert_eq!(catalog.text, ["gpt-6.2-sol", "gpt-5.4-mini"]);
        assert_eq!(
            catalog.speech,
            ["gpt-transcribe", "gpt-4o-mini-transcribe-2025-12-15"]
        );
    }

    #[test]
    fn gemini_catalog_reads_each_page_and_filters_by_supported_generation_method() {
        let pages = [
            json!({
                "models": [
                    {"name":"models/gemini-3.8-flash","supportedGenerationMethods":["generateContent"]},
                    {"name":"models/gemini-3.8-flash-tts","supportedGenerationMethods":["generateContent"]}
                ],
                "nextPageToken":"next+1"
            }),
            json!({"models": [
                {"name":"models/gemini-4-hydrogen","supportedGenerationMethods":["generateContent"]},
                {"name":"models/gemini-4-live","supportedGenerationMethods":["bidiGenerateContent"]},
                {"name":"models/gemini-3.5-transcribe","supportedGenerationMethods":[]},
                {"name":"models/gemini-3.5-transcribe-live","supportedGenerationMethods":["bidiGenerateContent"]}
            ]}),
        ];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = Url::parse(&format!(
            "http://{}/v1beta/models",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut requests = Vec::new();
            for page in pages {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("Catalog request not received: {error}"),
                    }
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut buff = BufReader::new(&mut stream);
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    if buff.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    headers.push_str(&line);
                }
                requests.push(headers);
                let body = page.to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            requests
        });
        let catalog = fetch(url, false, "gemini-fixture-key").unwrap();
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("GET /v1beta/models?pageSize=1000 "));
        assert!(requests[1].starts_with("GET /v1beta/models?pageSize=1000&pageToken=next%2B1 "));
        assert!(requests
            .iter()
            .all(|request| request.contains("x-goog-api-key: gemini-fixture-key")));
        assert_eq!(catalog.text, ["gemini-4-hydrogen", "gemini-3.8-flash"]);
        assert_eq!(
            catalog.speech,
            [
                "gemini-4-hydrogen",
                "gemini-3.8-flash",
                "gemini-3.5-transcribe"
            ]
        );
    }
}
