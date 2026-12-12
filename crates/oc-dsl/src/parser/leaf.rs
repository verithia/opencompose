//! Complete single-value rules shared across document grammars.
use super::*;

fn complete(rule: Rule, text: &str) -> Option<Pair<'_>> {
    let pair = OcpParser::parse(rule, text).ok()?.next()?;
    (pair.as_str() == text).then_some(pair)
}

pub(crate) fn key(text: &str) -> Option<KeySignature> {
    complete(Rule::key_signature, text).map(parse_key_signature)
}

pub(crate) fn export(text: &str) -> Option<ExportSettings> {
    let mut properties = ProjectProperties::default();
    parse_project_property(
        complete(Rule::export_prop, text)?,
        &mut properties,
        &WarningSink::default(),
    )
    .ok()?;
    properties.export
}

pub(crate) fn controller(text: &str) -> Option<ControllerKind> {
    let pair = complete(Rule::controller_head, text)?;
    match pair.as_rule() {
        Rule::cc_event => parse_cc_event(pair),
        Rule::pressure_event => parse_pressure_event(pair),
        Rule::bend_event => parse_bend_event(pair),
        Rule::poly_event => parse_poly_event(pair),
        _ => return None,
    }
    .ok()
}
