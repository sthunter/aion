# aion
Git-native SuperCollider synth engine, pattern player, and Digitakt sample exporter

Sounds and patterns are JavaScript files, and the synths that make them
("engines") are SuperCollider files. You set a sound's parameters, hear it change
on save in a playing pattern, and export the ones worth keeping as Digitakt WAVs.
All of it is plain text that you can keep in Git.

## Install

Aion runs on macOS, with [SuperCollider](https://supercollider.github.io) 3.14.1
and a Rust toolchain:

```sh
brew install --cask supercollider
cargo install --path crates/cli
```

Aion looks for SuperCollider in `sc_path` in `aion.json`, then in `AION_SC_DIR`,
then in `PATH`, then in `/Applications/SuperCollider.app`.

## Start a library

```sh
aion init my-sounds
cd my-sounds
aion check
aion play patterns/first.js
```

`init` takes a new or empty directory, and writes four engines, the pattern
`patterns/first.js`, `aion.json` and `AGENTS.md`. The last one tells you, or a
coding agent, how to write sounds, patterns and engines.

While it plays, edit `patterns/first.js` and save. A new parameter value is heard
at once, new steps from the next bar. A mistake is reported as
`file:line: message` and what played before goes on. In another terminal, export a
sound as it is now, then press Ctrl-C in the first one to stop:

```sh
aion export patterns/first.js --sound kick
```

## Commands

Apart from `init`, run them from the folder that holds `aion.json`; `analyze`
needs no library.

| Command | What it does |
| --- | --- |
| `aion init <dir>` | Make a new library |
| `aion check` | Compile changed engines and check every sound and pattern |
| `aion inspect` | List the engines' parameters, and what each `.js` file holds |
| `aion export <file.js>` | Render the file's sounds to `exports/`; `--sound <name>` for one sound or batch, `--profile stereo` for 24-bit stereo |
| `aion export <file.js> --pattern` | Render the pattern to one WAV; `--cycles <n>`, `--tail-wrap` for a loop |
| `aion play <file.js>` | Loop the pattern until Ctrl-C; `--sound <name>`, `--once`, `--plain`, `--preview stereo`, `--device <name>`, `--midi <name>` |
| `aion analyze <file.wav>` | Measure a WAV: levels, loudness, brightness, onsets and more |

Only `play` uses the audio device, and the others work while it runs.
Playback follows the sample rate of the selected output (including a 44.1 kHz
AirPlay output). Sound and pattern exports always use 48 kHz. Set
`AION_SILENT=1` to play without being heard.

### The grid

In a terminal, `aion play patterns/first.js` shows one bar of the pattern below
the shell's own output, and follows it:

```text
relay.js    126 BPM    swing 54%    bar 1/4    loop 3
                    ^
01 kick   ■··· ■··· ■··· ■···
02 snare  ···· ■··· ···· ■···
Playing   Space pause    Ctrl-C stop
```

| Key | What it does |
| --- | --- |
| Space | Pause, and go on from the same step |
| Ctrl-C | Stop |
| Ctrl-Z | Suspend `aion`, as with any program; `fg` brings it back |

Keys work without Enter, and only while `aion` runs in the foreground. Aion sends
what it plays a little ahead, so a pause begins a fraction of a second later, at
the next step that nothing was sent for. Until then it says `Pausing`, and then
`Paused`. You can save while it is paused: new parameters are heard when it goes
on, and new steps then start at bar 1.

Ctrl-Z stops `aion` but not what is sounding. A synth voice or MIDI note that is
held at that moment goes on until `fg`, and a MIDI device gets no Stop. To avoid
that, press Space first, and Ctrl-Z once it says `Paused`. With a positive
`midi_offset_ms`, wait that much longer, as MIDI notes and Stop are sent later by
that.

The caret and the state show where Aion's own clock is, and that is also what
Space acts on. What you hear comes later, by the delay of the output. That is
little for built-in speakers, but AirPlay or Bluetooth can go on sounding for a
moment after it says `Paused`, and be as late when it goes on. Aion does not know
that delay and does not make up for it. After you save new steps, it says
`Reload pending` and keeps the old ones until the bar in which the new ones
start. After a mistake, the full message is printed above the grid, and a line
below it says what is wrong until that is mended. Ctrl-C takes the grid away and
leaves the messages and one line about the end.

It is an ordinary part of the terminal's text: you can scroll back, and a slow
terminal skips frames without holding up the beat. While it shows, the terminal
does not show what you type. Aion puts its settings back when it ends or is
suspended, also after an error. Only a program that is killed with `kill -9` or
crashes cannot do that; `stty sane` then does.

If Aion cannot read keys from the terminal, you get the line log that `--plain`
asks for, with Ctrl-C and without Space.

### Colors

The interactive player has one palette for all your libraries. To change it,
make `theme.json` in `$XDG_CONFIG_HOME/aion/` if that variable holds an absolute
path, otherwise in `~/.config/aion/`. Aion never makes it. This is the built-in
palette:

```json
{
  "playhead": "#76B8FF",
  "visualizer": "#C0B5FF",
  "error": "#FF91C9",
  "success": "#60E5B9"
}
```

| Role | What it colors |
| --- | --- |
| `playhead` | The caret and the current step of each track |
| `visualizer` | The history of audio levels |
| `error` | Failures and clipping |
| `success` | A save that was loaded |

Give only the roles you want to change, each as `#RRGGBB`. The file is read
when `aion play` starts, so start it again after an edit. To go back to the
built-in colors, delete the file, or one line of it for one role. If it cannot
be read, or holds anything else, you get one warning and the built-in colors,
and it plays on.

A terminal with true color (`COLORTERM=truecolor` or `24bit`) shows these exact
colors, and others show the closest of their 256 or 16. Ordinary text and the
background stay those of your terminal. `NO_COLOR` turns the colors off, and
what they mark is still shown in text. `--plain`, `--json` and pipes never read
the file.

## For programs

Every command takes `--json`. All but `play` print one line:

```json
{"ok": true, "result": {}, "diagnostics": []}
{"ok": false, "error": {"code": "check_failed", "message": "found 1 problem"}, "diagnostics": [{"file": "engines/kick.scd", "line": 16, "message": "Variable 'pitchy' not defined.", "severity": "error"}]}
```

An export in which only some sounds fail has both `error` and `result`. `play`
prints one object per line as things happen, each with a `type`, its errors and
help too. `AGENTS.md` in a library describes them.

`aion play` picks its output once, when it starts, and `AION_SILENT` has no part
in that:

- `--json` gives the JSON lines, whatever else is given.
- Otherwise `--plain` gives an ordinary line log, in a terminal too. You get one
  as well with `--sound`, when `TERM` is unset, `dumb` or `unknown`, and unless
  stdin and stdout are both a terminal that runs `aion` in the foreground.
- Otherwise a pattern shows as a grid, and Space pauses it. If keys cannot be
  read from the terminal, you get the line log.
- A line log and the JSON lines read no input, leave the terminal as it was and
  have no terminal control codes.

A program or coding agent should start with `aion check --json`. To audition one
sound without hearing it, and end by itself:

```sh
AION_SILENT=1 aion play patterns/first.js --sound kick --once --json
```

A pattern loop, and a sound without `--once`, play until they are stopped, with
Ctrl-C or `SIGTERM`. `AION_SILENT` only mutes the audio: the audio device is
still opened, and MIDI notes, clock, start and stop are still sent. To check a
pattern without any device, use `aion check` or
`aion export <file.js> --pattern`. `--json` is no permission to trigger external
hardware. Only the grid can be paused, so a program stops a pattern and starts it
again.

| Exit code | Meaning |
| --- | --- |
| 0 | It worked; `play` ended by itself or was stopped with Ctrl-C |
| 1 | It failed |
| 2 | The command line was wrong (`usage`) |

## Playing a Digitakt over USB

A pattern can play the Digitakt's own samples along with Aion's sounds:

```js
const dtKick = midi(1)

export default pattern({ bpm: 128 }, [
  dtKick.play("x... x... x... x..."),
  bass.play("x..x ..x. x..x ...."),
])
```

`midi(1)` is audio track 1 of the Digitakt. The menu names below are from the
Digitakt User Manual for OS 1.54.

1. Connect the Digitakt to the Mac with a USB cable.
2. On the Digitakt, press [SETTINGS] and set:

   | Menu | Setting |
   | --- | --- |
   | SYSTEM > USB CONFIG | USB MIDI, or USB AUDIO/MIDI to use its audio over USB too |
   | MIDI CONFIG > PORT CONFIG | INPUT FROM: USB or MIDI+USB; RECEIVE NOTES: on |
   | MIDI CONFIG > SYNC | CLOCK RECEIVE: on; TRANSPORT RECEIVE: on |
   | MIDI CONFIG > CHANNELS | TRACK 1–8: channels 1–8, which is the default |

   Set them all, as the manual does not say which are on in a new project.
3. Find the name of the port. Playing a pattern with a MIDI track without a port,
   or with a wrong name, lists the ports that there are:

   ```sh
   aion play patterns/first.js --midi "?"
   ```

4. Put the name in `aion.json`, or give it with `--midi` each time:

   ```json
   {
     "sc_version": "3.14.1",
     "midi_device": "Elektron Digitakt"
   }
   ```

5. Select an empty pattern on the Digitakt. Aion also starts and stops its
   sequencer, so any trigs in its own pattern play along.
6. Run `aion play patterns/first.js`.

Notes: 60 is the default and should play a sample at its original pitch, with
TUNE at 0. The Digitakt calls it C5. It plays notes 12 to 84, so 48 is an octave
lower and 72 an octave higher.

If the Digitakt is heard before or after Aion's sounds, set `midi_offset_ms` in
`aion.json`, from -200 to 200. A positive number sends all MIDI later, and a
negative one sends it earlier. Start `aion play` again after changing it.

When a pattern is paused with Space, Aion ends its notes, sends MIDI Stop and
then no more clock. When the same pattern goes on, Aion sends Continue and the
clock pulse that comes next. It sends Start only for a pattern that plays from
its beginning, such as one that you saved during the pause. So a sequencer that
follows Aion has to honor Continue to go on from its own position. One that takes
it for Start, or ignores it, is out of step from then on. MIDI devices do not
answer these messages, so Aion cannot tell whether one was followed.
