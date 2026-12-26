// Kick: a sine wave whose pitch drops fast, with a short click at the front.
(
SynthDef(\kick, { |out = 0, amp = 0.8, seed = 0, voice = 0, gate = 1,
	freq = 50, sweep = 3, sweepTime = 0.05, decay = 0.4, click = 0.2, drive = 1.5|
	var pitch, body, tick, sig;

	// Gives this voice noise of its own, whatever else plays, and makes it the
	// same every time for the same seed.
	RandID.ir(voice);
	RandSeed.ir(1, seed);

	// 1. Pitch envelope: starts high and falls to freq. This fall is the "punch".
	//    Try: more sweep for a zappier hit, a longer sweepTime for a "boing".
	pitch = freq * (1 + (sweep * EnvGen.ar(Env.perc(0, sweepTime))));

	// 2. Body: a pure sine at that pitch, the weight of the drum.
	//    Try: LFTri.ar instead of SinOsc.ar for a few more overtones.
	body = SinOsc.ar(pitch);

	// 3. Amplitude envelope: how long the drum rings. The voice ends with it.
	//    Try: decay 0.15 for a tight kick, 1.5 for a long 808 boom.
	body = body * EnvGen.ar(Env.perc(0.001, decay), doneAction: 2);

	// 4. Click: a few milliseconds of bright noise, like the beater hitting.
	//    Try: click 0 for a soft kick, or a lower HPF frequency for a thud.
	tick = HPF.ar(WhiteNoise.ar, 3000) * EnvGen.ar(Env.perc(0, 0.006)) * click;
	sig = body + tick;

	// 5. Drive: squashes the peaks, which adds harmonics and loudness.
	//    Try: drive 5 for a distorted kick that cuts through small speakers.
	sig = (sig * drive).tanh / drive.tanh;

	// 6. Gate: fades out in 5 ms and ends the voice when gate goes to 0.
	sig = sig * EnvGen.ar(Env.asr(0, 1, 0.005), gate, doneAction: 2);

	// 7. Output: the level, copied to left and right.
	Out.ar(out, (sig * amp) ! 2);
}, metadata: (specs: (
	freq: [30, 120, \exp, 0, 50, "Hz"],
	sweep: [0, 10, \lin, 0, 3, "x"],
	sweepTime: [0.005, 0.3, \exp, 0, 0.05, "s"],
	decay: [0.05, 2, \exp, 0, 0.4, "s"],
	click: [0, 1, \lin, 0, 0.2],
	drive: [1, 10, \exp, 0, 1.5]
)))
)
