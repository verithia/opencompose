//! Parse every ` ```ocp ` block in the given Markdown files.
//!
//! Usage:
//!
//! ```text
//! cargo run -p oc-dsl --example check_doc_snippets -- docs/manual/dsl.md ...
//! ```
//!
//! Markdown uses the authored clip grammar, including fragments in their
//! enclosing blocks. The product catalog supplies score fragments and explicit
//! wrappers as a separate input. Neither input retries a different grammar.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// One fragment context, with the prefix that makes the fragment a document.
struct Context {
    name: &'static str,
    prefix: &'static str,
}

const CONTEXTS: &[Context] = &[
    Context {
        name: "document",
        prefix: "",
    },
    Context {
        name: "project body",
        prefix: "@project \"Snippet\"\n",
    },
    Context {
        name: "instrument events",
        prefix: "@clip snippet\n  - keys | preset: sound\n",
    },
    Context {
        name: "clip body",
        prefix: "@clip snippet\n",
    },
    Context {
        name: "track body",
        prefix: "@track snippet\n",
    },
    Context {
        name: "preset body",
        prefix: "@preset sound | source: builtin\n",
    },
    Context {
        name: "bus body",
        prefix: "@bus snippet\n",
    },
    Context {
        name: "master body",
        prefix: "@master\n",
    },
    Context {
        name: "effects",
        prefix: "@bus snippet\n  effects:\n",
    },
];

fn main() -> ExitCode {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut examples: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--examples" {
            examples = args.next().map(PathBuf::from);
        } else if arg.starts_with("--") {
            eprintln!("check_doc_snippets: unknown option {arg}");
            return ExitCode::from(2);
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    if paths.is_empty() && examples.is_none() {
        eprintln!("usage: check_doc_snippets [--examples <json>] <markdown>...");
        return ExitCode::from(2);
    }

    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for path in &paths {
        match check_file(path) {
            Ok(count) => checked += count,
            Err(error) => failures.push(error),
        }
    }
    if let Some(path) = examples {
        match check_examples(&path) {
            Ok(count) => checked += count,
            Err(error) => failures.push(error),
        }
    }

    if failures.is_empty() {
        println!("check_doc_snippets: {checked} snippet(s) parse");
        return ExitCode::SUCCESS;
    }
    for failure in &failures {
        eprintln!("{failure}");
    }
    eprintln!(
        "check_doc_snippets: {} input file(s) have errors",
        failures.len()
    );
    ExitCode::FAILURE
}

/// Check one Markdown file. Returns how many blocks were checked.
fn check_file(path: &Path) -> Result<usize, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("{}: cannot read: {error}", path.display()))?;
    let mut in_fence = false;
    let mut is_ocp = false;
    let mut skip = false;
    let mut block = String::new();
    let mut block_line = 0usize;
    let mut checked = 0usize;
    let mut failures = Vec::new();

    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let trimmed = line.trim_start();
        if let Some(info) = trimmed.strip_prefix("```") {
            if !in_fence {
                in_fence = true;
                let info = info.trim();
                is_ocp = info == "ocp" || info.starts_with("ocp ") || info.starts_with("ocp,");
                skip = info.contains("ignore");
                block.clear();
                block_line = number + 1;
                continue;
            }
            in_fence = false;
            if is_ocp && !skip {
                checked += 1;
                if let Err(error) = check_fragment(&block) {
                    failures.push(format!(
                        "{}:{block_line}: ocp snippet does not parse: {error}",
                        path.display()
                    ));
                }
            }
            is_ocp = false;
            skip = false;
            continue;
        }
        if in_fence && is_ocp {
            block.push_str(line);
            block.push('\n');
        }
    }

    if in_fence && is_ocp && !skip {
        failures.push(format!(
            "{}:{block_line}: unterminated ocp fence",
            path.display()
        ));
    }
    if !failures.is_empty() {
        return Err(failures.join("\n"));
    }
    Ok(checked)
}

/// Check every fragment in the product's escaped-example file.
fn check_examples(path: &Path) -> Result<usize, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("{}: cannot read: {error}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| format!("{}: invalid JSON: {error}", path.display()))?;
    let examples = value
        .get("examples")
        .and_then(|examples| examples.as_array())
        .ok_or_else(|| format!("{}: no `examples` array", path.display()))?;
    let mut checked = 0usize;
    let mut failures = Vec::new();
    for example in examples {
        let id = example
            .get("id")
            .and_then(|id| id.as_str())
            .unwrap_or("<unnamed>");
        let Some(fragment) = example.get("fragment").and_then(|f| f.as_str()) else {
            failures.push(format!(
                "{}: example '{id}' has no fragment",
                path.display()
            ));
            continue;
        };
        let wrap = example.get("wrap").and_then(|w| w.as_str()).unwrap_or("");
        let document = format!("{wrap}\n{fragment}\n");
        checked += 1;
        if let Err(error) = oc_dsl::parse(&document) {
            failures.push(format!(
                "{}: example '{id}' does not parse: {error}",
                path.display()
            ));
        }
    }
    if !failures.is_empty() {
        return Err(failures.join("\n"));
    }
    Ok(checked)
}

/// Parse one block in the first context that accepts it.
fn check_fragment(block: &str) -> Result<(), String> {
    if block.trim().is_empty() {
        return Ok(());
    }
    let mut first_error = None;
    for context in CONTEXTS {
        let document = format!("{}{block}", context.prefix);
        match oc_dsl::authored::parse(&document) {
            Ok(_) => return Ok(()),
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(format!("as a {}: {error:?}", context.name));
                }
            }
        }
    }
    Err(first_error.unwrap_or_else(|| "no context accepted the block".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_fragments_keep_their_owning_context() {
        for block in [
            "@track Keys\n  clip: answer [1:1 - 2:1]",
            "  tempo: 120\n    @9:1 108",
            "  - left | preset: piano\n    [C3 G3] h mf",
            "    @1/3q C4 12th mp",
            "  clip: answer [1:1 - 2:1], x2",
            "    - room | reverb: mix=20%",
        ] {
            check_fragment(block).unwrap_or_else(|error| panic!("{block}: {error}"));
        }
    }

    #[test]
    fn score_only_syntax_cannot_pass_in_any_document_context() {
        for block in [
            "@track Keys | instrument: piano/acoustic_grand",
            "@audio_clip take [1:1 - 2:1] | track: Keys\n  file: \"voice.wav\"",
            "@bus room\n  automation: gain.factor {1:1=1, 2:1=0}",
        ] {
            assert!(check_fragment(block).is_err(), "{block}");
        }
    }
}
