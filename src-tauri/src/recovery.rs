//! Manual recovery of a speech request that did not return a transcript.
//! Keep only file identity in this process. No audio, selection, key or target
//! is retained here, and reopening the app never starts a new upload.
use crate::{storage::TranscriptionService, AppConfig, DictationResult, Storage};
use serde::Serialize;
use std::{
    collections::HashMap,
    fs::{self, File, Metadata},
    io::{BufReader, Seek},
    path::Path,
    sync::{Arc, Mutex},
    time::SystemTime,
};

const UNAVAILABLE: &str = "錄音已更改或無法使用，未上載任何內容。";
const CHANGED_SERVICE: &str = "語音服務設定已有更改，請重新確認後再試。";

// Keep ordinary errors wire-compatible. Only a failed speech request with a
// validated local recording can put a retry action in the main window.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum DictationError {
    Other(String),
    Speech {
        message: String,
        recording_id: String,
    },
}

impl From<String> for DictationError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct FileIdentity {
    bytes: u64,
    modified: SystemTime,
    #[cfg(unix)]
    node: (u64, u64, i64, i64),
}

impl FileIdentity {
    fn read(metadata: Metadata) -> Result<Self, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !metadata.is_file() {
            return Err(UNAVAILABLE.into());
        }
        #[cfg(unix)]
        if metadata.nlink() != 1 {
            return Err(UNAVAILABLE.into());
        }
        Ok(Self {
            bytes: metadata.len(),
            modified: metadata.modified().map_err(|_| UNAVAILABLE)?,
            #[cfg(unix)]
            node: (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
        })
    }
}

pub(crate) struct Recording {
    pub file: File,
    pub name: String,
    pub seconds: f64,
    pub duration: u64,
    identity: FileIdentity,
}

impl Recording {
    pub fn open(path: &Path, storage: &Storage) -> Result<Self, String> {
        let directory = storage.recordings_dir();
        if path.parent() != Some(directory.as_path())
            || path.extension().and_then(|value| value.to_str()) != Some("wav")
            || !fs::symlink_metadata(&directory).is_ok_and(|meta| meta.is_dir())
        {
            return Err(UNAVAILABLE.into());
        }
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or(UNAVAILABLE)?;
        let identity = FileIdentity::read(fs::symlink_metadata(path).map_err(|_| UNAVAILABLE)?)?;
        let mut file = File::open(path).map_err(|_| UNAVAILABLE)?;
        if FileIdentity::read(file.metadata().map_err(|_| UNAVAILABLE)?)? != identity {
            return Err(UNAVAILABLE.into());
        }
        // Validate and send the same open file, even if the path is replaced
        // while the system is asking for access to a provider credential.
        let mut reader = hound::WavReader::new(BufReader::new(&file))
            .map_err(|e| format!("錄音檔案無效: {e}"))?;
        let frames = reader.duration();
        let rate = reader.spec().sample_rate;
        if rate == 0 || frames == 0 || !matches!(reader.samples::<i16>().next(), Some(Ok(_))) {
            return Err("錄音冇收到聲音，請檢查麥克風權限".into());
        }
        drop(reader);
        file.rewind().map_err(|_| UNAVAILABLE)?;
        Ok(Self {
            file,
            name: name.to_owned(),
            identity,
            seconds: f64::from(frames) / f64::from(rate),
            duration: u64::from(frames) / u64::from(rate),
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct PendingRecordings(Arc<Mutex<HashMap<String, FileIdentity>>>);

impl PendingRecordings {
    pub fn attempt(
        &self,
        recording: Recording,
        speech: impl FnOnce(Recording) -> Result<String, String>,
    ) -> Result<String, DictationError> {
        let id = recording.name.clone();
        let identity = recording.identity.clone();
        let result = speech(recording);
        let valid = id
            .strip_prefix("rec_")
            .and_then(|s| s.strip_suffix(".wav"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|n| n.is_ascii_digit()));
        if !valid {
            return result.map_err(Into::into);
        }
        match result {
            Ok(text) => {
                self.dismiss(&id);
                Ok(text)
            }
            Err(message) => {
                self.0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id.clone(), identity);
                Err(DictationError::Speech {
                    message,
                    recording_id: id,
                })
            }
        }
    }

    pub fn dismiss(&self, id: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    // The caller holds a standalone processing lease, so two commands cannot
    // consume the same retry or steal the context of another stopped recording.
    pub fn retry(
        &self,
        id: &str,
        service: TranscriptionService,
        provider_id: Option<&str>,
        storage: &Storage,
        speech: impl FnOnce(Recording, &AppConfig, &Storage) -> Result<String, String>,
    ) -> Result<DictationResult, String> {
        let identity = self
            .0
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .get(id)
            .cloned()
            .ok_or(UNAVAILABLE)?;
        let config = storage.load_settings()?;
        if config.transcription_service != service
            || config.speech_provider()?.as_ref().map(|p| p.id.as_str()) != provider_id
        {
            return Err(CHANGED_SERVICE.into());
        }
        let recording = Recording::open(&storage.recordings_dir().join(id), storage)?;
        if recording.identity != identity {
            return Err(UNAVAILABLE.into());
        }
        let duration = recording.duration;
        let text = speech(recording, &config, storage)?;
        self.dismiss(id);
        let mut result = DictationResult {
            history: None,
            raw_text: text.clone(),
            text,
            inserted: false,
            paste_posted: false,
            insertion_unknown: false,
            warning: None,
            insertion_detail: None,
            app_name: String::new(),
            mode: "raw".into(),
        };
        result.save_history(storage, &config, duration);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TranscriptionService::{ChatGpt, OpenAi};
    use std::io::Read;
    use std::path::PathBuf;

    const ID: &str = "rec_901.wav";

    struct Fixture {
        root: PathBuf,
        storage: Storage,
        pending: PendingRecordings,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "dictation-retry-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir(&root).unwrap();
            let storage = Storage::new(root.clone()).unwrap();
            let fixture = Self {
                root,
                storage,
                pending: PendingRecordings::default(),
            };
            write_wav(&fixture.path(), 12_000);
            fixture
        }

        fn path(&self) -> PathBuf {
            self.storage.recordings_dir().join(ID)
        }

        fn interrupt(&self) -> DictationError {
            let audio = Recording::open(&self.path(), &self.storage).unwrap();
            self.pending
                .attempt(audio, |_| Err("offline".into()))
                .unwrap_err()
        }

        fn retry(&self, answer: &str) -> DictationResult {
            self.pending
                .retry(
                    ID,
                    ChatGpt,
                    None,
                    &self.storage,
                    |_, _, _| Ok(answer.into()),
                )
                .unwrap()
        }

        fn reject(&self, id: &str) {
            assert!(self
                .pending
                .retry(id, ChatGpt, None, &self.storage, never_send)
                .is_err());
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    fn write_wav(path: &Path, frames: u32) {
        let mut writer = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 8_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..frames {
            writer.write_sample(123_i16).unwrap();
        }
        writer.finalize().unwrap();
    }

    fn never_send(_: Recording, _: &AppConfig, _: &Storage) -> Result<String, String> {
        panic!("an ineligible retry reached speech processing");
    }

    #[test]
    fn only_an_interrupted_app_recording_offers_an_id_and_no_path_or_audio() {
        let f = Fixture::new();
        f.reject(ID);
        let error = f.interrupt();
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            serde_json::json!({"recording_id": ID, "message":"offline"})
        );
        for name in [
            "unrelated.wav",
            "rec_.wav",
            "rec_１２.wav",
            "rec_42.other.wav",
        ] {
            let path = f.storage.recordings_dir().join(name);
            write_wav(&path, 40);
            let file = Recording::open(&path, &f.storage).unwrap();
            let error = f
                .pending
                .attempt(file, |_| Err("failed".into()))
                .unwrap_err();
            assert_eq!(serde_json::to_value(error).unwrap(), "failed");
            f.reject(name);
        }
        f.reject("../rec_901.wav");
        f.reject(f.path().to_str().unwrap());
        assert!(PendingRecordings::default()
            .retry(ID, ChatGpt, None, &f.storage, never_send)
            .is_err());
        f.pending.dismiss(ID);
        f.reject(ID);
        assert!(f.path().exists());
    }

    #[test]
    fn raw_retry_preserves_the_original_wav_and_saves_one_receipt_without_target_context() {
        let f = Fixture::new();
        fs::write(f.root.join("settings.json"), r#"{"text_mode":"polish","auto_insert":true,"snippets":[{"id":"1","trigger":"example","content":"expanded"}]}"#).unwrap();
        f.interrupt();
        let before = f.storage.history_snapshot().unwrap();
        let original = fs::read(f.path()).unwrap();
        let failure = f.pending.retry(ID, ChatGpt, None, &f.storage, |_, _, _| {
            Err("offline again".into())
        });
        assert_eq!(failure.err().unwrap(), "offline again");
        assert!(f.storage.history_snapshot().unwrap().entries.is_empty());
        let result = f
            .pending
            .retry(ID, ChatGpt, None, &f.storage, |mut audio, config, _| {
                assert!(config.auto_insert);
                assert_eq!(audio.duration, 1);
                assert_eq!(audio.seconds, 1.5);
                let mut received = Vec::new();
                audio.file.read_to_end(&mut received).unwrap();
                assert_eq!(received, original);
                Ok("example".into())
            })
            .unwrap();
        assert_eq!(result.mode, "raw");
        assert!(
            result.app_name.is_empty()
                && !result.inserted
                && !result.paste_posted
                && !result.insertion_unknown
        );
        assert!(result.insertion_detail.is_none() && result.warning.is_none());
        assert_eq!(result.text, "example");
        assert_eq!(result.raw_text, "example");
        let receipt = serde_json::to_value(result.history.unwrap()).unwrap();
        let after = f.storage.history_snapshot().unwrap();
        assert_eq!(receipt["previous_version"], before.version);
        assert_eq!(receipt["version"], after.version);
        assert_eq!(receipt["duration"], 1);
        assert_eq!(after.entries.len(), 1);
        assert_eq!(receipt["id"], after.entries[0].id);
        assert_eq!(after.entries[0].mode, "raw");
        assert_eq!(after.entries[0].raw_text, "example");
        assert!(after.entries[0].app_name.is_empty());
        assert_eq!(fs::read(f.path()).unwrap(), original);
        f.reject(ID);
    }

    #[test]
    fn retry_requires_the_service_and_exact_official_provider_the_user_saw() {
        let f = Fixture::new();
        f.interrupt();
        fs::write(
            f.root.join("settings.json"),
            r#"{"transcription_service":"openai"}"#,
        )
        .unwrap();
        f.reject(ID);
        for id in [None, Some("old-profile")] {
            let result = f.pending.retry(ID, OpenAi, id, &f.storage, never_send);
            assert_eq!(result.err().unwrap(), CHANGED_SERVICE);
        }
        let id = crate::text_ai::OPENAI_DIRECT_PROVIDER_ID;
        let result = f
            .pending
            .retry(ID, OpenAi, Some(id), &f.storage, |_, cfg, _| {
                assert_eq!(cfg.speech_provider()?.unwrap().id, id);
                Ok("manual".into())
            })
            .unwrap();
        assert_eq!(result.text, "manual");
    }

    #[test]
    fn successful_speech_is_not_lost_or_sent_again_if_history_is_unwritable() {
        let f = Fixture::new();
        f.interrupt();
        fs::write(f.root.join("history.json"), "invalid").unwrap();
        let result = f.retry("finished");
        assert_eq!(result.text, "finished");
        assert!(result.warning.unwrap().contains("歷史記錄未能儲存"));
        assert!(result.history.is_none());
        assert_eq!(
            fs::read_to_string(f.root.join("history.json")).unwrap(),
            "invalid"
        );
        f.reject(ID);
    }

    #[test]
    fn empty_speech_cannot_upload_a_selection_for_ai_processing() {
        let f = Fixture::new();
        let config = AppConfig {
            text_mode: "polish".into(),
            ..AppConfig::default()
        };
        for mode in ["dictate", "translate", "edit", "ask"] {
            let result = crate::dictation::prepare(
                " \n\t",
                mode,
                "private selection",
                "sample",
                &config,
                &f.storage,
            );
            assert!(result.text.trim().is_empty());
            assert!(!result.may_insert);
            assert!(
                result.warning.is_none(),
                "should never attempt AI when speech is empty"
            );
        }
    }

    #[test]
    fn disabled_history_and_blank_replies_do_not_create_local_history() {
        let f = Fixture::new();
        f.interrupt();
        assert!(f.retry("  ").history.is_none());
        f.reject(ID);
        f.interrupt();
        fs::write(f.root.join("settings.json"), r#"{"history_enabled":false}"#).unwrap();
        let result = f.retry("private");
        assert!(result.history.is_none() && result.warning.is_none());
        assert_eq!(result.text, "private");
        assert!(!f.root.join("history.json").exists());
    }

    #[test]
    fn removed_and_changed_recordings_never_reach_the_provider() {
        let f = Fixture::new();
        f.interrupt();
        write_wav(&f.path(), 100);
        f.reject(ID);
        f.interrupt();
        fs::remove_file(f.path()).unwrap();
        f.reject(ID);
        write_wav(&f.path(), 200);
        f.reject(ID);
    }

    #[test]
    #[cfg(unix)]
    fn replacing_an_identical_file_with_the_same_mtime_does_not_authorize_it() {
        let f = Fixture::new();
        f.interrupt();
        let original = f.path();
        let old = File::open(&original).unwrap();
        let mtime = old.metadata().unwrap().modified().unwrap();
        let other = f.root.join("same.wav");
        fs::copy(&original, &other).unwrap();
        File::open(&other).unwrap().set_modified(mtime).unwrap();
        fs::rename(other, original).unwrap();
        f.reject(ID);
    }

    #[test]
    #[cfg(unix)]
    fn invalid_audio_links_and_outside_paths_are_rejected_before_a_request() {
        let f = Fixture::new();
        let invalid = f.storage.recordings_dir().join("rec_11.wav");
        fs::write(&invalid, "not a wav").unwrap();
        assert!(Recording::open(&invalid, &f.storage).is_err());
        write_wav(&invalid, 0);
        assert!(Recording::open(&invalid, &f.storage).is_err());
        let outside = f.root.join("rec_12.wav");
        write_wav(&outside, 10);
        assert!(Recording::open(&outside, &f.storage).is_err());
        assert!(Recording::open(
            &f.storage.recordings_dir().join("../rec_12.wav"),
            &f.storage
        )
        .is_err());
        f.interrupt();
        fs::remove_file(f.path()).unwrap();
        std::os::unix::fs::symlink(&outside, f.path()).unwrap();
        f.reject(ID);
        assert!(Recording::open(&f.path(), &f.storage).is_err());
        fs::remove_file(f.path()).unwrap();
        fs::hard_link(outside, f.path()).unwrap();
        assert!(Recording::open(&f.path(), &f.storage).is_err());
    }

    #[test]
    fn replacement_after_validation_does_not_change_the_file_sent() {
        let f = Fixture::new();
        f.interrupt();
        let before = fs::read(f.path()).unwrap();
        f.pending
            .retry(ID, ChatGpt, None, &f.storage, |mut audio, _, _| {
                fs::rename(f.path(), f.root.join("old.wav")).unwrap();
                write_wav(&f.path(), 120);
                let mut received = Vec::new();
                audio.file.read_to_end(&mut received).unwrap();
                assert_eq!(received, before);
                Ok("same audio".into())
            })
            .unwrap();
    }
}
