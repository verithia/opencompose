//! A base clock edit changes just its value token. Reparse the proposed source
//! against the new clock before publishing it, since an anchor can become invalid.
use super::syntax::{Diagnostic, header, scan, span, split_tokens};
use super::{ProjectClockSpec, TimeSignature};

#[derive(Debug, Clone, Copy, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClockEdit {
    Tempo { tempo: f64 },
    Meter { numerator: u8, denominator: u8 },
}

impl ClockEdit {
    /// Change the same base value on a typed editor snapshot.
    pub fn apply(self, clock: &mut ProjectClockSpec) {
        match self {
            Self::Tempo { tempo } => clock.tempo = Some(tempo),
            Self::Meter {
                numerator,
                denominator,
            } => {
                clock.time_signature = Some(TimeSignature {
                    numerator,
                    denominator,
                });
            }
        }
    }

    /// Splice a proposal into the source of a parsed clip document. The caller
    /// validates the complete document, including the tempo and meter maps.
    pub fn splice(self, mut source: String) -> Result<String, Diagnostic> {
        let (name, value) = match self {
            Self::Tempo { tempo } => ("tempo", tempo.to_string()),
            Self::Meter {
                numerator,
                denominator,
            } => ("time_signature", format!("{numerator}/{denominator}")),
        };
        let tree = scan(&source, Default::default()).map_err(|err| err.locate(&source, &[]))?;
        let project = tree
            .blocks
            .iter()
            .find(|line| line.text.split_whitespace().next() == Some("@project"));
        let version = tree
            .blocks
            .first()
            .filter(|line| line.text.split_whitespace().next() == Some("@ocp"));
        let (range, replacement) = field_edit(&source, project, version, name, value)?;
        source.replace_range(range, &replacement);
        Ok(source)
    }
}

/// Header fields can appear inline or as direct children. Only replace the
/// value so other fields, comments, map entries and source spelling survive.
pub(super) fn field_edit(
    source: &str,
    project: Option<&super::syntax::Line<'_>>,
    version: Option<&super::syntax::Line<'_>>,
    name: &str,
    value: String,
) -> Result<(std::ops::Range<usize>, String), Diagnostic> {
    if let Some(project) = project {
        let (_, inline) = header(project.text)
            .map_err(|err| err.locate(source, std::slice::from_ref(project)))?;
        // The project header and its direct children share the same field
        // grammar. Map entries belong to grandchildren and stay untouched.
        let current = inline
            .into_iter()
            .chain(project.children.iter().map(|line| line.text))
            .flat_map(|line| split_tokens(line, ','))
            .filter_map(|item| item.split_once(':'))
            .find_map(|(key, token)| (key.trim() == name).then(|| token.trim()));
        if let Some(token) = current {
            let range = span(source, token);
            Ok((range.start()..range.end(), value))
        } else {
            let separator = if inline.is_some() { ", " } else { " | " };
            let at = project.span.end();
            Ok((at..at, format!("{separator}{name}: {value}")))
        }
    } else {
        // A version declaration, including its trailing comment, must stay first.
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else if source.contains('\r') {
            "\r"
        } else {
            "\n"
        };
        let mut at = 0;
        if let Some(version) = version {
            let end = version.span.end();
            at = source[end..].find(['\r', '\n']).map_or(source.len(), |i| {
                let next = end + i;
                next + if source[next..].starts_with("\r\n") {
                    2
                } else {
                    1
                }
            });
        }
        let prefix = if at > 0 && !source[..at].ends_with(['\r', '\n']) {
            newline
        } else {
            ""
        };
        Ok((
            at..at,
            format!("{prefix}@project | {name}: {value}{newline}"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authored::parse;

    #[test]
    fn export_settings_edit_preserves_inline_and_indented_headers() {
        use crate::ast::{ExportContainer, ExportSettings};
        use crate::authored::OwnedEditSession;
        let settings = ExportSettings {
            container: ExportContainer::Flac,
            sample_rate: Some(48_000),
            ..Default::default()
        };
        let initial = crate::serializer::export_value(&ExportSettings::default());
        for (prefix, suffix) in [
            (
                "@project \"Set\" | export: ",
                ", tempo: 98 // keep\r\n@track A\r\n",
            ),
            (
                "@project \"Set\"\n  export: ",
                " // keep\n  tempo: 98\n@track A\n",
            ),
        ] {
            let mut source = format!("{prefix}{initial}{suffix}");
            let reader = OwnedEditSession::open(&source, Default::default()).unwrap();
            let (range, text) = reader.export_settings_edit(&settings).unwrap();
            assert_eq!(&source[range.clone()], initial);
            source.replace_range(range, &text);
            assert_eq!(parse(&source).unwrap().export, Some(settings));
            assert!(source.starts_with(prefix) && source.ends_with(suffix));
        }
    }

    #[test]
    fn clock_tokens_preserve_comments_maps_and_other_fields() {
        let source = "// tempo: 22\r\n@project \"| tempo: 40\" | swing: 4%, tempo: 98.50  // tempo: 80\r\n    time_signature: 4/4 // meter\r\n        @7:1 6/8\r\n";
        parse(source).unwrap();
        let next = ClockEdit::Tempo { tempo: 101.25 }
            .splice(source.into())
            .unwrap();
        let next = ClockEdit::Meter {
            numerator: 3,
            denominator: 8,
        }
        .splice(next)
        .unwrap();
        assert_eq!(
            next,
            source.replace("98.50", "101.25").replace("4/4", "3/8")
        );
        let clock = parse(&next).unwrap().clock;
        assert_eq!(clock.tempo, Some(101.25));
        assert_eq!(clock.time_signature.unwrap().numerator, 3);
        assert_eq!(clock.time_sig_map.len(), 1);
    }

    #[test]
    fn implicit_fields_preserve_the_header_version_and_line_endings() {
        let edit = ClockEdit::Tempo { tempo: 110.0 };
        for (source, expected) in [
            (
                "@project \"set\" // title",
                "@project \"set\" | tempo: 110 // title",
            ),
            ("@project | swing: 7%", "@project | swing: 7%, tempo: 110"),
            (
                "@ocp \"0.2.0\" // v\r\n@track x\r\n",
                "@ocp \"0.2.0\" // v\r\n@project | tempo: 110\r\n@track x\r\n",
            ),
            ("@track x\n", "@project | tempo: 110\n@track x\n"),
        ] {
            let next = edit.splice(source.into()).unwrap();
            assert_eq!(next, expected);
            assert_eq!(parse(&next).unwrap().clock.tempo, Some(110.0));
        }
    }
}
