# oc-lsp

The `ocp-lsp` binary serves diagnostics, completion, hover and quick fixes
for `.ocp` files over the Language Server Protocol. The VS Code extension
starts the server. See [Troubleshooting](../manual/troubleshooting.md) for
executable discovery.

The protocol revision orders text changes. The separate
[project version](../versioning.md) determines which source can be used for
language features. An open document retains its admitted declaration while
the user types through a syntax error. Opening the same URI again starts a
fresh admission. An unsupported declaration receives a diagnostic and no
automatic version change.

## What it owns

| Module | Responsibility |
|---|---|
| `diagnostics` | Parses the document, locates syntax errors and authoring warnings, and offers exact replacements for supported spellings. |
| `validate` | Maps semantic findings from `oc-dsl` to diagnostics with severity, hints and related locations. |
| `completion` | Suggests blocks, properties, events and addresses in the current context, including incomplete lines. |
| `hover` | Resolves the token under the cursor to a duration, position or project object. |

## Validation

The server checks the authored document. It converts source spans to UTF-16
ranges for the editor and preserves diagnostic codes and structured details
for clients. A bare `muted` flag, for example, has an exact replacement
of `mute`. The server leaves a setting such as `muted: false` for the author
to resolve.

A project can pass document checks even when a sample is missing or a
feature lacks playback support. Use `ocp check` for document checks and
`ocp validate` to also check playback support, media and effects. The
language server never renders or plays audio.

## Depends on

The server uses `oc-dsl`, `tower-lsp`, `tokio`, `serde` and `serde_json`.
It has no dependency on the engine, host or GUI.

## API

Editors communicate with [the server](../api/ocp_lsp/index.html) over LSP.
The server modules are private. Rust callers can use the
[`oc-dsl` API](../api/oc_dsl/index.html) directly. Call
`oc_dsl::authored::parse_document` to parse source and read the document's
warnings, then `oc_dsl::authored::validate` to get semantic findings with
source spans. For an edited or deserialized project, `Project::validate()`
returns findings without source spans.
