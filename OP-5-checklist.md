# OP-5: try the inline player by hand

The last step of PLAN-6. Manual tests are complete. See Result for the
listening observations and terminal display issues.

`shogen show OP-5` has the original criteria.

## Record

| | |
| --- | --- |
| Dates | 2026-12-28 to 2026-12-29 |
| Terminal app and version | Integrated harness terminal, version unconfirmed |
| Audio output | External Headphones at setup. Confirmed the starter groove through Elektron Digitakt USB stereo at 48 kHz and studio speakers. |
| Digitakt model and OS version | Digitakt MKI, OS version unconfirmed |
| Delay or missed steps | Pause sounded accurate. Holding the marker on the last step felt better on retest. No missed steps confirmed. |

The checkboxes below are for the listening session and the actual terminal.
The separate muted checks are recorded under Result.

## 1. Set up

Set a comfortable volume first: this is not muted.

```bash
cargo install --path ~/projects/aion/crates/cli
```

```bash
aion init ~/aion-op5
```

## 2. The grid

Open `~/aion-op5/patterns/first.js` in your editor, with the terminal beside it.

```bash
cd ~/aion-op5 && aion play patterns/first.js
```

- [x] The playhead follows what you hear, and you can read it without relying on
      color.
- [x] The `Mix` strip moves with the sound.
- [x] **Break a step:** change an `x` to `?` and save. The old pattern keeps
      playing, and the grid says what is wrong.
- [x] **Fix it** and save. The grid says that the save was loaded.
- [x] **Pause, save, resume:** press Space, change a step, save, and press Space
      again. It is always clear which pattern is playing. New steps start at bar 1.
- [x] Pausing and resuming sound clean, with no click, burst or hanging note.
- [x] **Resize:** shrink the window, down to one line if you can, then enlarge it.
- [x] **Exit:** press Ctrl-C and type a command. Typing, the cursor and scrollback
      are normal.

If the strip shows `.`, `:`, `*` and `#` instead of Braille dots, the terminal has
no UTF-8 locale, or a Chinese, Japanese or Korean one.

## 3. The shape of one sound

```bash
cd ~/aion-op5 && aion play patterns/first.js --sound kick
```

- [x] Let the kick finish. Its shape stays on screen.
- [x] Change the kick's `decay` from `0.35` to `0.8` and save. The new shape is
      clearly longer.

Let each sound finish before you save. Otherwise the end of the old one can show
up at the start of the new shape (#579).

## 4. Colors

This uses a temporary theme with an orange level strip. It does not touch
`~/.config/aion`.

```bash
mkdir -p ~/aion-op5/tmp-config/aion && echo '{"visualizer":"#FFB000"}' > ~/aion-op5/tmp-config/aion/theme.json
```

```bash
cd ~/aion-op5 && XDG_CONFIG_HOME=~/aion-op5/tmp-config aion play patterns/first.js
```

```bash
cd ~/aion-op5 && XDG_CONFIG_HOME=~/aion-op5/tmp-config aion play patterns/first.js --sound kick
```

- [x] The strip is orange in both, and nothing else has changed color.
- [x] **Clipping** — On a muted run of the starter grid, duplicate the
      `kick.play(...)` line and set the kick's `amp` to `1.0`. Look for a
      separate `Clipping` message. Remove the duplicate and restore `0.55`
      before playing aloud. Values above `1.0` cause a validation error.

```bash
cd ~/aion-op5 && AION_SILENT=1 XDG_CONFIG_HOME=~/aion-op5/tmp-config aion play patterns/first.js
```

In Ghostty, Kitty or Alacritty, a color that is only roughly right may mean that
`COLORTERM` is not set (#488).

## 5. The Digitakt

### Set it up

Connect it over USB, then press [SETTINGS]. The menu names are from the manual for
OS 1.54.

| Menu | Setting |
| --- | --- |
| SYSTEM > USB CONFIG | USB MIDI, or USB AUDIO/MIDI |
| MIDI CONFIG > PORT CONFIG | INPUT FROM: USB or MIDI+USB; RECEIVE NOTES: on |
| MIDI CONFIG > SYNC | CLOCK RECEIVE: on; TRANSPORT RECEIVE: on |
| MIDI CONFIG > CHANNELS | TRACK 1–8: channels 1–8 (the default) |

Use A01 in the AION project. Leave its sequencer empty for the first test.
Audition the tom on track 3 and check that TRACK 3 receives on channel 3.

### Make the test pattern

Save this as `~/aion-op5/patterns/op5.js`. Aion's kick marks beat 1, and the
Digitakt plays all four beats with beat 1 an octave higher.

```js
// OP-5: a downbeat that is easy to pick out, on Aion and on the Digitakt.
export const kick = sound("kick", { decay: 0.35, amp: 0.55 })
export const hat = sound("hat", { amp: 0.25 })

const dt = midi(3) // Digitakt tom on track 3, using its default MIDI channel

export default pattern({ bpm: 100 }, [
  kick.play("x... .... .... ...."),
  hat.play("..x. ..x. ..x. ..x."),
  // Beat 1 is an octave higher than the others.
  dt.play([
    { note: 72 }, null, null, null, {}, null, null, null,
    {}, null, null, null, {}, null, null, null,
  ]),
])
```

### Find the port

This prints the port names and exits, because no port is called `?`:

```bash
cd ~/aion-op5 && aion play patterns/op5.js --midi "?"
```

### Play

Replace `Elektron Digitakt` if your port has another name:

```bash
cd ~/aion-op5 && aion play patterns/op5.js --device "Elektron Digitakt" --midi "Elektron Digitakt"
```

- [x] The Digitakt's high note lands on Aion's kick. If it is early or late, set
      `midi_offset_ms` in `aion.json` (-200 to 200; positive sends MIDI later),
      start again and write the value down.
- [x] **Pause mid-bar and resume, twice.** Both go on together, and the high note
      still lands on the kick.
- [x] **Its own sequencer keeps its place:** put one trig on step 1 of another
      Digitakt track, then pause and resume mid-bar again. That trig still lands on
      Aion's kick. This is the real test of Continue, because Aion's own notes
      would line up even if the sequencer had started over.
- [x] While paused, the Digitakt's sequencer stays stopped.
- [x] **Ctrl-C** stops it and leaves no held note. Try it while playing and while
      paused.

If the sequencer starts over after a resume, it did not follow Continue. Write that
down as a limitation of the device.

## Known problems

None of these need reporting again.

| What | Until it is fixed | Where |
| --- | --- | --- |
| Ctrl-Z leaves notes sounding | Press Space first and wait for `Paused`. With a positive `midi_offset_ms`, wait that much longer | T-65 |
| Ctrl-\ leaves `scsynth` running and can show a crash dialog for SuperCollider | Use Ctrl-C | T-63 |
| macOS sometimes refuses Aion a MIDI connection | Restart Aion | T-62 |
| The playhead can jump back slightly after a stall | | #494 |
| The shape of a sound is wrong after Ctrl-Z and `fg` | Play the sound again | #578 |

SuperCollider appearing and closing for a moment is normal: Aion starts it to
compile the sounds.

## Result

- [x] Manual checks completed. Two display issues are recorded below.

The integrated terminal showed cursor flicker over the filename and swing
value during playback. In muted tests, the invalid-edit status omitted
`Playing last valid pattern` at 80 and 132 columns. No Digitakt-specific
limitation was observed during these tests.

Notes:

- On A01 at 100 BPM, Aion's USB audio and the Digitakt's track 3 tom
  were both audible. The high tom sounded aligned with the kick on beat 1.
  Left `midi_offset_ms` at its default of 0 ms.
- Two mid-bar pauses and resumes sounded in sync with no clicks or hanging
  notes. In a separate MIDI Continue test, the Digitakt's track 2 snare on
  step 1 of A01 stayed aligned with Aion's kick after a mid-bar pause and resume.
- The Digitakt stayed stopped during the pause. Ctrl-C stopped playback
  cleanly both while playing and while paused, with no hanging notes.
- macOS detected the Digitakt MKI over USB. CoreMIDI listed the destination
  as `Elektron Digitakt`. No MIDI messages were sent during discovery.
  After selecting USB AUDIO/MIDI, macOS listed the same name for audio
  and MIDI. The default audio output remained Mac mini Speakers.
- In the single-kick audition, the orange trace stayed visible after the
  sound ended at the original decay of 0.35. Saving a decay of 0.8 replayed
  the kick automatically and produced a noticeably longer orange trace.
- The muted grid showed the orange Mix strip, blue playhead and `Muted`
  status. The previous single-sound audition was suspended and was stopped
  before testing clipping.
- The pink `Clipping` warning was visible beside the orange strip on the
  second run. Restored one kick at `amp: 0.55` with `decay: 0.8`.
  All three patterns passed `aion check`.
- Live edit in the integrated terminal: the line 6 error appeared while
  `pause.js` was playing. Restoring the kick cleared the error and briefly
  showed `Reloaded`. The groove continued uninterrupted throughout.
- Paused save in `pause.js`: reduced the kick from two hits per beat to one
  and left the hats unchanged. Playback resumed cleanly from the first kick.
- Grid: chose bold bullets (`•`), dim rests (`·`), one space between steps and
  three between beats. Installed and checked with the starter groove muted.
- Mix: hard to relate the movement to the starter groove by ear. In a separate
  muted 80×24 terminal run, a kick alone made a clear pulse moving right to
  left. In one two-second frame of the full groove, 31 of 40 columns reached
  the top two heights.
- Installed the downward marker (`▾`) and the preferred Mix scale. The new
  thresholds of -60, -26, -17 and -10 dBFS put 8 of 40 columns in the top
  two heights versus 31 before, measured on the same two seconds.
- Headphone retest in the integrated terminal with `NO_COLOR=1` and
  `patterns/mix.js` at 60 BPM. The kick and both hats were easy to pick out
  on the Mix strip, and the monochrome playhead was clear. Cursor flicker
  appeared over the filename and swing value. The experimental redraw change
  did not resolve it and was reverted. Leaving this as a minor visual issue.
- After reconnecting External Headphones, the installed player showed the
  moving Mix strip again in both a muted test and the integrated terminal.
- The original Digitakt project was saved separately. The combined audio
  and MIDI tests used A01 in the AION project.

### Muted checks with the installed release

These ran in a pseudo-terminal with a disposable copy of the starter library.

- [x] Monochrome marker, moving grid and Mix strip. The invalid kick step
      showed the file, line 13 and `?`. The old grid continued into the
      next loop. Restoring the step showed `Reloaded`.
- [x] Paused in bar 2 of a two-bar version. The changed grid said it would
      start at bar 1 on resume, then did so.
- [x] Resized to one line and back. Ctrl-C returned to an interactive shell
      with command echo and output working.
- [x] Held kick trace grew from four to nine occupied Braille cells when
      decay changed from 0.35 to 0.8. Both spans stayed at two seconds.
- [x] Both strips used the orange theme code. The marker stayed blue.
      Two overlapping kicks at 1.0 showed a separate clipping warning.

At 80 columns the invalid step message ends in `(aion check)`. The explicit
`Playing last valid pattern` text was missing at 80 and 132 columns and
visible at 180. The moving grid still showed the old pattern.

### Optional pause timing retest

The revised marker felt better on the listening retest. The two exercises
below are for reproducing the timing check independently of OP-5.

Initial listening result: the audio seemed to pause accurately. The original
marker advanced to the next step to play, which made the pause look late.

Before the change, four muted trials with Space during step 2 of the starter held at step 3
once and step 4 three times. The screen reached Paused in 113–247 ms.
The first playing frame after resume matched the held step in all four.
This measures the screen, not the sound. The scheduler sends hits up to
100 ms ahead.

The updated marker stays on the last step reached until the following step
is due. If a paused save replaces the grid, the marker waits for step 1.

Muted retest of the installed build: the slow pattern held at step 1 and
resumed at 2, then held at 2 and resumed at 3. In four starter runs, step 3
was already scheduled by the time the pause took effect. The marker held
at 3 and moved to 4 on resume.

```bash
cd ~/aion-op5 && aion play patterns/pause.js
```

The slow test originally alternated kick and hat every half second. To repeat
that version after the paused save, use `kick.play("x.x. x.x. x.x. x.x.")`.

- [ ] Press Space just after a kick. The marker should stay over the kick
      and advance to the hat when it sounds on resume.
- [ ] Repeat just after a hat. The marker should stay over the hat and
      advance to the kick when it sounds on resume.
