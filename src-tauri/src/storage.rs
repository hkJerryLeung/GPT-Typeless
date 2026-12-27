mod vocabulary;
pub use vocabulary::{ConfigSnapshot, VocabularyEdit, VocabularyMutation};

use crate::api_usage::{Metered, UsageLedger, UsageReport};
use crate::text_ai::{
    self, ProviderConfig, GEMINI_BASE_URL, GEMINI_DIRECT_PROVIDER_ID, OPENAI_BASE_URL,
    OPENAI_DIRECT_PROVIDER_ID,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptionService {
    #[default]
    ChatGpt,
    OpenAi,
    Gemini,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub chatgpt_token: String,
    pub transcription_service: TranscriptionService,
    pub transcription_provider_id: Option<String>,
    #[serde(skip_serializing)]
    pub openai_api_key: Option<String>,
    #[serde(skip_deserializing)]
    pub has_openai_key: bool,
    pub oai_client_build_number: String,
    pub oai_client_version: String,
    pub oai_device_id: String,
    pub hotkey: String,
    pub recording_format: String,
    pub audio_device: Option<String>,
    pub auto_insert: bool,
    pub shortcut_behavior: String,
    pub fn_shortcut_enabled: bool,
    pub text_mode: String,
    pub translation_language: String,
    pub language_variant: String,
    pub tone: String,
    pub custom_instructions: String,
    pub active_provider_id: Option<String>,
    pub providers: Vec<ProviderConfig>,
    pub dictionary: Vec<DictionaryEntry>,
    pub snippets: Vec<Snippet>,
    pub app_rules: Vec<AppRule>,
    pub history_enabled: bool,
    pub auto_update_enabled: bool,
    pub web_search_enabled: bool,
    pub sound_enabled: bool,
    pub voice_bar_enabled: bool,
    pub appearance: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            chatgpt_token: String::new(),
            transcription_service: TranscriptionService::default(),
            transcription_provider_id: None,
            openai_api_key: None,
            has_openai_key: false,
            oai_client_build_number: String::new(),
            oai_client_version: String::new(),
            oai_device_id: String::new(),
            hotkey: if cfg!(target_os = "macos") {
                "Cmd+Shift+R"
            } else {
                "Ctrl+Shift+R"
            }
            .into(),
            recording_format: "wav".into(),
            audio_device: None,
            auto_insert: true,
            shortcut_behavior: "hold".into(),
            fn_shortcut_enabled: false,
            text_mode: "raw".into(),
            translation_language: "English".into(),
            language_variant: "zh-Hant-HK".into(),
            tone: "natural".into(),
            custom_instructions: String::new(),
            active_provider_id: None,
            providers: Vec::new(),
            dictionary: Vec::new(),
            snippets: Vec::new(),
            app_rules: Vec::new(),
            history_enabled: true,
            auto_update_enabled: true,
            web_search_enabled: false,
            sound_enabled: true,
            voice_bar_enabled: true,
            appearance: "system".into(),
        }
    }
}

impl AppConfig {
    fn provider(&self, id: &str) -> Option<ProviderConfig> {
        self.providers
            .iter()
            .find(|provider| provider.id == id)
            .cloned()
            .or_else(|| (id == OPENAI_DIRECT_PROVIDER_ID).then(text_ai::openai_direct_provider))
    }

    pub fn speech_provider(&self) -> Result<Option<ProviderConfig>, String> {
        let (kind, default_id) = match self.transcription_service {
            TranscriptionService::ChatGpt => return Ok(None),
            TranscriptionService::OpenAi => ("openai", OPENAI_DIRECT_PROVIDER_ID),
            TranscriptionService::Gemini => ("gemini", GEMINI_DIRECT_PROVIDER_ID),
        };
        let id = self
            .transcription_provider_id
            .as_deref()
            .unwrap_or(default_id);
        self.provider(id)
            .filter(|provider| provider.kind == kind && provider.official_api_root().is_some())
            .map(Some)
            .ok_or_else(|| "請喺 AI 服務選擇 ChatGPT 或 Gemini 官方 API 做語音辨識。".into())
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct DictionaryEntry {
    pub id: String,
    pub term: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct Snippet {
    pub id: String,
    pub trigger: String,
    pub content: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AppRule {
    pub id: String,
    pub app_name: String,
    pub tone: String,
    pub instructions: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TranscriptionHistory {
    pub id: String,
    pub text: String,
    pub duration: u64,
    pub timestamp: i64,
    #[serde(default)]
    pub raw_text: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub app_name: String,
}

#[derive(Serialize)]
pub struct HistorySnapshot {
    pub entries: Vec<TranscriptionHistory>,
    pub version: String,
}

// Only the metadata is needed to prepend a result already held by the UI.
#[derive(Serialize)]
pub struct HistoryReceipt {
    id: String,
    timestamp: i64,
    duration: u64,
    previous_version: String,
    version: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum HistoryMutation {
    Saved { version: String },
    Changed { current: HistorySnapshot },
}

// Local cache validator only. This is not a signature or an authorization check.
fn history_version(bytes: &[u8]) -> String {
    use std::hash::{DefaultHasher, Hasher};
    let mut state = DefaultHasher::new();
    state.write(bytes);
    format!("{:016x}", state.finish())
}

fn available_history_id(base: String, used: &HashSet<String>) -> String {
    if !used.contains(&base) {
        return base;
    }
    let mut suffix = 1;
    while used.contains(&format!("{base}-{suffix}")) {
        suffix += 1;
    }
    format!("{base}-{suffix}")
}

#[derive(Clone)]
pub struct Storage {
    directory: PathBuf,
    lock: Arc<Mutex<()>>,
    pending_usage: Arc<Mutex<UsageLedger>>,
}

impl Storage {
    pub fn new(directory: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(directory.join("recordings")).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&directory, &directory.join("recordings")] {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(Self {
            directory,
            lock: Arc::new(Mutex::new(())),
            pending_usage: Arc::new(Mutex::new(UsageLedger::default())),
        })
    }

    pub fn recordings_dir(&self) -> PathBuf {
        self.directory.join("recordings")
    }

    pub fn record_api_response<T>(&self, reply: Metered<T>) -> Result<T, String> {
        if let Ok(mut pending) = self.pending_usage.lock() {
            pending.add(reply.usage);
            let _ = self.flush_usage(&mut pending);
        }
        reply.output
    }

    pub fn usage_report(&self) -> Result<UsageReport, String> {
        let mut pending = self
            .pending_usage
            .lock()
            .map_err(|error| error.to_string())?;
        if !pending.is_empty() {
            if let Ok(ledger) = self.flush_usage(&mut pending) {
                return Ok(ledger.report(false));
            }
        }
        let mut ledger = self.read_usage()?;
        ledger.merge(&pending);
        Ok(ledger.report(!pending.is_empty()))
    }

    fn read_usage(&self) -> Result<UsageLedger, String> {
        match fs::read(self.directory.join("api-usage.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(UsageLedger::default())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    // Hold the sidecar lock across the whole read/modify/rename transaction.
    // Locking the JSON file itself would lose exclusion after replacement.
    fn lock_file(&self, name: &str) -> Result<fs::File, String> {
        let lock_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.directory.join(name))
            .map_err(|error| error.to_string())?;
        lock_file.lock().map_err(|error| error.to_string())?;
        Ok(lock_file)
    }

    fn flush_usage(&self, pending: &mut UsageLedger) -> Result<UsageLedger, String> {
        let _lock = self.lock_file("api-usage.lock")?;
        let mut ledger = self.read_usage()?;
        ledger.merge(pending);
        let bytes = serde_json::to_vec(&ledger).map_err(|error| error.to_string())?;
        atomic_write(&self.directory.join("api-usage.json"), &bytes)?;
        *pending = UsageLedger::default();
        Ok(ledger)
    }

    pub fn load_settings(&self) -> Result<AppConfig, String> {
        let path = self.directory.join("settings.json");
        if !path.exists() {
            return Ok(AppConfig::default());
        }
        serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("無法讀取設定: {e}"))
    }

    pub fn load_config(&self) -> Result<AppConfig, String> {
        let _guard = self.lock.lock().map_err(|e| e.to_string())?;
        let mut config = self.load_settings()?;
        #[cfg(target_os = "macos")]
        {
            config.chatgpt_token = self.chatgpt_token()?;
        }
        config.has_openai_key = !self.openai_api_key()?.is_empty();
        for provider in &mut config.providers {
            provider.api_key.clear();
            provider.has_key = !self.provider_key(&provider.id)?.is_empty();
        }
        Ok(config)
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<(), String> {
        let _guard = self.lock.lock().map_err(|e| e.to_string())?;
        let _file = self.lock_file("settings.lock")?;
        // A stale settings dialog must not undo an edit by another window.
        let current = self.load_settings()?;
        if current.dictionary != config.dictionary || current.snippets != config.snippets {
            return Err("詞庫或常用短語已有更新。請重新載入設定後再儲存。".into());
        }
        let openai_key = config
            .openai_api_key
            .as_deref()
            .map(normalize_openai_key)
            .transpose()?;
        #[cfg(not(target_os = "macos"))]
        if openai_key.is_some() {
            return Err("呢個版本只支援 macOS 鑰匙圈".into());
        }
        let mut ids = std::collections::HashSet::new();
        for provider in &config.providers {
            validate_provider_id(&provider.id)?;
            if !ids.insert(&provider.id) {
                return Err("供應商識別重複".into());
            }
            validate_builtin_provider(provider)?;
            if !provider.model.trim().is_empty() || !provider.polish_model.trim().is_empty() {
                text_ai::validate_provider(provider)?;
            }
        }
        config.speech_provider()?;
        let bytes = settings_bytes(config)?;
        #[cfg(target_os = "macos")]
        return save_credentials_and_settings(
            config,
            openai_key,
            &self.directory.join("settings.json"),
            &bytes,
        );
        #[cfg(not(target_os = "macos"))]
        {
            if config
                .providers
                .iter()
                .any(|provider| !provider.api_key.trim().is_empty())
            {
                return Err("呢個版本只支援 macOS 鑰匙圈".into());
            }
            atomic_write(&self.directory.join("settings.json"), &bytes)
        }
    }

    pub fn chatgpt_token(&self) -> Result<String, String> {
        #[cfg(target_os = "macos")]
        {
            load_token()
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(self.load_settings()?.chatgpt_token)
        }
    }

    pub fn openai_api_key(&self) -> Result<String, String> {
        #[cfg(target_os = "macos")]
        {
            keychain_read(OPENAI_KEY_ACCOUNT)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(String::new())
        }
    }

    pub fn text_provider(
        &self,
        config: &AppConfig,
        provider_id: Option<&str>,
    ) -> Result<(ProviderConfig, String), String> {
        let id = provider_id
            .or(config.active_provider_id.as_deref())
            .ok_or("請先喺 AI 設定選擇供應商同模型")?;
        let provider = config.provider(id).ok_or("搵唔到所選供應商")?;
        validate_builtin_provider(&provider)?;
        Ok((provider, self.provider_key(id)?))
    }

    pub fn draft_provider_key(&self, provider: &ProviderConfig) -> Result<String, String> {
        validate_builtin_provider(provider)?;
        let entered_key = provider.api_key.trim();
        if !entered_key.is_empty() {
            return Ok(entered_key.into());
        }
        if let Some(saved) = self.load_settings()?.provider(&provider.id) {
            if saved.kind != provider.kind || saved.base_url.trim() != provider.base_url.trim() {
                return Err("API 服務已更改，請重新輸入金鑰。".into());
            }
        }
        self.provider_key(&provider.id)
    }

    fn settings_object(&self) -> Result<serde_json::Value, String> {
        match fs::read(self.directory.join("settings.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "無法讀取設定".to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::json!({})),
            Err(e) => Err(e.to_string()),
        }
    }

    // The live voice bar changes only this setting. Do not load or rewrite
    // Keychain credentials, and preserve any fields from future versions.
    pub fn save_translation_language(&self, language: &str) -> Result<(), String> {
        let language = language.trim();
        if language.is_empty() || language.len() > 256 || language.chars().any(char::is_control) {
            return Err("翻譯語言無效".into());
        }
        let _guard = self.lock.lock().map_err(|e| e.to_string())?;
        let _file = self.lock_file("settings.lock")?;
        let path = self.directory.join("settings.json");
        let mut settings = self.settings_object()?;
        let object = settings.as_object_mut().ok_or("設定格式無效")?;
        object.insert("translation_language".into(), language.into());
        let bytes = serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?;
        atomic_write(&path, &bytes)
    }

    #[cfg(test)]
    fn history(&self) -> Result<Vec<TranscriptionHistory>, String> {
        Ok(self.history_snapshot()?.entries)
    }

    pub fn history_snapshot(&self) -> Result<HistorySnapshot, String> {
        let path = self.directory.join("history.json");
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => b"[]".to_vec(),
            Err(error) => return Err(error.to_string()),
        };
        let mut history: Vec<TranscriptionHistory> =
            serde_json::from_slice(&bytes).map_err(|e| format!("無法讀取歷史記錄: {e}"))?;
        history.sort_by_key(|item| std::cmp::Reverse(item.timestamp));
        history.truncate(1000);
        // Older versions used milliseconds as IDs. Reserve existing IDs before
        // repairing collisions in memory so a deletion can target just one row.
        let mut ids: HashSet<_> = history.iter().map(|row| row.id.clone()).collect();
        if ids.len() < history.len() || ids.contains("") {
            let mut seen = HashSet::new();
            for row in &mut history {
                if row.id.is_empty() || !seen.insert(row.id.clone()) {
                    row.id = available_history_id(row.timestamp.to_string(), &ids);
                    ids.insert(row.id.clone());
                }
            }
        }
        Ok(HistorySnapshot {
            entries: history,
            version: history_version(&bytes),
        })
    }

    pub fn add_history(&self, text: String, duration: u64) -> Result<(), String> {
        self.add_dictation_history(text, String::new(), "raw".into(), String::new(), duration)
            .map(|_| ())
    }

    pub fn add_dictation_history(
        &self,
        text: String,
        raw_text: String,
        mode: String,
        app_name: String,
        duration: u64,
    ) -> Result<HistoryReceipt, String> {
        let _guard = self.lock_file("history.lock")?;
        let HistorySnapshot {
            mut entries,
            version: previous_version,
        } = self.history_snapshot()?;
        let timestamp = chrono::Utc::now().timestamp_millis();
        let ids = entries.iter().map(|row| row.id.clone()).collect();
        let id = available_history_id(timestamp.to_string(), &ids);
        entries.insert(
            0,
            TranscriptionHistory {
                id: id.clone(),
                text,
                duration,
                timestamp,
                raw_text,
                mode,
                app_name,
            },
        );
        entries.truncate(1000);
        let version = self.write_history(&entries)?;
        Ok(HistoryReceipt {
            id,
            timestamp,
            duration,
            previous_version,
            version,
        })
    }

    pub fn provider_key(&self, id: &str) -> Result<String, String> {
        validate_provider_id(id)?;
        if id == OPENAI_DIRECT_PROVIDER_ID {
            return self.openai_api_key();
        }
        #[cfg(target_os = "macos")]
        {
            keychain_read(&format!("provider:{id}"))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("呢個版本只支援 macOS 鑰匙圈".into())
        }
    }

    pub fn clear_provider_key(&self, id: &str) -> Result<(), String> {
        validate_provider_id(id)?;
        let _guard = self.lock.lock().map_err(|e| e.to_string())?;
        #[cfg(target_os = "macos")]
        {
            keychain_write(&format!("provider:{id}"), "")
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("呢個版本只支援 macOS 鑰匙圈".into())
        }
    }

    fn modify_history(
        &self,
        expected: &str,
        apply: impl FnOnce(&mut Vec<TranscriptionHistory>) -> Result<(), String>,
    ) -> Result<HistoryMutation, String> {
        let _guard = self.lock_file("history.lock")?;
        let mut current = self.history_snapshot()?;
        if current.version != expected {
            return Ok(HistoryMutation::Changed { current });
        }
        apply(&mut current.entries)?;
        Ok(HistoryMutation::Saved {
            version: self.write_history(&current.entries)?,
        })
    }

    pub fn update_history(
        &self,
        expected: &str,
        id: &str,
        text: String,
    ) -> Result<HistoryMutation, String> {
        self.modify_history(expected, |history| {
            let item = history
                .iter_mut()
                .find(|item| item.id == id)
                .ok_or("搵唔到記錄")?;
            item.text = text;
            Ok(())
        })
    }

    pub fn delete_history(&self, expected: &str, id: &str) -> Result<HistoryMutation, String> {
        self.modify_history(expected, |history| {
            let position = history
                .iter()
                .position(|row| row.id == id)
                .ok_or("搵唔到記錄")?;
            history.remove(position);
            Ok(())
        })
    }

    pub fn clear_history(&self, expected: &str) -> Result<HistoryMutation, String> {
        self.modify_history(expected, |history| {
            history.clear();
            Ok(())
        })
    }

    fn write_history(&self, history: &[TranscriptionHistory]) -> Result<String, String> {
        let bytes = serde_json::to_vec(history).map_err(|e| e.to_string())?;
        atomic_write(&self.directory.join("history.json"), &bytes)?;
        Ok(history_version(&bytes))
    }
}

fn settings_bytes(config: &AppConfig) -> Result<Vec<u8>, String> {
    let mut settings = serde_json::to_value(config).map_err(|e| e.to_string())?;
    let object = settings.as_object_mut().ok_or("設定格式無效")?;
    object.remove("has_openai_key");
    #[cfg(target_os = "macos")]
    object.remove("chatgpt_token");
    if let Some(providers) = object.get_mut("providers").and_then(|p| p.as_array_mut()) {
        for provider in providers {
            if let Some(object) = provider.as_object_mut() {
                object.remove("api_key");
                object.remove("has_key");
            }
        }
    }
    serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temp = path.with_extension("json.tmp");
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).map_err(|e| e.to_string())?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())?;
    fs::rename(temp, path).map_err(|e| e.to_string())
}

pub fn normalize_token(token: &str) -> Result<String, String> {
    let token = token.trim();
    let token = token.strip_prefix("Bearer ").unwrap_or(token).trim();
    if token.chars().any(char::is_whitespace) {
        return Err("Token 內含空白或換行，請只貼上 Authorization 的 Token 部分".into());
    }
    if token.starts_with("sk-") {
        return Err("呢度需要 ChatGPT 登入 Token；一般 OpenAI API key 不適用".into());
    }
    Ok(token.into())
}

fn normalize_openai_key(key: &str) -> Result<&str, String> {
    if key.is_empty() {
        return Ok("");
    }
    let key = key.trim();
    if !key.starts_with("sk-")
        || key.len() <= 3
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err("請貼上以 sk- 開頭嘅 OpenAI API 金鑰".into());
    }
    Ok(key)
}

#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "com.gpttypeless";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "chatgpt-token";
#[cfg(target_os = "macos")]
const OPENAI_KEY_ACCOUNT: &str = "openai-api-key";

#[cfg(target_os = "macos")]
fn load_token() -> Result<String, String> {
    match security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| "鑰匙圈內嘅 Token 格式無效".into()),
        Err(e) if e.code() == -25300 => Ok(String::new()),
        Err(e) => Err(format!("無法讀取 macOS 鑰匙圈: {e}")),
    }
}

fn validate_provider_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > 80
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("供應商識別無效".into());
    }
    Ok(())
}

fn validate_builtin_provider(provider: &ProviderConfig) -> Result<(), String> {
    match provider.id.as_str() {
        OPENAI_DIRECT_PROVIDER_ID if provider.official_api_root() != Some(OPENAI_BASE_URL) => {
            Err("ChatGPT API 金鑰只可連接 OpenAI 官方 API。".into())
        }
        GEMINI_DIRECT_PROVIDER_ID if provider.official_api_root() != Some(GEMINI_BASE_URL) => {
            Err("Gemini API 金鑰只可連接 Gemini 官方 API。".into())
        }
        _ => Ok(()),
    }
}

#[cfg(target_os = "macos")]
fn keychain_read(account: &str) -> Result<String, String> {
    match security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, account) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| "鑰匙圈資料無效".into()),
        Err(error) if error.code() == -25300 => Ok(String::new()),
        Err(error) => Err(format!("無法讀取鑰匙圈: {error}")),
    }
}

#[cfg(target_os = "macos")]
fn keychain_write(account: &str, key: &str) -> Result<(), String> {
    use security_framework::passwords::{delete_generic_password, set_generic_password};
    let result = if key.is_empty() {
        delete_generic_password(KEYCHAIN_SERVICE, account)
    } else {
        set_generic_password(KEYCHAIN_SERVICE, account, key.as_bytes())
    };
    match result {
        Ok(()) => Ok(()),
        Err(error) if key.is_empty() && error.code() == -25300 => Ok(()),
        Err(error) => Err(format!("無法儲存鑰匙圈: {error}")),
    }
}

#[cfg(target_os = "macos")]
fn save_credentials_and_settings(
    config: &AppConfig,
    openai_key: Option<&str>,
    path: &Path,
    bytes: &[u8],
) -> Result<(), String> {
    let mut changes = vec![(KEYCHAIN_ACCOUNT.to_owned(), config.chatgpt_token.as_str())];
    if let Some(key) = openai_key {
        changes.push((OPENAI_KEY_ACCOUNT.into(), key));
    }
    for provider in &config.providers {
        let key = provider.api_key.trim();
        if provider.id != OPENAI_DIRECT_PROVIDER_ID && !key.is_empty() {
            changes.push((format!("provider:{}", provider.id), key));
        }
    }
    let mut applied = Vec::new();
    let saved = (|| {
        for (account, key) in &changes {
            let previous = keychain_read(account)?;
            if previous != *key {
                keychain_write(account, key)?;
                applied.push((account, previous));
            }
        }
        atomic_write(path, bytes)
    })();
    if let Err(error) = saved {
        let mut restoration_failed = false;
        for (account, previous) in applied.into_iter().rev() {
            restoration_failed |= keychain_write(account, &previous).is_err();
        }
        if restoration_failed {
            return Err(format!("{error}。部分金鑰無法還原，請檢查 macOS 鑰匙圈。"));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_persists_across_instances_and_keeps_unpriced_calls() {
        use crate::api_usage::{Provider, Usage};

        let directory = std::env::temp_dir().join(format!(
            "gpttypeless-usage-concurrent-{}",
            std::process::id()
        ));
        let initial = Storage::new(directory.clone()).unwrap();
        let empty = serde_json::to_value(initial.usage_report().unwrap()).unwrap();
        assert_eq!(empty["total_usd"], 0.0);
        assert_eq!(empty["rows"], serde_json::json!([]));
        let workers: Vec<_> = (0..8)
            .map(|request| {
                let store = Storage::new(directory.clone()).unwrap();
                std::thread::spawn(move || {
                    let output = store.record_api_response(Metered {
                        output: Err::<(), _>("No complete output".into()),
                        usage: Usage {
                            provider: Provider::Gemini,
                            model: "fixture-model".into(),
                            estimated_usd: (request < 6).then_some(0.001),
                        },
                    });
                    assert!(output.is_err());
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let reloaded = Storage::new(directory.clone()).unwrap();
        let report = serde_json::to_value(reloaded.usage_report().unwrap()).unwrap();
        assert_eq!(report["rows"][0]["requests"], 8);
        assert_eq!(report["unpriced_requests"], 2);
        assert_eq!(report["total_usd"], 0.006);
        assert_eq!(report["unsaved"], false);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn usage_write_failure_keeps_the_output_and_retries_without_double_counting() {
        use crate::api_usage::{Provider, Usage};

        let directory =
            std::env::temp_dir().join(format!("gpttypeless-usage-retry-{}", std::process::id()));
        let storage = Storage::new(directory.clone()).unwrap();
        let blocked_temp = directory.join("api-usage.json.tmp");
        fs::create_dir(&blocked_temp).unwrap();
        let result = storage.record_api_response(Metered {
            output: Ok("Private transcript"),
            usage: Usage {
                provider: Provider::Openai,
                model: "gpt-transcribe".into(),
                estimated_usd: Some(0.001),
            },
        });
        assert_eq!(result.unwrap(), "Private transcript");
        let pending = serde_json::to_value(storage.usage_report().unwrap()).unwrap();
        assert_eq!(pending["unsaved"], true);
        assert_eq!(pending["total_usd"], 0.001);
        fs::remove_dir(blocked_temp).unwrap();
        for _ in 0..2 {
            let saved = serde_json::to_value(storage.usage_report().unwrap()).unwrap();
            assert_eq!(saved["unsaved"], false);
            assert_eq!(saved["rows"][0]["requests"], 1);
        }
        assert!(!fs::read_to_string(directory.join("api-usage.json"))
            .unwrap()
            .contains("Private transcript"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn live_language_save_preserves_unrelated_settings_and_rejects_invalid_values() {
        let dir =
            std::env::temp_dir().join(format!("gpttypeless-language-test-{}", std::process::id()));
        let storage = Storage::new(dir.clone()).unwrap();
        let path = dir.join("settings.json");
        let original = serde_json::json!({"hotkey":"Cmd+Shift+R", "future": {"keep": true}, "providers": [{"id":"unchanged"}], "translation_language":"English"});
        fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
        storage.save_translation_language("日本語").unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["translation_language"], "日本語");
        assert_eq!(saved["future"], original["future"]);
        assert_eq!(saved["providers"], original["providers"]);
        assert_eq!(saved["hotkey"], original["hotkey"]);
        assert!(storage.save_translation_language(" \n ").is_err());
        assert!(storage.save_translation_language(&"x".repeat(257)).is_err());
        assert_eq!(
            fs::read(&path).unwrap(),
            serde_json::to_vec_pretty(&saved).unwrap()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_settings_keep_working_and_new_secrets_never_enter_settings() {
        let mut config: AppConfig =
            serde_json::from_str(r#"{"hotkey":"Cmd+Shift+R","audio_device":null}"#).unwrap();
        assert!(config.auto_insert);
        assert!(config.auto_update_enabled);
        assert!(config.providers.is_empty());
        assert!(config.transcription_service == TranscriptionService::ChatGpt);
        config.transcription_service = TranscriptionService::OpenAi;
        config.openai_api_key = Some("sk-test-local".into());
        config.has_openai_key = true;
        let response = serde_json::to_value(&config).unwrap();
        assert!(response.get("openai_api_key").is_none());
        assert_eq!(response["has_openai_key"], true);
        config.providers.push(crate::text_ai::ProviderConfig {
            id: "gemini-test".into(),
            name: "Gemini".into(),
            kind: "gemini".into(),
            base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
            model: "fixture-model".into(),
            polish_model: "fixture-polish-model".into(),
            speech_model: "gemini-3.5-transcribe".into(),
            api_key: "fixture-secret-never-persist".into(),
            has_key: true,
        });
        let encoded = String::from_utf8(settings_bytes(&config).unwrap()).unwrap();
        assert!(!encoded.contains("fixture-secret"));
        assert!(!encoded.contains("sk-test-local"));
        assert!(!encoded.contains("api_key"));
        assert!(!encoded.contains("has_key"));
        assert!(!encoded.contains("has_openai_key"));
        let saved: AppConfig = serde_json::from_str(&encoded).unwrap();
        assert!(saved.transcription_service == TranscriptionService::OpenAi);
        assert_eq!(
            saved.speech_provider().unwrap().unwrap().id,
            OPENAI_DIRECT_PROVIDER_ID
        );
        assert_eq!(saved.providers[0].model, "fixture-model");
        assert_eq!(saved.providers[0].polish_model, "fixture-polish-model");
        assert_eq!(saved.providers[0].speech_model, "gemini-3.5-transcribe");
        let mut unified = saved;
        unified.transcription_service = TranscriptionService::Gemini;
        unified.transcription_provider_id = Some("gemini-test".into());
        unified.active_provider_id = unified.transcription_provider_id.clone();
        assert_eq!(
            unified.speech_provider().unwrap().unwrap().id,
            unified.active_provider_id.as_deref().unwrap()
        );
        unified.providers[0].base_url = "https://example.invalid/v1beta".into();
        assert!(unified.speech_provider().is_err());
    }

    #[test]
    fn automatic_updates_default_on_and_persist_the_explicit_choice() {
        let old: AppConfig = serde_json::from_str("{}").unwrap();
        assert!(old.auto_update_enabled);

        let disabled: AppConfig = serde_json::from_str(r#"{"auto_update_enabled":false}"#).unwrap();
        assert!(!disabled.auto_update_enabled);
        let saved = settings_bytes(&disabled).unwrap();
        let loaded: AppConfig = serde_json::from_slice(&saved).unwrap();
        assert!(!loaded.auto_update_enabled);
    }

    #[test]
    fn token_normalization_accepts_header_and_rejects_other_key_types() {
        assert_eq!(normalize_token("  Bearer eyJtest  ").unwrap(), "eyJtest");
        assert!(normalize_token("sk-project-test").is_err());
        assert!(normalize_token("token\nother").is_err());
    }

    #[test]
    fn openai_key_validation_distinguishes_removal_from_invalid_credentials() {
        assert_eq!(
            normalize_openai_key("  sk-proj-test_1 \n").unwrap(),
            "sk-proj-test_1"
        );
        assert_eq!(normalize_openai_key("").unwrap(), "");
        for input in ["   ", "session-token", "sk-", "sk-invalid\nkey"] {
            assert!(normalize_openai_key(input).is_err());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_settings_do_not_contain_token() {
        let config = AppConfig {
            chatgpt_token: "test-secret-never-persist".into(),
            ..Default::default()
        };
        let text = String::from_utf8(settings_bytes(&config).unwrap()).unwrap();
        assert!(!text.contains("test-secret"));
        assert!(!text.contains("chatgpt_token"));
    }

    #[test]
    fn receipts_link_only_committed_snapshots_and_never_repeat_dictation_text() {
        let dir = std::env::temp_dir().join(format!(
            "gpttypeless-history-receipt-{}",
            std::process::id()
        ));
        let storage = Storage::new(dir.clone()).unwrap();
        let initial = storage.history_snapshot().unwrap();
        let receipt = storage
            .add_dictation_history(
                "剪輯作品".into(),
                "private raw".into(),
                "ask".into(),
                "Fixture App".into(),
                17,
            )
            .unwrap();
        let saved = storage.history_snapshot().unwrap();
        assert_eq!(receipt.previous_version, initial.version);
        assert_eq!(receipt.version, saved.version);
        assert_ne!(saved.version, initial.version);
        let row = &saved.entries[0];
        assert_eq!(receipt.id, row.id);
        assert_eq!(receipt.timestamp, row.timestamp);
        assert_eq!(receipt.duration, row.duration);
        let serialized = serde_json::to_string(&receipt).unwrap();
        assert!(serialized.len() < 200);
        for value in ["剪輯作品", "private raw", "Fixture App"] {
            assert!(!serialized.contains(value));
        }
        let blocked = dir.join("history.json.tmp");
        fs::create_dir(&blocked).unwrap();
        assert!(storage.add_history("must not appear".into(), 1).is_err());
        assert_eq!(storage.history_snapshot().unwrap().version, saved.version);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_history_edit_delete_and_clear_return_current_rows_without_writing() {
        let dir =
            std::env::temp_dir().join(format!("gpttypeless-history-stale-{}", std::process::id()));
        let first = Storage::new(dir.clone()).unwrap();
        let other = Storage::new(dir.clone()).unwrap();
        first.add_history("first".into(), 1).unwrap();
        let before = first.history_snapshot().unwrap();
        let id = &before.entries[0].id;
        let changed = other
            .update_history(&before.version, id, "concurrent edit".into())
            .unwrap();
        let HistoryMutation::Saved { version } = changed else {
            panic!("expected accepted edit")
        };
        assert_ne!(before.version, version);
        for mutation in [
            first.update_history(&before.version, id, "overwrite".into()),
            first.delete_history(&before.version, id),
            first.clear_history(&before.version),
        ] {
            let HistoryMutation::Changed { current } = mutation.unwrap() else {
                panic!("expected conflict")
            };
            assert_eq!(current.version, version);
            assert_eq!(current.entries[0].text, "concurrent edit");
        }
        other.add_history("new item".into(), 1).unwrap();
        assert!(matches!(
            first.clear_history(&version).unwrap(),
            HistoryMutation::Changed { .. }
        ));
        let latest = first.history_snapshot().unwrap();
        assert_eq!(latest.entries.len(), 2);
        assert!(matches!(
            first.delete_history(&latest.version, id).unwrap(),
            HistoryMutation::Saved { .. }
        ));
        assert_eq!(other.history().unwrap()[0].text, "new item");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_history_is_not_overwritten_by_append_or_stale_clear() {
        let dir = std::env::temp_dir().join(format!(
            "gpttypeless-history-corrupt-{}",
            std::process::id()
        ));
        let storage = Storage::new(dir.clone()).unwrap();
        let path = dir.join("history.json");
        let version = storage.history_snapshot().unwrap().version;
        fs::write(&path, b"[").unwrap();
        assert!(storage.clear_history(&version).is_err());
        assert!(storage.add_history("test".into(), 1).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"[");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn independent_history_writers_keep_every_successful_record() {
        let dir = std::env::temp_dir().join(format!(
            "gpttypeless-history-parallel-{}",
            std::process::id()
        ));
        let storage = Storage::new(dir.clone()).unwrap();
        let ready = Arc::new(std::sync::Barrier::new(8));
        let writers = (0..8)
            .map(|i| {
                let source = Storage::new(dir.clone()).unwrap();
                let ready = ready.clone();
                std::thread::spawn(move || {
                    ready.wait();
                    (0..6)
                        .map(|j| source.add_history(format!("writer {i}/{j}"), i))
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        let writes = writers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect::<Vec<_>>();
        let loaded = storage.history();
        fs::remove_dir_all(dir).unwrap();
        let rows = loaded.unwrap();
        let saved = writes.iter().filter(|r| r.is_ok()).count();
        assert_eq!(rows.len(), saved, "successful writes must not disappear");
        assert_eq!(saved, 48);
        assert_eq!(
            rows.iter()
                .map(|row| &row.id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            48
        );
        assert_eq!(
            rows.iter()
                .map(|row| &row.text)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            48
        );
    }

    #[test]
    fn duplicate_legacy_millisecond_ids_are_individually_editable_without_collisions() {
        let dir = std::env::temp_dir().join(format!(
            "gpttypeless-history-duplicates-{}",
            std::process::id()
        ));
        let storage = Storage::new(dir.clone()).unwrap();
        let path = dir.join("history.json");
        let data = serde_json::json!([
            {"id":"42","text":"first","timestamp":42,"duration":1},
            {"id":"42","text":"second","timestamp":42,"duration":1},
            {"id":"42-1","text":"third","timestamp":41,"duration":1}
        ]);
        let bytes = serde_json::to_vec(&data).unwrap();
        fs::write(&path, &bytes).unwrap();
        let rows = storage.history().unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes,
            "reads cannot rewrite history"
        );
        assert_eq!(rows[0].id, "42");
        assert_eq!(rows[2].id, "42-1");
        assert_ne!(rows[1].id, rows[0].id);
        assert_ne!(rows[1].id, rows[2].id);
        storage
            .update_history(
                &storage.history_snapshot().unwrap().version,
                &rows[1].id,
                "edited".into(),
            )
            .unwrap();
        storage
            .delete_history(&storage.history_snapshot().unwrap().version, &rows[0].id)
            .unwrap();
        let reloaded = Storage::new(dir.clone()).unwrap().history().unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded[0].id, rows[1].id);
        assert_eq!(reloaded[0].text, "edited");
        assert_eq!(reloaded[1].text, "third");
    }

    #[test]
    fn history_survives_reload_without_old_five_item_limit() {
        let dir =
            std::env::temp_dir().join(format!("gpttypeless-storage-test-{}", std::process::id()));
        let storage = Storage::new(dir.clone()).unwrap();
        for n in 0..7 {
            storage.add_history(format!("test {n}"), n).unwrap();
        }
        let reloaded = Storage::new(dir.clone()).unwrap();
        assert_eq!(reloaded.history().unwrap().len(), 7);
        assert_eq!(reloaded.history().unwrap()[0].text, "test 6");
        storage
            .clear_history(&storage.history_snapshot().unwrap().version)
            .unwrap();
        assert!(reloaded.history().unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
