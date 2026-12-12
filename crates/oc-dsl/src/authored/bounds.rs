//! Per-document limits on the work described by lines of authored text.

pub const MAX_LINE_BYTES: usize = 65_536;
pub const MAX_GROUPS: usize = 65_536;
/// Route destinations, group memberships and control targets share a budget.
pub const MAX_EDGES: usize = 65_536;

use super::DiagnosticKind;
use super::syntax::{Issue, Read};

#[derive(Default)]
pub(super) struct Edges(usize);

impl Edges {
    pub fn new(nodes: usize) -> Self {
        Self(nodes.min(MAX_EDGES))
    }

    pub fn remaining(&self) -> usize {
        self.0
    }

    pub fn charge<'a>(&mut self, token: &'a str) -> Read<'a, ()> {
        self.0 = self
            .0
            .checked_sub(1)
            .ok_or(Issue(token, DiagnosticKind::Limit))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{authored::*, source_map::SourceLimits};
    use std::fmt::Write;

    fn limited(text: &str, at: &str) {
        let Err(err) = parse(text) else {
            panic!("expected a source limit")
        };
        assert_eq!(err.kind, DiagnosticKind::Limit);
        assert_eq!(err.span.text(text), Some(at));
    }

    #[test]
    fn groups_are_charged_before_collecting_block_references() {
        let mut text = String::new();
        for n in 0..MAX_GROUPS {
            writeln!(text, "@group g{n} | members: []").unwrap();
        }
        assert_eq!(parse(&text).unwrap().placement_groups.len(), MAX_GROUPS);
        text.push_str("@group extra | members: []");
        limited(&text, "@group");
    }

    #[test]
    fn route_lists_share_one_budget_across_mixer_owners() {
        let mut text = String::new();
        for i in 0..MAX_EDGES / 4096 {
            writeln!(
                text,
                "@bus b{i} | routes: [{}]",
                "master,".repeat(4096).trim_end_matches(',')
            )
            .unwrap();
        }
        assert!(parse(&text).is_ok());
        for last in [
            "@bus b | routes: [master]",
            "@clip c | sample: \"s\", routes: [master]",
            "@clip c\n  - lead | preset: p, routes: [master]\n    C4",
            "@clip c\n  - lead | preset: p\n    C4\n  - lead.out2 | routes: [master]",
        ] {
            limited(&format!("{text}{last}"), "master");
        }
    }

    #[test]
    fn a_membership_and_a_control_target_also_spend_edges() {
        let mut text = String::from("@track r\n  clip: c [0 - 1], name: take\n");
        for n in 0..MAX_EDGES {
            writeln!(text, "@group g{n} | members: [take]").unwrap();
        }
        assert!(parse(&text).is_ok());
        text.insert_str(0, "@clip s | sample: \"s\", routes: [master]\n");
        limited(&text, "take");
        let text = "@control_link c | from: env\n  -> target: master.vol, formula: linear\n@track t\n  clip: c [0 - 1], name: a\n@group g | members: [a]\n@bus b | routes: [master,master,master,master,master]";
        let err = parse_with_limits(
            text,
            SourceLimits {
                max_parse_nodes: 6,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, DiagnosticKind::Limit);
        assert_eq!(err.span.text(text), Some("master"));
    }

    #[test]
    fn a_long_tie_stops_collecting_at_the_first_excess_hint() {
        let tie = format!("{}1/130q~1/131q", "1/129q~".repeat(MAX_DIAGNOSTICS));
        let text = format!("@clip c\n  - lead | preset: p\n    C4 {tie}");
        limited(&text, "1/130q");
        let mut hints = vec![];
        let err = crate::position::parse_event_duration_bounded(&tie, &mut hints, MAX_DIAGNOSTICS)
            .unwrap_err();
        assert_eq!(err.offset, tie.find("1/130q").unwrap());
        assert_eq!(hints.len(), MAX_DIAGNOSTICS + 1);
    }

    #[test]
    fn precision_hints_have_a_document_budget() {
        let mut text = String::from("@clip c\n  - lead | preset: p\n");
        text.push_str(&"    C4 1/129q\n".repeat(MAX_DIAGNOSTICS));
        assert_eq!(
            parse_document(&text).unwrap().warnings.len(),
            MAX_DIAGNOSTICS
        );
        text.push_str("    @1.23456 C4");
        limited(&text, "1.23456");
    }

    #[test]
    fn lines_and_nodes_precede_map_allocation() {
        let line = format!("//{}", "x".repeat(MAX_LINE_BYTES - 2));
        assert!(parse(&line).is_ok());
        let huge = format!("{line}x");
        limited(&huge, "x");
        let limits = SourceLimits {
            max_parse_nodes: 1,
            ..Default::default()
        };
        let text = "@project // inline";
        let err = parse_with_limits(text, limits).unwrap_err();
        assert_eq!(err.kind, DiagnosticKind::Limit);
        assert_eq!(err.span.text(text), Some("// inline"));
    }

    #[test]
    fn file_limits_are_located_at_the_first_excess_character() {
        let text = "//🎵";
        let mut limits = SourceLimits::default();
        limits.document.max_encoded_bytes = 4;
        let err = parse_with_limits(text, limits).unwrap_err();
        assert_eq!(err.kind, DiagnosticKind::Limit);
        assert_eq!(err.span.text(text), Some("🎵"));
        for cap in 2..text.len() {
            limits.document.max_encoded_bytes = cap;
            assert_eq!(parse_bytes(text.as_bytes(), limits).unwrap_err(), err);
            assert_eq!(parse_bytes("//🎵🎼".as_bytes(), limits).unwrap_err(), err);
        }
        limits.document.max_encoded_bytes = text.len();
        assert!(parse_with_limits(text, limits).is_ok());
        limits.document.max_decoded_bytes = 2;
        assert_eq!(parse_with_limits(text, limits).unwrap_err(), err);
        assert_eq!(parse_bytes(text.as_bytes(), limits).unwrap_err(), err);
    }

    #[test]
    fn sparse_index_limits_identify_the_scalar_or_whole_line_break() {
        let mut limits = SourceLimits {
            max_index_entries: 1,
            ..Default::default()
        };
        for suffix in ["🎵", "\r", "\n", "\r\n"] {
            let text = format!("//{}{suffix}", "x".repeat(61));
            let err = parse_with_limits(&text, limits).unwrap_err();
            assert_eq!(err.kind, DiagnosticKind::Limit);
            assert_eq!(err.span.text(&text), Some(suffix));
            assert_eq!(parse_bytes(text.as_bytes(), limits).unwrap_err(), err);
        }
        limits.max_index_entries = 2;
        let text = format!("//{}\r\n@track t", "x".repeat(61));
        assert_eq!(
            parse_with_limits(&text, limits)
                .unwrap()
                .project
                .tracks
                .len(),
            1
        );
    }

    #[test]
    fn depth_protects_delimiters_and_indentation() {
        let text = format!("@clip x | routes: {}", "[".repeat(8192));
        limited(&text, "[");
        let mut deep = String::new();
        for i in 0..512 {
            writeln!(deep, "{}@track t{i}", " ".repeat(i)).unwrap();
        }
        limited(&deep, "@track t64");
    }

    #[test]
    fn expression_limit_applies_in_each_time_domain() {
        for (unit, prefix) in [
            ("q", "@marker m @"),
            ("q", "@clip c | length: "),
            ("s", "@clip c | sample: \"a\"\n  gain_envelope:\n    @"),
        ] {
            let mut token = [unit; crate::units::MAX_POSITION_TERMS].join("+");
            let suffix = if unit == "s" { " -1dB" } else { "" };
            assert!(parse(&format!("{prefix}{token}{suffix}")).is_ok());
            token.push('+');
            token.push_str(unit);
            let text = format!("{prefix}{token}{suffix}");
            let err = parse(&text).unwrap_err();
            assert!(matches!(err.kind, DiagnosticKind::Position(_)));
            assert_eq!(err.span.text(&text), Some(token.as_str()));
        }
    }

    #[test]
    fn arbitrary_bytes_and_truncated_unicode_point_to_the_valid_prefix() {
        let mut state = 0x12876abcu32;
        for n in 0..512 {
            let mut bytes = b"// header\r\n".to_vec();
            for _ in 0..n {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                bytes.push(state as u8);
            }
            bytes.push(0xff);
            let at = std::str::from_utf8(&bytes).unwrap_err().valid_up_to();
            let err = parse_bytes(&bytes, SourceLimits::default()).unwrap_err();
            assert_eq!(err.kind, DiagnosticKind::InvalidUtf8);
            assert_eq!((err.span.start(), err.span.end()), (at, at));
        }
        let text = "@project \"🎵\"";
        let mut limits = SourceLimits::default();
        assert!(parse_bytes(text.as_bytes(), limits).is_ok());
        for end in 10..text.len() {
            let err = parse_bytes(&text.as_bytes()[..end], limits).unwrap_err();
            if end == 10 || end == text.len() - 1 {
                assert_eq!(err.kind, DiagnosticKind::Delimiter);
                assert_eq!(err.span.text(text), Some(&text[..end]));
            } else {
                assert_eq!(err.kind, DiagnosticKind::InvalidUtf8);
                assert_eq!(err.span.start(), 10);
            }
        }
        limits.document.max_encoded_bytes = 0;
        assert_eq!(
            parse_bytes(&[0xff], limits).unwrap_err().kind,
            DiagnosticKind::Limit
        );
    }
}

#[test]
fn malformed_unicode_tokens_keep_byte_boundaries() {
    use crate::authored::{DiagnosticKind, parse};
    let alphabet = [
        '0', '3', '4', 'q', '+', '/', '*', '🎵', 'é', 'λ', '.', '字', '-', 'e',
    ];
    let mut state = 0x09af13_u32;
    for _ in 0..1024 {
        let mut text = String::from("@marker \"🎵\" @");
        let start = text.len();
        for _ in 0..9 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            text.push(alphabet[state as usize % alphabet.len()]);
        }
        text.push('🎵');
        let err = parse(&text).unwrap_err();
        assert!(matches!(err.kind, DiagnosticKind::Position(_)));
        assert_eq!(err.span.text(&text), Some(&text[start..]));
    }
}
