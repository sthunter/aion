# Aion library

This is an Aion library: sounds and patterns are JavaScript files, and the
synths that make them ("engines") are SuperCollider files in `engines/`. You are
the coding agent. The user is also learning synthesis from the engines you
write.

```
aion.json          the pinned SuperCollider version, and settings
engines/*.scd      one engine per file: kick, snare, hat, bass
patterns/*.js      sounds, batches of sounds, and patterns
.cache/            compiled engines (ignored by Git, safe to delete)
exports/           exported WAVs (ignored by Git)
```

## The loop

Run these from the folder that holds `aion.json`. Start with `aion check --json`,
which opens no audio device.

1. Edit an engine or a `.js` file.
2. Check it. This compiles the engines that changed and compares every sound
   and pattern with their parameters:

   ```sh
   aion check
   ```

3. Fix what it reports, as `file:line: message`, and check again until it is ok.
4. List the engines with their parameter ranges, and every sound, batch and
   pattern with the values it ended up with:

   ```sh
   aion inspect
   ```

5. Export a file's sounds as WAVs. This makes no sound. Each sound becomes
   `exports/<sound>.wav`, replacing the file of an earlier export:

   ```sh
   aion export patterns/first.js
   ```

   Export refuses names that differ only in case or that the disk treats as
   the same file, such as `ß.wav` and `ss.wav` on most Macs. To rename a sound
   from `hit` to `Hit`, delete `hit.wav` first. This holds for patterns too.

6. Read what it reports for each sound: the length, the peak and any warnings,
   such as a sound that never ends or one that cancels out in mono.

7. Measure an export, to check it against what you meant to make:

   ```sh
   aion analyze exports/kick.wav
   ```

Name one sound (`kick`, `kicks-3`) or a whole batch (`kicks`) to export only
that. The default profile, `digitakt-1`, is 16-bit mono; `stereo` is 24-bit
stereo:

```sh
aion export patterns/first.js --sound kick
aion export patterns/first.js --sound kick --profile stereo
```

`--pattern` exports the file's pattern as one WAV, `exports/<file>-pattern.wav`,
as `exports/first-pattern.wav` here:

```sh
aion export patterns/first.js --pattern
aion export patterns/first.js --pattern --cycles 2
aion export patterns/first.js --pattern --tail-wrap
```

It holds one cycle, or as many as `--cycles` says from cycle 1 on, and then
what still rings, at most 10 seconds of it. With `--tail-wrap` it is exactly as
long as the cycles and what rings on is added to its start, so it loops. A
sound with `vary` differs between the cycles as it does when played. With
`digitakt-1`, a hit cuts off the last one on its track, as in the default
preview; with `stereo`, hits ring over each other as in `--preview stereo`.

Exports are normalized to `headroom_dbfs` in `aion.json`, -0.5 unless set, so
`amp` does not change how loud a WAV is. The end is cut where the sound stays
below -60 dBFS, at the latest 10 seconds after its release, or after its start
if it has no `duration`.

Analyze takes any 16-bit, 24-bit or 32-bit float WAV, mono or stereo, not only
exports. It reports, with these names under `--json`:

- `peak_dbfs`, `rms_dbfs`: the largest sample and the average level. A
  full-scale sine has an RMS of -3.01. An export's peak is the headroom, so use
  the `rendered_peak_dbfs` of the export to see how loud the engine is.
- `lufs`: loudness by ITU-R BS.1770, `null` if the file is shorter than 0.4 s or
  too quiet.
- `spectral_centroid_hz`: the mean frequency by power. Higher is brighter.
- `onsets`: the times in seconds where the level jumps up. A hit less than 6 dB
  louder than what still rings, or a slow fade-in, is missed.
- `dc_offset`: the mean sample, where 1 is full scale. It should be near 0.
- `tail_seconds`: from the peak until the sound stays 60 dB below it.
- `mono_loss_db`: the power lost in mono, `null` for a mono file. 0 is none, 3
  is unrelated channels, and channels that cancel out entirely give 120.

A measurement of silence is `null`.

The `digitakt-1` export is already mono, so to measure mono loss export with
`--profile stereo`, which replaces the same file.

The user listens with the play command. It loops the file's pattern through the
speakers until Ctrl-C, or plays one sound or batch now and after each save:

```sh
aion play patterns/first.js
aion play patterns/first.js --sound kick
aion play patterns/first.js --sound kick --once
aion play patterns/first.js --preview stereo
```

While it plays, it follows what is saved, so the user hears your edits at once:

- New values for the params of a `sound` apply to what sounds now and to later
  hits. A step that sets a param itself keeps its value.
- Any other change of the pattern, alone or together with params, starts at the
  next bar, in time. In the last quarter of a second before a bar line, that can
  be the bar after it. Cycles count from 1 again.
- A changed engine is compiled and plays from the next hit.
- After an error, it reports `file:line: message` and goes on with the last
  version that worked, until the file is fixed.

With `--sound`, each save plays the sound or batch from its start, and `--once`
ends it after the first time. A new `audio_device` in `aion.json` needs a restart,
and the option `--device <name>` of the play command uses another output without
changing that file. You can check and export while it plays. Ctrl-C stops it.

Tracks made with `midi` go to a MIDI port, such as a Digitakt on USB, together
with a clock at the pattern's tempo, start and stop. The name of the port is
`midi_device` in `aion.json`, or the option `--midi <name>` of the play command.
If it is missing or wrong, the error lists the ports that there are.

If MIDI and audio are not heard together, set `midi_offset_ms` in `aion.json`,
from -200 to 200: a positive number sends all MIDI later, a negative one earlier.
A change of the port or the offset needs a restart. With a negative offset, a save
has to come that much earlier to make the next bar.

The default preview, `digitakt`, is what the hardware does: mono, and a new hit
on a track cuts off the last one there. `stereo` lets hits ring over each other,
each for at most 10 seconds after its release, or after its start if it has no
`duration`.
Only play something when the user asks for it, as it makes sound and does not
end by itself, except with `--once`. If it reports clipping, lower `amp`. It
warns if an engine keeps sounding after its `gate` goes to 0.

In a terminal, the play command shows a pattern as a small grid that follows it.
Space pauses the pattern and Ctrl-C stops it, both without Enter. The marker
stays on the last step reached. Press Space again to resume on the next step.
If you change the steps during a pause, the new grid appears without a marker
until it starts at bar 1. The grid shows Aion's own clock. The output has a
delay that Aion does not know, which is long with AirPlay or Bluetooth, so the
sound comes, pauses and goes on later than it is shown.

The strip `Mix` below the grid shows how loud Aion's own sounds were together in
the last two seconds. With `--sound`, a single sound leaves such a strip from its
start on, until the next save plays it again. It is a coarse envelope for the eye:
the RMS of the louder channel in each 50 ms. The four heights start at -60,
-26, -17 and -10 dBFS for the mix, and -60, -45, -30 and -15 for one sound.
It is measured after the limiter and before muting, and has nothing of MIDI
devices in it. Only a terminal shows it, never `--json`, a line log, a batch or
`--once`. To measure a sound, export it and analyze the WAV.

It prints an ordinary line log when its output is redirected, with `--once`, with
a batch, when `TERM` is unset, `dumb` or `unknown`, or when stdin and stdout are
not both a terminal that runs it in the foreground and gives it the keys.
`--plain` asks for the line log in a terminal too. A line log and the JSON lines
read no input and have no terminal control codes.

To audition one sound without hearing it, and end by itself:

```text
AION_SILENT=1 aion play patterns/first.js --sound kick --once --json
```

A pattern loop, and a sound without `--once`, need an explicit stop: Ctrl-C or
`SIGTERM`. `AION_SILENT` only mutes the audio. The audio device is still opened,
and MIDI notes, clock, start and stop are still sent. To check a pattern without
any device, use `aion check`, or export it offline with `--pattern`. `--json` is no
permission to trigger external hardware: do that only when the user asks. A pause
sends MIDI Stop, and going on sends Continue. Whether a device follows is up to
it, and Aion cannot tell.

Add `--json` to read the result as a program. It prints one line:

```sh
aion check --json
aion inspect --json
aion export patterns/first.js --json
aion analyze exports/kick.wav --json
```

Only the play command prints more lines, one object each, while it plays. Each
has a `type`: `start`, `sound`, `bar`, `clip`, `reload`, `warning`, `error` or
`stop`. A `reload` says in `change` what a save changed: `parameter`,
`structural`, `engine`, or `none` when all is as it was, such as after an error.
Once it has started, only `stop` means that it ended, not `error`.

For the others, success is `{"ok": true, "result": ..., "diagnostics": [...]}`
with exit code 0. Failure is
`{"ok": false, "error": {"code": ..., "message": ...}, "diagnostics": [...]}`
with exit code 1, or 2 if the command line itself is wrong, where the code is
`usage`. The play command ends with the same exit codes, and 0 after Ctrl-C.
Each diagnostic has `file`, `line`, `message` and `severity`. If only some sounds
of an export fail, the others are still written: it counts as a failure, but has
a `result` too, where `failed` names the ones that are missing.

A passing check means the library is well formed, and an export without warnings
means that the WAV is usable. Neither tells you what anything sounds like, so do
not claim to know how a sound sounds.

## Engine contract

An engine is `engines/<name>.scd`. `aion check` enforces these rules:

- The file's last expression is a `SynthDef` called `<name>`.
- It has the controls `out`, `amp`, `seed`, `voice` and `gate`. Aion sets all of
  them but `amp`; sounds set `amp` and the other parameters.
- It calls `RandID.ir(voice)` and then `RandSeed.ir(1, seed)`, even if it has no
  noise. The first gives each voice that plays a random generator of its own, so
  that no other voice changes its noise. The second makes the noise the same
  every time. It has no other `RandID`, and no spec for `voice`: a parameter of
  the engine itself needs another name.
- It writes stereo audio with `Out.ar(out, ...)`.
- Each other control has a single number as its default and a spec in
  `metadata: (specs: (...))`, written `[min, max, warp, step, default, units]`.
  A spec for `amp` is optional.
- Both ends of a spec are finite, and the default lies between them. The warp is
  `\lin`, `\exp`, `\amp`, `\db`, `\sin`, `\cos` or a curve number.

Keep these too, though `aion check` cannot test them:

- Give `voice` the default 0, and put `RandID.ir` and `RandSeed.ir` before any
  noise.
- When `gate` goes to 0, fade out in 5 ms and free the voice:
  `EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2)`.
- End without the gate as well: some envelope has `doneAction: 2`, and it is the
  longest one. A sound with no `duration` rings until the engine ends it, and
  its export warns if that takes over 10 seconds.
- Keep left and right alike enough to survive in mono, which is their average.
- With `\exp`, keep both ends of the range above 0.

### How to write an engine

The user learns synthesis by reading engines, so write every new one like the
starter engines:

- Keep it short.
- Put the stages in signal-flow order: sources, then what shapes them, then the
  gate and the output.
- Comment **every stage of the signal path** in plain language: what it does to
  the sound, and what to try changing. Explain a term such as "resonance" the
  first time you use it.
- Keep the comments true when you change the code.

A complete example, to be saved as `engines/tom.scd`:

```supercollider
// Tom: a tone that bends down a little, with some noise for the skin.
(
SynthDef(\tom, { |out = 0, amp = 0.7, seed = 0, voice = 0, gate = 1,
	freq = 110, bend = 0.5, decay = 0.35, skin = 0.15|
	var pitch, tone, hiss, sig;

	// Gives this voice noise of its own, whatever else plays, and makes it the
	// same every time for the same seed.
	RandID.ir(voice);
	RandSeed.ir(1, seed);

	// 1. Pitch envelope: starts a bit above freq and settles, like a struck skin.
	//    Try: bend 0 for a steady note, 2 for a laser-like "pew".
	pitch = freq * (1 + (bend * EnvGen.ar(Env.perc(0, 0.08))));

	// 2. Tone: a triangle wave, a sine with a few soft overtones.
	//    Try: SinOsc.ar(pitch) for a rounder tom.
	tone = LFTri.ar(pitch);

	// 3. Skin: low-pass filtered noise, which removes the harsh highs.
	//    Try: a higher filter frequency for a brighter slap.
	hiss = LPF.ar(WhiteNoise.ar, 3000) * skin;

	// 4. Amplitude envelope: how long the drum rings. The voice ends with it.
	//    Try: decay 0.1 for a dry tom, 1 for a floor tom that booms.
	sig = (tone + hiss) * EnvGen.ar(Env.perc(0.001, decay), doneAction: 2);

	// 5. Gate: fades out in 5 ms and ends the voice when gate goes to 0.
	sig = sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2);

	// 6. Output: the level, copied to left and right.
	Out.ar(out, (sig * amp) ! 2);
}, metadata: (specs: (
	freq: [50, 400, \exp, 0, 110, "Hz"],
	bend: [0, 2, \lin, 0, 0.5, "x"],
	decay: [0.05, 2, \exp, 0, 0.35, "s"],
	skin: [0, 1, \lin, 0, 0.15]
)))
)
```

## JavaScript API

`sound`, `midi`, `pattern` and `rng` are globals.

- `sound(engine, params = {}, options = {})` makes a sound. `params` are numbers
  inside the engine's ranges. `options`:
  - `duration`: seconds until the gate goes to 0. Without it the sound rings
    until the engine ends it.
  - `seed`: a whole number, default 0. Another seed gives other noise.
  - `vary`: `true` changes the noise on each pattern cycle. Default `false`.
- `sound(...).play(steps)` makes a track. Steps are 16th notes. `steps` is a
  string of `x` (hit), `-` (tie) and `.` (rest), ignoring whitespace and `|`, or an array
  holding `null` for a rest and an object of params for a hit. A track shorter
  than the pattern repeats.
- For a sound, `play(string, symbols)` maps each character in the dictionary
  to a hit object, just like an array entry. Keys are case-sensitive. The
  characters `x`, `.`, whitespace, `|` and `-` are reserved.
- `midi(channel, { note = 60 })` makes a MIDI voice, used like a sound:
  `midi(1).play("x...")`. Channels are 1 to 16. In an array, a hit can set `note`
  (0 to 127) and `velocity` (1 to 127, 100 if not set), as in
  `[{ velocity: 60 }, null]`. Each note lasts for a 16th. Exports leave MIDI
  tracks out and say so. A MIDI voice is not a sound, so it cannot be exported or
  be part of a batch.
- `pattern(options, tracks)` makes a pattern. `options`: `bpm` (1 to 1000,
  required), `bars` (1 to 256, default 1), `swing` (50 to 80, default 50 which
  is straight) and `seed` (default 0).
- `rng(seed)` returns a function that gives numbers from 0 up to 1, the same
  series for the same seed.

On an engine with `freq` and no `note` parameter, a sound or hit can set
`note: "F1"` in place of `freq: 43.65`. Use A to G, an optional `#` or `b`,
then the octave. A4 is 440 Hz in twelve-tone equal temperament. A hit can
override the sound using either form. Use only one form per object.

Set `duration` on an array hit or a symbol to release that hit after a
positive number of seconds. The next hit inherits the sound's duration.
If the engine has a parameter named `duration`, it keeps that meaning.
Use `gate` for seconds on that hit, as in `{ duration: 2, gate: 0.1 }`.

Here the uppercase hit plays an octave higher with a shorter gate and a higher cutoff.
The four steps repeat across the bar.

```js
const bass = sound("bass", {}, { duration: 0.2 })
export default pattern({ bpm: 120 }, [
  bass.play(".fF.", { f: { note: "F1" }, F: { note: "F2", cutoff: 470, duration: 0.08 } }),
])
```

Use a template literal to put each bar on its own line. The `|` marks are
only for reading. Set `bars` explicitly. The hat repeats every seven steps,
so its first three hits fall on steps 1, 8 and 15, then step 6 of bar two.

```js
export default pattern({ bpm: 120, bars: 4, swing: 60 }, [
  sound("kick").play(`
    | x... x... x... x... |
    | x... x... x... x..x |
    | x... x... x... x... |
    | x... x... x..x x... |
  `),
  sound("hat").play("x......"),
])
```

A dash holds the previous sound through that step without another attack.
It must follow a hit or another dash. The last dash sets the release at the
next swung step boundary, overriding seconds on the sound or hit. At 120 BPM,
`f---` holds for half a second. A gate cannot keep an engine sounding after
its own envelope ends, so this four-bar bassline sets a longer decay.

```js
const bass = sound("bass", { decay: 1 }, { duration: 0.08 })
export default pattern({ bpm: 120, bars: 4, swing: 60 }, [
  bass.play(`
    | f--- .... ..c. f... |
    | f--. ...c .a-- .... |
    | a--- .... ..c. a... |
    | c--. ...a .... f--- |
  `, { f: { note: "F1" }, a: { note: "Ab1" }, c: { note: "C2" } }),
])
```

What a file exports:

- a named sound is a sound, called by the export's name;
- a named array of sounds is a batch, its sounds called `name-1`, `name-2`, ...;
- the default export is the file's pattern.

Files can import other `.js` files of the library by relative path. They have no
network, clock or other file access, and must finish within 2 seconds and 64 MB.

```js
import { kick } from "./first.js"

export const openHat = sound("hat", { decay: 0.5 }, { seed: 3, vary: true })

export default pattern({ bpm: 128, bars: 2, swing: 56, seed: 1 }, [
  kick.play("x... x... x... x..."),
  openHat.play(".... ...x"),
  sound("bass", { note: "F1" }, { duration: 0.25 }).play([
    null, null, {}, null, null, null, { note: "Gb1", res: 0.7 }, null,
  ]),
])
```

## Exploring a sound

Start by asking what the user wants the sound to feel like and where it sits in
the track. Generate a batch from ranges, let the user listen and choose, then
narrow the ranges. When you ask for feedback, name what changed and ask two or
three concrete listening questions (for example, whether the attack hits hard
enough, whether the tail feels too long, or which variants stand out). Do not
narrow a batch or call a sound finished until the user has heard it.

Start wide. Pick random values with `rng`, so that the batch is the same each
time it is read. Spread frequencies and times with `spread`, which gives low
values as much room as high ones:

```js
const random = rng(1)
const between = (low, high) => low + random() * (high - low)
const spread = (low, high) => low * (high / low) ** random()

export const kicks = Array.from({ length: 16 }, () =>
  sound("kick", {
    freq: spread(35, 90),
    sweep: between(1, 8),
    decay: spread(0.1, 1.2),
    drive: spread(1, 6),
  }),
)
```

`aion inspect` shows the values of `kicks-1` to `kicks-16`. When the user names
the ones they like, shrink each range around those values, keep what they agree
on fixed, and change the seed:

```js
const random = rng(2)
const between = (low, high) => low + random() * (high - low)
const spread = (low, high) => low * (high / low) ** random()

export const kicksNarrow = Array.from({ length: 8 }, () =>
  sound("kick", {
    freq: spread(45, 55),
    sweep: between(3, 4),
    decay: spread(0.3, 0.5),
    drive: 2,
  }),
)
```

Once one is right, copy its values into a named sound.

## Updating this guide

Aion never rewrites an existing library when you update the CLI. To pull in
updated instructions, command docs, or starter rules while keeping your own
notes and settings:

1. Create a fresh temporary library with the `init` command in a disposable
   folder outside this library (for example `/tmp/aion-fresh`).
2. Compare this library's `AGENTS.md` against the fresh copy with `diff -u`
   (for example `diff -u AGENTS.md /tmp/aion-fresh/AGENTS.md`).
3. Merge in the updated command, API, or engine contract sections you want,
   keeping any local conventions, sound notes, or workflow rules you added.
4. If you also compare starter files in `engines/` or `patterns/`, leave your
   own sounds, patterns, and `aion.json` version pins (`sc_version`) and device
   settings untouched.
5. Run `aion check` from this library root, then delete the temporary folder.
