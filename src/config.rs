use std::path::PathBuf;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

#[path = "credentials.rs"]
pub mod credentials;

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub schema_version: u32,
    pub check_updates_on_start: bool,
    pub theme: ThemePreference,
    pub subtitle: SubtitleConfig,
    pub live: LiveConfig,
    pub meeting: MeetingConfig,
    pub asr: AsrConfig,
    pub translate: TranslateConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            check_updates_on_start: false,
            theme: ThemePreference::default(),
            subtitle: SubtitleConfig::default(),
            live: LiveConfig::default(),
            meeting: MeetingConfig::default(),
            asr: AsrConfig::default(),
            translate: TranslateConfig::default(),
        }
    }
}

impl AppConfig {
    /// `%APPDATA%\timf\config.toml`, or `<exe_dir>\data\config.toml` in portable mode.
    pub fn path() -> Option<PathBuf> {
        crate::diagnostics::data_dir().map(|dir| dir.join("config.toml"))
    }

    pub fn load_or_default() -> Self {
        let Some(path) = Self::path() else {
            tracing::warn!("APPDATA is not set; using default config");
            return Self::default();
        };
        Self::load_from_or_default(&path)
    }

    pub fn load_from_or_default(path: &std::path::Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match toml::from_str::<Self>(&text) {
                Ok(mut config) => {
                    config.asr.migrate_api();
                    config.asr.migrate_legacy_models();
                    if config
                        .translate
                        .local_model
                        .as_deref()
                        .is_some_and(|id| id.starts_with("plamo-"))
                    {
                        config.translate.local_model =
                            Some(crate::translate_model::DEFAULT_MODEL_ID.to_owned());
                    }
                    match credentials::read_api_key() {
                        Ok(key) => config.translate.api_key = key,
                        Err(_) => tracing::warn!("could not read translation credential"),
                    }
                    // 3 s was the previous hard-coded default and split sentences
                    // mid-phrase; there was no UI to choose it deliberately.
                    if (config.asr.max_segment_seconds - 3.0).abs() < f32::EPSILON {
                        config.asr.max_segment_seconds = 5.0;
                        tracing::info!("migrated legacy 3 s segment limit to 5 s");
                    }
                    tracing::info!(path = %path.display(), "loaded config");
                    config
                }
                Err(_) => {
                    // Preserve the corrupt file before any exit-time save can overwrite it.
                    let backup = corrupt_backup_path(path);
                    if let Err(err) = std::fs::rename(path, &backup) {
                        tracing::warn!(
                            path = %path.display(),
                            backup = %backup.display(),
                            "config parse failed and could not back up corrupt file: {err:#}"
                        );
                    } else {
                        tracing::warn!(
                            path = %path.display(),
                            backup = %backup.display(),
                            "config parse failed; backed up corrupt file and loaded defaults"
                        );
                    }
                    Self::default()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!(path = %path.display(), "no config file, using defaults");
                Self::default()
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), "config read failed, using defaults: {err:#}");
                Self::default()
            }
        }
    }

    /// Persist the current config atomically.
    pub fn save(&self) -> Result<()> {
        let path = Self::path().context("APPDATA is not set")?;
        // None also represents an unavailable credential after a load failure.
        // Preserve the saved value in that case; Some("") explicitly clears it.
        let previous_key = if let Some(key) = self.translate.api_key.as_deref() {
            let previous = credentials::read_api_key().ok().flatten();
            credentials::write_api_key(Some(key))?;
            Some(previous)
        } else {
            None
        };
        if let Err(error) = self.save_to(&path) {
            if let Some(previous) = previous_key {
                let _ = credentials::write_api_key(Some(previous.as_deref().unwrap_or("")));
            }
            return Err(error);
        }
        Ok(())
    }

    /// Atomic write to an explicit path (temp file + sync + rename).
    pub fn save_to(&self, path: &std::path::Path) -> Result<()> {
        use std::io::Write as _;
        let dir = path
            .parent()
            .context("config path has no parent directory")?;
        std::fs::create_dir_all(dir)
            .with_context(|| format!("create config directory {}", dir.display()))?;
        let text = toml::to_string_pretty(self)?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let temporary = dir.join(format!(".{file_name}.{}.{nanos}.tmp", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .with_context(|| format!("create temporary config {}", temporary.display()))?;
        let result = (|| -> Result<()> {
            file.write_all(text.as_bytes())
                .with_context(|| format!("write temporary config {}", temporary.display()))?;
            file.sync_all()
                .with_context(|| format!("flush temporary config {}", temporary.display()))?;
            drop(file);
            std::fs::rename(&temporary, path)
                .with_context(|| format!("replace config file {}", path.display()))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}

fn corrupt_backup_path(path: &std::path::Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".corrupt.bak");
    PathBuf::from(os)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MeetingConfig {
    pub system_enabled: bool,
    pub microphone_enabled: bool,
    pub system_device: Option<String>,
    pub microphone_device: Option<String>,
}

impl Default for MeetingConfig {
    fn default() -> Self {
        Self {
            system_enabled: true,
            microphone_enabled: false,
            system_device: None,
            microphone_device: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitleConfig {
    pub mode: SubtitleMode,
    pub font_size_px: f32,
    pub original_font_size_px: f32,
    pub text_color: u32,
    pub background_alpha: f32,
    pub max_lines: usize,
    pub position: Option<[f32; 2]>,
    /// Saved size of the vertical session panel, separate from legacy overlay size.
    pub panel_size: Option<[f32; 2]>,
}

impl Default for SubtitleConfig {
    fn default() -> Self {
        Self {
            mode: SubtitleMode::ChineseOnly,
            font_size_px: 20.0,
            original_font_size_px: 15.0,
            text_color: 0xE9E9EA,
            background_alpha: 1.0,
            max_lines: 2,
            position: None,
            panel_size: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveConfig {
    pub position: Option<[f32; 2]>,
    pub size: [f32; 2],
    pub locked: bool,
    /// Hide the Live overlay from screen sharing and capture tools (Windows 10 2004+).
    pub exclude_from_capture: bool,
}

impl Default for LiveConfig {
    fn default() -> Self {
        Self {
            position: None,
            size: [960.0, 180.0],
            locked: false,
            exclude_from_capture: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleMode {
    #[default]
    ChineseOnly,
    Bilingual,
    OriginalOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AsrConfig {
    /// Selected ASR model id; None keeps the default FireRedASR2 CTC.
    pub model: Option<String>,
    /// Directory containing the local ASR model files.
    pub model_dir: Option<PathBuf>,
    /// TEN-VAD model file.
    pub vad_model: PathBuf,
    /// Inference threads for the CPU backend.
    pub num_threads: usize,
    pub source_language: SourceLanguage,
    pub api_protocol: AsrApiProtocol,
    pub api_url: String,
    pub api_model: String,
    pub api_stream: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    magpie_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    magpie_model: String,
    /// Force a segment boundary after this many seconds of continuous speech.
    pub max_segment_seconds: f32,
    /// Silence that ends a segment.
    pub trailing_silence_ms: u32,
}

impl Default for AsrConfig {
    fn default() -> Self {
        Self {
            model: None,
            model_dir: None,
            vad_model: PathBuf::from("models/ten-vad.onnx"),
            num_threads: 2,
            source_language: SourceLanguage::Auto,
            api_protocol: AsrApiProtocol::default(),
            api_url: String::new(),
            api_model: String::new(),
            api_stream: false,
            magpie_url: String::new(),
            magpie_model: String::new(),
            max_segment_seconds: 5.0,
            trailing_silence_ms: 300,
        }
    }
}

impl AsrConfig {
    pub fn api_defaults(&self, protocol: AsrApiProtocol) -> (&str, &str) {
        match protocol {
            AsrApiProtocol::Transcriptions => ("", ""),
            AsrApiProtocol::AudioChat => {
                (crate::ant_ling::DEFAULT_URL, crate::ant_ling::DEFAULT_MODEL)
            }
            AsrApiProtocol::Gemini => (
                if self.magpie_url.is_empty() {
                    crate::gemini::DEFAULT_URL
                } else {
                    &self.magpie_url
                },
                if self.magpie_model.is_empty() {
                    crate::gemini::DEFAULT_MODEL
                } else {
                    &self.magpie_model
                },
            ),
        }
    }

    fn migrate_api(&mut self) {
        let protocol = match self.model.as_deref() {
            Some("ant-ling") => AsrApiProtocol::AudioChat,
            Some("gemini-magpie") => AsrApiProtocol::Gemini,
            _ => return,
        };
        let (url, model) = self.api_defaults(protocol);
        let (url, model) = (url.to_owned(), model.to_owned());
        self.api_protocol = protocol;
        self.api_url = url;
        self.api_model = model;
        self.model = Some("custom-api".into());
    }

    fn migrate_legacy_models(&mut self) {
        if self.model.as_deref() == Some("sensevoice") {
            self.model = Some(crate::asr_models::DEFAULT_MODEL_ID.to_owned());
        }
        if self
            .vad_model
            .file_name()
            .is_some_and(|name| name == "silero_vad.onnx")
        {
            self.vad_model = self.vad_model.with_file_name(crate::asr_models::VAD_NAME);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AsrApiProtocol {
    #[default]
    Transcriptions,
    AudioChat,
    Gemini,
}

impl AsrApiProtocol {
    pub fn translates_inline(self) -> bool {
        self != Self::Transcriptions
    }

    /// Ant Ling and Gemini hosts need their own request shape; everything
    /// else is treated as an OpenAI-compatible transcription service.
    pub fn detect(url: &str, model: &str) -> Self {
        let host = reqwest::Url::parse(url.trim())
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_default();
        if host == "api.ant-ling.com" || host.ends_with(".ant-ling.com") {
            Self::AudioChat
        } else if host.contains("generativelanguage")
            || model.to_ascii_lowercase().contains("gemini")
        {
            Self::Gemini
        } else {
            Self::Transcriptions
        }
    }

    pub fn endpoint(self, url: &str, model: &str) -> Result<reqwest::Url> {
        anyhow::ensure!(!model.trim().is_empty(), "请填写模型 ID");
        match self {
            Self::Transcriptions => crate::asr_api::endpoint(url),
            Self::AudioChat => crate::ant_ling::endpoint(url),
            Self::Gemini => crate::gemini::endpoint(url, model),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceLanguage {
    #[default]
    Auto,
    Korean,
    Japanese,
    English,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TranslationMode {
    Local,
    #[default]
    Api,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlossaryEntry {
    pub source: String,
    pub target: String,
}

impl GlossaryEntry {
    /// One entry per line, `source=target`. A tab or `→` also separates the
    /// pair; a line without a separator is kept so saving can report it.
    pub fn parse_lines(text: &str) -> Vec<Self> {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| {
                let (source, target) = line
                    .split_once('=')
                    .or_else(|| line.split_once('\t'))
                    .or_else(|| line.split_once('→'))
                    .unwrap_or((line, ""));
                Self {
                    source: source.trim().to_owned(),
                    target: target.trim().to_owned(),
                }
            })
            .collect()
    }

    pub fn to_lines(entries: &[Self]) -> String {
        entries
            .iter()
            .map(|entry| format!("{} = {}", entry.source, entry.target))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TranslateConfig {
    pub enabled: bool,
    pub mode: TranslationMode,
    /// Directory containing downloaded local models.
    pub local_model_dir: Option<PathBuf>,
    /// Selected local model id; None selects the default HY-MT1.5 1.8B Q4_K_M.
    pub local_model: Option<String>,
    /// Preferred source/target term pairs, applied to API and local backends.
    pub glossary: Vec<GlossaryEntry>,
    /// Stored in Windows Credential Manager, never in TOML.
    #[serde(skip)]
    pub api_key: Option<String>,
    pub base_url: String,
    pub model: String,
    pub target_language: String,
    pub max_concurrency: usize,
    pub timeout_seconds: u64,
}

impl std::fmt::Debug for TranslateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranslateConfig")
            .field("enabled", &self.enabled)
            .field("mode", &self.mode)
            .field("local_model_dir", &self.local_model_dir)
            .field("local_model", &self.local_model)
            .field("glossary", &self.glossary)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("target_language", &self.target_language)
            .field("max_concurrency", &self.max_concurrency)
            .field("timeout_seconds", &self.timeout_seconds)
            .finish()
    }
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: TranslationMode::Api,
            local_model_dir: None,
            local_model: None,
            glossary: Vec::new(),
            api_key: None,
            base_url: String::new(),
            model: String::new(),
            target_language: "zh".to_string(),
            max_concurrency: 2,
            timeout_seconds: 8,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_api_protocol_from_url_and_model() {
        use AsrApiProtocol::*;
        assert_eq!(
            AsrApiProtocol::detect("https://api.ant-ling.com/v1", "Ming-3.0-audio-flash"),
            AudioChat
        );
        assert_eq!(
            AsrApiProtocol::detect("http://127.0.0.1:3425", "google/gemini-3.5-flash-lite"),
            Gemini
        );
        assert_eq!(
            AsrApiProtocol::detect(
                "https://generativelanguage.googleapis.com",
                "gemini-3.5-flash"
            ),
            Gemini
        );
        assert_eq!(
            AsrApiProtocol::detect("https://api.example.com/v1", "whisper-large-v3"),
            Transcriptions
        );
        assert_eq!(
            AsrApiProtocol::detect("not a url", "whisper-1"),
            Transcriptions
        );
    }

    #[test]
    fn migrates_preexisting_cloud_asr_selections() {
        let mut gemini: AsrConfig = toml::from_str(
            r#"
            model = "gemini-magpie"
            magpie_url = "http://127.0.0.1:4000"
            magpie_model = "my-provider/gemini"
        "#,
        )
        .unwrap();
        gemini.migrate_api();
        assert_eq!(gemini.model.as_deref(), Some("custom-api"));
        assert_eq!(gemini.api_protocol, AsrApiProtocol::Gemini);
        assert_eq!(gemini.api_url, "http://127.0.0.1:4000");
        assert_eq!(gemini.api_model, "my-provider/gemini");

        let mut ant_ling: AsrConfig = toml::from_str(r#"model = "ant-ling""#).unwrap();
        ant_ling.migrate_api();
        assert_eq!(ant_ling.model.as_deref(), Some("custom-api"));
        assert_eq!(ant_ling.api_protocol, AsrApiProtocol::AudioChat);
        assert_eq!(ant_ling.api_url, crate::ant_ling::DEFAULT_URL);
        assert_eq!(ant_ling.api_model, crate::ant_ling::DEFAULT_MODEL);
    }

    #[test]
    fn default_config_round_trips_through_toml() {
        let mut config = AppConfig::default();
        assert_eq!(config.subtitle.text_color, 0xE9E9EA);
        config.subtitle.text_color = 0x12AB34;
        config.translate.api_key = Some("test-secret-do-not-persist".to_owned());
        config.asr.model_dir = Some(PathBuf::from(r"D:\模型\识别"));
        config.asr.vad_model = PathBuf::from(r"D:\模型\silero_vad.onnx");
        config.translate.local_model_dir = Some(PathBuf::from(r"E:\模型\翻译"));
        config.translate.local_model = Some("plamo-q3-k-m".to_owned());
        config.translate.glossary = vec![GlossaryEntry {
            source: "라방".to_owned(),
            target: "直播".to_owned(),
        }];
        let text = toml::to_string_pretty(&config).expect("serialize");
        assert!(!text.contains("test-secret-do-not-persist"));
        assert!(!text.contains("api_key"));
        assert!(!format!("{config:?}").contains("test-secret-do-not-persist"));
        let parsed: AppConfig = toml::from_str(&text).expect("parse");
        assert_eq!(parsed.subtitle.mode, SubtitleMode::ChineseOnly);
        assert_eq!(parsed.subtitle.text_color, config.subtitle.text_color);
        assert_eq!(parsed.asr.num_threads, 2);
        assert_eq!(parsed.asr.model_dir, config.asr.model_dir);
        assert_eq!(parsed.asr.vad_model, config.asr.vad_model);
        assert_eq!(
            parsed.translate.local_model_dir,
            config.translate.local_model_dir
        );
        assert_eq!(parsed.translate.local_model, config.translate.local_model);
        assert_eq!(parsed.translate.glossary, config.translate.glossary);
        assert!(!parsed.translate.enabled);
        assert_eq!(parsed.translate.mode, TranslationMode::Api);
        assert!(parsed.translate.api_key.is_none());
        let parsed: TranslateConfig = toml::from_str("mode = 'api'\napi_key = 'legacy-plaintext'")
            .expect("parse mode and ignore legacy plaintext key");
        assert_eq!(parsed.mode, TranslationMode::Api);
        assert!(parsed.api_key.is_none());
    }

    #[test]
    fn glossary_lines_accept_equals_tab_and_arrow() {
        let entries = GlossaryEntry::parse_lines(
            "# comment\n라방=直播\n숙진팩\t足贴\n프로젝트 → 项目\n\nbad line\n",
        );
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].source, "라방");
        assert_eq!(entries[0].target, "直播");
        assert_eq!(entries[1].target, "足贴");
        assert_eq!(entries[2].target, "项目");
        assert!(entries[3].target.is_empty());
        assert_eq!(
            GlossaryEntry::to_lines(&entries[..2]),
            "라방 = 直播\n숙진팩 = 足贴"
        );
    }

    #[test]
    fn corrupt_config_is_backed_up_before_atomic_save() {
        let dir = std::env::temp_dir().join(format!("timf-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "not valid = [toml").unwrap();

        let loaded = AppConfig::load_from_or_default(&path);
        assert_eq!(loaded.asr.num_threads, 2);
        let backup = corrupt_backup_path(&path);
        assert!(backup.exists(), "corrupt config should be backed up");
        assert!(!path.exists(), "corrupt original moved to backup");

        loaded.save_to(&path).unwrap();
        assert!(path.exists());
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "not valid = [toml"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_models_migrate_to_current_defaults() {
        let dir = std::env::temp_dir().join(format!("timf-mig-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            r#"
[asr]
model = "sensevoice"
vad_model = "models/silero_vad.onnx"

[translate]
local_model = "plamo-q4-k-m"
"#,
        )
        .unwrap();

        let loaded = AppConfig::load_from_or_default(&path);
        assert_eq!(
            loaded.asr.model.as_deref(),
            Some(crate::asr_models::DEFAULT_MODEL_ID)
        );
        assert_eq!(loaded.asr.vad_model, PathBuf::from("models/ten-vad.onnx"));
        assert_eq!(
            loaded.translate.local_model.as_deref(),
            Some(crate::translate_model::DEFAULT_MODEL_ID)
        );
        assert_eq!(loaded.schema_version, CURRENT_SCHEMA_VERSION);
        assert!(!loaded.check_updates_on_start);
        assert!(!loaded.live.exclude_from_capture);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
