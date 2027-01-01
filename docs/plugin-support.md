# External plugin support

OpenCompose hosts third-party instruments and effects in five formats (VST3,
VST2, CLAP, AU, LV2). A hosted plugin is one device in a project: its
parameters, preset format and DSP are the plugin's own, and the host does not
reimplement them.

This chapter is the one place in the manual where third-party products are named
by name. It is about supporting them, the way a DAW manual lists the plug-ins it
has been tested with. Design provenance is not recorded in this chapter; see
[Compatibility and originality](compatibility.md).

## How a hosted plugin becomes a device

1. **Scan.** The scanner enumerates the platform's plugin directories and writes
   one entry per device. A VST3 class has a class ID. A standalone VST2
   device uses a name-based ID. A VST2 shell lists each child by its own
   four-byte ID. CLAP uses the descriptor ID, AU the AudioComponent
   description and LV2 the plugin URI.
2. **Inventory.** On load the host calls the plugin's parameter API
   (`getParameterInfo` for VST3) once per parameter and records the id, the name,
   the step count and the default. Units are not a separate field in VST3; the
   host formats the normalised minimum, maximum and default through the plugin's
   own `getParamStringByValue`, so a unit such as `dB`, `Hz` or `%` comes from
   the plugin's string, not from a host table.
3. **Model.** Every parameter becomes a normalised `0.0..=1.0` automation lane.
   That is the only surface the host guarantees for an arbitrary plugin. Plain
   values (dB, Hz, enum index) are available only when the host can invert the
   plugin's own formatted string, which is what the `.ffp` importer uses.
4. **Render.** The effect is called with the block and the transport; parameter
   changes are queued and delivered in the parameter-change queue of the block,
   not written into the processor behind its back. On the streaming path a
   plugin that has been silent and inputless for four seconds stops being
   called; its reported tail lengths that decision, and a track or effect can
   opt out with `smart_disable=false`. See
   [Playback latency](playback-latency.md#smart-disable-for-silent-plugins).

`ocp plugin-params <id> --json` prints the inventory (id, name, step count,
formatted minimum/maximum/default, flags) without opening an editor. It is the
same data the device panel shows.

### Inventory cache

Building the inventory is expensive: a cold scan inspects every CLAP, VST3 and
VST2 bundle in its own helper process, and the helper loads the bundle's binary
to read its plugin classes (up to 10 s per bundle before it times out, with one
retry). The app therefore keeps two caches:

- **Per-bundle receipts.** A scan reuses a bundle's passing receipt when its
  binary keeps the same path, file identity, size and change stamp, and the
  receipt matches the host version. A scan after one new install can reuse
  receipts for the other bundles. The bundles that do need a helper run up to four at a time;
  each helper is its own process, so a slow plugin holds only its own slot.
  The explicit **Rescan** ignores passing receipts and inspects every bundle
  again.
- **The inventory** in `~/.opencompose/plugin-inventory.json`, so a warm start
  is a cache read.

Startup and passive browsing serve the saved classes, installed list and root
coverage without opening plugin folders. A requested scan uses the same
directory walk for coverage and cache validation, including bundles below
vendor folders. A normal request can reuse a complete inventory when the
bundle executable stamps, scan receipts, runtime directory and app version
match.

Complete roots replace their entries, including when they are empty. A
missing root removes its entries. If a root refuses access or times out,
the last successful entries stay visible with an incomplete status. The
same preservation applies to a bundle whose helper or metadata check fails.
Incomplete results are checked again on the next scan. You can inspect the
root and bundle outcomes in the local-content summary or with `ocp scan`.

The **Rescan** button and `plugins_scan` with `rescan: true` retry quarantined
bundles. The inventory event `plugin_inventory_updated` carries the entry
count. The desktop reads coverage separately. The inventory cache carries its schema tag and accepts legacy v2 metadata as a starting
snapshot. `OCP_PLUGIN_INVENTORY` overrides the cache path for harnesses.

### VST3 class selectors

A VST3 instrument or effect can declare its factory class with
`vst3:cid:<32 hexadecimal digits>`. If the same class is installed in
multiple bundles, select the installation in the device picker to save a
bundle-qualified selector. A display name or an older name-based ID
continues to resolve when it identifies one class unambiguously.

### Scan quarantine

A bundle that crashes the helper or fails to load produces a receipt in
`~/.opencompose/plugin-scan-receipts.json`. The receipt keys the bundle's
loadable binary by its path and the change stamp recorded from its open file
handle. Replacing the binary in place invalidates the receipt. A bundle whose
binary stays unchanged remains quarantined. The background inventory scan and
on-demand project lookups merge receipts under a shared file lock. The host
reuses the parsed catalog until the file changes. The catalog has a 64 MiB
limit. An update that would exceed it leaves the existing catalog available.

Overlapping requests in one OpenCompose process share the helper and its
result for the same bundle path, format and binary identity. A project lookup
can use the result as soon as that helper finishes, while the inventory is
still scanning other bundles. Distinct bundles can use separate slots in the
same bounded helper pool.

The explicit **Rescan** button, `ocp scan --rescan`, and `plugins_scan` with
`rescan: true` retry every bundle, including the quarantined ones. Requests
that overlap an existing scan share its results. Each bundle still gets at
most one bounded helper run per rescan, so one that keeps crashing is
quarantined again instead of looping; the rescan logs how many bundles it
retried and how many still failed, including timeouts. A `timed_out` receipt also stops
quarantining after 24 hours, and a `HelperMissing` receipt is never written.

The host drains the helper's stdout and stderr while it runs and bounds both
streams, so a helper that prints without limit cannot grow the scan's memory.
The deadline covers the helper's descendants too: a child process that keeps an
inherited pipe open is killed with the helper and the bundle is recorded as
`timed_out`, rather than leaving the scanner blocked after the helper exits.

Adding or removing a bundle or a managed runtime moves a stamped directory;
replacing a binary in place invalidates its scan receipt.

### Unverified plugins

Most hosted plugins are unverified. They still load and render, and their
parameters are still discoverable and automatable, but the host knows nothing
about their meaning:

- parameters are addressed by the plugin's own names and indices, with no
  musical mapping and no rename;
- no preset parser: the plugin's state is saved and restored as an opaque blob,
  so a preset written by the plugin's own UI round-trips but a factory preset
  file does not import;
- an unverified plugin may fail to instantiate, may render silence, or may crash
  the process, because rendering is not sandboxed; scanning is.

A plugin graduates to *verified* when the host has been measured against it.

## Choosing a device inside a VST2 shell

Rescan the plugin folder, then choose the child by name in the instrument
or effect browser. Scanning reads the directory without opening each child.
The shell supplies names and IDs only. The browser offers the children in
both pickers and the host checks the selected device's actual ports on load.

Use the scanned ID in a project, for example `vst2:shell:41424344`. The eight
hex digits identify one child. When several installations export the same
ID, use the complete selector from the scan, including the `@path` suffix.
A path alone cannot choose a child. If the selected child is missing, the
host refuses to apply its saved state to a sibling.

## What "verified" means

"Verified" is a claim about the host, not about the sound. A plugin is verified
when all of the following were measured with the installed
build:

- it instantiates at a chosen sample rate and block size;
- the parameter inventory is stable across loads, and parameter edits reach the
  audio of the next block;
- it renders offline, repeatably where the plugin itself is deterministic;
- its state saves and restores through the host;
- a preset format is implemented if the plugin ships one.

The measurement lives in the test suite (`crates/oc-host/tests/suite/` and the
gated probes) and in the `.ffp` fixtures; it is not a compatibility guarantee
for other builds, other versions or other platforms.

Plugins that are not hosted still have special handling. Serum preset files are
imported by their own parser ([the synth import component](components/oc-synth-import.md)),
and a `.ffp` file can be imported into a loaded VST3
instance by `ocp plugin-preset import`. Both are format importers, not hosting.

## Verified plugins

All rows were measured on macOS arm64, 48 kHz, against the builds installed in
the standard plugin directories.

| Plugin | Formats | What was verified | Not supported |
|---|---|---|---|
| Pro-Q 2 | VST3, AU, CLAP | Inventory (328 parameters, 191 real), offline render, `.ffp` factory presets, deterministic render | Dynamic bands (the plugin has none) |
| Pro-Q 3 | — (not installed) | `.ffp` signature dispatch from a third-party file | Everything else: the plugin is not installed |
| Pro-Q 4 | VST3, AU, CLAP | Inventory (737 parameters), editor attach, output-level render, `.ffp` text presets | Spectral and surround band controls are exposed but unmeasured |
| Pro-C 3 | VST3, AU, CLAP | Inventory (237 parameters, 100 real), `.ffp` ASCII presets, parameter round trip | — |
| Pro-R | VST3, AU, CLAP | Inventory (222 parameters, 85 real), `.ffp` binary presets | The render is not bit-repeatable while Character is above 0, because the plugin modulates randomly |
| Pro-MB | VST3, AU, CLAP | Inventory (288 parameters, 151 real), `.ffp` binary presets | — |
| Pro-DS | VST3, AU, CLAP | Inventory (157 parameters, 20 real), `.ffp` binary presets | — |
| Pro-L 2 | VST3, AU, CLAP | Inventory (169 parameters, 32 real), `.ffp` binary presets | Loading requires the plugin's `*.limiter` resources next to the host binary |
| Kontakt 8 | VST3, AU | Instantiates (4145 parameters), declares 32 stereo output pairs, renders offline, accepts a factory multi through state | Renders silence until a multi is loaded; a `.nki` is not host state; a multi cannot be built without the plugin's UI |
| ChowMultiTool | VST3 | Editor opens, attaches, resizes and closes | — |
| Airwindows Consolidated | VST3 | Editor opens, attaches, resizes and closes | — |

"Not supported" is specific to the host path that was measured; a plugin's own
features remain available through its editor.

### Kontakt 8

The VST3 build (8.14.0) declares 32 stereo output pairs and 4145 parameters. An
empty rack renders silence: a 4 s phrase renders 32 s at peak 0.0, because the
plugin reports an infinite tail and the renderer bounds it. A factory multi
loads through the state port as a native `.nkm`, and the state read back differs
by a few bytes between loads, so compare audio rather than bytes. A `.nki`
instrument is not host state: feeding one to `vst3_state_file` aborts the
process inside the plugin. Building a multi needs the plugin's own editor, which
a headless render does not provide.

The AU build reports one stereo output, so a multi-output project cannot route
it, and it accepts a `.aupreset` rather than a native multi. Loading the VST3
build in-process has crashed in the plugin's own Qt teardown at process exit, so
the gated probe measures in a child process and asserts on its report. The
scanner's cached metadata for the bundle still reports two inputs and two
outputs; the instance's bus inventory is authoritative.

## `.ffp` preset import

Factory presets in the `.ffp` container are read directly and applied to the
plugin:

- two containers: a binary one (4-byte signature, version, parameter count,
  then one little-endian `f32` per parameter in id order) and an ASCII one
  (`[Preset]`/`[Parameters]` with `name=value` lines);
- the signature selects the product and the expected parameter count;
- the payload holds **plain** values (frequencies are `log2(Hz)`, enums are
  indices, gains are dB); the importer converts them through the plugin's own
  normalisation, so the numbers land where the plugin puts them;
- a parameter the running plugin does not expose is reported as unmapped rather
  than guessed.

The import was verified against the factory presets shipped with the installed
plugins. Custom presets written by another version of a plugin
are not covered: an unknown signature is refused, and a known signature with a
different count is refused.

## Limits

- CLAP, VST3 and VST2 instruments expose their declared stereo output pairs.
  LV2 and AudioUnit instruments use one pair. See [Multi-output routing](multi-output-routing.md),
  [VST 2 hosting](vst2.md) and [AudioUnit hosting](au-hosting.md).
- VST2 and LV2 have no in-app editor.
- Scanning and translated playback run in helper processes. A native plugin
  can still take the host down if it crashes during in-process rendering.
- Parameter automation is normalised. A plain-value automation curve is not
  guaranteed for an unverified plugin.
