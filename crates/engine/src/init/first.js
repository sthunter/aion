// A one bar pattern with the four starter engines. Change a number, then run
// `aion check`. While `aion play patterns/first.js` runs, you hear each save.

// sound(engine, params, options): params not given here use the engine's default.
export const kick = sound("kick", { decay: 0.35, amp: 0.55 })
export const snare = sound("snare")
export const hat = sound("hat", { amp: 0.35 })
export const bass = sound("bass", { freq: 55, cutoff: 250, amp: 0.35 }, { duration: 0.2 })

// Each character is a 16th note: "x" is a hit and "." a rest. Spaces only make
// the beats easier to see.
export default pattern({ bpm: 120, swing: 54 }, [
  kick.play("x... .... x.x. ...."),
  snare.play(".... x... .... x..."),
  hat.play("x.x. x.x. x.x. x.xx"),
  // An array sets params for single hits: {} hits as is, null is a rest.
  bass.play([
    null, null, {}, null, null, null, {}, null,
    null, null, { freq: 65.4 }, null, null, null, { freq: 82.4 }, null,
  ]),
])
