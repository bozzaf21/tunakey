use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_TRIGGER_WINDOW_MS: u64 = 400;
pub const DEFAULT_TIMEOUT_MS: u64 = 4000;
pub const DEFAULT_GROQ_ENDPOINT: &str = "https://api.groq.com/openai/v1/chat/completions";
pub const DEFAULT_GROQ_MODEL: &str = "openai/gpt-oss-20b";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-2.0-flash";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Provider {
    #[default]
    Google,
    OpenAiCompat,
    Gemini,
}

impl Provider {
    #[cfg(test)]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::OpenAiCompat => "openai_compat",
            Self::Gemini => "gemini",
        }
    }

    pub fn from_str_value(s: &str) -> Result<Self, String> {
        match s {
            "google" => Ok(Self::Google),
            "openai_compat" => Ok(Self::OpenAiCompat),
            "gemini" => Ok(Self::Gemini),
            _ => Err(format!(
                "Invalid config.toml: unknown provider '{s}' (expected google, openai_compat, or gemini)"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub trigger_window_ms: u64,
    pub ime_enabled: bool,
    pub telex_traditional_tone: bool,
    pub provider: Provider,
    pub api_key: String,
    pub model: String,
    pub endpoint: String,
    pub timeout_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            trigger_window_ms: DEFAULT_TRIGGER_WINDOW_MS,
            ime_enabled: true,
            telex_traditional_tone: true,
            provider: Provider::Google,
            api_key: String::new(),
            model: String::new(),
            endpoint: String::new(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

impl Config {
    pub fn sanitized(mut self) -> Self {
        if self.trigger_window_ms == 0 {
            self.trigger_window_ms = DEFAULT_TRIGGER_WINDOW_MS;
        }
        if self.timeout_ms == 0 {
            self.timeout_ms = DEFAULT_TIMEOUT_MS;
        }
        self
    }

    pub fn effective_timeout_ms(&self) -> u64 {
        match self.provider {
            // Spec requires HTTP timeout <= 4s for Google Translate.
            Provider::Google => self.timeout_ms.clamp(250, DEFAULT_TIMEOUT_MS),
            Provider::OpenAiCompat | Provider::Gemini => self.timeout_ms.clamp(250, 15_000),
        }
    }

    pub fn effective_model(&self) -> &str {
        let trimmed = self.model.trim();
        if !trimmed.is_empty() {
            return trimmed;
        }
        match self.provider {
            Provider::Google => "",
            Provider::OpenAiCompat => DEFAULT_GROQ_MODEL,
            Provider::Gemini => DEFAULT_GEMINI_MODEL,
        }
    }

    pub fn effective_endpoint(&self) -> String {
        let trimmed = self.endpoint.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        match self.provider {
            Provider::Google => String::new(),
            Provider::OpenAiCompat => DEFAULT_GROQ_ENDPOINT.to_string(),
            Provider::Gemini => format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent",
                self.effective_model()
            ),
        }
    }

    pub fn from_toml_str(input: &str) -> Result<Self, String> {
        let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
        let mut cfg = Self::default();
        for (idx, raw_line) in input.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
                return Err(format!("Invalid config.toml line {line_no}: expected key = value"));
            };
            let key = raw_key.trim();
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(format!("Invalid config.toml line {line_no}: invalid key '{key}'"));
            }
            let val_str = raw_val.trim();
            let val = parse_toml_value(val_str)
                .map_err(|e| format!("Invalid config.toml line {line_no}: {e}"))?;

            match key {
                "trigger_window_ms" => cfg.trigger_window_ms = val.into_u64(key)?,
                "ime_enabled" => cfg.ime_enabled = val.into_bool(key)?,
                "telex_traditional_tone" => cfg.telex_traditional_tone = val.into_bool(key)?,
                "provider" => cfg.provider = Provider::from_str_value(&val.into_string(key)?)?,
                "api_key" => cfg.api_key = val.into_string(key)?,
                "model" => cfg.model = val.into_string(key)?,
                "endpoint" => cfg.endpoint = val.into_string(key)?,
                "timeout_ms" => cfg.timeout_ms = val.into_u64(key)?,
                _ => {} // Ignore unknown keys for forward compatibility.
            }
        }
        Ok(cfg.sanitized())
    }

    #[cfg(test)]
    pub fn to_toml_string(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("trigger_window_ms = {}\n", self.trigger_window_ms));
        out.push_str(&format!("ime_enabled = {}\n", self.ime_enabled));
        out.push_str(&format!(
            "telex_traditional_tone = {}\n",
            self.telex_traditional_tone
        ));
        out.push_str(&format!("provider = \"{}\"\n", self.provider.as_str()));
        out.push_str("api_key = ");
        push_toml_escaped(&mut out, &self.api_key);
        out.push('\n');
        out.push_str("model = ");
        push_toml_escaped(&mut out, &self.model);
        out.push('\n');
        out.push_str("endpoint = ");
        push_toml_escaped(&mut out, &self.endpoint);
        out.push('\n');
        out.push_str(&format!("timeout_ms = {}\n", self.timeout_ms));
        out
    }
}

enum TomlVal {
    Str(String),
    Int(u64),
    Bool(bool),
}

impl TomlVal {
    fn into_string(self, key: &str) -> Result<String, String> {
        match self {
            Self::Str(s) => Ok(s),
            _ => Err(format!("expected string for '{key}'")),
        }
    }
    fn into_u64(self, key: &str) -> Result<u64, String> {
        match self {
            Self::Int(n) => Ok(n),
            _ => Err(format!("expected integer for '{key}'")),
        }
    }
    fn into_bool(self, key: &str) -> Result<bool, String> {
        match self {
            Self::Bool(b) => Ok(b),
            _ => Err(format!("expected boolean for '{key}'")),
        }
    }
}

#[cfg(test)]
fn push_toml_escaped(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r#"\\"#),
            '\n' => out.push_str(r#"\n"#),
            '\r' => out.push_str(r#"\r"#),
            '\t' => out.push_str(r#"\t"#),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn parse_toml_value(raw: &str) -> Result<TomlVal, String> {
    if raw.starts_with('"') {
        return parse_basic_string(raw).map(TomlVal::Str);
    }
    if raw.starts_with('\'') {
        return parse_literal_string(raw).map(TomlVal::Str);
    }
    let bare = strip_inline_comment(raw).trim();
    match bare {
        "true" => Ok(TomlVal::Bool(true)),
        "false" => Ok(TomlVal::Bool(false)),
        _ => {
            if bare.is_empty()
                || bare.starts_with('_')
                || bare.ends_with('_')
                || bare.contains("__")
            {
                return Err(format!("invalid value '{bare}'"));
            }
            let cleaned: String = bare.chars().filter(|&c| c != '_').collect();
            let num = cleaned
                .parse::<u64>()
                .map_err(|_| format!("invalid value '{bare}'"))?;
            Ok(TomlVal::Int(num))
        }
    }
}

fn strip_inline_comment(s: &str) -> &str {
    match s.find('#') {
        Some(idx) => &s[..idx],
        None => s,
    }
}

fn parse_literal_string(raw: &str) -> Result<String, String> {
    let rest = &raw[1..];
    let Some(end) = rest.find('\'') else {
        return Err("unterminated literal string".to_string());
    };
    let trailing = rest[end + 1..].trim();
    if !trailing.is_empty() && !trailing.starts_with('#') {
        return Err("unexpected trailing characters after string".to_string());
    }
    Ok(rest[..end].to_string())
}

fn parse_basic_string(raw: &str) -> Result<String, String> {
    let mut chars = raw[1..].chars();
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                let trailing = chars.as_str().trim();
                if !trailing.is_empty() && !trailing.starts_with('#') {
                    return Err("unexpected trailing characters after string".to_string());
                }
                return Ok(out);
            }
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('b') => out.push('\u{0008}'),
                Some('f') => out.push('\u{000C}'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if hex.len() != 4 {
                        return Err("incomplete \\u escape".to_string());
                    }
                    let code = u32::from_str_radix(&hex, 16)
                        .map_err(|_| "invalid \\u escape".to_string())?;
                    let c = char::from_u32(code).ok_or_else(|| "invalid unicode scalar".to_string())?;
                    out.push(c);
                }
                Some(other) => return Err(format!("invalid escape '\\{other}'")),
                None => return Err("unterminated escape".to_string()),
            },
            c => out.push(c),
        }
    }
    Err("unterminated basic string".to_string())
}

pub fn default_config_toml() -> &'static str {
    r#"# TunaKey configuration (auto-generated)
# Triple-Space time window in milliseconds (default: 400)
trigger_window_ms = 400

# Built-in Vietnamese Telex IME (Alt+Z to toggle V/E)
ime_enabled = true

# Traditional ("kiểu cũ": hoà, thuý, khoẻ) vs modern ("kiểu mới": hòa, thúy, khỏe) tone placement
telex_traditional_tone = true

# Translation provider: "google" (zero-config), "openai_compat" (Groq/OpenAI), or "gemini"
provider = "google"

# Required only when provider is "openai_compat" or "gemini"
api_key = ""

# Optional model override:
#   openai_compat default: "openai/gpt-oss-20b"
#   gemini default:        "gemini-2.0-flash"
model = ""

# Optional endpoint override:
#   openai_compat default: "https://api.groq.com/openai/v1/chat/completions"
#   gemini default:        "https://generativelanguage.googleapis.com/v1beta/models/<model>:generateContent"
endpoint = ""

# HTTP request timeout in milliseconds (capped at 4000ms for Google Translate)
timeout_ms = 4000
"#
}

pub fn config_path_next_to_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join("config.toml"))
}

pub fn load_or_create_config(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(path, default_config_toml())
            .map_err(|e| format!("Failed to create {}: {e}", path.display()))?;
        return Ok(Config::default());
    }

    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    Config::from_toml_str(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn default_config_values_match_spec() {
        let cfg = Config::default();
        assert_eq!(cfg.trigger_window_ms, 400);
        assert_eq!(cfg.provider, Provider::Google);
        assert_eq!(cfg.timeout_ms, 4000);
        assert!(cfg.telex_traditional_tone);
        assert!(cfg.ime_enabled);
        assert!(cfg.api_key.is_empty());
        assert_eq!(cfg.effective_timeout_ms(), 4000);
        assert_eq!(DEFAULT_GROQ_MODEL, "openai/gpt-oss-20b");
    }

    #[test]
    fn default_template_parses_to_default_config() {
        let parsed = Config::from_toml_str(default_config_toml()).expect("default template valid");
        assert_eq!(parsed, Config::default());
    }

    #[test]
    fn toml_roundtrip_all_providers() {
        for (provider, model, endpoint) in [
            (Provider::Google, "", ""),
            (
                Provider::OpenAiCompat,
                "llama-3.1-8b-instant",
                "https://api.groq.com/openai/v1/chat/completions",
            ),
            (
                Provider::Gemini,
                "gemini-2.0-flash",
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:generateContent",
            ),
        ] {
            let original = Config {
                trigger_window_ms: 350,
                ime_enabled: false,
                telex_traditional_tone: false,
                provider,
                api_key: "secret-\"key\"\\1".to_string(),
                model: model.to_string(),
                endpoint: endpoint.to_string(),
                timeout_ms: 3500,
            };
            let serialized = original.to_toml_string();
            let deserialized = Config::from_toml_str(&serialized).expect("deserialize toml");
            assert_eq!(original, deserialized);
        }
    }

    #[test]
    fn partial_toml_uses_defaults_and_sanitizes_zero() {
        let raw = r#"
provider = 'gemini' # inline comment
api_key = "abc"
trigger_window_ms = 0 # sanitized to 400
timeout_ms = 2_500
unknown_future_flag = true
"#;
        let cfg = Config::from_toml_str(raw).expect("partial config");
        assert_eq!(cfg.provider, Provider::Gemini);
        assert_eq!(cfg.api_key, "abc");
        assert_eq!(cfg.trigger_window_ms, 400);
        assert_eq!(cfg.timeout_ms, 2500);
        assert_eq!(cfg.effective_model(), DEFAULT_GEMINI_MODEL);
        assert!(cfg.effective_endpoint().contains(DEFAULT_GEMINI_MODEL));
    }

    #[test]
    fn rejects_invalid_toml_inputs() {
        assert!(Config::from_toml_str("provider = \"unknown\"").is_err());
        assert!(Config::from_toml_str("timeout_ms = \"4000\"").is_err());
        assert!(Config::from_toml_str("ime_enabled = 1").is_err());
        assert!(Config::from_toml_str("api_key = \"unterminated").is_err());
        assert!(Config::from_toml_str("bad_line_without_equals").is_err());
    }

    #[test]
    fn google_timeout_is_capped_at_4000ms() {
        let cfg = Config {
            provider: Provider::Google,
            timeout_ms: 9000,
            ..Config::default()
        };
        assert_eq!(cfg.effective_timeout_ms(), 4000);
    }

    #[test]
    fn load_or_create_creates_missing_file_and_reads_existing() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("tunakey_opt4_cfg_test_{unique}"));
        let path = dir.join("config.toml");

        let cfg = load_or_create_config(&path).expect("auto-create config");
        assert_eq!(cfg, Config::default());
        assert!(path.exists());

        fs::write(&path, "provider = \"openai_compat\"\napi_key = \"gsk_123\"\n")
            .expect("update config");
        let reloaded = load_or_create_config(&path).expect("reload config");
        assert_eq!(reloaded.provider, Provider::OpenAiCompat);
        assert_eq!(reloaded.api_key, "gsk_123");
        assert_eq!(reloaded.effective_endpoint(), DEFAULT_GROQ_ENDPOINT);

        let _ = fs::remove_dir_all(&dir);
    }
}
