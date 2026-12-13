//! Render warnings and progress can include generated identifiers and file paths.
//! Escape at the terminal boundary so the engine keeps the original identities.

pub(super) fn print_warnings() {
    for warning in oc_engine::render_warnings::take() {
        print_warning(&warning);
    }
}

pub(super) fn print_warning(warning: &str) {
    eprintln!("warning: {}", single_line(warning));
}

pub(super) fn path(path: &std::path::Path) -> String {
    single_line(&path.to_string_lossy())
}

pub(super) fn single_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            line.extend(ch.escape_debug());
        } else {
            line.push(ch);
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_are_visible_and_cannot_start_a_new_line_or_terminal_sequence() {
        assert_eq!(
            single_line("A\r\n\t\x1b[31mB\u{9b}0m\u{85}\u{2028}\u{2029}"),
            r"A\r\n\t\u{1b}[31mB\u{9b}0m\u{85}\u{2028}\u{2029}"
        );
        for ch in ('\0'..='\x1f').chain('\x7f'..='\u{9f}') {
            let escaped = single_line(&ch.to_string());
            assert!(!escaped.is_empty() && !escaped.contains(char::is_control));
        }
    }

    #[test]
    fn generated_identifiers_stay_distinct_and_printable_text_is_verbatim() {
        let text = "'stage.0' → \"🎹 e\u{301}\" +31 -42 (6 occurrences)";
        assert_eq!(single_line(text), text);
        assert_eq!(single_line("\x1fstage.0"), r"\u{1f}stage.0");
    }
}
