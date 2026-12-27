# GPT-Typeless for macOS

An independent macOS port of [GPT-Typeless](https://github.com/cablate/GPT-Typeless), a voice transcription and AI writing application. This project is not an official Typeless or OpenAI product. It builds on the upstream work by GPTService and contributors; the upstream MIT copyright and licence are included in [LICENSE](LICENSE). The macOS port and its behaviour may differ from upstream.

## Build

The source targets macOS 11 or later. You need Xcode Command Line Tools, Rust and Cargo, and Node.js with npm (Node 20.19+ or 22.12+ is required by Vite 7). Install the appropriate Rust target for your Mac. Dependency installation and the initial build require network access.

```sh
npm ci
npm run test:frontend
node --test test/dictionary-csv.mjs
node test/voice-language.mjs
npm run tauri -- build --bundles app --config '{"bundle":{"createUpdaterArtifacts":false}}'
```

The final command builds a local app bundle without generating signed updater artifacts. It does not install or launch the app. A local build is not automatically Developer ID signed or notarized; macOS may warn about it. Published updates additionally require a suitable Apple signing identity and a Tauri updater signing key matching the configured public key. Those private credentials are not supplied. Keep signing keys outside the project and never commit them. `scripts/release-macos.sh` is for a separately configured release environment.

## Dictation polish

AI polish removes filler and abandoned tangents, groups related ideas, and applies later corrections to the intended message. Long work requests become organized briefs; short messages and personal narratives keep an appropriate form and dialect. Review AI output for omissions or invented details before relying on it.

Under **Settings → AI services**, choose **Use ChatGPT for everything** or **Use Gemini for everything** to use one API key for speech recognition, polish, translation, selected-text editing, and Ask. **Separate settings** lets you choose the speech and text services independently. The optional web search toggle applies to Ask when using a supported OpenAI or Gemini text model.

Click **Load latest models** to fetch the models available to the key you entered or saved. Pick a speech and text model from the dropdowns. **Advanced** includes a separate polish model dropdown, manual model IDs, and connection tests that send a fixed test prompt. Model selections take effect when you save.

Model dropdowns show standard USD rates where available. **Usage & costs** estimates charges for API requests recorded on this Mac from version 1.3.5 onward. Check your provider's bill for the final amount.

Recording, completed-audio transcription, text polish, and insertion still happen in sequence. Faster polish does not remove the transcription wait.

## Recover an interrupted transcription

If speech recognition fails and the recording is still available, **Home → 未完成的轉錄** lists the recording time, mode and duration. Check the displayed service before choosing **重試轉錄**. This sends the recording again to the currently selected speech service and may incur another charge. You can update an expired token or switch services first.

A retry returns only the raw transcript. It leaves the clipboard untouched and skips automatic insertion, editing, translation, AI polish, Ask and web search. The original selection and target are discarded. Review the recovered text, then copy it yourself. If local history is enabled, a successful nonempty transcript is saved once. Empty recognition results never trigger an AI text request.

Choose **略過** to dismiss an offer without deleting its WAV. Offers last for the current app session. Quitting clears the list and the existing recording retention rules still apply. An outstanding offer pauses automatic installation of downloaded updates. A changed or missing recording cannot be retried through the list.

## Local vocabulary and history

Search covers all pages, including aliases, snippet contents, raw transcripts and app names. Select all includes every matching vocabulary or snippet entry across pages. Changing the search clears the selection. Review the selected count before confirming a bulk deletion.

While editing a history entry, managing vocabulary or importing a CSV, dismiss the dialog before starting a new recording with a global shortcut. If another window has changed the history, the app refreshes it before allowing a destructive edit. Copy any conflicting draft before closing the editor. The existing history format remains a local JSON list, with up to 1,000 records.

Vocabulary edits send just the changed entries or selected IDs to the local app. Saving a word, a snippet or a CSV import leaves shortcuts and Keychain credentials alone. The app checks both lists against their last loaded revision and saves the update atomically. If a newer revision exists, it loads both lists and keeps your draft visible for copying. Compare the latest text before reopening the editor. A separate settings window with old lists also needs to reload before it can save.

CSV import accepts one UTF-8 column up to 5 MB. Quote fields that contain commas, double embedded quotation marks, and tick the header option only if your first nonempty row is a heading. Duplicate spellings are skipped. An invalid record cancels the entire import. Existing aliases stay intact, including punctuation when only the spelling changes.

Local aliases are case-sensitive. The longest valid phrase at the current position wins. An exact canonical spelling wins a tie, then the first saved alias. Replacements are applied once to the original transcript. Whole-utterance snippets keep their contents unchanged.

AI text requests can include saved dictionary terms as spelling hints. Small dictionaries are included in full. Above an 8 KiB hint budget (UTF-8 term bytes plus three bytes per entry before escaping), only terms or aliases matching the current input are considered, in dictionary order. Edit and Ask can also match the selected text. This limit leaves the source text and local vocabulary intact. Keep confidential names out of the dictionary if they should never be sent to a provider.

## Credentials and permissions

1. In first-time setup or **Settings → AI services**, enter a key from your OpenAI API project or Google AI Studio. Each provider meters API usage separately. The app accepts recordings up to 25 MB for OpenAI and up to 14.9 MB for Gemini.
2. Allow microphone access for recording. Accessibility and permission to control/post input to other apps are needed for automatic text insertion. The optional Fn shortcuts additionally need Input Monitoring and Accessibility. Permissions can be managed in macOS Privacy & Security.

The ChatGPT login token option sends recorded audio and the token to `https://chatgpt.com/backend-api/transcribe`, an unofficial ChatGPT web backend that may change or stop working. ChatGPT controls when the login token expires. When it expires, the app guides you to replace it or switch to an API key.

On macOS, the app stores the OpenAI API key, ChatGPT token, and other provider keys in Keychain. Settings and optional text history are stored locally under `~/Library/Application Support/com.gpttypeless`; recordings are stored in its `recordings` directory. Local history can contain dictated text. The current code attempts to remove recordings older than seven days at startup; recordings can remain until then, and failures can leave files behind. Review local data before sharing a computer or diagnostics.

## Updates and network privacy

Automatic updates are enabled by default in the current source. Once the app is ready it checks a GitHub Releases feed, repeats checks while running, downloads an available update, and can install it after an idle period and restart. Disable **Settings → About → Automatic updates** to stop automatic checks; a manual check still contacts the update service. The configured feed is `https://github.com/hkJerryLeung/GPT-Typeless/releases/latest/download/latest.json` and release downloads may involve GitHub's delivery hosts. They can receive ordinary connection metadata such as your IP address. The updater uses a configured public key to verify signed artifacts; the source does not add the speech token or recordings to its update requests. This describes the code, not an independent network audit or a guarantee about hosting providers. Review the feed and public key before distributing a fork.

Transcription sends audio to the selected speech recognition service, and enabled AI features send their input and related context to the selected text provider. Network services, usage policies and retention are controlled by those services. Review the source and settings for your use case.

## Preparing a clean public snapshot

From the private source tree, run the preparation script with an **absolute, new destination outside that tree**. It copies only its explicit file list, creates this document as the snapshot's `README.md`, and refuses symlinked inputs and unsafe destinations. It does not copy Git history, local config, recordings, build outputs, verification docs, project-local certificates or signing keys. It also does not publish anything.

```sh
python3 scripts/prepare-public-snapshot.py /absolute/path/to/new-snapshot
python3 scripts/prepare-public-snapshot.py --check /absolute/path/to/new-snapshot
```

Run `--check` **before installing dependencies or building**: it refuses extra files, including build outputs. Build in a separate disposable copy, or create a fresh snapshot to check again. The snapshot includes both existing `.gitignore` files, with extra certificate and output exclusions added to the snapshot's root copy. Ignore rules do not remove previously tracked files or prevent forced additions.

The check reports paths and finding categories, never matching secret values. It scans the candidate files and, when present, the candidate's own Git index; staged content must match the candidate working files. When the original known index entry is available, its credential is compared in memory against the candidate, without displaying it. If that entry is unavailable, the check reports the limitation. No original Git history is included or cleaned by this process. The rules are heuristic, not a guarantee: review the source, binary assets, attribution, licenses and any staged changes before publishing. New project files are excluded until explicitly added to the script's allowlist.
