mod api;
mod api_usage;
mod audio;
mod dictation;
mod fn_shortcut;
mod macos_input;
mod microphone;
mod models;
mod recording_shortcut;
mod recovery;
mod setup_drag;
mod single_key_shortcut;
mod storage;
mod text_ai;
mod updater;
#[cfg(target_os = "macos")]
mod voice_panel;

use api::TranscribeClient;
use audio::{AudioDevice, AudioManager, StopRecordingResult};
use recovery::{DictationError, PendingRecordings, Recording};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use storage::{AppConfig, HistoryMutation, HistoryReceipt, HistorySnapshot, Storage};
use tauri::{Emitter, Manager, State};
use tauri_plugin_global_shortcut::ShortcutState;

// Read-only local permission diagnostics. Never prompts, captures text or loads keys.
pub fn diagnose_permissions() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let accessibility = macos_input::accessibility_trusted().map_err(|e| e.message)?;
        let post_event = objc2_core_graphics::CGPreflightPostEventAccess();
        println!(
            "{}",
            serde_json::json!({"accessibility":accessibility,"post_event":post_event})
        );
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    Err("Permission diagnostics require macOS.".into())
}

// Explicit local acceptance test, with a fixed harmless string and no model call.
pub fn diagnose_insertion() -> Result<(), String> {
    let target = macos_input::capture_target().map_err(|e| e.message)?;
    let app_name = macos_input::target_app_name(target).unwrap_or_default();
    macos_input::insert_text(target, "GPT-Typeless 自動輸入測試").map_err(|e| e.error.message)?;
    println!(
        "{}",
        serde_json::json!({"inserted":true,"target_app":app_name})
    );
    Ok(())
}

// Local-only reproduction path. Never reads credentials or contacts a server.
pub fn diagnose_audio(hold_ms: u64, directory: std::path::PathBuf) -> Result<(), String> {
    microphone::ensure_permission()?;
    let manager = AudioManager::new(directory)?;
    let start = std::time::Instant::now();
    manager.start_recording(None)?;
    let startup_ms = start.elapsed().as_millis();
    let monitor = manager.level_monitor();
    let hold = std::time::Duration::from_millis(hold_ms.min(5000));
    let capture_start = std::time::Instant::now();
    let mut meter_readings = 0;
    let mut max_rms = 0.0_f32;
    while capture_start.elapsed() < hold {
        let level = monitor.snapshot();
        meter_readings += usize::from(level.recording);
        max_rms = max_rms.max(level.rms);
        std::thread::sleep(std::time::Duration::from_millis(33));
    }
    let result = manager.stop_recording()?;
    let stopped_level = monitor.snapshot();
    let reader = hound::WavReader::open(result.audio_path).map_err(|e| e.to_string())?;
    println!(
        "{}",
        serde_json::json!({"startup_ms":startup_ms,"hold_ms":hold_ms,"frames":reader.duration(),"sample_rate":reader.spec().sample_rate,"meter_readings":meter_readings,"max_rms":max_rms,"meter_stopped":!stopped_level.recording && stopped_level.rms == 0.0})
    );
    Ok(())
}

pub struct AppState {
    audio_manager: AudioManager,
    storage: Storage,
    shortcut: Mutex<recording_shortcut::RegistrationState>,
    shortcut_router: recording_shortcut::SharedRouter,
    shortcut_cleanup_warning: recording_shortcut::CleanupWarning,
    main_focused: Arc<AtomicBool>,
    config_lock: Arc<tokio::sync::Mutex<()>>,
    target: Mutex<Option<TargetContext>>,
    pending_recordings: PendingRecordings,
    fn_shortcut: Mutex<Option<fn_shortcut::FnShortcut>>,
    fn_error: Mutex<Option<String>>,
    update_gate: updater::ActivityGate,
}

#[derive(Serialize)]
pub struct RecordingStatus {
    is_recording: bool,
    recording_id: Option<String>,
}

#[tauri::command]
async fn start_recording(
    device_name: Option<String>,
    mode: Option<String>,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let start_guard = state.update_gate.begin_recording()?;
    let config = state.storage.load_settings()?;
    let needs_selection = matches!(mode.as_deref(), Some("ask" | "edit"));
    if config.auto_insert || needs_selection {
        let target = on_main(&app, move || {
            let selection = if needs_selection {
                macos_input::capture_selected_text().unwrap_or_default()
            } else {
                String::new()
            };
            match macos_input::capture_target() {
                Ok(token) => TargetContext {
                    app_name: macos_input::target_app_name(token).unwrap_or_default(),
                    token: Some(token),
                    selection: if needs_selection {
                        macos_input::selected_text(token).unwrap_or(selection)
                    } else {
                        String::new()
                    },
                    warning: None,
                },
                Err(error) => TargetContext {
                    selection,
                    warning: Some(error.message),
                    ..Default::default()
                },
            }
        })
        .await?;
        *state.target.lock().map_err(|e| e.to_string())? = Some(target);
    }
    let manager = state.audio_manager.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        microphone::ensure_permission()?;
        let recording_id = manager.start_recording(device_name)?;
        start_guard.recording_started()?;
        Ok(recording_id)
    })
    .await
    .map_err(|e| e.to_string())?;
    if result.is_ok() && config.sound_enabled {
        let _ = on_main(&app, || play_feedback("Tink")).await;
    }
    if result.is_err() {
        let target = state.target.lock().map_err(|e| e.to_string())?.take();
        if let Some(token) = target.and_then(|target| target.token) {
            let _ = on_main(&app, move || macos_input::cancel_target(token)).await;
        }
    }
    result
}

#[tauri::command]
async fn stop_recording(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<StopRecordingResult, String> {
    let stop_guard = state.update_gate.begin_stop()?;
    let manager = state.audio_manager.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let result = manager.stop_recording();
        if result.is_ok() {
            stop_guard.finished();
        } else if matches!(manager.get_recording_status(), Ok(None)) {
            stop_guard.no_recording();
        }
        result
    })
    .await
    .map_err(|e| e.to_string())?;
    if result.is_ok()
        && state
            .storage
            .load_settings()
            .map(|config| config.sound_enabled)
            .unwrap_or(false)
    {
        let _ = on_main(&app, || play_feedback("Pop")).await;
    }
    result
}

#[tauri::command]
async fn test_microphone(
    device_name: Option<String>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let test_guard = state.update_gate.begin_test()?;
    let manager = state.audio_manager.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _test_guard = test_guard;
        microphone::ensure_permission()?;
        manager.start_recording(device_name)?;
        std::thread::sleep(std::time::Duration::from_secs(2));
        let result = manager.stop_recording()?;
        let mut reader = hound::WavReader::open(result.audio_path).map_err(|e| e.to_string())?;
        let seconds = f64::from(reader.duration()) / f64::from(reader.spec().sample_rate);
        let mut peak = 0_i32;
        for sample in reader.samples::<i16>() {
            peak = peak.max(i32::from(sample.map_err(|e| e.to_string())?).abs());
        }
        if peak == 0 {
            return Err("已收到音訊資料但完全無聲，請選擇實際嘅麥克風再測試".into());
        }
        Ok(format!(
            "麥克風正常：收到 {seconds:.1} 秒音訊。測試錄音只存喺本機，冇上載。"
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_recording_status(state: State<'_, AppState>) -> Result<RecordingStatus, String> {
    let manager = state.audio_manager.clone();
    let recording_id = tauri::async_runtime::spawn_blocking(move || manager.get_recording_status())
        .await
        .map_err(|e| e.to_string())??;
    Ok(RecordingStatus {
        is_recording: recording_id.is_some(),
        recording_id,
    })
}

#[tauri::command]
async fn list_audio_devices(state: State<'_, AppState>) -> Result<Vec<AudioDevice>, String> {
    let manager = state.audio_manager.clone();
    tauri::async_runtime::spawn_blocking(move || manager.list_devices())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn transcribe_audio(
    audio_path: String,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let processing_guard = state.update_gate.begin_processing()?;
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _processing_guard = processing_guard;
        let config = storage.load_settings()?;
        let recording = Recording::open(audio_path.as_ref(), &storage)?;
        let duration = recording.duration;
        let text = transcribe_file(recording, &config, &storage)?;
        if config.history_enabled {
            storage.add_history(text.clone(), duration)?;
        }
        Ok(text)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn transcribe_file(
    recording: Recording,
    config: &AppConfig,
    storage: &Storage,
) -> Result<String, String> {
    let text = match config.speech_provider()? {
        None => {
            let token = storage.chatgpt_token()?;
            if token.is_empty() {
                return Err("請先喺設定輸入 ChatGPT Token".into());
            }
            TranscribeClient::from_fields(
                token,
                config.oai_client_build_number.clone(),
                config.oai_client_version.clone(),
                config.oai_device_id.clone(),
            )?
            .transcribe_file(recording.file, recording.name.as_ref())?
            .text
        }
        Some(provider) => {
            let key = storage.provider_key(&provider.id)?;
            let selected_model = provider.speech_model.trim();
            let model = if selected_model.is_empty() {
                if provider.kind == "gemini" {
                    api::GEMINI_TRANSCRIPTION_MODEL
                } else {
                    api::OPENAI_TRANSCRIPTION_MODEL
                }
            } else {
                selected_model
            };
            let reply = if provider.kind == "gemini" {
                api::transcribe_gemini(&provider, model, recording.file, &key)?
            } else {
                api::transcribe_openai(model, recording.file, &key, recording.seconds)?
            };
            storage.record_api_response(reply)?
        }
    };
    Ok(text)
}

#[tauri::command]
fn copy_to_clipboard(text: String) -> Result<(), String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    clipboard
        .set_text(text)
        .map_err(|e| format!("無法複製到剪貼簿: {e}"))
}

#[tauri::command]
async fn get_config_command(state: State<'_, AppState>) -> Result<storage::ConfigSnapshot, String> {
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || storage.load_config().map(Into::into))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_config(
    mut config: AppConfig,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let save_guard = state.update_gate.begin_settings_save()?;
    let guard = state.config_lock.clone().lock_owned().await;
    config.chatgpt_token = storage::normalize_token(&config.chatgpt_token)?;
    let saved = tauri::async_runtime::spawn_blocking(move || {
        // Keep the transaction alive even if the invoking webview goes away.
        let _guard = guard;
        let _save_guard = save_guard;
        let state = app.state::<AppState>();
        let spec = recording_shortcut::parse(&config.hotkey)?;
        let change = {
            let current = state.shortcut.lock().unwrap_or_else(|e| e.into_inner());
            current
                .active
                .as_ref()
                .is_none_or(|active| active.spec != spec || active.status().is_err())
        };
        let candidate = if change {
            Some(recording_shortcut::Registration::prepare(
                &app,
                spec,
                &state.shortcut_router,
                &state.shortcut_cleanup_warning,
                &state.main_focused,
            )?)
        } else {
            None
        };
        // Do not report a failure after settings were already written.
        let saved = if !config.auto_update_enabled {
            state
                .update_gate
                .cancel_update()
                .and_then(|_| state.storage.save_config(&config))
        } else {
            state.storage.save_config(&config)
        };
        recording_shortcut::finish_change(
            candidate,
            saved,
            |registration| registration.activate(&state.shortcut_router, &app),
            |registration| {
                let mut current = state.shortcut.lock().unwrap_or_else(|e| e.into_inner());
                current.error = None;
                current.active.replace(registration)
            },
        )?;
        state
            .shortcut
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .error = None;
        update_fn_shortcut(&app, &state, config.fn_shortcut_enabled);
        Ok::<(), String>(())
    })
    .await
    .map_err(|e| e.to_string())?;
    saved
}

#[tauri::command]
async fn edit_vocabulary(
    expected_version: String,
    edit: storage::VocabularyEdit,
    state: State<'_, AppState>,
) -> Result<storage::VocabularyMutation, String> {
    let save_guard = state.update_gate.begin_settings_save()?;
    let guard = state.config_lock.clone().lock_owned().await;
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        let _save_guard = save_guard;
        storage.edit_vocabulary(&expected_version, edit)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_translation_language(
    language: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let _guard = state.config_lock.lock().await;
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || storage.save_translation_language(&language))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
fn check_hotkey(state: State<'_, AppState>) -> Result<(), String> {
    if let Some(warning) = state
        .shortcut_cleanup_warning
        .lock()
        .map_err(|e| e.to_string())?
        .clone()
    {
        return Err(warning);
    }
    let shortcut = state.shortcut.lock().map_err(|e| e.to_string())?;
    match &shortcut.active {
        Some(active) => active.status(),
        None => Err(shortcut.error.clone().unwrap_or_else(|| {
            "未能啟用全域快捷鍵；請喺設定更改快捷鍵再儲存，亦可以使用錄音按鈕。".into()
        })),
    }
}

#[tauri::command]
async fn cleanup_old_recordings(
    days: Option<u64>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let manager = state.audio_manager.clone();
    let count = tauri::async_runtime::spawn_blocking(move || {
        manager.cleanup_old_recordings(days.unwrap_or(7))
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(format!("已清理 {count} 個舊錄音檔案"))
}

async fn history_io<T: Send + 'static>(
    state: &AppState,
    task: impl FnOnce(Storage) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || task(storage))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_transcription_history(state: State<'_, AppState>) -> Result<HistorySnapshot, String> {
    history_io(&state, |storage| storage.history_snapshot()).await
}

#[tauri::command]
async fn delete_history_item(
    id: String,
    expected_version: String,
    state: State<'_, AppState>,
) -> Result<HistoryMutation, String> {
    history_io(&state, move |storage| {
        storage.delete_history(&expected_version, &id)
    })
    .await
}

#[tauri::command]
async fn clear_all_history(
    expected_version: String,
    state: State<'_, AppState>,
) -> Result<HistoryMutation, String> {
    history_io(&state, move |storage| {
        storage.clear_history(&expected_version)
    })
    .await
}

#[derive(Default)]
struct TargetContext {
    token: Option<macos_input::TargetToken>,
    selection: String,
    app_name: String,
    warning: Option<String>,
}

fn play_feedback(name: &str) {
    if let Some(sound) =
        objc2_app_kit::NSSound::soundNamed(&objc2_foundation::NSString::from_str(name))
    {
        sound.setVolume(0.2);
        sound.play();
    }
}

async fn on_main<R: Send + 'static>(
    app: &tauri::AppHandle,
    work: impl FnOnce() -> R + Send + 'static,
) -> Result<R, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let _ = sender.send(work());
    })
    .map_err(|e| e.to_string())?;
    receiver.await.map_err(|e| e.to_string())
}

#[tauri::command]
fn show_main_window(app: tauri::AppHandle) -> Result<(), String> {
    let window = app.get_webview_window("main").ok_or("搵唔到主視窗")?;
    window.show().map_err(|error| error.to_string())?;
    window.set_focus().map_err(|error| error.to_string())
}

#[derive(Serialize)]
struct DictationResult {
    history: Option<HistoryReceipt>,
    text: String,
    raw_text: String,
    inserted: bool,
    paste_posted: bool,
    insertion_unknown: bool,
    warning: Option<String>,
    insertion_detail: Option<String>,
    app_name: String,
    mode: String,
}

impl DictationResult {
    fn warn(&mut self, message: &str) {
        self.warning = Some(match self.warning.take() {
            Some(previous) => format!("{previous} {message}"),
            None => message.to_owned(),
        });
    }

    fn save_history(&mut self, storage: &Storage, config: &AppConfig, duration: u64) {
        if !config.history_enabled || self.text.trim().is_empty() {
            return;
        }
        match storage.add_dictation_history(
            self.text.clone(),
            self.raw_text.clone(),
            self.mode.clone(),
            self.app_name.clone(),
            duration,
        ) {
            Ok(receipt) => self.history = Some(receipt),
            Err(error) => self.warn(&format!("歷史記錄未能儲存：{error}")),
        }
    }
}

#[tauri::command]
fn dismiss_interrupted(recording_id: String, state: State<'_, AppState>) {
    state.pending_recordings.dismiss(&recording_id);
}

#[tauri::command]
async fn retry_transcription(
    recording_id: String,
    service: storage::TranscriptionService,
    provider_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<DictationResult, String> {
    let processing_guard = state.update_gate.begin_standalone_processing()?;
    let storage = state.storage.clone();
    let pending = state.pending_recordings.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _processing_guard = processing_guard;
        pending.retry(
            &recording_id,
            service,
            provider_id.as_deref(),
            &storage,
            transcribe_file,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn complete_dictation(
    audio_path: String,
    mode: Option<String>,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<DictationResult, DictationError> {
    let processing_guard = state.update_gate.begin_processing()?;
    let mode = mode.unwrap_or_else(|| "dictate".into());
    if !["dictate", "translate", "edit", "ask"].contains(&mode.as_str()) {
        return Err("未知嘅錄音模式".to_owned().into());
    }
    let context = state
        .target
        .lock()
        .map_err(|e| e.to_string())?
        .take()
        .unwrap_or_default();
    let token = context.token;
    let storage = state.storage.clone();
    let request_mode = mode;
    let pending = state.pending_recordings.clone();
    let worker_guard = processing_guard.clone();
    let processed = tauri::async_runtime::spawn_blocking(move || {
        let _worker_guard = worker_guard;
        let config = storage.load_settings()?;
        let recording = Recording::open(audio_path.as_ref(), &storage)?;
        let duration = recording.duration;
        let raw_text =
            pending.attempt(recording, |file| transcribe_file(file, &config, &storage))?;
        let prepared = dictation::prepare(
            &raw_text,
            &request_mode,
            &context.selection,
            &context.app_name,
            &config,
            &storage,
        );
        let mut result = DictationResult {
            history: None,
            text: prepared.text,
            raw_text,
            inserted: false,
            paste_posted: false,
            insertion_unknown: false,
            warning: prepared.warning,
            insertion_detail: None,
            app_name: context.app_name,
            mode: request_mode,
        };
        result.save_history(&storage, &config, duration);
        Ok::<_, DictationError>((
            result,
            config.auto_insert && prepared.may_insert,
            context.warning,
        ))
    })
    .await
    .unwrap_or_else(|error| Err(error.to_string().into()));
    let (mut result, auto_insert, capture_warning) = match processed {
        Ok(processed) => processed,
        Err(error) => {
            if let Some(token) = token {
                let _ = on_main(&app, move || macos_input::cancel_target(token)).await;
            }
            return Err(error);
        }
    };
    if auto_insert && !result.text.trim().is_empty() {
        if let Some(token) = token {
            let text = result.text.clone();
            let insertion_guard = processing_guard.clone();
            match on_main(&app, move || {
                let _insertion_guard = insertion_guard;
                macos_input::insert_text(token, &text)
            })
            .await
            {
                Ok(Ok(())) => {
                    result.inserted = true;
                    result.paste_posted = true;
                }
                Err(error) => {
                    // The dispatcher may have lost the reply after posting the paste.
                    let _ = on_main(&app, move || macos_input::cancel_target(token)).await;
                    result.insertion_detail = Some(error);
                    result.insertion_unknown = true;
                    result.warn("無法確認自動輸入結果。請先檢查原本輸入位置，再決定是否貼上。");
                }
                Ok(Err(error)) => {
                    result.paste_posted = error.may_have_inserted;
                    result.insertion_detail = Some(error.error.message);
                    let message = if error.may_have_inserted {
                        "貼上已送出一次，但目標 App 未回報確認。請先檢查原本輸入位置；已有完整文字就毋須再貼上。"
                    } else {
                        "未能自動輸入；轉錄已保留，可以手動複製。"
                    };
                    result.warn(message);
                }
            }
        } else {
            result.warn(&format!(
                "未能自動輸入：{}。轉錄已保留，可以手動複製。",
                capture_warning
                    .unwrap_or_else(|| "請先啟用輔助使用，再喺目標輸入欄開始錄音".into())
            ));
        }
    } else if let Some(token) = token {
        let _ = on_main(&app, move || macos_input::cancel_target(token)).await;
    }
    Ok(result)
}

#[tauri::command]
async fn cancel_recording(app: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let Some(cancel_guard) = state.update_gate.begin_cancel()? else {
        return Ok(());
    };
    let worker_guard = cancel_guard.clone();
    let manager = state.audio_manager.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _worker_guard = worker_guard;
        if manager.get_recording_status()?.is_some() {
            let _ = manager.stop_recording();
        }
        if manager.get_recording_status()?.is_some() {
            return Err("未能停止錄音".to_string());
        }
        _worker_guard.stopped();
        Ok::<(), String>(())
    })
    .await
    .map_err(|e| e.to_string())??;
    let context = state.target.lock().map_err(|e| e.to_string())?.take();
    if let Some(token) = context.and_then(|c| c.token) {
        let _ = on_main(&app, move || macos_input::cancel_target(token)).await;
    }
    let _ = update_voice_bar(app, None).await;
    Ok(())
}

#[tauri::command]
async fn get_insertion_status(
    app: tauri::AppHandle,
) -> Result<macos_input::InsertionStatus, String> {
    on_main(&app, macos_input::get_insertion_status)
        .await?
        .map_err(|e| e.message)
}

#[tauri::command]
async fn test_insertion(app: tauri::AppHandle) -> Result<String, String> {
    on_main(&app, || {
        let token = macos_input::capture_target().map_err(|error| error.message)?;
        let selected = macos_input::selected_text(token).unwrap_or_default();
        if !selected.is_empty() {
            let _ = macos_input::cancel_target(token);
            return Err("請先喺空白測試文件放低游標，唔好選取現有文字，再試一次。".into());
        }
        let app_name = macos_input::target_app_name(token).unwrap_or_default();
        match macos_input::insert_text(token, "GPT-Typeless 自動輸入測試") {
            Ok(()) => Ok(format!(
                "已確認插入 {app_name} 嘅原來游標位置。測試冇使用語音辨識或 AI。"
            )),
            Err(failure) => {
                let advice = if failure.may_have_inserted {
                    "請先檢查測試文件，避免重複輸入。"
                } else {
                    "未能插入文字，請檢查權限同測試文件嘅輸入位置。"
                };
                Err(format!("{} {advice}", failure.error.message))
            }
        }
    })
    .await?
}

#[tauri::command]
async fn request_accessibility(app: tauri::AppHandle) -> Result<bool, String> {
    on_main(&app, macos_input::request_accessibility)
        .await?
        .map_err(|e| e.message)
}

#[tauri::command]
async fn request_post_event_access(app: tauri::AppHandle) -> Result<bool, String> {
    on_main(&app, macos_input::request_post_event_access)
        .await?
        .map_err(|e| e.message)
}

/// Opens the system pane only in response to the setup button; it does not grant permission.
#[tauri::command]
async fn open_accessibility_settings(app: tauri::AppHandle) -> Result<(), String> {
    on_main(&app, macos_input::open_accessibility_settings)
        .await?
        .map_err(|e| e.message)
}

/// Reveal this running bundle, never a guessed install path or arbitrary frontend path.
#[tauri::command]
async fn reveal_running_app() -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let bundle = executable
        .ancestors()
        .find(|p| p.extension().is_some_and(|ext| ext == "app"))
        .ok_or_else(|| "搵唔到執行中嘅 App，請喺 Finder 開啟應用程式資料夾。".to_string())?;
    tauri_plugin_opener::reveal_item_in_dir(bundle).map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_provider_key(id: String, state: State<'_, AppState>) -> Result<(), String> {
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || storage.clear_provider_key(&id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn test_provider(
    provider: text_ai::ProviderConfig,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let key = storage.draft_provider_key(&provider)?;
        storage.record_api_response(text_ai::test_connection(&provider, &key)?)?;
        Ok("連線測試成功".into())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn load_provider_models(
    provider: text_ai::ProviderConfig,
    state: State<'_, AppState>,
) -> Result<models::ModelCatalog, String> {
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let key = storage.draft_provider_key(&provider)?;
        models::list(&provider, &key)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn get_model_prices() -> std::collections::BTreeMap<
    api_usage::Provider,
    std::collections::BTreeMap<&'static str, api_usage::DisplayPrice>,
> {
    api_usage::display_prices()
}

#[tauri::command]
async fn get_api_usage(state: State<'_, AppState>) -> Result<api_usage::UsageReport, String> {
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || storage.usage_report())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn process_text(
    request: text_ai::TextRequest,
    provider_id: Option<String>,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let processing_guard = state.update_gate.begin_standalone_processing()?;
    let storage = state.storage.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _processing_guard = processing_guard;
        let config = storage.load_settings()?;
        let (provider, key) = storage.text_provider(&config, provider_id.as_deref())?;
        storage.record_api_response(text_ai::process(&provider, &key, &request)?)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn update_history_item(
    id: String,
    text: String,
    expected_version: String,
    state: State<'_, AppState>,
) -> Result<HistoryMutation, String> {
    history_io(&state, move |storage| {
        storage.update_history(&expected_version, &id, text)
    })
    .await
}

#[derive(Clone, Serialize, Deserialize)]
struct VoiceStatus {
    status: String,
    mode: String,
    translation_language: Option<String>,
}

#[tauri::command]
async fn set_voice_status(
    status: String,
    mode: Option<String>,
    picker_open: Option<bool>,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    if ![
        "idle",
        "starting",
        "recording",
        "processing",
        "done",
        "error",
    ]
    .contains(&status.as_str())
    {
        return Err("未知嘅錄音狀態".into());
    }
    // Only the selected language leaves the main process, never the config.
    let settings = state.storage.load_settings()?;
    let mode = mode.unwrap_or_else(|| "dictate".into());
    let translating = mode == "translate" && ["starting", "recording"].contains(&status.as_str());
    let expanded = translating && picker_open.unwrap_or(false);
    let payload = VoiceStatus {
        status: status.clone(),
        mode,
        translation_language: translating.then_some(settings.translation_language),
    };
    app.emit("dictation-status", payload)
        .map_err(|e| e.to_string())?;
    let size = if settings.voice_bar_enabled
        && ["starting", "recording", "processing"].contains(&status.as_str())
    {
        let width = if translating { 240.0 } else { 196.0 };
        let height = if expanded {
            304.0
        } else if translating {
            76.0
        } else {
            44.0
        };
        Some((width, height))
    } else {
        None
    };
    update_voice_bar(app, size).await
}

async fn update_voice_bar(app: tauri::AppHandle, size: Option<(f64, f64)>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let handle = app.clone();
        on_main(&app, move || voice_panel::update(&handle, size)).await?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Some(window) = app.get_webview_window("voice-bar") else {
            return Ok(());
        };
        let Some((width, height)) = size else {
            return window.hide().map_err(|error| error.to_string());
        };
        let _ = window.set_size(tauri::LogicalSize::new(width, height));
        if let Some(main) = app.get_webview_window("main") {
            if let Ok(Some(monitor)) = main.current_monitor() {
                let scale = monitor.scale_factor();
                let size = monitor.size();
                let position = monitor.position();
                let x = (f64::from(position.x) + f64::from(size.width) / 2.0) / scale - width / 2.0;
                let y = (f64::from(position.y) + f64::from(size.height)) / scale
                    - 110.0
                    - (height - 44.0);
                let _ = window.set_position(tauri::LogicalPosition::new(x, y));
            }
        }
        window.show().map_err(|error| error.to_string())
    }
}

fn update_fn_shortcut(app: &tauri::AppHandle, state: &AppState, enabled: bool) {
    let Ok(mut handle) = state.fn_shortcut.lock() else {
        return;
    };
    let Ok(mut error) = state.fn_error.lock() else {
        return;
    };
    if !enabled {
        if let Some(mut listener) = handle.take() {
            listener.uninstall();
        }
        *error = None;
    } else if handle.is_none() {
        let app = app.clone();
        match fn_shortcut::install(true, move |mode| {
            let _ = app.emit("fn-shortcut", mode.as_str());
        }) {
            Ok(listener) => {
                *handle = Some(listener);
                *error = None;
            }
            Err(problem) => *error = Some(problem.to_string()),
        }
    }
}

#[derive(Serialize)]
struct FnStatus {
    enabled: bool,
    available: bool,
    message: String,
}

#[tauri::command]
fn get_fn_status(state: State<'_, AppState>) -> Result<FnStatus, String> {
    let enabled = state.storage.load_settings()?.fn_shortcut_enabled;
    let handle = state.fn_shortcut.lock().map_err(|e| e.to_string())?;
    let available = handle
        .as_ref()
        .is_some_and(|h| h.status() == fn_shortcut::ShortcutStatus::Running);
    let problem = handle
        .as_ref()
        .and_then(|listener| match listener.status() {
            fn_shortcut::ShortcutStatus::Unavailable(error) => Some(error.to_string()),
            _ => None,
        });
    let message = if available {
        "Fn 監聽已啟用，請用鍵盤實際測試。".into()
    } else if enabled {
        let error = problem.or(state.fn_error.lock().map_err(|e| e.to_string())?.clone());
        match error.as_deref() {
            Some("Fn shortcuts unavailable: Accessibility trust is missing.") => {
                "請先允許控制其他 App 嘅權限。".into()
            }
            Some("Fn shortcuts unavailable: Input Monitoring access is missing.") => {
                "請喺系統設定允許輸入監控，然後重新檢查。".into()
            }
            Some(error) => format!("Fn 快捷鍵未能啟用：{error}"),
            None => "Fn 快捷鍵未運作，請重新檢查。".into(),
        }
    } else {
        "未啟用 Fn，仍可使用已設定嘅 Mac 快捷鍵".into()
    };
    Ok(FnStatus {
        enabled,
        available,
        message,
    })
}

// This never grants permission or changes the user's saved choice. It retries
// the listener only after the user previously opted into Fn shortcuts.
#[tauri::command]
fn retry_fn_shortcut(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<FnStatus, String> {
    if state.storage.load_settings()?.fn_shortcut_enabled {
        let stale = {
            let mut handle = state.fn_shortcut.lock().map_err(|e| e.to_string())?;
            if handle
                .as_ref()
                .is_some_and(|listener| listener.status() != fn_shortcut::ShortcutStatus::Running)
            {
                handle.take()
            } else {
                None
            }
        };
        drop(stale);
        update_fn_shortcut(&app, &state, true);
    }
    get_fn_status(state)
}

#[tauri::command]
async fn request_input_monitoring(app: tauri::AppHandle) -> Result<(), String> {
    on_main(&app, || {
        // Only invoked by the user's explicit request. This registers the app
        // with macOS and may show the system permission prompt.
        if objc2_core_graphics::CGRequestListenEventAccess() {
            return Ok::<_, String>(());
        }
        let url = objc2_foundation::NSURL::URLWithString(&objc2_foundation::NSString::from_str(
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent",
        ))
        .ok_or("無法開啟輸入監控設定")?;
        if objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url) {
            Ok::<_, String>(())
        } else {
            Err("請喺系統設定 → 私隱與保安 → 輸入監控，啟用 GPT-Typeless".into())
        }
    })
    .await?
}

pub fn run() {
    let context = tauri::generate_context!();
    let builder = tauri::Builder::default();
    let shortcut_router: recording_shortcut::SharedRouter =
        Arc::new(Mutex::new(Default::default()));
    let plugin_router = shortcut_router.clone();
    // Fail open for typing until the main window's focus is known.
    let main_focused = Arc::new(AtomicBool::new(true));
    let focus_observer = main_focused.clone();
    // Do not prevent the rest of the app from starting before the parent
    // supplies a complete, signed-version updater configuration.
    let builder = if updater::configured(context.config()) {
        builder.plugin(tauri_plugin_updater::Builder::new().build())
    } else {
        builder
    };
    let app = builder
        .plugin(tauri_plugin_opener::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(move |app, shortcut, event| {
                    recording_shortcut::dispatch(
                        &plugin_router,
                        app,
                        recording_shortcut::RouteId::Global(shortcut.id()),
                        event.state() == ShortcutState::Pressed,
                    );
                })
                .build(),
        )
        .setup(move |app| {
            let _ = macos_input::start_target_tracking();
            let voice_bar = tauri::WebviewWindowBuilder::new(
                app,
                "voice-bar",
                tauri::WebviewUrl::App("index.html?overlay=1".into()),
            )
            .title("GPT-Typeless Voice")
            .inner_size(196.0, 44.0)
            .decorations(false)
            .resizable(false)
            .focused(false)
            .focusable(false)
            .accept_first_mouse(true)
            .always_on_top(true)
            .visible_on_all_workspaces(true)
            .skip_taskbar(true)
            .shadow(false)
            .visible(false)
            .background_color(tauri::window::Color(0, 0, 0, 0))
            .build();
            #[cfg(target_os = "macos")]
            if let Err(error) = voice_bar
                .map_err(|error| error.to_string())
                .and_then(|window| voice_panel::attach(&window))
            {
                eprintln!("無法建立錄音浮窗：{error}");
            }
            let storage = Storage::new(app.path().app_data_dir()?)?;
            let audio_manager = AudioManager::new(storage.recordings_dir())?;
            let levels = audio_manager.level_monitor();
            let meter_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_millis(33));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut was_recording = false;
                loop {
                    ticker.tick().await;
                    let reading = levels.snapshot();
                    if reading.recording || was_recording {
                        let _ = meter_app.emit_to("voice-bar", "audio-level", reading);
                    }
                    was_recording = reading.recording;
                }
            });
            // Old recordings are removed locally; they are never uploaded on startup.
            audio_manager.cleanup_old_recordings(7)?;
            let config = storage.load_settings()?;
            let focused = app
                .get_webview_window("main")
                .and_then(|window| window.is_focused().ok())
                .unwrap_or(true);
            main_focused.store(focused, Ordering::Release);
            let cleanup_warning: recording_shortcut::CleanupWarning = Arc::new(Mutex::new(None));
            let initial = recording_shortcut::parse(&config.hotkey).and_then(|spec| {
                recording_shortcut::Registration::prepare(
                    app.handle(),
                    spec,
                    &shortcut_router,
                    &cleanup_warning,
                    &main_focused,
                )
            });
            let (active, error) =
                recording_shortcut::initial_registration(initial, |registration| {
                    registration.activate(&shortcut_router, app.handle());
                });
            if let Some(error) = &error {
                eprintln!("快捷鍵未能啟用: {error}");
            }
            app.manage(AppState {
                audio_manager,
                storage,
                shortcut: Mutex::new(recording_shortcut::RegistrationState { active, error }),
                shortcut_router,
                shortcut_cleanup_warning: cleanup_warning,
                main_focused,
                config_lock: Arc::new(tokio::sync::Mutex::new(())),
                target: Mutex::new(None),
                pending_recordings: PendingRecordings::default(),
                fn_shortcut: Mutex::new(None),
                fn_error: Mutex::new(None),
                update_gate: updater::ActivityGate::default(),
            });
            update_fn_shortcut(
                app.handle(),
                &app.state::<AppState>(),
                config.fn_shortcut_enabled,
            );
            Ok(())
        })
        .on_window_event(move |window, event| {
            if window.label() == "main" {
                if let tauri::WindowEvent::Focused(focused) = event {
                    focus_observer.store(*focused, Ordering::Release);
                }
            }
            #[cfg(target_os = "macos")]
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                // Keep the global recording shortcut available after closing the window.
                api.prevent_close();
                if window.hide().is_ok() && window.label() == "main" {
                    focus_observer.store(false, Ordering::Release);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            start_recording,
            stop_recording,
            test_microphone,
            complete_dictation,
            retry_transcription,
            dismiss_interrupted,
            cancel_recording,
            get_insertion_status,
            test_insertion,
            get_fn_status,
            retry_fn_shortcut,
            request_input_monitoring,
            request_accessibility,
            request_post_event_access,
            open_accessibility_settings,
            reveal_running_app,
            setup_drag::set_setup_drag_region,
            clear_provider_key,
            test_provider,
            load_provider_models,
            get_model_prices,
            get_api_usage,
            process_text,
            update_history_item,
            set_voice_status,
            show_main_window,
            get_recording_status,
            list_audio_devices,
            transcribe_audio,
            copy_to_clipboard,
            get_config_command,
            set_config,
            edit_vocabulary,
            set_translation_language,
            cleanup_old_recordings,
            get_transcription_history,
            delete_history_item,
            clear_all_history,
            check_hotkey,
            updater::check_update,
            updater::download_update,
            updater::install_update,
            updater::cancel_update,
            updater::update_system_idle,
        ])
        .build(context)
        .expect("無法啟動 GPT-Typeless");
    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { .. } = &event {
            let _ = macos_input::stop_target_tracking();
            if let Some(state) = app.try_state::<AppState>() {
                if state
                    .audio_manager
                    .get_recording_status()
                    .ok()
                    .flatten()
                    .is_some()
                {
                    let _ = state.audio_manager.stop_recording();
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Reopen { .. } = event {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }
    });
}
