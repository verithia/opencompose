//! Display the same authored rules for a freshly parsed document and for
//! edits or typed JSON that have no original source ranges.
use super::{authored, bytes, validate_playback};
use anyhow::{Result, bail};
use authored::validation::{Finding, Severity};
use oc_dsl::{ParseWarningKind, source_map::ByteSpan};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn require_valid(findings: &[Finding]) -> Result<()> {
    if let Some(error) = findings.iter().find(|f| f.severity() == Severity::Error) {
        bail!("{}: {error}. {}", error.code(), error.hint());
    }
    Ok(())
}

fn category(value: oc_dsl::authored::validation::Category) -> &'static str {
    use oc_dsl::authored::validation::Category::*;
    match value {
        Syntax => "syntax",
        Timing => "timing",
        Reference => "reference",
        Performance => "performance",
        Output => "output",
        Automation => "automation",
        Routing => "routing",
        Capacity => "capacity",
    }
}

fn severity(value: Severity) -> &'static str {
    match value {
        Severity::Error => "error",
        Severity::Warning => "warning",
    }
}

fn range(span: ByteSpan) -> Value {
    json!({"start":span.start(),"end":span.end()})
}

fn finding(f: &Finding) -> Value {
    let mut result = json!({
        "code":f.code(),"message":f.to_string(),"hint":f.hint(),
        "category":category(f.category()),
        "severity":severity(f.severity()),
        "owner":f.owner,"entry":f.entry,"kind":f.kind,
        "related":f.related.iter().copied().map(range).collect::<Vec<_>>()
    });
    if let Some(span) = f.span {
        result["start"] = span.start().into();
        result["end"] = span.end().into();
    }
    result
}

fn collect(input: &Path, playback: bool, diagnostics: &mut Vec<Value>) -> Result<()> {
    let data = bytes(input).inspect_err(|e| {
        diagnostics.push(json!({
            "code":"project.read", "category":"io", "severity":"error",
            "message":e.to_string()
        }));
    })?;
    let source = std::str::from_utf8(&data).inspect_err(|e| {
        let start = e.valid_up_to();
        diagnostics.push(json!({
            "code":"authored.invalid_utf8", "category":"syntax", "severity":"error",
            "message":e.to_string(), "start":start, "end":start
        }));
    })?;
    let doc = authored::parse_document(source).inspect_err(|error| {
        diagnostics.push(json!({
            "code":error.code(), "category":category(error.category()), "severity":severity(error.severity()),
            "message":error.kind.to_string(), "hint":error.hint(),
            "kind":error.kind, "subject":error.subject,
            "start":error.span.start(), "end":error.span.end()
        }));
    })?;
    for warning in &doc.warnings {
        let code = match warning.kind {
            ParseWarningKind::UnitDenominator => "authored.unit_denominator",
            ParseWarningKind::DecimalCoefficient => "authored.decimal_coefficient",
            ParseWarningKind::BareDecimal => "authored.bare_decimal",
        };
        diagnostics.push(json!({
            "code":code, "category":"timing", "severity":"warning",
            "message":warning.hint, "hint":warning.hint,
            "start":warning.span.start(), "end":warning.span.end()
        }));
    }
    let findings = authored::validate(&doc);
    diagnostics.extend(findings.iter().map(finding));
    require_valid(&findings)?;
    if playback {
        validate_playback(&doc.project, input).inspect_err(|error| {
            diagnostics.push(json!({
                "code":"project.preflight", "category":"playback", "severity":"error",
                "message":error.to_string()
            }));
        })?;
    }
    Ok(())
}

pub fn check(input: &Path, json: bool, playback: bool) -> Result<()> {
    let mut diagnostics = vec![];
    let result = collect(input, playback, &mut diagnostics);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"valid":result.is_ok(),"diagnostics":diagnostics})
            )?
        );
    } else {
        let mut messages = vec![];
        for diagnostic in &diagnostics {
            let code = diagnostic["code"].as_str().unwrap_or_default();
            let message = diagnostic["message"].as_str().unwrap_or_default();
            messages.push(format!("{code}: {message}"));
            if let Some(hint) = diagnostic["hint"].as_str()
                && hint != message
            {
                messages.push(hint.to_owned());
            }
        }
        if result.is_err() {
            bail!("{}", messages.join("\n"));
        }
        for message in messages {
            eprintln!("{message}");
        }
        println!("Valid: {}", input.display());
    }
    result
}
