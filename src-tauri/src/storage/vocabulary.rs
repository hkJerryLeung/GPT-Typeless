use super::{atomic_write, AppConfig, DictionaryEntry, Snippet, Storage};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

// The revision belongs to the IPC response, never to settings.json. It covers
// both lists in order, including aliases, but no credentials or device settings.
#[derive(Serialize)]
pub struct ConfigSnapshot {
    #[serde(flatten)]
    config: AppConfig,
    vocabulary_version: String,
}

impl From<AppConfig> for ConfigSnapshot {
    fn from(config: AppConfig) -> Self {
        let vocabulary_version = vocabulary_version(&config.dictionary, &config.snippets);
        Self {
            config,
            vocabulary_version,
        }
    }
}

fn vocabulary_version(dictionary: &[DictionaryEntry], snippets: &[Snippet]) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut state = DefaultHasher::new();
    (dictionary, snippets).hash(&mut state);
    format!("{:016x}", state.finish())
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Vocabulary {
    dictionary: Vec<DictionaryEntry>,
    snippets: Vec<Snippet>,
}

#[derive(Deserialize)]
#[serde(tag = "collection", rename_all = "lowercase", deny_unknown_fields)]
pub enum VocabularyEdit {
    Dictionary {
        change: CollectionChange<DictionaryEntry>,
    },
    Snippets {
        change: CollectionChange<Snippet>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum CollectionChange<T> {
    Append { entries: Vec<T> },
    Replace { entry: T },
    Remove { ids: Vec<String> },
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum VocabularyMutation {
    Saved {
        previous_version: String,
        version: String,
        count: usize,
    },
    Changed {
        version: String,
        dictionary: Vec<DictionaryEntry>,
        snippets: Vec<Snippet>,
    },
}

impl<T: Serialize> CollectionChange<T> {
    // Raw rows retain extra fields from newer versions. Change only the
    // named fields of the affected rows, keeping their identity and order.
    fn apply(
        self,
        rows: &mut Vec<T>,
        settings: &mut serde_json::Value,
        collection: &str,
        id: fn(&T) -> &str,
        valid: fn(&T) -> bool,
    ) -> Result<usize, String> {
        let raw = settings
            .as_object_mut()
            .ok_or("設定格式無效")?
            .entry(collection)
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or("詞庫或短語格式無效")?;
        if raw.len() != rows.len() {
            return Err("詞庫或短語格式無效".into());
        }
        let mut used = HashSet::with_capacity(rows.len());
        for row in rows.iter() {
            if id(row).trim().is_empty() || !used.insert(id(row)) {
                return Err("項目識別碼空白或重複，沒有儲存變更。".into());
            }
        }
        let encode = |row: &T| serde_json::to_value(row).map_err(|e| e.to_string());
        match self {
            Self::Append { entries } => {
                if entries.is_empty()
                    || entries
                        .iter()
                        .any(|e| !valid(e) || id(e).trim().is_empty() || !used.insert(id(e)))
                {
                    return Err("新增項目內容無效或識別碼重複。".into());
                }
                for entry in &entries {
                    raw.push(encode(entry)?);
                }
                rows.extend(entries);
            }
            Self::Replace { entry } => {
                if !valid(&entry) {
                    return Err("請填寫完整內容。".into());
                }
                let pos = rows
                    .iter()
                    .position(|e| id(e) == id(&entry))
                    .ok_or("找不到要編輯的項目。")?;
                let serde_json::Value::Object(fields) = encode(&entry)? else {
                    return Err("項目格式無效".into());
                };
                raw[pos]
                    .as_object_mut()
                    .ok_or("項目格式無效")?
                    .extend(fields);
                rows[pos] = entry;
            }
            Self::Remove { ids } => {
                let count = ids.len();
                let removed: HashSet<_> = ids.into_iter().collect();
                if count == 0
                    || count != removed.len()
                    || removed.iter().any(|key| !used.contains(key.as_str()))
                {
                    return Err("刪除清單有重複或找不到的項目。".into());
                }
                raw.retain(|row| !row["id"].as_str().is_some_and(|key| removed.contains(key)));
                rows.retain(|row| !removed.contains(id(row)));
            }
        }
        Ok(rows.len())
    }
}

impl Storage {
    pub fn edit_vocabulary(
        &self,
        expected: &str,
        edit: VocabularyEdit,
    ) -> Result<VocabularyMutation, String> {
        let _guard = self.lock.lock().map_err(|e| e.to_string())?;
        let _file = self.lock_file("settings.lock")?;
        let mut settings = self.settings_object()?;
        if !settings.is_object() {
            return Err("設定格式無效".into());
        }
        let Vocabulary {
            mut dictionary,
            mut snippets,
        } = Vocabulary::deserialize(&settings).map_err(|_| "詞庫或常用短語格式無效".to_string())?;
        let previous_version = vocabulary_version(&dictionary, &snippets);
        if previous_version != expected {
            return Ok(VocabularyMutation::Changed {
                version: previous_version,
                dictionary,
                snippets,
            });
        }
        let count = match edit {
            VocabularyEdit::Dictionary { change } => change.apply(
                &mut dictionary,
                &mut settings,
                "dictionary",
                |e| &e.id,
                |e| !e.term.trim().is_empty(),
            )?,
            VocabularyEdit::Snippets { change } => change.apply(
                &mut snippets,
                &mut settings,
                "snippets",
                |e| &e.id,
                |e| !e.trigger.trim().is_empty() && !e.content.trim().is_empty(),
            )?,
        };
        let version = vocabulary_version(&dictionary, &snippets);
        let bytes = serde_json::to_vec_pretty(&settings).map_err(|e| e.to_string())?;
        atomic_write(&self.directory.join("settings.json"), &bytes)?;
        Ok(VocabularyMutation::Saved {
            previous_version,
            version,
            count,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::fs;
    use std::sync::{Arc, Barrier};

    struct Fixture(Storage);
    impl Fixture {
        fn new(case: &str, settings: Value) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "gpttypeless-vocabulary-{case}-{}",
                std::process::id()
            ));
            fs::create_dir(&dir).unwrap();
            let storage = Storage::new(dir).unwrap();
            fs::write(
                storage.directory.join("settings.json"),
                serde_json::to_vec_pretty(&settings).unwrap(),
            )
            .unwrap();
            Self(storage)
        }
        fn bytes(&self) -> Vec<u8> {
            fs::read(self.0.directory.join("settings.json")).unwrap()
        }
        fn data(&self) -> Value {
            serde_json::from_slice(&self.bytes()).unwrap()
        }
        fn revision(&self) -> String {
            ConfigSnapshot::from(self.0.load_settings().unwrap()).vocabulary_version
        }
        fn edit(&self, expected: &str, change: Value) -> Result<Value, String> {
            let edit = serde_json::from_value(change).map_err(|e| e.to_string())?;
            let reply = self.0.edit_vocabulary(expected, edit)?;
            Ok(serde_json::to_value(reply).unwrap())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0.directory);
        }
    }

    fn word(id: &str, term: &str) -> Value {
        json!({"id":id,"term":term,"aliases":["Acme, Inc.","名、稱"]})
    }
    fn insert(id: &str) -> Value {
        json!({"collection":"dictionary","change":{"op":"append","entries":[word(id,"原名")]}})
    }

    #[test]
    fn revision_and_success_receipt_exclude_every_unrelated_setting() {
        let f = Fixture::new(
            "revision",
            json!({"future":{"preserve":true},"hotkey":"unrelated","translation_language":"English"}),
        );
        let initial = f.revision();
        let loaded = f.0.load_settings().unwrap();
        let snapshot = serde_json::to_value(ConfigSnapshot::from(loaded)).unwrap();
        assert_eq!(snapshot["vocabulary_version"], initial);
        assert_eq!(snapshot["hotkey"], "unrelated");
        assert_eq!(snapshot["dictionary"], json!([]));
        f.0.save_translation_language("日本語").unwrap();
        assert_eq!(initial, f.revision());
        let result = f.edit(&initial, insert("a")).unwrap();
        let current = f.revision();
        assert_ne!(current, initial);
        assert_eq!(
            result,
            json!({"status":"saved","version":current,"previous_version":initial,"count":1})
        );
        let raw = f.data();
        assert_eq!(raw["future"]["preserve"], true);
        assert_eq!(raw["translation_language"], "日本語");
        assert_eq!(raw["dictionary"][0], word("a", "原名"));
        assert!(raw.get("vocabulary_version").is_none());
        assert!(raw.get("snippets").is_none());
        let encoded =
            String::from_utf8(super::super::settings_bytes(&f.0.load_settings().unwrap()).unwrap())
                .unwrap();
        assert!(!encoded.contains("vocabulary_version"));
    }

    #[test]
    fn scoped_edits_preserve_extra_fields_position_and_unedited_content() {
        let initial = json!({"unrelated":{"new":5},"providers":[{"unreadable_by_older_client":true}],
          "dictionary":[{"id":"a","term":"first","rank":3},{"id":"b","term":"second","extra":{"keep":1}},word("c","third")],
          "snippets":[{"id":"s","trigger":"片段","content":"  行一\n行二  ","pin":true}]});
        let f = Fixture::new("preserve", initial.clone());
        let expected = |f: &Fixture| {
            let v: Vocabulary = serde_json::from_value(f.data()).unwrap();
            vocabulary_version(&v.dictionary, &v.snippets)
        };
        let saved=f.edit(&expected(&f),json!({"collection":"dictionary","change":{"op":"replace","entry":word("b","改名")}})).unwrap();
        assert_eq!(saved["version"], expected(&f));
        assert_eq!(saved["count"], 3);
        assert_eq!(f.data()["dictionary"][1]["extra"]["keep"], 1);
        assert_eq!(f.data()["dictionary"][0], initial["dictionary"][0]);
        assert_eq!(f.data()["dictionary"][2], initial["dictionary"][2]);
        assert_eq!(f.data()["snippets"], initial["snippets"]);
        let add=f.edit(&expected(&f),json!({"collection":"snippets","change":{"op":"append","entries":[{"id":"n","trigger":"另一句","content":"多謝"}]}})).unwrap();
        assert_eq!(add["count"], 2);
        f.edit(&expected(&f),json!({"collection":"snippets","change":{"op":"replace","entry":{"id":"s","trigger":"改名","content":"  行一\n行二  "}}})).unwrap();
        let saved = f
            .edit(
                &expected(&f),
                json!({"collection":"dictionary","change":{"op":"remove","ids":["c","a"]}}),
            )
            .unwrap();
        assert_eq!(saved["count"], 1);
        f.edit(
            &expected(&f),
            json!({"collection":"snippets","change":{"op":"remove","ids":["n"]}}),
        )
        .unwrap();
        let now = f.data();
        assert_eq!(now["snippets"][0]["pin"], true);
        assert_eq!(
            now["snippets"][0]["content"],
            initial["snippets"][0]["content"]
        );
        assert_eq!(now["dictionary"][0]["id"], "b");
        assert_eq!(now["dictionary"][0]["term"], "改名");
        assert_eq!(
            now["dictionary"][0]["aliases"],
            word("b", "改名")["aliases"]
        );
        assert_eq!(now["providers"], initial["providers"]);
        assert_eq!(now["unrelated"], initial["unrelated"]);
    }

    #[test]
    fn stale_changes_return_only_current_lists_and_cannot_recreate_removed_words() {
        let f = Fixture::new(
            "stale",
            json!({"hotkey":"private","dictionary":[word("a","original")]}),
        );
        let initial = f.revision();
        f.edit(
            &initial,
            json!({"collection":"dictionary","change":{"op":"remove","ids":["a"]}}),
        )
        .unwrap();
        let bytes = f.bytes();
        for op in [
            insert("new"),
            json!({"collection":"dictionary","change":{"op":"replace","entry":word("a","draft")}}),
            json!({"collection":"dictionary","change":{"op":"remove","ids":["a"]}}),
        ] {
            let reply = f.edit(&initial, op).unwrap();
            assert_eq!(
                reply,
                json!({"status":"changed","version":f.revision(),"dictionary":[],"snippets":[]})
            );
            assert_eq!(bytes, f.bytes());
        }
    }

    #[test]
    fn invalid_input_and_io_failure_never_acknowledge_an_edit() {
        let f = Fixture::new("invalid", json!({"dictionary":[word("a","A")]}));
        let previous = f.bytes();
        for action in [
            insert("a"),
            insert(" "),
            json!({"collection":"dictionary","change":{"op":"remove","ids":["a","missing"]}}),
            json!({"collection":"dictionary","change":{"op":"remove","ids":["a","a"]}}),
            json!({"collection":"dictionary","change":{"op":"remove","ids":[]}}),
            json!({"collection":"dictionary","change":{"op":"append","entries":[word("b","B"),word("b","C")]}}),
            json!({"collection":"dictionary","change":{"op":"append","entries":[]}}),
            json!({"collection":"dictionary","change":{"op":"replace","entry":word("missing","a")}}),
            json!({"collection":"dictionary","change":{"op":"replace","entry":word("a","   ")}}),
            json!({"collection":"snippets","change":{"op":"append","entries":[{"id":"s","trigger":"a","content":"  "}]}}),
            json!({"collection":"providers","change":{"op":"remove","ids":["a"]}}),
            json!({"collection":"dictionary","change":{"op":"remove","ids":["a"],"extra":true}}),
        ] {
            assert!(f.edit(&f.revision(), action).is_err());
            assert_eq!(previous, f.bytes());
        }
        fs::create_dir(f.0.directory.join("settings.json.tmp")).unwrap();
        assert!(f.edit(&f.revision(), insert("next")).is_err());
        assert_eq!(previous, f.bytes());
    }

    #[test]
    fn malformed_storage_or_duplicate_ids_never_trigger_bulk_removal() {
        let f = Fixture::new("malformed", json!({}));
        for source in [
            json!({"dictionary":[word("a","one"),word("a","two")]}).to_string(),
            json!({"dictionary":[word("","one")]}).to_string(),
            "null".into(),
            "[]".into(),
            "{".into(),
            r#"{"dictionary":null}"#.into(),
        ] {
            fs::write(f.0.directory.join("settings.json"), source.as_bytes()).unwrap();
            let expected =
                f.0.load_settings()
                    .map(|c| ConfigSnapshot::from(c).vocabulary_version)
                    .unwrap_or_default();
            assert!(f
                .edit(
                    &expected,
                    json!({"collection":"dictionary","change":{"op":"remove","ids":["a"]}})
                )
                .is_err());
            assert_eq!(f.bytes(), source.as_bytes());
        }
    }

    #[test]
    fn independent_writers_from_one_revision_commit_exactly_once_and_preserve_language() {
        let f = Fixture::new("parallel", json!({"next_version":{"keep":"unchanged"}}));
        let start = f.revision();
        let barrier = Arc::new(Barrier::new(13));
        let writers: Vec<_> = (0..12)
            .map(|pos| {
                let storage = Storage::new(f.0.directory.clone()).unwrap();
                let expected = start.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let change = serde_json::from_value(insert(&format!("w{pos}"))).unwrap();
                    barrier.wait();
                    storage.edit_vocabulary(&expected, change).unwrap()
                })
            })
            .collect();
        barrier.wait();
        f.0.save_translation_language("繁體中文").unwrap();
        let replies: Vec<_> = writers.into_iter().map(|h| h.join().unwrap()).collect();
        let saved = replies
            .iter()
            .filter(|v| matches!(v, VocabularyMutation::Saved { .. }))
            .count();
        assert_eq!(saved, 1);
        assert_eq!(f.data()["dictionary"].as_array().unwrap().len(), 1);
        assert_eq!(f.data()["translation_language"], "繁體中文");
        assert_eq!(f.data()["next_version"]["keep"], "unchanged");
        for reply in replies {
            let data = serde_json::to_value(reply).unwrap();
            assert_eq!(data["version"], f.revision());
            if data["status"] == "changed" {
                assert_eq!(data["dictionary"], f.data()["dictionary"]);
            }
        }
    }
}
