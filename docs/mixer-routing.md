# Mixer routing

Start with a piano and a reverb return. Keep the dry signal on master, and send a quarter of the signal amplitude to the room. Turn down the room to change the wet balance for every instrument that feeds it.

```ocp
@preset piano | source: soundfont, program: 0
@clip chords
  - keys | preset: piano, vol: -3dB, routes: [master, room: 25%]
    @0 [C4 E4 G4] w mp
@track "Keys"
  clip: chords [1:1 - 2:1]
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

When a route uses a plugin output name that has yet to be verified, start playback with the plugin installed and reopen the picker. Playback prepares the output layout for the current document.

## Route controls

```ocp
@bus keys | routes: [master, room: {level: -6dB, tap: pre_fx, pan: 0.2}]
@bus room | routes: [master]
```

| Key | Meaning | Default |
|---|---|---|
| `level:` | Gain in dB or linear percent. `room: 25%` is a short form | 0dB |
| `tap:` | `post` follows the fader. `pre` takes the signal after inserts but before the fader. `pre_fx` takes it before inserts | `post` |
| `pan:` | Balance from −1 to 1 on this route | Center |
| `layout:` | A declared layout map | Source layout |
| `scope:` | `all` or `placement(name)` for a sidechain on a clip's output insert | `all` |
| `name:` | Distinguish parallel paths to the same destination | None |

A pre-insert tap still includes upstream processing. Two full-level paths to the same destination can add 6dB for identical signals. Name parallel routes and leave headroom. Avoid cycles, including a path that returns through another bus. Use `mute` to silence a bus in the project. Solo is a preview control.

## Sidechains

The kick below goes to master and to the detector of the bass compressor. The detector receives the kick without adding it to the bass audio. The label `duck` keeps the route attached to that compressor when you insert another effect ahead of it.

```ocp
@preset low | source: soundfont, program: 33
@preset kit | source: soundfont, program: 0
@clip groove
  - kick | preset: kit, ch: 10, routes: [master, bass.fx(duck).sidechain1]
    @0 C2 8th f
    @2 C2 8th f
  - bass | preset: low, routes: [bass]
    @0 C2 w mf
@track "Rhythm"
  clip: groove [1:1 - 2:1]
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

A mono send at hard left produces `√2` (about +3.01 dB) on the left and `0.0`
on the right, matching the total power of a center send. A stereo send at
`−0.5` produces `(1.0, 0.5)`.

## Solo behavior

When soloing a channel or bus during preview, OpenCompose keeps its musical
routing audible rather than isolating a silent node:

- **Soloing a channel** keeps its output bus and both pre-fader and post-fader
  sends audible, along with the bus returns carrying that channel.
- **Soloing a bus** keeps every channel and upstream bus feeding it audible, as
  well as its route to master. Preview defaults to bidirectional (`both`) solo
  scope, which also keeps side returns hanging off upstream buses; `upstream`
  scope keeps only the direct feeds and drops those side returns.
- **Mute always wins over solo:** a muted bus stays silent even while soloed.
- **Solo-safe channels** remain audible when another channel is soloed, along
  with their bus returns.

For editing buses, incoming streams, sends, and sidechains in the desktop app,
see [Mixer](manual/gui.md#mixer).

## Latency compensation

OpenCompose automatically compensates for plugin and effect lookahead latency
along every route so parallel signals arrive sample-aligned at their
destination:

```
delay(src -> dst) = latency(dst) - latency(src)       # never negative
```

Each source's latency is its instrument latency plus its insert chain; a bus's
latency is the accumulated arrival time of its inputs. All direct routes and
bus returns into **Master** align to the longest path in the mix so no signal
is dropped or advanced. If a route's destination already carries more latency
than a source can make up, the renderer reports a latency warning while keeping
the master mix aligned.

For live monitoring, latency compensation supports three policies:

| Policy | Behavior |
| --- | --- |
| `on` | Compensate every route (default) |
| `off` | Leave this channel's output undelayed |
| `when_recording` | Leave it undelayed only while recording |

When a channel skips compensation, its sends and direct output are not delayed,
so a monitored recording path aligns with the timeline rather than the master
delay reference.

### Manual latency offset

You can apply a signed sample offset (`latency_offset`) to calibrate an external
instrument's round-trip latency or a plugin that reports an inaccurate latency:

```
effective(track) = reported(track) + latency_offset
delay(src -> dst) = max(0, latency(dst) - effective(src))
```

The offset redistributes delay already present in the mix rather than adding
extra latency, and is clamped to the available headroom on the channel's main
output routes (reporting a warning if a requested offset exceeds that range).
Auxiliary plugin outputs bypass the main channel output and are unaffected by
the offset. For engine-level latency diagnostics and API details, see
[oc-engine](components/oc-engine.md).
