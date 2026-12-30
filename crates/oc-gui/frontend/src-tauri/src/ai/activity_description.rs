//! A caller-supplied title may appear in live activity and stored conversations.

pub(crate) const MAX_CHARS: usize = 160;
pub(crate) const INVALID_MESSAGE: &str = "Supply a single line of plain text up to 160 characters, without paths, source, or credentials.";

pub(crate) fn validate(raw: &str) -> Option<&str> {
    if raw.chars().take(MAX_CHARS + 1).count() > MAX_CHARS
        || raw.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    let title = raw.trim();
    if title.is_empty() || title.contains(['{', '}', '`']) {
        return None;
    }

    let mut previous = "";
    for token in title.split(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                '"' | '\''
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '<'
                    | '>'
                    | ','
                    | ';'
                    | '，'
                    | '；'
                    | '“'
                    | '”'
                    | '（'
                    | '）'
            )
    }) {
        if token.is_empty() {
            continue;
        }
        let word = token.trim_end_matches(['.', ':', '=', '!', '?']);
        if token.split('=').any(absolute_path_like)
            || token.contains("://")
            || token.contains('\\')
            || ["./", "../", "~/"]
                .iter()
                .any(|prefix| word.starts_with(*prefix))
            || word.rsplit_once('.').is_some_and(|(_, extension)| {
                [
                    "ocp", "wav", "flac", "mp3", "aif", "aiff", "mid", "midi", "sf2", "sfz",
                ]
                .iter()
                .any(|name| extension.eq_ignore_ascii_case(name))
            })
            || word
                .strip_prefix('@')
                .is_some_and(|rest| rest.starts_with(char::is_alphabetic))
            || (word.len() == 64 && word.bytes().all(|byte| byte.is_ascii_hexdigit()))
            || previous.eq_ignore_ascii_case("bearer")
            || token.split_once([':', '=']).is_some_and(|(key, _)| {
                [
                    "authorization",
                    "password",
                    "secret",
                    "token",
                    "api_key",
                    "api-key",
                ]
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name))
            })
        {
            return None;
        }
        previous = word;
    }
    Some(title)
}

pub(crate) fn absolute_path_like(value: &str) -> bool {
    let value = value.trim_start();
    value.starts_with(['/', '\\'])
        || value
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
        || matches!(value.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_descriptions_allow_unicode_and_music_punctuation() {
        for description in [
            "Trim 2.5 dB at 1 kHz",
            "Fix 4/4 pickup",
            "Adjust L/R levels",
            "调整第 1–2 小节",
        ] {
            let padded = format!("  {description}  ");
            assert_eq!(validate(&padded), Some(description));
        }
        let at_limit = "节".repeat(MAX_CHARS);
        assert_eq!(validate(&at_limit), Some(at_limit.as_str()));
        assert_eq!(validate(&(at_limit + "度")), None);
    }

    #[test]
    fn external_descriptions_refuse_sensitive_shapes_and_non_display_text() {
        for description in [
            "",
            "  ",
            "First\nsecond",
            "Hidden\u{202e}end",
            "First\u{2028}second",
            "Open (/Users/example/project.ocp)",
            "Open C:\\example\\project.ocp",
            "Open media/voice.wav",
            "Open file://example/project.ocp",
            "Replace @clip voice",
            "Replace `pitch=hidden`",
            "authorization: Bearer example-token",
        ] {
            assert_eq!(validate(description), None, "{description:?}");
        }
        assert_eq!(validate(&format!("Inspect {}", "a1".repeat(32))), None);
    }
}
