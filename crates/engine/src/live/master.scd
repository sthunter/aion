// The safety bus: everything that Aion plays live goes through this one synth,
// which stands between the voices and the speakers. Exports do not use it.
// master.scsyndef is this file compiled; a test in bus.rs keeps the two alike.
//
// The defaults make no sound, so a control that Aion failed to set is harmless.
(
SynthDef('aion-master', {
	var ceiling = \ceiling.ir(0);
	var mark = \mark.kr(0);
	var loud, report;
	var sig = In.ar(\in.ir(0), 2);

	// 1. Replace NaN and infinity with silence. This has to come first, as the
	//    filters below would hold on to a bad value forever.
	sig = Sanitize.ar(sig);

	// 2. Clip what is finite but absurd (above +40 dBFS). Values near the
	//    largest float would overflow in LeakDC, and the limiter is only exact
	//    to a few millionths of its input.
	sig = sig.clip2(100);

	// 3. For the Digitakt preview, fold down to mono as an export for it does:
	//    the average of left and right, on both channels.
	sig = Select.ar(\mono.ir(0), [sig, (sig.sum * 0.5) ! 2]);

	// 4. Remove DC, which moves a speaker without making sound. This cuts below
	//    4 Hz; the default of 0.995 cuts below 38 Hz and would thin out kicks.
	sig = LeakDC.ar(sig, 0.9995);

	// 5. Hold peaks at the ceiling. It looks 10 ms ahead, which delays the
	//    sound by 20 ms. The clip takes off what little it lets through.
	loud = sig;
	sig = Limiter.ar(sig, ceiling, 0.01).clip2(ceiling);

	// 6. Report the peak and RMS of each channel, 20 times a second. A peak
	//    falls by 60 dB in 3 seconds.
	SendPeakRMS.kr(sig, 20, 3, '/aion/levels');

	// 7. Report the highest peaks before the limiter since the last report, 20
	//    times a second and whenever Aion changes the mark, together with the
	//    mark that they belong to. Peak counts the block in which it is reset,
	//    so the sound and the mark are one block late: that block is then the
	//    last one before the change.
	report = Impulse.kr(20) + Changed.kr(mark);
	loud = Peak.kr(DelayN.ar(loud, 0.01, ControlDur.ir), report);
	SendReply.kr(report, '/aion/loudest', loud ++ Delay1.kr(mark));

	// 8. The hardware output, all zeros in silent mode.
	Out.ar(0, sig * (1 - \silent.ir(1)));
})
)
