// 10: 4-voice PolyBLEP sawtooth + nonlinear 4-pole saturating ladder filter.
import("stdfaust.lib");

baseFreq = hslider("baseFreq", 110.0, 40.0, 880.0, 0.1);
cutoff = hslider("cutoff", 1400.0, 80.0, 12000.0, 0.1);
res = hslider("res", 2.2, 0.0, 3.6, 0.02);

g = min(max(1.0 - exp((-2.0 * ma.PI * cutoff) / ma.SR), 0.001), 0.85);

padeTanh(x) = (c * (27.0 + c2)) / (27.0 + 9.0 * c2)
with {
  c = min(max(x, -3.0), 3.0);
  c2 = c * c;
};

polyBlepSaw(freq) = raw - blep
with {
  inc = min(max(freq / ma.SR, 1e-6), 0.45);
  invInc = 1.0 / inc;
  phase = step ~ _
  with {
    step(prev) = select2(adv >= 1.0, adv, adv - 1.0)
    with {
      adv = prev + inc;
    };
  };
  raw = 2.0 * phase - 1.0;
  tStart = phase * invInc;
  bStart = tStart + tStart - tStart * tStart - 1.0;
  tEnd = (phase - 1.0) * invInc;
  bEnd = tEnd * tEnd + tEnd + tEnd + 1.0;
  blep = select2(phase < inc, select2(phase > 1.0 - inc, 0.0, bEnd), bStart);
};

ladder4(x) = (step ~ si.bus(4)) : (!, !, !, _)
with {
  step(p0, p1, p2, p3) = s1, s2, s3, s4
  with {
    u = padeTanh(x - res * p3);
    s1 = p0 + g * (u - padeTanh(p0));
    s2 = p1 + g * (padeTanh(s1) - padeTanh(p1));
    s3 = p2 + g * (padeTanh(s2) - padeTanh(p2));
    s4 = p3 + g * (padeTanh(s3) - padeTanh(p3));
  };
};

voice(ratio, extIn) = ladder4(polyBlepSaw(baseFreq * ratio) * 0.5 + extIn * 0.25);

synth(inL, inR) = 0.5 * (v0 + v2), 0.5 * (v1 + v3)
with {
  v0 = voice(1.000, inL);
  v1 = voice(1.007, inR);
  v2 = voice(1.498, inL);
  v3 = voice(2.003, inR);
};

process = synth;
