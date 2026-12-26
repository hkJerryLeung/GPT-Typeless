use crate::storage::{AppConfig, Storage};
use crate::text_ai::{self, TextRequest};

pub struct PreparedText {
    pub text: String,
    pub warning: Option<String>,
    pub may_insert: bool,
}

pub fn prepare(
    raw: &str,
    mode: &str,
    selection: &str,
    app_name: &str,
    config: &AppConfig,
    storage: &Storage,
) -> PreparedText {
    // Silence must not turn selected text into a new AI request.
    if raw.trim().is_empty() {
        return PreparedText {
            text: String::new(),
            warning: None,
            may_insert: false,
        };
    }
    let local = apply_local(raw, config);
    let ai_mode = match mode {
        "translate" => Some("translate"),
        "edit" => Some("edit"),
        "ask" => Some("ask"),
        _ if config.text_mode == "polish" => Some("polish"),
        _ => None,
    };
    let Some(ai_mode) = ai_mode else {
        return PreparedText {
            text: local,
            warning: None,
            may_insert: true,
        };
    };
    if ai_mode == "edit" && selection.trim().is_empty() {
        return PreparedText {
            text: local,
            warning: Some("請先選取要編輯嘅文字，再開始語音編輯。原始轉錄已保留。".into()),
            may_insert: false,
        };
    }
    let result = (|| {
        let (provider, key) = storage.text_provider(config, None)?;
        let request = build_text_request(ai_mode, &local, selection, app_name, config);
        storage.record_api_response(text_ai::process(&provider, &key, &request)?)
    })();
    match result {
        Ok(text) => PreparedText {
            text,
            warning: None,
            may_insert: ai_mode != "ask",
        },
        Err(error) => PreparedText {
            text: local,
            warning: Some(format!(
                "AI 處理未完成：{error}。原始轉錄已保留，未自動輸入。"
            )),
            may_insert: false,
        },
    }
}

fn build_text_request(
    ai_mode: &str,
    local: &str,
    selection: &str,
    app_name: &str,
    config: &AppConfig,
) -> TextRequest {
    let rule = config
        .app_rules
        .iter()
        .find(|r| r.app_name.eq_ignore_ascii_case(app_name));
    let instructions = match rule {
        Some(rule) => format!("{}\n{}", config.custom_instructions, rule.instructions),
        None => config.custom_instructions.clone(),
    };
    let selected =
        (matches!(ai_mode, "edit" | "ask") && !selection.is_empty()).then_some(selection);
    TextRequest {
        mode: ai_mode.into(),
        text: local.into(),
        selected_text: selected.map(str::to_owned),
        target_language: if ai_mode == "translate" {
            config.translation_language.clone()
        } else {
            config.language_variant.clone()
        },
        tone: rule
            .map(|r| r.tone.clone())
            .unwrap_or_else(|| config.tone.clone()),
        dictionary_terms: spelling_references(config, local, selected),
        custom_instructions: instructions,
        app_name: app_name.into(),
        web_search: ai_mode == "ask" && config.web_search_enabled,
    }
}

// Budget dictionary hints separately. Never shorten the dictation, selected
// text, instructions or local vocabulary to make a model request fit.
fn spelling_references(config: &AppConfig, local: &str, selected: Option<&str>) -> Vec<String> {
    const BUDGET: usize = 8 * 1024;
    let small = config
        .dictionary
        .iter()
        .try_fold(BUDGET, |remaining, entry| {
            remaining.checked_sub(entry.term.len() + 3)
        });
    if small.is_some() {
        return config.dictionary.iter().map(|d| d.term.clone()).collect();
    }

    let local = local.to_lowercase();
    let selected = selected.map(str::to_lowercase);
    let sources: Vec<_> = std::iter::once(local.as_str())
        .chain(selected.as_deref())
        .map(SpellingIndex::new)
        .collect();
    let mut remaining = BUDGET;
    let mut terms = Vec::new();
    for entry in &config.dictionary {
        let cost = entry.term.len() + 3;
        if cost > remaining || entry.term.trim().is_empty() {
            continue;
        }
        let relevant = std::iter::once(&entry.term)
            .chain(&entry.aliases)
            .any(|term| {
                let needle = term.to_lowercase();
                sources.iter().any(|source| source.contains_phrase(&needle))
            });
        if relevant {
            terms.push(entry.term.clone());
            remaining -= cost;
        }
    }
    terms
}

fn inside_ascii_word(bytes: &[u8], index: usize) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    index > 0 && index < bytes.len() && word(bytes[index - 1]) && word(bytes[index])
}

pub fn apply_local(raw: &str, config: &AppConfig) -> String {
    let trimmed = raw.trim();
    if let Some(snippet) = config
        .snippets
        .iter()
        .find(|s| !s.trigger.trim().is_empty() && s.trigger.trim() == trimmed)
    {
        return snippet.content.clone();
    }
    if raw.is_empty()
        || !config
            .dictionary
            .iter()
            .any(|entry| !entry.aliases.is_empty())
    {
        return raw.to_owned();
    }
    // Only consider literal spellings present in the original utterance. Correct
    // spellings come first so they win same-length ties before any aliases.
    let terms = config
        .dictionary
        .iter()
        .map(|entry| (entry.term.as_str(), entry.term.as_str()));
    let aliases = config.dictionary.iter().flat_map(|entry| {
        entry
            .aliases
            .iter()
            .map(move |alias| (alias.as_str(), entry.term.as_str()))
    });
    let index = SpellingIndex::new(raw);
    let mut candidates = std::collections::HashMap::<char, Vec<(&str, &str)>>::new();
    for (pattern, term) in terms.chain(aliases) {
        if term.is_empty() || !index.contains(pattern) {
            continue;
        }
        if let Some(first) = pattern.chars().next() {
            candidates.entry(first).or_default().push((pattern, term));
        }
    }
    for list in candidates.values_mut() {
        list.sort_by_key(|(pattern, _)| std::cmp::Reverse(pattern.len()));
    }

    // Read once from the source, never from a previous replacement. An ASCII
    // word edge still matters when the rest of the phrase contains spaces or CJK.
    let bytes = raw.as_bytes();
    let mut result = String::with_capacity(bytes.len());
    let mut cursor = 0;
    for (start, first) in raw.char_indices() {
        if start < cursor || inside_ascii_word(bytes, start) {
            continue;
        }
        let Some(list) = candidates.get(&first) else {
            continue;
        };
        for &(pattern, term) in list {
            if !raw[start..].starts_with(pattern) {
                continue;
            }
            let end = start + pattern.len();
            if inside_ascii_word(bytes, end) {
                continue;
            }
            result.push_str(&raw[cursor..start]);
            result.push_str(term);
            cursor = end;
            break;
        }
    }
    result.push_str(&raw[cursor..]);
    result
}

/// Quickly rule out absent dictionary entries without rescanning a long
/// transcript for every one. Always verify the full UTF-8 string on a hit.
struct SpellingIndex<'a> {
    text: &'a str,
    suffixes: Option<std::collections::HashSet<&'a [u8]>>,
}

impl<'a> SpellingIndex<'a> {
    const WINDOW: usize = 8;

    fn new(text: &'a str) -> Self {
        let suffixes = (256..=65536)
            .contains(&text.len())
            .then(|| text.as_bytes().windows(Self::WINDOW).collect());
        Self { text, suffixes }
    }

    fn possible(&self, pattern: &str) -> bool {
        if pattern.is_empty() || pattern.len() > self.text.len() {
            return false;
        }
        if let Some(suffixes) = &self.suffixes {
            if pattern.len() >= Self::WINDOW
                && !suffixes.contains(&pattern.as_bytes()[pattern.len() - Self::WINDOW..])
            {
                return false;
            }
        }
        true
    }

    fn contains(&self, pattern: &str) -> bool {
        self.possible(pattern) && self.text.contains(pattern)
    }

    fn contains_phrase(&self, pattern: &str) -> bool {
        let bytes = self.text.as_bytes();
        self.possible(pattern)
            && self.text.match_indices(pattern).any(|(start, _)| {
                !inside_ascii_word(bytes, start) && !inside_ascii_word(bytes, start + pattern.len())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{AppRule, DictionaryEntry, Snippet};

    fn glossary(rules: &[(&str, &[&str])]) -> AppConfig {
        AppConfig {
            dictionary: rules
                .iter()
                .enumerate()
                .map(|(id, (term, aliases))| DictionaryEntry {
                    id: id.to_string(),
                    term: (*term).into(),
                    aliases: aliases.iter().map(|a| (*a).into()).collect(),
                })
                .collect(),
            ..AppConfig::default()
        }
    }

    #[test]
    fn replacement_never_rewrites_inserted_text_or_correct_phrases() {
        let config = glossary(&[
            ("WWT Studio", &["製作工作室", "WWT"]),
            ("影樓", &["Studio"]),
            ("Studio Plus", &["工作室"]),
        ]);
        assert_eq!(
            apply_local("製作工作室、WWT、WWT Studio、Studio、Studio Plus", &config),
            "WWT Studio、WWT Studio、WWT Studio、影樓、Studio Plus"
        );
    }

    #[test]
    fn aliases_respect_ascii_word_edges_inside_mixed_language_phrases() {
        let config = glossary(&[("ChordMap", &["chord map"]), ("CPlus", &["C++"])]);
        assert_eq!(
            apply_local(
                "chord map2 mychord map chord map_a 用chord map。同C++、ABC++",
                &config
            ),
            "chord map2 mychord map chord map_a 用ChordMap。同CPlus、ABC++"
        );
    }

    #[test]
    fn longest_valid_match_wins_and_ties_are_stable() {
        let config = glossary(&[
            ("剪輯", &["剪", "剪片", "剪片 Pro", "", "剪輯"]),
            ("備用", &["剪片"]),
            ("短片", &["剪片 Pro Max"]),
        ]);
        assert_eq!(
            apply_local("剪片 Pro Max 🎥剪片、剪片 Pro MaxXYZ、剪剪", &config),
            "短片 🎥剪輯、剪輯 MaxXYZ、剪輯剪輯"
        );
    }

    #[test]
    fn index_matches_literal_unicode_search_with_shared_suffixes() {
        for n in [0, 1, 84, 85, 500, 24000] {
            let text = format!("{}剪片 🎥短片 project002 作品第一版。", "字".repeat(n));
            let index = SpellingIndex::new(&text);
            for needle in [
                "字字",
                "剪片",
                "🎥短片",
                "project002",
                "project003",
                "作品第一版",
                "長片第一版",
                "project",
            ] {
                assert_eq!(
                    index.contains(needle),
                    text.contains(needle),
                    "{n}: {needle}"
                );
            }
            assert!(!index.contains(""));
        }
    }

    #[test]
    fn large_reference_lists_keep_only_relevant_spellings_in_authorized_fields() {
        let mut config = glossary(&[
            ("OnlyInSelection", &[]),
            ("Layout", &[]),
            ("背景音樂", &["配樂別名"]),
            ("Cut", &[]),
        ]);
        for i in 0..10000 {
            config.dictionary.push(DictionaryEntry {
                id: format!("term-{i}"),
                term: format!("Client{i:05}"),
                aliases: vec![],
            });
        }
        let input = "試吓layout，套用 client09999 shortcut。";
        for mode in ["polish", "translate", "ask", "edit"] {
            let req = build_text_request(mode, input, "OnlyInSelection 配樂別名", "App", &config);
            let expected = if matches!(mode, "edit" | "ask") {
                vec!["OnlyInSelection", "Layout", "背景音樂", "Client09999"]
            } else {
                vec!["Layout", "Client09999"]
            };
            assert_eq!(req.text, input);
            let size = serde_json::to_vec(&req.dictionary_terms).unwrap().len();
            assert!(
                size < 100,
                "{mode} sent {size} bytes of spelling references"
            );
            assert_eq!(req.dictionary_terms, expected);
        }
    }

    #[test]
    fn large_dictionary_never_truncates_the_transcript_or_local_snippet() {
        let long = "長片製作".repeat(1400);
        let mut config = glossary(&[(&long, &["長片"]), ("結尾", &[])]);
        config.snippets.push(Snippet {
            id: "s".into(),
            trigger: "測試".into(),
            content: long.clone(),
        });
        assert_eq!(apply_local("測試", &config), long);
        assert_eq!(apply_local("長片", &config), long);
        let req = build_text_request("ask", &long, "結尾", "App", &config);
        assert_eq!(req.text, long);
        assert_eq!(req.selected_text.as_deref(), Some("結尾"));
        assert_eq!(req.dictionary_terms.len(), 1);
        assert_eq!(req.dictionary_terms[0], "結尾");
    }

    #[test]
    fn ai_requests_only_include_selection_for_edit_and_ask() {
        let config = AppConfig {
            translation_language: "English".into(),
            language_variant: "zh-Hant-HK".into(),
            tone: "natural".into(),
            custom_instructions: "Keep the style.".into(),
            web_search_enabled: true,
            dictionary: vec![DictionaryEntry {
                id: "d".into(),
                term: "Example".into(),
                aliases: vec![],
            }],
            app_rules: vec![AppRule {
                id: "r".into(),
                app_name: "Mail".into(),
                tone: "formal".into(),
                instructions: "Use short paragraphs.".into(),
            }],
            ..Default::default()
        };
        let selection = "選取文字 \n  example";
        for (mode, expected_selection) in [
            ("polish", None),
            ("translate", None),
            ("edit", Some(selection)),
            ("ask", Some(selection)),
            ("dictate", None),
        ] {
            let request = build_text_request(mode, "Spoken text", selection, "mail", &config);
            assert_eq!(
                request.selected_text.as_deref(),
                expected_selection,
                "{mode}"
            );
            assert_eq!(request.mode, mode);
            assert_eq!(request.text, "Spoken text");
            assert_eq!(
                request.target_language,
                if mode == "translate" {
                    "English"
                } else {
                    "zh-Hant-HK"
                }
            );
            assert_eq!(request.tone, "formal");
            assert_eq!(request.dictionary_terms, vec!["Example"]);
            assert_eq!(
                request.custom_instructions,
                "Keep the style.\nUse short paragraphs."
            );
            assert_eq!(request.app_name, "mail");
            assert_eq!(request.web_search, mode == "ask");
        }
    }

    #[test]
    fn ai_request_selection_preserves_existing_empty_and_whitespace_behavior() {
        let config = AppConfig::default();
        for mode in ["polish", "translate", "edit", "ask"] {
            assert_eq!(
                build_text_request(mode, "text", "", "", &config).selected_text,
                None,
                "{mode}"
            );
        }
        for mode in ["edit", "ask"] {
            assert_eq!(
                build_text_request(mode, "text", "  ", "", &config)
                    .selected_text
                    .as_deref(),
                Some("  "),
                "{mode}"
            );
        }
    }

    #[test]
    fn dictionary_preserves_words_and_unicode_and_snippets_require_exact_utterance() {
        let config = AppConfig {
            dictionary: vec![DictionaryEntry {
                id: "d".into(),
                term: "ChordMap".into(),
                aliases: vec!["chord map".into(), "CM".into()],
            }],
            snippets: vec![Snippet {
                id: "s".into(),
                trigger: "我的地址".into(),
                content: "第一行\n第二行".into(),
            }],
            ..Default::default()
        };
        assert_eq!(
            apply_local("用 chord map 同 CM；ACME 唔變。", &config),
            "用 ChordMap 同 ChordMap；ACME 唔變。"
        );
        assert_eq!(apply_local(" 我的地址 ", &config), "第一行\n第二行");
        assert_eq!(apply_local("講我的地址", &config), "講我的地址");
    }
}
