import { useEffect, useState, type Dispatch, type SetStateAction } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Plus, RefreshCw, Trash2 } from "lucide-react";
import {
  bestApiProvider, defaultSpeechModel, GEMINI_DIRECT_PROVIDER_ID, newProvider,
  officialService, OPENAI_DIRECT_PROVIDER_ID, providerById, providerHasKey, providerPresets,
  speechProvider, storeProvider, supportsWebSearch, validOpenAIKey, withSpeechProvider,
  withTextProvider, withTranscriptionService, type ApiService, type AppConfig, type ModelCatalog,
  type ModelPrices, type ProviderConfig,
} from "../types";
import { SettingRow, Toggle } from "./NativeControls";

interface Props {
  draft: AppConfig;
  setDraft: Dispatch<SetStateAction<AppConfig>>;
  catalogs: Record<string, ModelCatalog>;
  setCatalogs: Dispatch<SetStateAction<Record<string, ModelCatalog>>>;
  onKeyCleared: (id: string) => void;
  working: string | null;
  run: (id: string, action: () => Promise<void>) => Promise<void>;
}

export function ApiSettings({ draft, setDraft, catalogs, setCatalogs, onKeyCleared, working, run }: Props) {
  const [split, setSplit] = useState(false);
  const [testResult, setTestResult] = useState<{ id: string; text: string } | null>(null);
  const [prices, setPrices] = useState<ModelPrices | null>(null);
  useEffect(() => {
    let disposed = false;
    void invoke<ModelPrices>("get_model_prices").then(value => {
      if (!disposed) setPrices(value);
    }).catch(() => {
      if (!disposed) setPrices({ openai: {}, gemini: {} });
    });
    return () => { disposed = true; };
  }, []);
  const speech = speechProvider(draft);
  const text = providerById(draft, draft.active_provider_id);
  const unified = speech?.id === text?.id ? officialService(speech) : undefined;
  const showSplit = split || !unified;
  const searchReady = supportsWebSearch(draft);
  const visibleProfiles = [speech, text].filter((provider, index, list): provider is ProviderConfig =>
    !!provider && list.findIndex(item => item?.id === provider.id) === index);
  const officialProfiles = [
    providerById(draft, OPENAI_DIRECT_PROVIDER_ID)!,
    ...draft.providers.filter(provider => provider.id !== OPENAI_DIRECT_PROVIDER_ID && officialService(provider)),
  ];
  if (!officialProfiles.some(provider => provider.kind === "gemini")) {
    officialProfiles.push(newProvider(GEMINI_DIRECT_PROVIDER_ID, "gemini"));
  }
  const otherProfiles = draft.providers.filter(provider => !visibleProfiles.some(visible => visible.id === provider.id));

  const update = <K extends keyof AppConfig>(key: K, value: AppConfig[K]) =>
    setDraft(previous => ({ ...previous, [key]: value }));
  const discardCatalog = (id: string) => setCatalogs(previous => {
    const { [id]: _, ...remaining } = previous;
    return remaining;
  });
  const changeProfile = (provider: ProviderConfig, patch: Partial<ProviderConfig>) => {
    if (patch.api_key !== undefined || patch.kind !== undefined || patch.base_url !== undefined) discardCatalog(provider.id);
    setDraft(previous => {
      const next = storeProvider(previous, { ...provider, ...patch });
      return { ...next, web_search_enabled: next.web_search_enabled && supportsWebSearch(next) };
    });
    setTestResult(null);
  };
  const changeOpenAiKey = (value: string | null) => {
    discardCatalog(OPENAI_DIRECT_PROVIDER_ID);
    setDraft(previous => ({
      ...previous,
      openai_api_key: value,
      web_search_enabled: previous.web_search_enabled && !(value === "" && previous.active_provider_id === OPENAI_DIRECT_PROVIDER_ID),
    }));
    setTestResult(null);
  };
  const useForBoth = (service: ApiService) => {
    setSplit(false);
    setDraft(previous => {
      const provider = bestApiProvider(previous, service);
      return withTextProvider(withSpeechProvider(previous, provider), provider.id);
    });
  };
  const removeProfile = (id: string) => {
    discardCatalog(id);
    setDraft(previous => {
      const next = { ...previous, providers: previous.providers.filter(provider => provider.id !== id) };
      if (previous.active_provider_id === id) {
        next.active_provider_id = null;
        next.web_search_enabled = false;
      }
      if (speechProvider(previous)?.id === id) return withTranscriptionService(next, "chatgpt");
      return next;
    });
  };
  const forRequest = (provider: ProviderConfig) => provider.id === OPENAI_DIRECT_PROVIDER_ID
    ? { ...provider, api_key: draft.openai_api_key ?? "" }
    : provider;
  const test = (provider: ProviderConfig, polish = false) => run(`${provider.id}:test`, async () => {
    setTestResult(null);
    const text = await invoke<string>("test_provider", {
      provider: forRequest(polish ? { ...provider, model: provider.polish_model.trim() } : provider),
    });
    setTestResult({ id: provider.id, text: polish ? `潤飾模型 ${text}` : text });
  });
  const loadModels = (provider: ProviderConfig) => run(`${provider.id}:models`, async () => {
    const request = forRequest(provider);
    if (request.api_key && provider.kind === "openai" && !validOpenAIKey(request.api_key.trim())) {
      throw new Error("請貼上以 sk- 開頭嘅 OpenAI API 金鑰。");
    }
    const catalog = await invoke<ModelCatalog>("load_provider_models", { provider: request });
    setCatalogs(previous => ({ ...previous, [provider.id]: catalog }));
  });
  const renderKey = (provider: ProviderConfig) => {
    const directOpenAi = provider.id === OPENAI_DIRECT_PROVIDER_ID;
    const savedKey = directOpenAi ? draft.has_openai_key && draft.openai_api_key !== "" : provider.has_key;
    return <label className="field api-key-field">
      {directOpenAi ? "OpenAI API 金鑰" : "API 金鑰"}
      <input id={directOpenAi ? "openai-key-input" : `api-key-${provider.id}`} type="password" autoComplete="off" spellCheck={false}
        value={directOpenAi ? draft.openai_api_key ?? "" : provider.api_key}
        placeholder={savedKey ? "已儲存，留空即可保留" : "輸入 API 金鑰"}
        onChange={event => directOpenAi
          ? changeOpenAiKey(event.target.value.trim() ? event.target.value : null)
          : changeProfile(provider, { api_key: event.target.value })} />
    </label>;
  };
  const renderActions = (provider: ProviderConfig) => {
    const ready = providerHasKey(draft, provider) && !!provider.base_url.trim();
    const isWorking = working === `${provider.id}:test`;
    return <>
      <div className="api-actions">
        <button className="button" disabled={!ready || !provider.model.trim()} onClick={() => void test(provider)}>
          {isWorking ? "請求中…" : "測試連線（發送請求）"}
        </button>
        {!!provider.polish_model.trim() && <button className="button" disabled={!ready} onClick={() => void test(provider, true)}>
          測試潤飾模型（發送請求）
        </button>}
        {provider.id === OPENAI_DIRECT_PROVIDER_ID && draft.has_openai_key && (
          draft.openai_api_key === ""
            ? <button className="text-button" onClick={() => changeOpenAiKey(null)}>取消移除金鑰</button>
            : <button className="text-button danger" onClick={() => changeOpenAiKey("")}>儲存時移除金鑰</button>
        )}
        {provider.id !== OPENAI_DIRECT_PROVIDER_ID && provider.has_key && <button className="text-button danger" onClick={() => void run(`${provider.id}:key`, async () => {
          await invoke("clear_provider_key", { id: provider.id });
          onKeyCleared(provider.id);
          changeProfile(provider, { has_key: false, api_key: "" });
        })}>立即移除金鑰</button>}
      </div>
      {testResult?.id === provider.id && <p className="hint" role="status">{testResult.text}</p>}
    </>;
  };
  const renderPolishField = (provider: ProviderConfig) => {
    const models = catalogs[provider.id]?.text;
    const service = officialService(provider);
    return <>
      {service && <ModelSelect label="潤飾模型" id={`polish-model-${provider.id}`} value={provider.polish_model}
        models={models ?? []} prices={prices?.[service]} emptyLabel="跟隨文字模型" onChange={model => changeProfile(provider, { polish_model: model })} />}
      <label className="field">{service ? "自訂潤飾模型 ID" : "潤飾模型（選填）"}
        <input aria-label={`${provider.name} 潤飾模型`} value={provider.polish_model} placeholder="留空使用文字模型"
          onChange={event => changeProfile(provider, { polish_model: event.target.value })} spellCheck={false} />
      </label>
    </>;
  };

  const renderOfficial = (provider: ProviderConfig, usesSpeech: boolean, usesText: boolean) => {
    const catalog = catalogs[provider.id];
    const service = officialService(provider);
    const rates = service ? prices?.[service] : undefined;
    const isLoading = working === `${provider.id}:models`;
    const defaultSpeech = defaultSpeechModel(provider.kind);
    const selectedSpeech = provider.speech_model || defaultSpeech;
    const showSpeech = usesSpeech || !usesText;
    const showText = usesText || !usesSpeech;
    return <section key={provider.id} className="api-connection" aria-label={provider.name}>
      {(showSplit || !usesSpeech && !usesText) && <h3>{provider.name}</h3>}
      {renderKey(provider)}
      <div className="api-models">
        <div className="api-model-selects">
          {showSpeech && <ModelSelect label="語音模型" id={`speech-model-${provider.id}`} value={selectedSpeech}
            models={catalog?.speech ?? []} prices={rates} speech onChange={model => changeProfile(provider, { speech_model: model })} />}
          {showText && <ModelSelect label="文字模型" id={`text-model-${provider.id}`} value={provider.model}
            models={catalog?.text ?? []} prices={rates} onChange={model => changeProfile(provider, { model })} />}
        </div>
        <button className="button load-models" disabled={!providerHasKey(draft, provider) || isLoading}
          onClick={() => void loadModels(provider)}><RefreshCw size={14} />{isLoading ? "載入中…" : "載入最新模型"}</button>
      </div>
      {catalog && <p className="hint" role="status">
        {usesSpeech && usesText || !usesSpeech && !usesText
          ? `已載入 ${catalog.speech.length} 個語音模型、${catalog.text.length} 個文字模型`
          : `已載入 ${usesSpeech ? catalog.speech.length : catalog.text.length} 個模型`}
      </p>}
      <details className="api-advanced">
        <summary>進階</summary>
        {showSpeech && <label className="field">自訂語音模型 ID<input value={provider.speech_model} placeholder={defaultSpeech}
          onChange={event => changeProfile(provider, { speech_model: event.target.value })} spellCheck={false} /></label>}
        <label className="field">自訂文字模型 ID<input value={provider.model}
          onChange={event => changeProfile(provider, { model: event.target.value })} spellCheck={false} /></label>
        {renderPolishField(provider)}
        {renderActions(provider)}
        {provider.id !== OPENAI_DIRECT_PROVIDER_ID && provider.id !== GEMINI_DIRECT_PROVIDER_ID &&
          <button className="text-button danger profile-remove" onClick={() => removeProfile(provider.id)}>刪除設定檔</button>}
      </details>
    </section>;
  };
  const renderCustom = (provider: ProviderConfig) => <article className="provider-profile" key={provider.id}>
    <header><h4>{provider.name || "AI 設定檔"}</h4><button className="icon-button danger" aria-label={`刪除 ${provider.name} 設定檔`}
      onClick={() => removeProfile(provider.id)}><Trash2 size={16} /></button></header>
    <div className="form-grid">
      <label className="field">名稱<input value={provider.name} onChange={event => changeProfile(provider, { name: event.target.value })} /></label>
      <label className="field">服務<select value={provider.kind} onChange={event => {
        const kind = event.target.value as ProviderConfig["kind"];
        changeProfile(provider, { kind, ...providerPresets[kind], model: "" });
      }}>
        <option value="gemini">Gemini</option><option value="openai">OpenAI</option>
        <option value="anthropic">Anthropic</option><option value="openai-compatible">OpenAI 相容</option>
      </select></label>
    </div>
    <label className="field">API 網址<input type="url" value={provider.base_url} placeholder="https://…" spellCheck={false}
      onChange={event => changeProfile(provider, { base_url: event.target.value })} /></label>
    <label className="field">文字模型 ID<input value={provider.model} placeholder="輸入供應商提供的模型 ID" spellCheck={false}
      onChange={event => changeProfile(provider, { model: event.target.value })} /></label>
    {renderPolishField(provider)}
    {renderKey(provider)}
    {renderActions(provider)}
  </article>;

  return <div className="api-settings">
    <div className="segmented api-routing" role="group" aria-label="AI 服務配置">
      <button aria-pressed={!showSplit && unified === "openai"} onClick={() => useForBoth("openai")}>全用 ChatGPT</button>
      <button aria-pressed={!showSplit && unified === "gemini"} onClick={() => useForBoth("gemini")}>全用 Gemini</button>
      <button aria-pressed={showSplit} onClick={() => setSplit(true)}>分開設定</button>
    </div>
    {showSplit && <div className="api-model-selects api-service-selects">
      <label className="field">語音辨識<select id="transcription-service" aria-label="語音辨識服務" value={speech?.id ?? "chatgpt"}
        onChange={event => {
          const provider = officialProfiles.find(profile => profile.id === event.target.value);
          setDraft(previous => provider ? withSpeechProvider(previous, provider) : withTranscriptionService(previous, "chatgpt"));
        }}>
        {officialProfiles.map(provider => <option key={provider.id} value={provider.id}>{provider.name}</option>)}
        <option value="chatgpt">ChatGPT 登入 Token</option>
      </select></label>
      <label className="field">AI 文字處理<select id="active-provider" aria-label="AI 文字處理服務" value={draft.active_provider_id ?? ""}
        onChange={event => {
          const id = event.target.value || null;
          setDraft(previous => withTextProvider(previous, id));
        }}>
        <option value="">停用 AI</option>
        {officialProfiles.map(provider => <option key={provider.id} value={provider.id}>{provider.name}</option>)}
        {draft.providers.filter(provider => !officialService(provider)).map(provider => <option key={provider.id} value={provider.id}>{provider.name}</option>)}
      </select></label>
    </div>}
    {visibleProfiles.map(provider => officialService(provider)
      ? renderOfficial(provider, speech?.id === provider.id, text?.id === provider.id)
      : <details key={provider.id} className="api-advanced api-other"><summary>{provider.name} 設定</summary>{renderCustom(provider)}</details>)}
    {showSplit && draft.transcription_service === "chatgpt" && <details className="api-advanced api-other">
      <summary>ChatGPT 登入 Token</summary>
      <label className="field">ChatGPT Token<input id="token-input" type="password" autoComplete="off" spellCheck={false}
        value={draft.chatgpt_token} onChange={event => update("chatgpt_token", event.target.value)} placeholder="貼上 Token，可包含 Bearer 前綴" /></label>
      {([["oai_client_build_number", "oai-client-build-number"], ["oai_client_version", "oai-client-version"], ["oai_device_id", "oai-device-id"]] as const)
        .map(([key, label]) => <label className="field" key={key}>{label}<input value={draft[key]}
          onChange={event => update(key, event.target.value)} autoComplete="off" spellCheck={false} /></label>)}
    </details>}
    <SettingRow title="網上搜尋" description={searchReady ? "只用於問 AI，回答會附上來源。" : "請先設定 ChatGPT 或 Gemini 文字服務。"}>
      <Toggle label="網上搜尋" checked={searchReady && draft.web_search_enabled} disabled={!searchReady}
        onChange={value => update("web_search_enabled", value)} />
    </SettingRow>
    <details className="api-advanced api-other">
      <summary>其他 API 設定</summary>
      {otherProfiles.map(provider => officialService(provider) ? renderOfficial(provider, false, false) : renderCustom(provider))}
      <button className="button" id="add-provider" onClick={() => {
        setDraft(previous => storeProvider(previous, newProvider(crypto.randomUUID(), "openai-compatible")));
      }}><Plus size={15} />新增自訂服務</button>
    </details>
  </div>;
}

const rateNumber = new Intl.NumberFormat("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 4 });

function ModelSelect({ label, id, value, models, prices, speech, emptyLabel, onChange }: {
  label: string; id: string; value: string; models: string[]; emptyLabel?: string; onChange: (model: string) => void;
  prices?: ModelPrices[ApiService]; speech?: boolean;
}) {
  const priceFor = (model: string) => {
    if (!prices) return "";
    const id = model.trim().replace(/^models\//, "");
    const price = Object.prototype.hasOwnProperty.call(prices, id) ? prices[id] : undefined;
    if (!price) return "未有單價";
    if ("per_minute" in price) return `${price.approximate ? "約 " : ""}US$${rateNumber.format(price.per_minute)}/分鐘`;
    const input = speech ? price.audio ?? price.input : price.input;
    const appliesFrom = price.long_context ? " 起" : "";
    return `US$${rateNumber.format(input)} 入 / $${rateNumber.format(price.output)} 出／百萬 token${appliesFrom}`;
  };
  const optionLabel = (model: string) => {
    const price = priceFor(model);
    return price ? `${model} · ${price}` : model;
  };
  const selectedPrice = value && priceFor(value);
  return <div className="field">
    <label htmlFor={id}>{label}</label>
    <select id={id} value={value} aria-describedby={selectedPrice ? `${id}-price` : undefined} onChange={event => onChange(event.target.value)}>
      {(emptyLabel || !value) && <option value="">{emptyLabel ?? "選擇模型"}</option>}
      {value && !models.includes(value) && <option value={value}>{optionLabel(value)}</option>}
      {models.map(model => <option key={model} value={model}>{optionLabel(model)}</option>)}
    </select>
    {selectedPrice && <small id={`${id}-price`} className="model-price">{selectedPrice}</small>}
  </div>;
}
