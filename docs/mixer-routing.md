# Mixer routing

Start with a piano and a reverb return. Keep the dry signal on master, and send a quarter of the signal amplitude to the room. Turn down the room to change the wet balance for every instrument that feeds it.

```ocp
@preset piano | source: soundfont, program: 0
@track "Keys"
  @clip chords [1:1 - 2:1]
    - keys | preset: piano, vol: -3dB, routes: [master, room: 25%]
      [C4 E4 G4] w mp
@bus room | vol: -6dB, routes: [master]
  effects:
    - reverb: decay=2s, mix=100%
@master | vol: -1dB
```

## Follow the signal

An instrument sends its output through the preset's insert chain and then through the output level and pan controls. A sample has its own output. A bus sums incoming audio, runs its inserts and applies the return fader before sending audio downstream. Each output or bus has its own route list. Moving a placement to another track leaves those connections intact.

- Omit `routes:` to use the default path to master.
- Use `routes: [room]` to hear only the return. Include `master` explicitly for a parallel dry path.
- Use `routes: []` to disconnect the output. Turning a fader back up cannot reconnect an empty list.

In the clip editor, the route picker lists the existing destinations available for the selected output and edit scope. It explains when it hides destinations because the send already exists or the connection would create feedback through an audio, sidechain or control dependency.

When a route uses a plug-in output name that has yet to be verified, start playback with the plug-in installed and reopen the picker. Playback prepares the output layout for the current document.

## Route controls

```ocp
@bus keys | routes: [master, room: {level: -6dB, tap: pre_fx, pan: 0.2}]
@bus room | routes: [master]
```

| Key | Meaning | Default |
|---|---|---|
| `level:` | Gain in dB or linear percent. `room: 25%` is a short form | 0dB |
| `tap:` | `post` follows the fader. `pre` takes the signal after inserts but before the fader. `pre_fx` takes it before inserts | `post` |
| `pan:` | Balance from −1 to 1 on this route | Centre |
| `layout:` | A declared layout map | Source layout |
| `scope:` | `all` or `placement(name)` for a sidechain on a clip's output insert | `all` |
| `name:` | Distinguish parallel paths to the same destination | None |

A pre-insert tap still includes upstream processing. Two full-level paths to the same destination can add 6dB for identical signals. Name parallel routes and leave headroom. Avoid cycles, including a path that returns through another bus. Use `mute` to silence a bus in the project. Solo is a preview control.

## Sidechains

The kick below goes to master and to the detector of the bass compressor. The detector receives the kick without adding it to the bass audio. The label `duck` keeps the route attached to that compressor when you insert another effect ahead of it.

```ocp
@preset low | source: soundfont, program: 33
@preset kit | source: soundfont, program: 0
@track "Rhythm"
  @clip groove [1:1 - 2:1]
    - kick | preset: kit, ch: 10, routes: [master, bass.fx(duck).sidechain1]
      @0 C2 8th f
      @2 C2 8th f
    - bass | preset: low, routes: [bass]
      C2 w mf
@bus bass
  effects:
    - duck | compression: threshold=-24dB, ratio=4:1
```

In the clip editor, open the source output's routing picker and select the
detector on a bus, the master or an instrument output. Check the output
name or port number to pick the correct insert. Choose a declared key input
and connect the sidechain. Adding a send keeps the source's ordinary outputs.
Select an existing send to replace its target instead.

In the bus graph, drag the sidechain output to the numbered detector socket.
With the keyboard, focus each socket in order and press Enter or Space.
Escape cancels a pending connection. A dashed cable marks a detector feed.

Playback supports the first sidechain input of a built-in detector and one
selected input per VST3 or CLAP insert that declares native key inputs.
Several sends can feed that same input. Remove the sends to the previous
input before selecting a different input on the same insert. Custom layouts
and restricted placement scopes can prevent playback. Check the [address grammar](manual/syntax.md#addresses)
before adding an [auxiliary output](multi-output-routing.md).

## Send level and headroom

A linear gain of 1 means unity (0dB). At 25%, the send reaches the bus at about −12dB.

```
level_db = 20 * log10(amount)
amount   = 10 ^ (level_db / 20)
```

- `amount = 0` (−inf) is silence.
- Every renderer applies one gain: `bus += tap * amount`. For a post send the
  tap already contains the fader and pan; for a pre send it does not. The send
  level is never applied twice, and the channel pan law is never applied again
  behind the send pan.

Keep the bus return below 0dBFS. To drive a saturator harder increase the incoming level, then reduce the return fader.

## Per-send pan

Each send has its own balance at the bus input, independent of the channel
pan.

`pan = 0` is exactly unity for every width. The engine returns `(1.0, 1.0)`
without any arithmetic, so a send with no `pan` adds no processing and renders
bit-identically to an unpanned send.

A mono tap (a mono channel with the same content on both sides) uses the
channel's constant-power curve, renormalized so that center is unity:

```
gL = √2·cos((pan+1)·π/4)
gR = √2·sin((pan+1)·π/4)
```

Hard left is +3.01 dB on the left and silence on the right, and `gL² + gR²`
stays constant.

A stereo tap (independent left and right content) uses the channel balance
law:

```
gL = clamp(1−pan, 0, 1)
gR = clamp(1+pan, 0, 1)
```

The near side stays at unity and only the far side is attenuated. A hard pan
mutes the far side; pan `−0.5` gives `(1.0, 0.5)`, which is −6.02 dB on the far
side.

Plugin auxiliary sends are stereo pairs and always use the balance law.

### Mono compatibility

Both laws keep the two channels in phase, with no delay and no polarity flip,
so a mono fold-down of a send never cancels. The mono law preserves power
(`L² + R²` is constant). The stereo law attenuates one side, so its fold-down
level changes with the pan, as it does for a stereo channel. The send pan is
applied at the bus input, after the tap and before the bus effects. It does not
act as a second channel pan.

A mono send at hard left measures exactly `√2` (1.41421) on the left and `0.0`
on the right, with the same total power as the center send. A stereo send at
`−0.5` measures `(1.0, 0.5)`. The render tests check both laws sample by
sample.

The following sections describe the internal mixer graph. A track here means an engine channel. A single placement row can feed several such channels. Solo and latency overrides are mixer controls and cannot be written on a row.

### The solo rule

`any_solo` covers channels and buses:

```
any_solo = any track.solo || any bus.solo

audible(bus)   = !bus.mute && (!any_solo || bus.solo || keep(bus))
audible(track) = !track.mute
                 && (!any_solo || track.solo || track.solo_safe
                     || (any_bus_solo && track routes into a kept source bus))
```

The preview defaults to both directions.

| Solo scope | `keep` / source buses |
| --- | --- |
| `upstream` | the soloed buses and every bus that can reach them (their inputs); channels feeding those buses stay audible |
| `both` | everything reachable in either direction over bus edges; every channel feeding a kept bus stays audible |

The soloed node's own route to master is always kept. A soloed channel keeps
its output bus and both send taps, and a soloed bus keeps its feeds and its
returns. Soloed and solo-safe channels also add their send targets to `keep`.

There is no destinations-only mode. A bus generates no sound of its own:
muting the buses that feed it mutes its content, and keeping its returns
audible without its feeds gives silence. Keeping the feeds as well makes it the
`both` closure. A "downstream" mode would therefore be either silent or the
same as `both`, so the two shipped modes cover every behaviour the graph has.

Sibling sources are unmuted only while a bus solo is active, so a channel-only
solo renders the same in either mode. You hear the difference on bus solos:
`both` keeps a return that hangs off a bus feeding the soloed bus, and
`upstream` drops it.

Each of these consequences has a render test:

- A soloed bus keeps its inputs audible in both modes. The input channels'
  parallel main route also stays audible, because a send does not take the
  channel out of the master.
- A soloed bus is never silent. `upstream` keeps the feeds and drops the side
  return; `both` keeps the side return with its tail.
- A direct-to-master channel that does not route into the kept component is
  silenced, sends included.
- A solo-safe channel keeps running under another channel's solo, and its bus
  returns keep running too.
- `mute` wins over `solo`: a muted bus stays silent even while soloed.
- A channel solo does not silence the bus returns that carry the channel, and
  its pre and post send taps stay audible in either mode.
- A channel that feeds no bus reaches master in either mode.

Measured values:

- A bus at `−6 dB` scales its return by exactly `0.5011872336272722`.
- A muted bus return has a peak of `0.0`, and the direct path is untouched.
- A bus solo renders sample-identically (within 1e-7) to the same graph with
  the hand-computed audible set written as explicit mutes.
- With `src_a` and `src_b` feeding `main` through `bus_a`, and `bus_a` also
  feeding a reverb return, soloing `main` gives a `both` minus `upstream`
  difference of `0.988592` max sample delta and `0.206224` RMS delta (test
  `upstream_drops_the_return_that_both_keeps`).

### Routing toolbar, node actions and the connection card

Create a bus:

1. Type a name in the **New bus name** field, or leave it empty to take the
   first free `Bus N`.
2. Press **+ Bus** or **Enter**.

The new bus routes to master and becomes the selected node. Creating it is one
`add_bus` command and one undo entry. The toolbar holds only this action, so
its content does not change with the selection. To add a track, drop a preset
on the mixer: a track is a source, and the toolbar does not create one.

Select a connection by clicking an edge, or by focusing it and pressing
**Enter** or **Space**. The invisible hit stroke is 12 px wide, so you do not
have to hit the thin curve exactly. A press that starts on an edge selects it
and never starts a background pan. Selecting an edge also selects its source
node, so the inspector shows the channel that owns the edge. Clicking a node or
the graph background clears the edge selection.

Selecting an edge opens a connection card under the source node's controls in
the inspector column:

- **To** moves the selected connection. Depending on the edge, this is a
  track's exclusive main output (`set_track_output`), a send
  (`set_send_target`) or one bus route (`set_bus_routes`). A moved send keeps
  its level, tap and pan. The list leaves out targets that would duplicate an
  existing send from the same tap or route to the same target twice.
- A send edge shows its level in dB, its **PRE**/**POST** tap, its input pan
  and a remove button. Only channel taps can switch between **PRE** and
  **POST**; an auxiliary tap is fixed before the inserts and shows **AUX**.
- **Escape** leaves the card, **Delete** (or **Backspace**) removes the
  connection, and focus returns to the source node.

Next to the channel controls, a track can add a send to any bus that the tap
does not already feed, and a bus can add a route to master or to another bus.
Each is one command.

The **Delete bus** button sits in the **Bus actions** card under the channel
detail. A bus with no incoming edge is deleted at once. A bus that still
receives a track output, a send or a bus route is refused with an error that
names every reference. A confirmation card then shows what **Re-route &
delete** does:

- track outputs that pointed at the bus return to master;
- sends into the bus are dropped;
- buses that routed into it return to master, if that was their only route.

Nothing is left orphaned without notice. The confirmation runs one
`remove_bus` command with `reroute: true`.

The channel detail below the inspector keeps the per-send list, including the
auxiliary-source picker. For a CLAP or VST3 preset, the add-send row has a
source selector (**Main**, `out2`, `out3`, …) and an **AUX** button. The button
loads the instrument if needed and returns its declared number of stereo output
pairs. The selector then offers one entry for each pair after the main one. A
multi-output instrument keeps its main pair: **Main** is still `out1`.

Every control commits through the project's mutation and undo path once per
gesture. dB fields commit on change, not on each keystroke. Toggles commit on
click. A send, a route or an edge re-point is one command. A bus fader, mute or
solo edit is one `update_bus_mix` command and one undo entry.

## Latency compensation

A route is delayed by the latency its destination already carries, minus the
source's own:

```
delay(src -> dst) = latency(dst) - latency(src)       # never negative
```

`latency(track)` is the source's reported latency plus its insert chain.
`latency(bus)` is the accumulated arrival time at the bus input from its
sources. A source that feeds a later destination waits for that destination,
and not for the slowest path in the graph.

Direct routes and bus returns into master are the exception. Every path has to
arrive at master on the same sample, so these routes keep the global maximum as
their reference. That maximum is the smallest reference that aligns the mix
without advancing any path, and it is the value `pre_master_latency_samples`
reports to the renderers.

If a route's destination already carries more latency than the source, the
source cannot make up the difference. The plan does not clamp this silently. It
records a `LatencyDiagnostic { source, destination, delta }`, where `delta` is
`latency(source) - latency(destination)`. The render carries it as a warning,
and `AudioGraph::validate_latency_compensation()` passes it to a validator as a
typed error. The destination's own reference absorbs the difference, so the
master mix stays sample-aligned in either case.

Monitoring can use one of these compensation policies.

| Policy | Behaviour |
| --- | --- |
| `on` | compensate every route (default; a document without the key behaves this way) |
| `off` | leave this channel's output undelayed |
| `when_recording` | leave it undelayed only on a recording pass (`AudioGraph::set_recording`) |

The `off` and `when_recording` policies apply per source channel. When a
channel skips compensation, its sends and direct route are not delayed, so a
monitored recording path lines up with the timeline and not with the master
reference.

### Manual latency offset

The engine adds a signed sample offset to the reported latency.

```
effective(track) = reported(track) + latency_offset
delay(src -> dst) = max(0, latency(dst) - effective(src))
```

The offset is a calibration and does not add a delay. It tells the plan how
late the track really is, for example the round trip of an external instrument
or a plugin that reports the wrong number. The plan then removes exactly that
much delay from the route. A correct offset leaves the destination alignment
unchanged; a missing one shows up as a fixed sample shift.

The offset only redistributes delay the plan already applies. It is clamped to
`-reported <= offset <= min(destination_reference - reported)` over the track's
main-output routes. In that range every route's compensation stays inside
`[0, pre_master_latency_samples]`: no delay line grows, the master reference
does not move, and the render length does not change. A requested value outside
that range is clamped with one warning per track, and the readout reports both
numbers. Auxiliary plugin outputs bypass the track output, so they do not limit
the offset and do not receive it.

The offset is part of the declared latency, so it still applies when
`pdc=off` or `when_recording` drops the compensation; those passes do not delay
the route. `AudioGraph::latency_readout()` reports three parts per track:

- the reported latency;
- the requested and applied manual offset;
- for each destination, the reference it is compared against, the compensation
  applied there, and the diagnostic delta when there is one.

The GUI inspector shows this readout for the selected track through the
`track_latency_readout` command.
