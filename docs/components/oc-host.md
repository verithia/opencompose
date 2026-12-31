# oc-host

The plugin bridge: discovering plugins, loading them, keeping their state, and
exposing their parameters and programs to everything above.

## What it owns

| Area | Modules | What it does |
|---|---|---|
| Discovery | `scanner`, `clap_host`, `vst2::scan`, `lv2::metadata` | Finds bundles and reports them as `PluginInfo`, with a receipt so a scan is not repeated and a broken bundle can be quarantined. |
| Instances | `clap_instance`, `vst3_instance`, `vst2`, `au_instance`, `lv2` | Loads one plugin and drives it as an `AudioEffect`. |
| Parameters | `params`, `param_edit` | Describes a plugin's parameter surface, and edits one parameter without a full reload. |
| Programs | `programs` | Enumerates and selects programs where the format supports it, and reports the per-format capability. |
| State | `plugin_state` | Encodes and decodes a plugin's state into a project, including a migration path from one format's state to another. |
| Built-ins | `builtin` | The internal instruments and utilities the host itself provides: gain, pan, tremolo, bitcrusher, test tone. |
| Editor bridge | `editor_host`, `editor_monitor`, `host_app`, `host_message` | The host objects a plugin's editor needs, and the lock-free monitor that carries an editor's own audio output. |

The inventory publishes one generation at a time. The same bounded directory
walk supplies discovery and coverage for every format. A complete root
replaces its entries. A missing root removes its entries. An inaccessible
root or a failed bundle retains its last successful entries alongside the
failure. Passive inventory reads use the published snapshot.

A VST3 descriptor carries the factory class ID as `vst3:cid:<hex>`. Duplicate
installations get a bundle qualifier. Display names and legacy IDs resolve
only when they identify one class. Preparation, parameter inspection and
editor helpers consume that resolved class. State envelopes can accept a
legacy alias when the published inventory identifies the same class uniquely.
For an explicitly opened bundle outside that inventory, an isolated scan
receipt supplies its class list while the executable retains its recorded file
identity and change stamp. Another class sharing the alias makes the state
ambiguous.

Translated scans also record the worker executable's identity and revision.
Replacing or removing that worker invalidates its matching scan results and
quarantine receipts. An older translated VST3 receipt without the worker stamp
keeps a crash or timeout quarantine, while other outcomes require a new scan.

For each processing block, the native CLAP, VST3, VST2 and AudioUnit adapters
read tempo, quarter-note position, bar and meter from one musical clock
snapshot. Translated VST2 and VST3 workers carry those coordinates through
the existing timing message.

## CLAP ownership and execution

The GUI and CLI register a `clap_main` executor on their actual main thread
before loading plugins. Preparation, native editors, state access and final
destruction run there. An exclusive audio-call permit identifies the processing
thread, including offline worker migration; host callbacks only publish flags
from that thread. The GUI event loop services those flags. The CLI enables
explicit offline service boundaries and pumps main work while joining parallel
render jobs; this servicing is disabled on realtime processing paths.

Canonical module leases pair successful entry initialization with deinitialization
and release the owned library reference after the final instance, editor or
control plan retires. Native calls use typed C++ exception barriers, and a
recorded failure retains its first cause and quarantines the affected owner.
Memory faults, process aborts and hung native calls require process isolation.

GUI adapters release the document mutex before native preparation or teardown.
Export, range and bounce workers keep shutdown receipts with their actual
snapshots, sharing cancellation with the renderer. Shutdown closes admission,
cancels registered work and services main-thread retirement while cooperative
workers finish. Its wait budget does not bound a hung call inside a plugin.

## VST3 native calls

Native C++ adapters invoke processing, setup, processing/activation transitions,
processor/controller state methods, audio bus discovery and arrangement, bus
activation, latency and tail queries inside their exception barriers. The
prepared instrument API returns a bounded `Vst3ProcessError`, including its
`Vst3Operation` and any native result code. The shared `native_fault` owner
publishes the first immutable cause without allocating on the processing path;
diagnostic strings are produced on the reporting side.

Failed processing discards the touched block and returns silence. A quarantined
owner is not entered again and retains its interfaces, host callbacks and
buffers. Refused or throwing stop/deactivate transitions also retain ownership.
Bus metadata failures retain the exact failed operation and abort construction
or quarantine a loaded owner. Ordinary optional arrangement refusals retain the
plugin’s default layout. Editor, controller metadata, factory and reference-count
calls still have unguarded paths. Native memory faults and hangs require process
isolation.

The offline VST3 group services application callbacks after its final block
while the group still owns the processor and controller. This service is
enabled only inside the CLI's offline main-thread scope.

## Native editor parameter selection

VST3 saves an automation target using the factory class ID and controller
parameter ID. CLAP uses the plug-in ID and its parameter ID. Both preserve the
label for display, so a controller rename leaves the binding intact. The host
accepts normalized automation values and maps CLAP values to the declared range.

For listed VST2, Audio Unit and LV2 controls, the host panel advertises only
names that can address the selected parameter. VST2 checks index syntax and
name precedence. LV2 checks port names and symbols, including read-only ports.
Both build the lookup once per list. The capture command checks the current
name and the document revision again when a user confirms a selection.

The authored name key includes the device selector. A source change leaves
the placement dormant. Instrument lanes carry normalized values. The LV2
adapter maps those values to the port range and applies changes at block
boundaries split at the event frame. Insert lanes carry native values.

VST3 advances the touch generation when the controller performs an edit,
including edits forwarded by the helper process. Controller value snapshots
and gesture boundaries leave the generation alone. The editor receipt keeps
its own parameter ID and value. A later host write cannot replace them.
Polling, capture and close check the window token. Reopening a preview
establishes a fresh generation baseline. Each helper connection records
touches separately while forwarding parameter changes to the processing
bus. Insert editors collect those edits in a private bus.

CLAP captures recordable global parameter
events from plug-in-requested flushes and live global value events from
processing while an editor is open. Per-note values, non-recordable events
and host writes to the same parameter are excluded. The processing callback
uses the prepared parameter inventory and fixed stack storage. It keeps at
most one receipt per call and discards capture when a block exceeds 4,096
input events, 64 host parameter writes or 128 output events. The receipt
contains the captured value and belongs to that editor session. A close
or parameter-inventory rescan retires the receipt.

CLAP and VST3 cache native input labels alongside their layout. The label
order matches the routable sidechain indices and omits zero-channel inputs.
A native VST3 insert editor opened for inspection closes on the registered
application owner before its component retires.

When preparing a restored VST3 insert for mixing, the host sends two
one-frame silent blocks with transport stopped at the same project origin.
The first block delivers the restored controls. The second lets a processor
publish changed latency at the next block boundary. The host resets
processing history before project audio enters the graph.

## Command-line shutdown

The CLI retires instances and drains the main-thread queue before exiting.
A failure at that boundary makes the command fail. When a native module
has been loaded, `exit_process` flushes the streams and preserves the command
status while skipping process-global teardown. Unix uses `_exit` and Windows
terminates the calling process to avoid DLL detach callbacks after worker
threads have stopped. Commands without loaded modules exit normally.

## AudioUnit process teardown

An AudioUnit construction attempt can register global destructors even when
it fails. The hosting process registers an exit guard after the attempt so
the guard runs before those destructors on framework exit.

## VST2 prepared processing

After state restoration, a checked graph validates active device automation
against the restored titles using the same ambiguity rules as explicit
controls. Native and translated instances share the resolver. Slot mix and
bypass remain host controls. A failed lookup reports the graph owner and
insert before rendering starts.

Block preparation initializes the input and output planes to the supported
frame capacity. The process call borrows transport and auxiliary audio,
clears disconnected inputs and the active output span, then publishes PCM
when the callback completes with the same admitted topology. A disconnected
sidechain receives silence even when it supplied audio to the preceding block.

## Key types

| Type | Role |
|---|---|
| [`PluginInfo`](../api/oc_host/struct.PluginInfo.html) | One discovered plugin: format, id, name, vendor, path, category. |
| [`ClapInstance`](../api/oc_host/clap_instance/struct.ClapInstance.html), [`Vst3Instance`](../api/oc_host/vst3_instance/struct.Vst3Instance.html), `Vst2Instance`, `AuInstance` (macOS), `Lv2Instance` | One loaded plugin per format, each usable as an effect or an instrument. |
| [`ParamSurface`](../api/oc_host/params/enum.ParamSurface.html) | The parameters a plugin exposes, with units, ranges and edit handling. |
| [`ProgramEnumeration`](../api/oc_host/programs/enum.ProgramEnumeration.html) | Program list and selection capability for one format. |
| `PluginStateContext`, `encode_plugin_state`, `decode_plugin_state` | Storing a plugin's state in a project, with the format and version it was written for. |

## Depends on

`oc-audio`, `oc-dsp`, `oc-dsl`, `oc-synth`, `oc-device-schema`, `oc-diag`, plus
the format bindings (`clap-sys`, `vst3`, `vst2` ABI, macOS AU, LV2).

## Rules

- The host does not mix, route or schedule. A plugin receives audio and events
  for a block; `oc-engine` decides when.
- Native lifecycle and processing affinity belong to each format's owner.
  Never share an active instance between concurrent render jobs; retain code
  and callback storage until its native users finish. Editor monitoring uses
  the lock-free ring in `editor_monitor`.
- A format quirk goes in the format's module and is reported as a warning or a
  capability flag. Do not weaken the shared interface to fit one format.
- State is versioned. A new encoding gets a version number and a decode path for
  the old one, because projects in the wild contain old state.
- Do not add a plugin's product name to this crate. The importer names a format;
  the host names a plugin id.

## API

[`api/oc_host/`](../api/oc_host/index.html).
