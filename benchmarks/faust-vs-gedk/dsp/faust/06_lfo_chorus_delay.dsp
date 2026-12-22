// 06: Stereo LFO-modulated fractional linear-interpolated feedback chorus/delay.
import("stdfaust.lib");

lfoRate = hslider("lfoRate", 1.5, 0.1, 12.0, 0.05);
fb = hslider("fb", 0.45, 0.0, 0.85, 0.01);
mix = hslider("mix", 0.5, 0.0, 1.0, 0.01);

inc = min(max(lfoRate / ma.SR, 0.0), 0.25);
phase = step ~ _
with {
  step(prev) = select2(adv >= 1.0, adv, adv - 1.0)
  with {
    adv = prev + inc;
  };
};

angle = 2.0 * ma.PI * phase;
lfoL = 0.5 + 0.5 * sin(angle);
lfoR = 0.5 + 0.5 * cos(angle);
tapL = 64.0 + 64.0 * lfoL;
tapR = 80.0 + 48.0 * lfoR;

delayLin255(d, x) = s0 + (s1 - s0) * frac
with {
  f0 = floor(d);
  i0 = int(f0);
  frac = d - f0;
  s0 = de.delay(255, i0, x);
  s1 = de.delay(255, i0 + 1, x);
};

chorusCh(tap, x) = x * (1.0 - mix) + wet * mix
with {
  wet = (step ~ _)
  with {
    step(prev) = delayLin255(tap, x + prev * fb);
  };
};

process = chorusCh(tapL), chorusCh(tapR);
