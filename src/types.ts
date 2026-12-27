export type DictationMode = "dictate" | "translate" | "edit" | "ask";
export type ApiService = "openai" | "gemini";
export type TranscriptionService = "chatgpt" | ApiService;
export type VoiceStatus = "idle" | "starting" | "recording" | "processing" | "done" | "error";
export interface AudioDevice { name: string; is_default: boolean }
export interface RecordingStatus { is_recording: boolean; recording_id: string | null }
export interface ProviderConfig {
  id: string; name: string; kind: "gemini" | "openai" | "anthropic" | "openai-compatible";
  base_url: string; model: string; polish_model: string; speech_model: string; api_key: string; has_key: boolean;
}
export interface ModelCatalog { text: string[]; speech: string[] }
export type ModelPrice =
  | { per_minute: number; approximate: boolean }
  | { input: number; output: number; audio: number | null; long_context: number | null };
export type ModelPrices = Record<ApiService, Record<string, ModelPrice | undefined>>;
export interface ApiUsageRow {
  provider: ApiService | "custom";
  model: string;
  requests: number;
  unpriced_requests: number;
  estimated_usd: number;
}
export interface ApiUsageReport {
  rows: ApiUsageRow[];
  total_usd: number;
  unpriced_requests: number;
  unsaved: boolean;
}
export interface DictionaryEntry { id: string; term: string; aliases: string[] }
export interface Snippet { id: string; trigger: string; content: string }
export interface AppRule { id: string; app_name: string; tone: string; instructions: string }
export interface AppConfig {
  vocabulary_version?: string;
  chatgpt_token: string; transcription_service: TranscriptionService; transcription_provider_id: string | null;
  openai_api_key: string | null; has_openai_key: boolean;
  oai_client_build_number: string; oai_client_version: string;
  oai_device_id: string; hotkey: string; recording_format: string; audio_device: string | null;
  auto_insert: boolean; fn_shortcut_enabled: boolean; shortcut_behavior: "hold" | "toggle"; text_mode: "raw" | "polish";
  translation_language: string; language_variant: string; tone: string; custom_instructions: string;
  active_provider_id: string | null; providers: ProviderConfig[]; web_search_enabled: boolean; dictionary: DictionaryEntry[];
  snippets: Snippet[]; app_rules: AppRule[]; history_enabled: boolean; sound_enabled: boolean;
  voice_bar_enabled: boolean; auto_update_enabled: boolean; appearance: "system" | "light" | "dark";
}
export interface TranscriptionHistory {
  id: string; text: string; duration: number; timestamp: number;
  raw_text: string; mode: string; app_name: string;
}
export interface HistorySnapshot {
  entries: TranscriptionHistory[];
  version: string;
}
export type HistoryMutation =
  | { status: "saved"; version: string }
  | { status: "changed"; current: HistorySnapshot };
export interface HistoryReceipt {
  id: string; timestamp: number; duration: number;
  previous_version: string; version: string;
}
export interface DictationResult {
  history: HistoryReceipt | null;
  text: string; raw_text: string; inserted: boolean; paste_posted?: boolean;
  warning?: string; insertion_detail?: string; insertion_unknown?: boolean;
  app_name: string; mode: string;
}
export interface InsertionStatus { trusted: boolean; post_event: boolean; target_app?: string }
export interface FnStatus { enabled: boolean; available: boolean; message: string }

export const defaultConfig: AppConfig = {
  chatgpt_token: "", transcription_service: "chatgpt", transcription_provider_id: null, openai_api_key: null, has_openai_key: false,
  oai_client_build_number: "", oai_client_version: "", oai_device_id: "",
  hotkey: "Cmd+Shift+R", recording_format: "wav", audio_device: null,
  auto_insert: true, fn_shortcut_enabled: false, shortcut_behavior: "hold", text_mode: "raw", translation_language: "English",
  language_variant: "zh-Hant-HK", tone: "natural", custom_instructions: "", active_provider_id: null,
  providers: [], web_search_enabled: false, dictionary: [], snippets: [], app_rules: [], history_enabled: true,
  sound_enabled: true, voice_bar_enabled: true, auto_update_enabled: true, appearance: "system",
};

export const OPENAI_DIRECT_PROVIDER_ID = "openai-direct";
export const GEMINI_DIRECT_PROVIDER_ID = "gemini-direct";
export const providerPresets: Record<ProviderConfig["kind"], Pick<ProviderConfig, "name" | "base_url" | "model" | "polish_model">> = {
  gemini: { name: "Gemini", base_url: "https://generativelanguage.googleapis.com/v1beta", model: "gemini-3.8-flash", polish_model: "gemini-3.5-flash-lite" },
  openai: { name: "ChatGPT", base_url: "https://api.openai.com/v1", model: "gpt-5.4-mini", polish_model: "" },
  anthropic: { name: "Anthropic", base_url: "https://api.anthropic.com/v1", model: "", polish_model: "" },
  "openai-compatible": { name: "OpenAI 相容", base_url: "", model: "", polish_model: "" },
};
const builtinApiIds = { openai: OPENAI_DIRECT_PROVIDER_ID, gemini: GEMINI_DIRECT_PROVIDER_ID } as const;

export function newProvider(id: string, kind: ProviderConfig["kind"]): ProviderConfig {
  return { id, kind, ...providerPresets[kind], speech_model: "", api_key: "", has_key: false };
}

export function officialService(provider: ProviderConfig | undefined): ApiService | undefined {
  if (provider?.kind !== "openai" && provider?.kind !== "gemini") return undefined;
  try {
    const url = new URL(provider.base_url);
    if (url.protocol !== "https:" || url.port || url.username || url.password || url.search || url.hash) return undefined;
    const path = url.pathname.replace(/\/+$/, "");
    if (provider.kind === "openai" && url.hostname === "api.openai.com" && ["", "/v1", "/v1/chat/completions", "/v1/responses"].includes(path)) return "openai";
    if (provider.kind === "gemini" && url.hostname === "generativelanguage.googleapis.com" && ["", "/v1beta", "/v1beta/models", "/v1", "/v1/models"].includes(path)) return "gemini";
  } catch { return undefined; }
}

export function providerById(config: AppConfig, id: string | null): ProviderConfig | undefined {
  const saved = config.providers.find(provider => provider.id === id);
  if (saved) return saved;
  if (id === OPENAI_DIRECT_PROVIDER_ID) return newProvider(id, "openai");
  if (id === GEMINI_DIRECT_PROVIDER_ID) return newProvider(id, "gemini");
}

export function hasOpenAIKey(config: AppConfig): boolean {
  return config.openai_api_key === null ? config.has_openai_key : !!config.openai_api_key.trim();
}

export function providerHasKey(config: AppConfig, provider: ProviderConfig): boolean {
  return provider.id === OPENAI_DIRECT_PROVIDER_ID ? hasOpenAIKey(config) : provider.has_key || !!provider.api_key.trim();
}

export function speechProvider(config: AppConfig): ProviderConfig | undefined {
  if (config.transcription_service === "chatgpt") return undefined;
  const provider = providerById(config, config.transcription_provider_id ?? builtinApiIds[config.transcription_service]);
  if (officialService(provider) === config.transcription_service) return provider;
}

export function bestApiProvider(config: AppConfig, kind: ApiService): ProviderConfig {
  const options = [
    providerById(config, config.active_provider_id),
    speechProvider(config),
    providerById(config, builtinApiIds[kind]),
    ...config.providers,
  ].filter((provider): provider is ProviderConfig => !!provider && officialService(provider) === kind);
  return options.find(provider => providerHasKey(config, provider)) ?? options[0] ?? newProvider(builtinApiIds[kind], kind);
}

export function defaultSpeechModel(kind: ProviderConfig["kind"]): string {
  return kind === "gemini" ? "gemini-3.5-transcribe" : "gpt-transcribe";
}

export function transcriptionReady(config: AppConfig, service = config.transcription_service): boolean {
  if (service === "chatgpt") return !!config.chatgpt_token.trim();
  const provider = service === config.transcription_service ? speechProvider(config) : bestApiProvider(config, service);
  return !!provider && providerHasKey(config, provider);
}

export function storeProvider(config: AppConfig, provider: ProviderConfig): AppConfig {
  const providers = config.providers.some(existing => existing.id === provider.id)
    ? config.providers.map(existing => existing.id === provider.id ? provider : existing)
    : [...config.providers, provider];
  return { ...config, providers };
}

export function withTextProvider(config: AppConfig, id: string | null): AppConfig {
  const provider = providerById(config, id);
  const next = provider ? storeProvider(config, provider) : config;
  return { ...next, active_provider_id: id, web_search_enabled: config.web_search_enabled && config.active_provider_id === id };
}

export function withSpeechProvider(config: AppConfig, provider: ProviderConfig): AppConfig {
  const service = officialService(provider);
  if (!service) return config;
  return { ...storeProvider(config, provider), transcription_service: service, transcription_provider_id: provider.id };
}

export function withTranscriptionService(config: AppConfig, service: TranscriptionService): AppConfig {
  if (service === "chatgpt") {
    const next: AppConfig = { ...config, transcription_service: service, transcription_provider_id: null };
    return config.active_provider_id === OPENAI_DIRECT_PROVIDER_ID && !hasOpenAIKey(config) ? withTextProvider(next, null) : next;
  }
  const current = service === config.transcription_service ? speechProvider(config) : undefined;
  const provider = current ?? bestApiProvider(config, service);
  const next = withSpeechProvider(config, provider);
  return config.active_provider_id ? next : withTextProvider(next, provider.id);
}

export function validOpenAIKey(key: string): boolean {
  return /^sk-[A-Za-z0-9_-]+$/.test(key);
}

// Spread the native object so fields added by the backend survive every frontend save.
export function normalizeConfig(config: Partial<AppConfig>): AppConfig {
  return { ...defaultConfig, ...config, openai_api_key: null, providers: (config.providers ?? []).map(p => ({ ...p, polish_model: p.polish_model ?? "", speech_model: p.speech_model ?? "", api_key: p.api_key ?? "" })) };
}
export function prepareConfig(config: AppConfig): AppConfig {
  return { ...config,
    web_search_enabled: config.web_search_enabled && supportsWebSearch(config),
    chatgpt_token: config.chatgpt_token.trim().replace(/^Bearer(?:\s+|$)/i, "").trim(),
    openai_api_key: config.openai_api_key === "" ? "" : config.openai_api_key?.trim() || null,
    hotkey: config.hotkey.trim(),
    providers: config.providers.map(p => ({ ...p, name: p.name.trim(), base_url: p.base_url.trim(), model: p.model.trim(), polish_model: p.polish_model.trim(), speech_model: p.speech_model.trim(), api_key: p.api_key.trim() })),
  };
}
export function redactApiKeys(config: AppConfig): AppConfig {
  return { ...config, has_openai_key: hasOpenAIKey(config), openai_api_key: null, providers: config.providers.map(p => ({ ...p, has_key: p.has_key || !!p.api_key.trim(), api_key: "" })) };
}
export function activeProvider(config: AppConfig): ProviderConfig | undefined {
  const provider = providerById(config, config.active_provider_id);
  if (provider && providerHasKey(config, provider) && provider.model.trim() && provider.base_url.trim()) return provider;
}
export function supportsWebSearch(config: AppConfig): boolean {
  const provider = activeProvider(config);
  return provider?.kind === "gemini" || officialService(provider) === "openai";
}
export const modeLabels: Record<DictationMode, string> = { dictate: "聽寫", translate: "翻譯", edit: "編輯選取文字", ask: "問 AI" };
export const toneOptions = [["natural", "自然"], ["casual", "輕鬆"], ["formal", "正式"], ["concise", "精簡"]] as const;
export const languageOptions = [["English", "英文"], ["繁體中文（香港）", "繁體中文（香港）"], ["繁體中文（台灣）", "繁體中文（台灣）"], ["日本語", "日文"], ["한국어", "韓文"], ["Français", "法文"], ["Deutsch", "德文"], ["Español", "西班牙文"]];
export function shortcutKeys(shortcut: string): string[] {
  const symbols: Record<string, string> = { cmd: "⌘", command: "⌘", super: "⌘", meta: "⌘", shift: "⇧", alt: "⌥", option: "⌥", ctrl: "⌃", control: "⌃", space: "Space", fn: "Fn" };
  return shortcut.split("+").map(key => symbols[key.trim().toLowerCase()] ?? key.trim().toUpperCase());
}
export function formatDuration(seconds: number): string {
  const safe = Math.max(0, Math.floor(seconds));
  return `${Math.floor(safe / 60)}:${String(safe % 60).padStart(2, "0")}`;
}
