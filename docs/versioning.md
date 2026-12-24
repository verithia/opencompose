# Project versioning and compatibility

Use one project version, `@ocp`. It determines how to read the document,
including the meaning of omitted controls. A musician chooses a filter model
or a compressor mode. They never have to choose a build of the synth.

This page defines the release policy. A development build supports its
current target and the exact set of supported official releases.

## When compatibility starts

The first official release establishes the baseline. Until then, replace
development behavior in place. Update examples, presets and tests together.
Remove code and assertions that exist only to reproduce an unpublished
revision. A development file with the same number as a release has no separate
compatibility guarantee.

Use the [release version](release.md) for new projects. The existing version
check keeps `oc_dsl::DSL_VERSION` in step with the release manifests. Record
the first official version once in `oc-dsl` and keep it fixed. Releases with
identical project semantics share the same rules. A release that changes
only the interface needs no migration.

After a release, reserve a distinct development target **before** landing
the first incompatible change. Never assign new semantics to a released
number. Keep the list of supported releases explicit, even when several
versions share a rule set. Version order alone never admits a document.

## Which version applies?

The header is the first declaration in a saved project. For example,
`@ocp "0.1.0"` declares the rules for that version.
Accept the current development target and supported official releases.
An unpublished number does not qualify merely because it sorts below
the current version.

| Operation | Rule |
|---|---|
| Create a project, including an import into a new document | Write the current version. |
| Read a supported header | Use the declared version, even in a newer app. |
| Read a file with no header | Use the first official version and report the assumption once. Until that release, use the current development rules. |
| Read an invalid, duplicate or unsupported header | Report the declaration and the supported versions. Stop before replacing the open project, rendering or overwriting the file. |
| Format source | Preserve the header or its absence, and preserve comments. |
| Save or Save As | Write the resolved version. Supply the missing header on save. Keep the version when the current document still fits it. |
| Use a feature the declared version cannot express | Require an explicit project upgrade before committing that edit. |

Resolve this once in `oc-dsl` for both the clip and score readers. Keep the
written header available for formatting. Pass the resolved rules to validation,
editing and lowering. The desktop, CLI, language server and agent tools use
that same decision. Opening a file creates no edit or history entry. Recovery
and undo must resolve the same document the same way.

Comments and blank lines can precede the header. A source editor may keep an
invalid draft for inspection and diagnostics. It cannot publish that draft
to playback, history or disk. Opening another document resolves its own
version. Changing or deleting the header of an open document cannot bypass
an upgrade, including through source edits, language-server actions, agent
tools or the session server.

For a missing header, insert it before the first declaration at save time.
Keep the original comments, line endings and remaining source intact. Publish
the file, saved source and document identity together. Undo, recovery and the
dirty indicator must agree on the saved text. Supplying a missing header does
not add a musical edit. A failed save or a stale snapshot must leave later
edits intact.

## What belongs in the file?

| Information | Where it belongs |
|---|---|
| Language, timing, automation mapping and built-in defaults | One `@ocp` header for the project. |
| A chosen model, mode, unit or parameter value | The preset or device that owns it. Explicit settings win over defaults. |
| External plugin identity and optional version or state requirements | The plugin reference, for dependency checks and diagnostics. |
| Patch, bundle or plugin state encoding | The asset or state container that needs to decode it. |
| Catalog revisions, cache keys and implementation revisions | Internal consumers only. |

Give each rule one owner. Keep current parameter IDs, units, ranges and
defaults in `oc-device-schema`. Record only the differences required by a
released project in the shared document layer. Resolve those differences
before playback. The audio callback processes the selected models and values
without consulting release numbers.

For example, adding a model to a selector must preserve the model chosen
by a released automation curve. Resolve the curve using the project's
parameter mapping. Keep that decision out of the first knob gesture and
out of individual presets.

Apply the same rule to controller links, LFOs and other modulation sources.
Matching the endpoints of a nonlinear mapping can still change the values
between them. Preserve the mapping or convert it without loss. If the
destination cannot represent it, report the device and control and decline
the operation. Do not approximate a curve silently.

## Changing a sound

Suppose a release changes the default limiter from sample peak to true peak.
An older project can omit the detector setting. On upgrade, write sample
peak explicitly on the affected devices, including any other defaults needed
to preserve their timing. A new limiter can then use true peak in the same
project. Both instances share the same implementation.

Use the smallest change that preserves the released behavior.

- For a performance change, test the output against the same inputs.
- For a new default, unit or range, resolve omitted values and convert any
  affected automation and modulation. Check the curve between points as well
  as its anchors. Preserve the old mapping if a conversion loses information.
- For a distinct sound that parameters cannot reproduce, keep the affected
  algorithm under a stable model ID. Keep the rest of the device shared.
- For a defect such as unstable feedback, fix the implementation directly.
  Document audible corrections and test the corrected behavior.

Check the header before looking up cached audio. Key reuse on the resolved
models, defaults, units, parameter mappings, timing and DSP implementation
that affect the result. Equivalent rules may reuse the same audio. A change
in sound must invalidate the affected audio even with the same header.
Compatibility covers the
musical meaning of the settings. It does not promise bit-identical samples
across machines or third-party plugin builds.

## Upgrading and verifying a project

Resolve the source version before changing the header. Apply the relevant
changes in release order to a candidate document. Preserve explicit choices,
references and comments. Validate and lower the candidate under the target
rules. Commit the affected owners and header as one undoable change. On
failure keep the source, open document and history intact. A second upgrade
to the same version must make no further changes.

Resolve preset defaults while the source rules are available, including when
exporting a patch or saving it to a library. Make sound-defining choices
such as the model, units, control values and effect settings explicit in a
standalone copy. It needs neither a source project nor a second project
version. Apply the destination checks on reuse. If the destination needs
an upgrade, require it explicitly before accepting the preset. Leave unrelated
devices and the source project alone.

At the first release, keep small fixtures for omitted and explicit defaults,
automation, timing and representative device output. At each later change,
test the affected released fixtures through open, save, reopen and upgrade.
Compare preview and export with the same render settings. Include a missing
header, an unsupported header, mixed models and a failed upgrade. Reuse the
existing test suites and add cases only for distinct behavior.
