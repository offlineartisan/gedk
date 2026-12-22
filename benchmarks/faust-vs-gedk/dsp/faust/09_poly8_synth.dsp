// 09: 8-voice additive/subtractive synth bank (phasor + sin + 1-pole LP + cubic softclip).
import("stdfaust.lib");

baseFreq = hslider("baseFreq", 110.0, 40.0, 880.0, 0.1);
cutoff = hslider("cutoff", 1200.0, 80.0, 12000.0, 0.1);
drive = hslider("drive", 0.85, 0.1, 1.5, 0.01);

invSr = 1.0 / ma.SR;
coef = exp(-2.0 * ma.PI * cutoff * invSr);

synthVoice(ratio, x) = d - 0.3333333333333333 * (d * d * d)
with {
  inc = min(max(baseFreq * ratio * invSr, 0.0), 0.25);
  step(ph, lp) = nextPhase, nextLp
  with {
    adv = ph + inc;
    nextPhase = select2(adv >= 1.0, adv, adv - 1.0);
    osc = sin(2.0 * ma.PI * ph);
    mixIn = 0.5 * (x + osc);
    nextLp = mixIn + coef * (lp - mixIn);
  };
  v = (step ~ si.bus(2)) : (!, _);
  d = v * drive;
};

poly8(inL, inR) = 0.25 * (v0 + v2 + v4 + v6), 0.25 * (v1 + v3 + v5 + v7)
with {
  v0 = synthVoice(1.00,  inL);
  v1 = synthVoice(1.125, inR);
  v2 = synthVoice(1.25,  inL);
  v3 = synthVoice(1.50,  inR);
  v4 = synthVoice(1.667, inL);
  v5 = synthVoice(2.00,  inR);
  v6 = synthVoice(2.25,  inL);
  v7 = synthVoice(2.50,  inR);
};

process = poly8;
