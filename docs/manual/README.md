# OpenCompose manual

OpenCompose is a digital audio workstation that stores a song as a text file.
A `.ocp` document lists the tracks, clips, notes, mixer settings, and effects
as readable lines. In the desktop app, choose **Open project file…** for the
repository's examples, **New project** for an empty project, or **Create starter
sketch** for a ready-to-play built-in synth sketch.
Use the [command line](cli.md) to check and render `.ocp` projects.

## What you work with

Projects use the `.ocp` format (v0.1.0)—plain text you can read, edit, and diff
in version control, independent of any single audio engine. See
[The .ocp file](dsl.md).

The `ocp` CLI parses, validates, formats, exports, and renders projects. It
also analyzes audio and converts MIDI. See [Command line](cli.md).

The desktop app provides a timeline, piano roll, mixer, device rack, synth
editor, plugin browser, DSL sidebar, and AI panel. See [The window](gui.md).

The running app also exposes an MCP and HTTP agent API, described in
[AI assistant and agent API](agents.md).

## Chapters

1. [Getting started](getting-started.md): build the desktop app and CLI, create
   a starter sketch, and render an example from the command line.
2. [The .ocp file](dsl.md): clips, instruments, placements, and routes. See also
   [Units and positions](units.md) and [Syntax and migration](syntax.md).
3. [Command line](cli.md): every `ocp` subcommand with examples.
4. [The window](gui.md): transport, timeline, piano roll, mixer, device rack,
   synth editor, plugin browser, DSL editor, AI panel, diagnostics, and
   shortcuts.
5. [Built-in devices](devices.md): mixer device reference—what each device does,
   its controls, and when to use it.
6. [OpenSynth](synth.md): the built-in synthesizer—oscillators, warp, unison,
   filters, envelopes, LFOs, mod matrix, FX rack, and preset import.
7. [AI assistant and agent API](agents.md): using the built-in AI panel,
   connecting external agents, permissions, and limits.
8. [Plugins](plugins.md): supported plugin formats, how a project addresses a
   plugin, and the free-plugin catalog.
9. [Troubleshooting](troubleshooting.md): common issues and how to collect a
   diagnostic bundle.

## Conventions

- Media paths inside a `.ocp` file are relative to that file's folder; CLI
  examples use paths relative to the repository root.
- **Mod** means Cmd on macOS and Ctrl on Windows and Linux.
- Clip, bus, and preset names are case-sensitive. Routes refer to outputs and
  buses.
- Bar and beat positions start at 1. The end of a range is exclusive.
- Each chapter describes current behavior and links to deeper feature and audio
  design pages in [the documentation map](../README.md).

## Deeper topics

- [Audio clips](../audio-clip.md) and [time-stretch](../audio-clip-stretch.md)
- [Mixer routing](../mixer-routing.md)
- [Modulation](../modulation.md) and [filter character](../filter-character.md)
- [Drum kits](../drum-kit.md), [swing](../timing.md#swing), and
  [arrangement](../arrangement.md)
- [Devices](../eq-editor.md), [vocal chain](../vocal-chain.md),
  [limiter](../limiter.md), and [multiband](../multiband.md)
- [MIDI import/export](../midi-import-export.md) and [live MIDI](../midi-live.md)
- [AudioUnit hosting](../au-hosting.md): which AU components render offline and
  which stay scan-only
- [Agent feedback loop](../agent-loop.md)
