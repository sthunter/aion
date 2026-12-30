# Playing and loading a Digitakt MKI

This guide connects Aion to a Digitakt MKI over USB so Aion can trigger the
Digitakt's samples alongside Aion's own synths, check timing and pause/resume
behavior, and transfer exported WAV samples onto the hardware.

The steps below clearly separate what happens **on your Mac with no hardware**,
what happens **on the Digitakt**, and what happens **during combined playback**.
Menu names are from the Digitakt User Manual for OS 1.54.

## Before you start: protect your original project

**On the Digitakt:**

1. Save the project you are currently working on.
2. Create or load a separate test project (for example, `AION`).
3. Select an empty pattern (for example, `A01`) and leave its sequencer empty
   for the first test.

Aion sends MIDI Start, Stop, Continue, and clock, so any trigs left inside the
selected Digitakt pattern will play along.

## 1. Create the test pattern (no hardware needed)

**On your Mac:**

Copy this self-contained file into your library as `patterns/digitakt.js`. Aion's
kick marks beat 1, Aion's hat plays off-beats, and the Digitakt plays all four
beats on track 3 with beat 1 an octave higher.

<!-- file: patterns/digitakt.js -->
```js
// Self-contained Digitakt MKI test pattern:
// Aion's kick marks beat 1, and the Digitakt plays all four beats with beat 1
// an octave higher so alignment is easy to hear.
export const kick = sound("kick", { decay: 0.35, amp: 0.55 })
export const hat = sound("hat", { amp: 0.25 })

// Digitakt audio track 3 uses MIDI channel 3 by default.
const dt = midi(3)

export default pattern({ bpm: 100 }, [
  kick.play("x... .... .... ...."),
  hat.play("..x. ..x. ..x. ..x."),
  // Beat 1 plays note 72 (one octave above the default 60).
  dt.play([
    { note: 72 }, null, null, null, {}, null, null, null,
    {}, null, null, null, {}, null, null, null,
  ]),
])
```

The JavaScript in this file builds on the starter pattern:

- `export const kick = ...` and `export const hat = ...` define the two Aion
  voices right inside the file so it works in any fresh library with no imports.
- `const dt = midi(3)` creates a MIDI voice on channel `3` (without `export`,
  because MIDI voices are not exportable audio sounds). Its default note is `60`
  (what the Digitakt calls C5, original sample pitch when `TUNE` is `0`).
- `dt.play([...])` takes 16 steps: `{ note: 72 }` triggers beat 1 one octave
  higher (C6), `{}` triggers beats 2, 3, and 4 at the default note `60`, and
  `null` leaves the other 16th notes silent.
- `pattern({ bpm: 100 }, [...])` runs slowly enough that you can hear timing
  and test pausing mid-bar comfortably.

Verify the file offline — this compiles the engines and checks the MIDI track
without opening audio or sending MIDI:

```sh
aion check
aion inspect
```

In `aion inspect`, confirm the third track of `patterns/digitakt.js` reads
`MIDI channel 3, note 60` with `step 1: note: 72` (or check the `midi.channel`
field with `aion inspect --json`).

## 2. Configure the Digitakt

**On the Digitakt:**

Connect the Digitakt to your Mac with a USB cable, then press **[SETTINGS]** and
set:

| Menu | Setting |
| --- | --- |
| `SYSTEM > USB CONFIG` | `USB MIDI`, or `USB AUDIO/MIDI` if you also want Digitakt audio over USB |
| `MIDI CONFIG > PORT CONFIG` | `INPUT FROM`: `USB` or `MIDI+USB`; `RECEIVE NOTES`: on |
| `MIDI CONFIG > SYNC` | `CLOCK RECEIVE`: on; `TRANSPORT RECEIVE`: on |
| `MIDI CONFIG > CHANNELS` | `TRACK 1–8`: channels `1–8` (the default) |

Verify all four menus even on a new project.

### Check channel mapping

**On the Digitakt:**

1. Load or pick a recognizable sound (such as a tom) on **track 3**.
2. Audition track 3 on the Digitakt to confirm you can hear it.
3. Confirm in `MIDI CONFIG > CHANNELS` that `TRACK 3` is set to channel `3`.

To target a different Digitakt track, change `midi(3)` to that track's channel
(`1` through `8` by default).

## 3. Monitoring and audio routing

**On your Mac and Digitakt:**

- **If you want both Aion and the Digitakt through one pair of headphones or
  speakers:** set `SYSTEM > USB CONFIG` to `USB AUDIO/MIDI`, monitor from the
  Digitakt's headphone/main outs (or route both in your audio interface/DAW),
  and pass `--device "Elektron Digitakt"` to `aion play`.
- **If you keep Mac speakers or headphones as your default output:** choose
  `USB MIDI` (or leave `USB AUDIO/MIDI` enabled while keeping your Mac's default
  output unchanged) and omit `--device`.
- Start at a low monitoring volume before running `aion play`.

## 4. Discover MIDI ports

**On your Mac (with the Digitakt connected):**

Running `aion play` with a port name that does not exist lists every CoreMIDI
destination macOS sees and exits without sending MIDI messages:

```sh
aion play patterns/digitakt.js --midi "?"
```

Look for a line matching your Digitakt — typically `Elektron Digitakt`.

You can pass `--midi` (and optionally `--device`) on the command line, or store
them in `aion.json` so you do not have to type them every time:

```json
{
  "sc_version": "3.14.1",
  "audio_device": "Elektron Digitakt",
  "midi_device": "Elektron Digitakt",
  "midi_offset_ms": 0
}
```

Leave `audio_device` out if you prefer to play Aion through your Mac's default
output.

## 5. Combined playback

**On your Mac:**

Replace `Elektron Digitakt` if `--midi "?"` printed a different name (and drop
`--device` if you are monitoring Aion on your Mac's default output):

```sh
aion play patterns/digitakt.js --device "Elektron Digitakt" --midi "Elektron Digitakt"
```

What to listen for:

- Aion's kick marks beat 1.
- The Digitakt's track 3 plays all four beats.
- The high note on beat 1 (`72`) lands together with Aion's kick.

Press **Ctrl-C** to stop cleanly when finished.

## 6. Align timing with `midi_offset_ms`

If the Digitakt hits consistently before or after Aion's sounds, add
`midi_offset_ms` to `aion.json` (allowed range: `-200` to `200`):

- **Positive value** (for example `15`): sends all MIDI messages **later**. Use
  this if the Digitakt plays too early.
- **Negative value** (for example `-15`): sends all MIDI messages **earlier**.
  Use this if the Digitakt plays too late.

Restart `aion play` after changing `midi_offset_ms`. With a negative offset, a
live edit saved near a bar boundary needs to arrive that much earlier to take
effect on the next bar.

## 7. Test pause, resume, and MIDI Continue

Aion stops notes and sends MIDI Stop when you pause with **Space**, then sends
**Continue** (not Start) when you resume the same pattern. Aion only sends Start
when a pattern plays from bar 1 (for example after saving new steps during a
pause).

1. **Basic pause/resume:** while `patterns/digitakt.js` plays, press **Space**
   mid-bar. The Digitakt's sequencer should stay stopped. Press **Space** again;
   the high note should still land on Aion's kick. Repeat once more.
2. **The independent snare test (verifying Continue):** on the Digitakt's
   otherwise empty `A01` pattern, put **one trig** — such as a snare — on
   **step 1 of track 2**. Run `aion play patterns/digitakt.js` again, pause
   mid-bar with **Space**, confirm the Digitakt stays stopped, and press
   **Space** to resume.
   - If the Digitakt's snare on step 1 still lands on Aion's kick, the Digitakt
     followed Continue and kept its place.
   - *Why this test matters:* Aion's own MIDI notes would still line up even if
     the sequencer wrongly restarted from step 1. Only a trig sequenced by the
     Digitakt itself proves Continue worked.
3. **Stop cleanly:** press **Ctrl-C** both while playing and while paused to
   confirm no notes hang.

If you need to suspend Aion with **Ctrl-Z**, press **Space** first and wait
for `Paused` (plus `midi_offset_ms` if positive) so no MIDI note is left held.
Use **Ctrl-C**, not Ctrl-\\, to stop Aion.

If macOS occasionally refuses Aion a MIDI connection, restart `aion play`.

## 8. Triggered hardware sounds vs. exported audio

It is easy to confuse what Aion plays live with what Aion writes to disk:

| Feature | Aion synth tracks (`sound(...)`) | Digitakt MIDI tracks (`midi(...)`) |
| --- | --- | --- |
| Live playback (`aion play`) | Heard through Mac/audio device | Triggered on the Digitakt over USB |
| `Mix` level strip | Measured after Aion's limiter | Not included (Aion cannot hear hardware) |
| `aion export` (sounds or `--pattern`) | Rendered to WAV in `exports/` | Left out with a warning |
| `AION_SILENT=1` | Audio muted (device still opened) | MIDI notes, clock, Start, and Stop **still sent** |

To check a pattern with zero audio or hardware activity, use `aion check` or
`aion export patterns/digitakt.js --pattern`. To capture the Digitakt's audio
into a WAV file, record the Digitakt's USB audio or analog outputs in a DAW or
audio recorder.

## 9. Transfer exported WAVs to the Digitakt

Aion's default export profile (`digitakt-1`) writes **48 kHz, 16-bit mono WAV**
files — the Digitakt MKI's native sample format.

**On your Mac:**

1. Export the sounds you want to load:

   ```sh
   aion export patterns/first.js --sound kick
   ```

2. Download and open **Elektron Transfer** from the official Elektron site:
   <https://www.elektron.se/support-downloads/transfer>
3. Connect the Digitakt over USB, select it in Transfer, and drag the WAV files
   from `exports/` into Transfer to copy them to the Digitakt's **+Drive**.

**On the Digitakt:**

4. Load the transferred samples from the **+Drive** into your project's sample
   pool and assign each sample to an audio track.

For the full sample-management and transfer instructions, see Elektron's
[Digitakt support and User Manual page](https://www.elektron.se/support-downloads/digitakt)
and the Transfer manual on the
[Elektron Transfer download page](https://www.elektron.se/support-downloads/transfer).
