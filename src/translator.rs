use crate::config::{Config, Provider};
use crate::json::{self, JsonValue};
use std::fmt;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
    WINHTTP_DECOMPRESSION_FLAG_GZIP, WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME_HTTP,
    WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPTION_DECOMPRESSION, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

pub const TRANSLATION_SYSTEM_PROMPT: &str = "You are a bilingual Vietnamese-English writing assistant. Convert the user's input into natural, grammatically correct English: (1) if Vietnamese, translate to natural English; (2) if mixed Vietnamese and English, infer the intended meaning and rewrite in fluent English; (3) if English with spelling, typo, or grammar mistakes, fix them into natural English. Preserve the original tone and technical terms. Return ONLY the final English text without quotes, explanations, or extra text.";

const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslateError {
    MissingApiKey(String),
    Http(String),
    Parse(String),
    EmptyResult,
}

impl fmt::Display for TranslateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingApiKey(p) => write!(f, "Missing api_key for {p}"),
            Self::Http(msg) => write!(f, "HTTP error: {msg}"),
            Self::Parse(msg) => write!(f, "Parse error: {msg}"),
            Self::EmptyResult => write!(f, "Empty translation returned"),
        }
    }
}

pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 3 / 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

pub fn build_google_translate_url(text: &str) -> String {
    format!(
        "https://translate.googleapis.com/translate_a/single?client=gtx&sl=vi&tl=en&dt=t&q={}",
        percent_encode(text)
    )
}

pub fn build_openai_compat_payload(model: &str, text: &str) -> String {
    let mut out = String::with_capacity(256 + text.len());
    out.push_str(r#"{"model":"#);
    json::push_escaped_str(&mut out, model);
    out.push_str(r#","temperature":0.1,"messages":[{"role":"system","content":"#);
    json::push_escaped_str(&mut out, TRANSLATION_SYSTEM_PROMPT);
    out.push_str(r#"},{"role":"user","content":"#);
    json::push_escaped_str(&mut out, text);
    out.push_str(r#"}]}"#);
    out
}

pub fn build_gemini_payload(text: &str) -> String {
    let mut out = String::with_capacity(256 + text.len());
    out.push_str(r#"{"systemInstruction":{"parts":[{"text":"#);
    json::push_escaped_str(&mut out, TRANSLATION_SYSTEM_PROMPT);
    out.push_str(r#"}]},"contents":[{"role":"user","parts":[{"text":"#);
    json::push_escaped_str(&mut out, text);
    out.push_str(r#"}]}],"generationConfig":{"temperature":0.1}}"#);
    out
}

/// Parses Google Translate `translate_a/single` JSON and concatenates all `response[0][*][0]` segments.
pub fn parse_google_translate_response(body: &str) -> Result<String, TranslateError> {
    let root: JsonValue =
        json::parse(body).map_err(|e| TranslateError::Parse(format!("Invalid JSON: {e}")))?;

    let segments = root
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_array())
        .ok_or_else(|| TranslateError::Parse("Missing response[0] array".to_string()))?;

    let mut out = String::new();
    for seg in segments {
        if let Some(piece) = seg.as_array().and_then(|s| s.first()).and_then(|v| v.as_str()) {
            out.push_str(piece);
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        return Err(TranslateError::EmptyResult);
    }
    Ok(trimmed.to_string())
}

/// Parses OpenAI-compatible (including Groq) chat completions JSON (`choices[0].message.content`).
pub fn parse_openai_compat_response(body: &str) -> Result<String, TranslateError> {
    let root: JsonValue =
        json::parse(body).map_err(|e| TranslateError::Parse(format!("Invalid JSON: {e}")))?;

    if let Some(err_msg) = root
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
    {
        return Err(TranslateError::Parse(err_msg.to_string()));
    }

    let content = root
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("message"))
        .and_then(|msg| msg.get("content"))
        .and_then(|c| c.as_str())
        .ok_or_else(|| TranslateError::Parse("Missing choices[0].message.content".to_string()))?;

    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(TranslateError::EmptyResult);
    }
    Ok(trimmed.to_string())
}

/// Parses Gemini `generateContent` JSON (`candidates[0].content.parts[*].text`).
pub fn parse_gemini_response(body: &str) -> Result<String, TranslateError> {
    let root: JsonValue =
        json::parse(body).map_err(|e| TranslateError::Parse(format!("Invalid JSON: {e}")))?;

    if let Some(err_msg) = root
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
    {
        return Err(TranslateError::Parse(err_msg.to_string()));
    }

    let parts = root
        .get("candidates")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("content"))
        .and_then(|content| content.get("parts"))
        .and_then(|p| p.as_array())
        .ok_or_else(|| {
            TranslateError::Parse("Missing candidates[0].content.parts".to_string())
        })?;

    let mut out = String::new();
    for part in parts {
        if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
            out.push_str(t);
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        return Err(TranslateError::EmptyResult);
    }
    Ok(trimmed.to_string())
}

struct WinHttpHandle(*mut core::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn encode_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn winhttp_err(op: &str) -> TranslateError {
    let code = unsafe { GetLastError() };
    TranslateError::Http(format!("{op} failed (error {code})"))
}

struct CrackedUrl {
    is_https: bool,
    host_w: Vec<u16>,
    port: u16,
    object_w: Vec<u16>,
}

fn crack_url(url: &str) -> Result<CrackedUrl, TranslateError> {
    let url_w = encode_wide_null(url);
    let buf_len = url_w.len() + 1;
    let mut host_buf = vec![0u16; buf_len];
    let mut path_buf = vec![0u16; buf_len];
    let mut extra_buf = vec![0u16; buf_len];

    let mut uc: URL_COMPONENTS = unsafe { zeroed() };
    uc.dwStructSize = size_of::<URL_COMPONENTS>() as u32;
    uc.lpszHostName = host_buf.as_mut_ptr();
    uc.dwHostNameLength = host_buf.len() as u32;
    uc.lpszUrlPath = path_buf.as_mut_ptr();
    uc.dwUrlPathLength = path_buf.len() as u32;
    uc.lpszExtraInfo = extra_buf.as_mut_ptr();
    uc.dwExtraInfoLength = extra_buf.len() as u32;

    let ok = unsafe { WinHttpCrackUrl(url_w.as_ptr(), (url_w.len() - 1) as u32, 0, &mut uc) };
    if ok == 0 {
        return Err(winhttp_err("WinHttpCrackUrl"));
    }

    let is_https = match uc.nScheme {
        WINHTTP_INTERNET_SCHEME_HTTPS => true,
        WINHTTP_INTERNET_SCHEME_HTTP => false,
        _ => return Err(TranslateError::Http("Unsupported URL scheme".to_string())),
    };

    let host_len = uc.dwHostNameLength as usize;
    if host_len == 0 {
        return Err(TranslateError::Http("Empty host in URL".to_string()));
    }
    let mut host_w = host_buf[..host_len].to_vec();
    host_w.push(0);

    let path_len = uc.dwUrlPathLength as usize;
    let extra_len = uc.dwExtraInfoLength as usize;
    let mut object_w = Vec::with_capacity(path_len + extra_len + 2);
    if path_len == 0 {
        object_w.push(b'/' as u16);
    } else {
        object_w.extend_from_slice(&path_buf[..path_len]);
    }
    if extra_len > 0 {
        object_w.extend_from_slice(&extra_buf[..extra_len]);
    }
    object_w.push(0);

    Ok(CrackedUrl {
        is_https,
        host_w,
        port: uc.nPort,
        object_w,
    })
}

fn winhttp_request(
    method: &str,
    url: &str,
    headers: Option<&str>,
    body: Option<&[u8]>,
    timeout_ms: u64,
) -> Result<String, TranslateError> {
    let cracked = crack_url(url)?;
    let agent_w = encode_wide_null("TunaKey/0.1");

    let mut session_ptr = unsafe {
        WinHttpOpen(
            agent_w.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    };
    if session_ptr.is_null() {
        session_ptr = unsafe {
            WinHttpOpen(
                agent_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                null(),
                null(),
                0,
            )
        };
    }
    if session_ptr.is_null() {
        return Err(winhttp_err("WinHttpOpen"));
    }
    let session = WinHttpHandle(session_ptr);

    let t = timeout_ms.min(i32::MAX as u64) as i32;
    if unsafe { WinHttpSetTimeouts(session.0, t, t, t, t) } == 0 {
        return Err(winhttp_err("WinHttpSetTimeouts"));
    }

    let connect_ptr =
        unsafe { WinHttpConnect(session.0, cracked.host_w.as_ptr(), cracked.port, 0) };
    if connect_ptr.is_null() {
        return Err(winhttp_err("WinHttpConnect"));
    }
    let connect = WinHttpHandle(connect_ptr);

    let method_w = encode_wide_null(method);
    let flags = if cracked.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        0
    };
    let request_ptr = unsafe {
        WinHttpOpenRequest(
            connect.0,
            method_w.as_ptr(),
            cracked.object_w.as_ptr(),
            null(),
            null(),
            null(),
            flags,
        )
    };
    if request_ptr.is_null() {
        return Err(winhttp_err("WinHttpOpenRequest"));
    }
    let request = WinHttpHandle(request_ptr);

    let decomp_flags: u32 = WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
    let _ = unsafe {
        WinHttpSetOption(
            request.0,
            WINHTTP_OPTION_DECOMPRESSION,
            &decomp_flags as *const u32 as *const core::ffi::c_void,
            size_of::<u32>() as u32,
        )
    };

    if let Some(hdrs) = headers {
        if !hdrs.is_empty() {
            let hdrs_w = encode_wide_null(hdrs);
            let ok = unsafe {
                WinHttpAddRequestHeaders(
                    request.0,
                    hdrs_w.as_ptr(),
                    (hdrs_w.len() - 1) as u32,
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                )
            };
            if ok == 0 {
                return Err(winhttp_err("WinHttpAddRequestHeaders"));
            }
        }
    }

    let body_bytes = body.unwrap_or(&[]);
    let body_ptr = if body_bytes.is_empty() {
        null()
    } else {
        body_bytes.as_ptr() as *const core::ffi::c_void
    };
    let body_len = u32::try_from(body_bytes.len())
        .map_err(|_| TranslateError::Http("Request body too large".to_string()))?;

    let send_ok = unsafe {
        WinHttpSendRequest(
            request.0,
            null(),
            0,
            body_ptr,
            body_len,
            body_len,
            0,
        )
    };
    if send_ok == 0 {
        return Err(winhttp_err("WinHttpSendRequest"));
    }

    if unsafe { WinHttpReceiveResponse(request.0, null_mut()) } == 0 {
        return Err(winhttp_err("WinHttpReceiveResponse"));
    }

    let mut status_code: u32 = 0;
    let mut status_len: u32 = size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            &mut status_code as *mut u32 as *mut core::ffi::c_void,
            &mut status_len,
            null_mut(),
        )
    } == 0
    {
        return Err(winhttp_err("WinHttpQueryHeaders"));
    }

    let mut resp_bytes = Vec::new();
    loop {
        let mut avail: u32 = 0;
        if unsafe { WinHttpQueryDataAvailable(request.0, &mut avail) } == 0 {
            return Err(winhttp_err("WinHttpQueryDataAvailable"));
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(MAX_RESPONSE_BYTES.saturating_sub(resp_bytes.len()));
        if to_read == 0 {
            return Err(TranslateError::Http("Response exceeded 2 MiB limit".to_string()));
        }
        let start = resp_bytes.len();
        resp_bytes.resize(start + to_read, 0);
        let mut read: u32 = 0;
        if unsafe {
            WinHttpReadData(
                request.0,
                resp_bytes[start..].as_mut_ptr() as *mut core::ffi::c_void,
                to_read as u32,
                &mut read,
            )
        } == 0
        {
            return Err(winhttp_err("WinHttpReadData"));
        }
        resp_bytes.truncate(start + read as usize);
        if read == 0 {
            break;
        }
    }

    let resp_str = String::from_utf8(resp_bytes)
        .map_err(|e| TranslateError::Parse(format!("Invalid UTF-8 response: {e}")))?;

    if !(200..300).contains(&status_code) {
        if let Ok(val) = json::parse(&resp_str) {
            if let Some(msg) = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
            {
                return Err(TranslateError::Http(format!("HTTP {status_code}: {msg}")));
            }
        }
        return Err(TranslateError::Http(format!("HTTP {status_code}")));
    }

    Ok(resp_str)
}

pub fn translate(config: &Config, text: &str) -> Result<String, TranslateError> {
    let timeout_ms = config.effective_timeout_ms();

    match config.provider {
        Provider::Google => {
            let url = build_google_translate_url(text);
            let body = winhttp_request("GET", &url, None, None, timeout_ms)?;
            parse_google_translate_response(&body)
        }
        Provider::OpenAiCompat => {
            let api_key = config.api_key.trim();
            if api_key.is_empty() {
                return Err(TranslateError::MissingApiKey("openai_compat".to_string()));
            }
            let endpoint = config.effective_endpoint();
            let payload = build_openai_compat_payload(config.effective_model(), text);
            let headers = format!("Authorization: Bearer {api_key}\r\nContent-Type: application/json");
            let body = winhttp_request(
                "POST",
                &endpoint,
                Some(&headers),
                Some(payload.as_bytes()),
                timeout_ms,
            )?;
            parse_openai_compat_response(&body)
        }
        Provider::Gemini => {
            let api_key = config.api_key.trim();
            if api_key.is_empty() {
                return Err(TranslateError::MissingApiKey("gemini".to_string()));
            }
            let endpoint = config.effective_endpoint();
            let payload = build_gemini_payload(text);
            let headers = format!("x-goog-api-key: {api_key}\r\nContent-Type: application/json");
            let body = winhttp_request(
                "POST",
                &endpoint,
                Some(&headers),
                Some(payload.as_bytes()),
                timeout_ms,
            )?;
            parse_gemini_response(&body)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_encoded_google_url() {
        let url = build_google_translate_url("Xin chào, bạn khỏe không?");
        assert!(url.starts_with(
            "https://translate.googleapis.com/translate_a/single?client=gtx&sl=vi&tl=en&dt=t&q="
        ));
        assert!(url.contains("Xin%20ch%C3%A0o%2C%20b%E1%BA%A1n%20kh%E1%BB%8Fe%20kh%C3%B4ng%3F"));
    }

    #[test]
    fn percent_encode_preserves_unreserved_only() {
        assert_eq!(percent_encode("abc-123_4.5~"), "abc-123_4.5~");
        assert_eq!(percent_encode("a b+c&d=e"), "a%20b%2Bc%26d%3De");
    }

    #[test]
    fn builds_valid_json_payloads_with_special_chars() {
        let openai = build_openai_compat_payload("openai/gpt-oss-20b", "Anh ấy nói: \"Xin chào\"\nHết.");
        let parsed = json::parse(&openai).expect("valid openai payload json");
        assert_eq!(
            parsed.get("model").and_then(|v| v.as_str()),
            Some("openai/gpt-oss-20b")
        );
        let msgs = parsed.get("messages").and_then(|v| v.as_array()).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            msgs[1].get("content").and_then(|v| v.as_str()),
            Some("Anh ấy nói: \"Xin chào\"\nHết.")
        );

        let gemini = build_gemini_payload("Chào\\nhé");
        let gparsed = json::parse(&gemini).expect("valid gemini payload json");
        let text = gparsed
            .get("contents")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("parts"))
            .and_then(|p| p.as_array())
            .and_then(|a| a.first())
            .and_then(|p| p.get("text"))
            .and_then(|t| t.as_str());
        assert_eq!(text, Some("Chào\\nhé"));
    }

    #[test]
    fn cracks_http_and_https_urls() {
        let c = crack_url("https://translate.googleapis.com/translate_a/single?client=gtx&q=hi")
            .expect("crack https");
        assert!(c.is_https);
        assert_eq!(c.port, 443);
        let host = String::from_utf16_lossy(&c.host_w[..c.host_w.len() - 1]);
        let obj = String::from_utf16_lossy(&c.object_w[..c.object_w.len() - 1]);
        assert_eq!(host, "translate.googleapis.com");
        assert_eq!(obj, "/translate_a/single?client=gtx&q=hi");

        let c2 = crack_url("http://127.0.0.1:8080").expect("crack http no path");
        assert!(!c2.is_https);
        assert_eq!(c2.port, 8080);
        let obj2 = String::from_utf16_lossy(&c2.object_w[..c2.object_w.len() - 1]);
        assert_eq!(obj2, "/");
    }

    #[test]
    fn parses_multi_segment_google_translate_json() {
        let raw = r#"[
            [
                ["Hello there. ", "Xin chào. ", null, null, 1],
                ["How are you today?", "Hôm nay bạn thế nào?", null, null, 1],
                [null, null, "Xin chao. Hom nay ban the nao?"]
            ],
            null,
            "vi"
        ]"#;
        let parsed = parse_google_translate_response(raw).expect("parse multi-segment");
        assert_eq!(parsed, "Hello there. How are you today?");
    }

    #[test]
    fn rejects_empty_or_malformed_google_json() {
        assert!(matches!(
            parse_google_translate_response("not json"),
            Err(TranslateError::Parse(_))
        ));
        assert!(matches!(
            parse_google_translate_response(r#"[[["   ", "   "]]]"#),
            Err(TranslateError::EmptyResult)
        ));
        assert!(matches!(
            parse_google_translate_response(r#"{}"#),
            Err(TranslateError::Parse(_))
        ));
    }

    #[test]
    fn parses_openai_compat_json_and_errors() {
        let ok = r#"{
            "choices": [
                {
                    "index": 0,
                    "message": { "role": "assistant", "content": "  Good morning! \n" }
                }
            ]
        }"#;
        assert_eq!(
            parse_openai_compat_response(ok).expect("parse openai"),
            "Good morning!"
        );

        let api_err = r#"{"error":{"message":"Invalid API Key"}}"#;
        assert_eq!(
            parse_openai_compat_response(api_err),
            Err(TranslateError::Parse("Invalid API Key".to_string()))
        );

        let empty_content = r#"{"choices":[{"message":{"content":"   "}}]}"#;
        assert_eq!(
            parse_openai_compat_response(empty_content),
            Err(TranslateError::EmptyResult)
        );
    }

    #[test]
    fn parses_gemini_json_multi_part_and_errors() {
        let ok = r#"{
            "candidates": [
                {
                    "content": {
                        "parts": [
                            {"text": "I am writing "},
                            {"text": "Rust code."}
                        ]
                    }
                }
            ]
        }"#;
        assert_eq!(
            parse_gemini_response(ok).expect("parse gemini"),
            "I am writing Rust code."
        );

        let api_err = r#"{"error":{"code":403,"message":"API key expired"}}"#;
        assert_eq!(
            parse_gemini_response(api_err),
            Err(TranslateError::Parse("API key expired".to_string()))
        );

        let missing = r#"{"candidates":[{"finishReason":"SAFETY"}]}"#;
        assert!(matches!(
            parse_gemini_response(missing),
            Err(TranslateError::Parse(_))
        ));
    }

    #[test]
    fn missing_api_key_fails_before_network() {
        let cfg = Config {
            provider: Provider::Gemini,
            api_key: "   ".to_string(),
            ..Config::default()
        };
        assert_eq!(
            translate(&cfg, "xin chào"),
            Err(TranslateError::MissingApiKey("gemini".to_string()))
        );

        let groq_cfg = Config {
            provider: Provider::OpenAiCompat,
            api_key: String::new(),
            ..Config::default()
        };
        assert_eq!(
            translate(&groq_cfg, "xin chào"),
            Err(TranslateError::MissingApiKey("openai_compat".to_string()))
        );
    }
}
