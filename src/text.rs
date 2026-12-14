#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedLine {
    pub leading_ws: String,
    pub text: String,
}

/// Preserves exact leading whitespace while trimming trailing whitespace
/// (which includes the two trigger spaces that passed through before the 3rd Space).
/// Returns `None` if nothing remains after trimming.
pub fn prepare_line_for_translation(raw: &str) -> Option<PreparedLine> {
    let leading_bytes = raw
        .char_indices()
        .find(|&(_, ch)| !ch.is_whitespace())
        .map(|(idx, _)| idx)
        .unwrap_or(raw.len());

    let leading_ws = &raw[..leading_bytes];
    let core = raw[leading_bytes..].trim_end();
    if core.is_empty() {
        return None;
    }

    Some(PreparedLine {
        leading_ws: leading_ws.to_string(),
        text: core.to_string(),
    })
}

/// Reassembles the translated line with the original leading indentation.
/// Returns `None` if the translated payload is empty after trimming.
pub fn format_translated_line(leading_ws: &str, translated: &str) -> Option<String> {
    let trimmed = translated.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(format!("{leading_ws}{trimmed}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_leading_spaces_and_tabs_and_strips_trigger_spaces() {
        let prepared =
            prepare_line_for_translation("  \t  xin chào thế giới  ").expect("non-empty");
        assert_eq!(prepared.leading_ws, "  \t  ");
        assert_eq!(prepared.text, "xin chào thế giới");

        let out = format_translated_line(&prepared.leading_ws, "hello world\n").expect("output");
        assert_eq!(out, "  \t  hello world");
    }

    #[test]
    fn handles_no_leading_whitespace() {
        let prepared = prepare_line_for_translation("tôi đang viết mã  ").expect("non-empty");
        assert_eq!(prepared.leading_ws, "");
        assert_eq!(prepared.text, "tôi đang viết mã");
    }

    #[test]
    fn detects_empty_or_whitespace_only_lines() {
        assert_eq!(prepare_line_for_translation(""), None);
        assert_eq!(prepare_line_for_translation("  "), None);
        assert_eq!(prepare_line_for_translation("   \t  \r\n "), None);
    }

    #[test]
    fn rejects_empty_translation() {
        assert_eq!(format_translated_line("  ", "   \n\t "), None);
    }
}
