//! Resolve release semantics independently of the clip and score grammars.
//! Preserve the author's spelling in the AST. Only persistence inserts a header.
use crate::DSL_VERSION;
use std::borrow::Cow;

/// Versions with identical musical semantics use the same rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub enum ProjectRules {
    Initial,
}

#[derive(Clone, Copy, Debug)]
struct Target {
    number: &'static str,
    rules: ProjectRules,
}

const CURRENT: Target = Target {
    number: DSL_VERSION,
    rules: ProjectRules::Initial,
};

/// Official releases in publication order. The first entry is the permanent
/// baseline for handwritten files. Development builds never add entries.
const RELEASES: &[Target] = &[];

#[derive(Clone, Copy, Debug)]
pub struct ResolvedVersion {
    target: Target,
    assumed: bool,
}

impl ResolvedVersion {
    pub fn number(self) -> &'static str {
        self.target.number
    }

    pub fn rules(self) -> ProjectRules {
        self.target.rules
    }

    pub fn assumed(self) -> bool {
        self.assumed
    }

    pub fn written(self) -> Option<&'static str> {
        (!self.assumed()).then_some(self.number())
    }

    /// Surface this at document open, never from a render or edit loop.
    pub fn notice(self) -> Option<String> {
        self.assumed.then(|| {
            format!(
                "No @ocp header. Using project version {}. Saving will make it explicit.",
                self.number()
            )
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, serde::Serialize)]
pub enum VersionError {
    #[error("Unsupported @ocp declaration {0:?}. Supported versions: {versions}", versions = supported_versions())]
    Unsupported(String),
    #[error("Expected one quoted @ocp version before other declarations. Supported versions: {versions}", versions = supported_versions())]
    Declaration,
    #[error("Changing or removing @ocp requires an explicit project upgrade")]
    Edit,
    #[error("The @ocp declaration does not match the project being saved")]
    Mismatch,
    #[error("Adding @ocp would exceed the project source limit")]
    SourceLimit,
}

fn supported_versions() -> String {
    std::iter::once(CURRENT.number)
        .chain(
            RELEASES
                .iter()
                .map(|r| r.number)
                .filter(|v| *v != CURRENT.number),
        )
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn resolve(written: Option<&str>) -> Result<ResolvedVersion, VersionError> {
    let target = match written {
        None => RELEASES.first().copied().unwrap_or(CURRENT),
        Some(version) if version == CURRENT.number => CURRENT,
        Some(version) => RELEASES
            .iter()
            .find(|r| r.number == version)
            .copied()
            .ok_or_else(|| VersionError::Unsupported(version.chars().take(64).collect()))?,
    };
    Ok(ResolvedVersion {
        target,
        assumed: written.is_none(),
    })
}

/// A source edit may make an assumption explicit. It may never replace a
/// declaration with a different version or make a declared document implicit.
pub fn check_edit(previous: Option<&str>, next: Option<&str>) -> Result<(), VersionError> {
    let from = resolve(previous)?;
    let to = resolve(next)?;
    if from.number() != to.number() || (!from.assumed() && to.assumed()) {
        return Err(VersionError::Edit);
    }
    Ok(())
}

/// Cache identity is meaningful only for two admitted projects.
pub fn same_rules(first: Option<&str>, second: Option<&str>) -> bool {
    matches!((resolve(first), resolve(second)), (Ok(a), Ok(b)) if a.rules() == b.rules())
}

/// The header belongs just before the first declaration. Look only at the
/// preamble so comments, blank lines, indentation and line endings survive.
fn preamble_end(source: &str) -> usize {
    let rest = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut at = source.len() - rest.len();
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if !line.ends_with('\n') || (!trimmed.is_empty() && !trimmed.starts_with("//")) {
            break;
        }
        at += line.len();
    }
    at
}

/// Save a validated source and its paired AST header. Formatters instead
/// preserve the exact presence or absence of the declaration.
pub fn source_for_save<'a>(
    source: &'a str,
    written: Option<&str>,
) -> Result<Cow<'a, str>, VersionError> {
    let version = resolve(written)?;
    let limit = crate::source_map::SourceLimits::default().max_source_bytes();
    if source.len() > limit {
        return Err(VersionError::SourceLimit);
    }
    if !version.assumed() {
        return Ok(Cow::Borrowed(source));
    }
    let at = preamble_end(source);
    if source[at..].trim_start().starts_with("@ocp") {
        return Err(VersionError::Mismatch);
    }
    let newline = if source
        .split_once('\n')
        .is_some_and(|(line, _)| line.ends_with('\r'))
    {
        "\r\n"
    } else {
        "\n"
    };
    let size = source.len() + version.number().len() + "@ocp \"\"".len() + newline.len();
    if size > limit {
        return Err(VersionError::SourceLimit);
    }
    let mut out = String::with_capacity(size);
    out.push_str(&source[..at]);
    out.push_str("@ocp \"");
    out.push_str(version.number());
    out.push('"');
    out.push_str(newline);
    out.push_str(&source[at..]);
    Ok(Cow::Owned(out))
}

/// Candidate for replaying a verified history endpoint from before a
/// header-only save. Callers must still check that endpoint's exact identity.
pub fn source_before_stamp(source: &str, written: Option<&str>) -> Option<String> {
    if written? != resolve(None).ok()?.number() {
        return None;
    }
    let at = preamble_end(source);
    let first = source[at..].split_inclusive('\n').next()?;
    if !first.starts_with("@ocp ") {
        return None;
    }
    let mut old = String::with_capacity(source.len() - first.len());
    old.push_str(&source[..at]);
    old.push_str(&source[at + first.len()..]);
    (source_for_save(&old, None).ok()? == source).then_some(old)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authored;

    #[test]
    fn the_same_declaration_controls_both_grammars_and_lowering() {
        for version in [
            None,
            Some(DSL_VERSION),
            Some("0.0.1"),
            Some("9.8.7"),
            Some("1"),
            Some(" 0.1.0"),
        ] {
            let header = version.map_or(String::new(), |v| format!("@ocp \"{v}\"\n"));
            let source = format!("// heading\n{header}@project \"Clock\"\n");
            let score = crate::parse(&source).unwrap();
            let clips = authored::parse_document(&source).unwrap();
            assert_eq!(score.ocp_version.as_deref(), version);
            assert_eq!(clips.project.version.as_deref(), version);
            let accepted = version.is_none() || version == Some(DSL_VERSION);
            assert_eq!(crate::validate(&score).is_ok(), accepted);
            assert_eq!(clips.project.lower().is_ok(), accepted);
            let findings = authored::validate(&clips);
            if accepted {
                assert!(findings.is_empty(), "{findings:?}");
                let resolved = resolve(version).unwrap();
                assert_eq!(resolved.written(), version);
                assert_eq!(resolved.notice().is_some(), version.is_none());
            } else {
                assert_eq!(findings[0].code(), "authored.version");
                assert_eq!(
                    findings[0].span.unwrap().text(&source),
                    Some(header.trim_end())
                );
                assert!(findings[0].to_string().contains(DSL_VERSION));
                assert!(source_for_save(&source, version).is_err());
            }
        }
    }

    #[test]
    fn repeated_misplaced_and_unquoted_headers_fail_in_both_grammars() {
        for source in [
            "@ocp \"0.1.0\"\n@ocp \"0.1.0\"\n@project\n",
            "@project\n@ocp \"0.1.0\"\n",
            "@ocp 0.1.0\n@project\n",
        ] {
            assert!(crate::parse(source).is_err(), "{source}");
            assert!(authored::parse(source).is_err(), "{source}");
        }
    }

    #[test]
    fn save_only_inserts_a_header_and_replay_requires_an_exact_stamp() {
        for preamble in [
            "",
            "// café\n\n",
            "\u{feff}// comment\r\n",
            "// @ocp ignored\r\n  \r\n",
        ] {
            let nl = if preamble.contains('\r') {
                "\r\n"
            } else {
                "\n"
            };
            let body = format!("@project  \"test\"  // keep{nl}  tempo: 125{nl}");
            let original = format!("{preamble}{body}");
            let number = resolve(None).unwrap().number();
            let saved = source_for_save(&original, None).unwrap();
            assert_eq!(saved, format!("{preamble}@ocp \"{number}\"{nl}{body}"));
            assert_eq!(
                source_before_stamp(&saved, Some(number)).as_ref(),
                Some(&original)
            );
            assert!(matches!(
                source_for_save(&saved, Some(number)),
                Ok(Cow::Borrowed(_))
            ));
            assert!(source_for_save(&saved, None).is_err());
            let handmade = saved.replacen("@ocp \"", "@ocp   \"", 1);
            assert_eq!(source_before_stamp(&handmade, Some(number)), None);
        }
    }

    #[test]
    fn explicit_headers_cannot_be_erased_by_local_edits() {
        let current = Some(DSL_VERSION);
        assert!(check_edit(current, None).is_err());
        assert!(check_edit(current, Some("9.0.0")).is_err());
        assert!(check_edit(current, current).is_ok());
        assert!(check_edit(None, None).is_ok());
        assert!(check_edit(None, Some(resolve(None).unwrap().number())).is_ok());
    }
}
