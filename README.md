# aion
Git-native SuperCollider synth engine, pattern player, and Digitakt sample exporter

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
