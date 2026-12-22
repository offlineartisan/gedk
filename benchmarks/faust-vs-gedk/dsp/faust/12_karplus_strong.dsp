// 12: Stereo Karplus-Strong fractional-delay plucked waveguide string resonator.
import("stdfaust.lib");

freq = hslider("freq", 196.0, 40.0, 2000.0, 0.1);
fb = hslider("fb", 0.96, 0.5, 0.995, 0.001);
bright = hslider("bright", 0.5, 0.0, 1.0, 0.01);

padeTanh(x) = (c * (27.0 + c2)) / (27.0 + 9.0 * c2)
with {
  c = min(max(x, -3.0), 3.0);
  c2 = c * c;
};

stringVoice(fHz, x) = (step ~ si.bus(2)) : (_, !)
with {
  period = min(max(ma.SR / fHz - 1.5, 2.0), 2044.0);
  f0 = floor(period);
  i0 = int(f0);
  frac = period - f0;
  invBright = 1.0 - bright;
  step(yPrev, tapPrev) = nextY, tap
  with {
    d0 = de.delay(2047, i0, yPrev);
    d1 = de.delay(2047, i0 + 1, yPrev);
    tap = d0 + (d1 - d0) * frac;
    lp = bright * tap + invBright * tapPrev;
    nextY = padeTanh(x * 0.25 + fb * lp);
  };
};

process = stringVoice(freq), stringVoice(freq * 1.005);
