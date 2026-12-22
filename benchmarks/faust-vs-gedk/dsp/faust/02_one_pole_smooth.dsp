// 02: Stereo one-pole lowpass smoother.
import("stdfaust.lib");

cutoff = hslider("cutoff", 1800.0, 20.0, 20000.0, 0.1);
drive = hslider("drive", 1.0, 0.1, 2.0, 0.01);

coef = exp((-2.0 * ma.PI * cutoff) / ma.SR);

onePole(x) = step ~ _
with {
  u = x * drive;
  step(prev) = u + coef * (prev - u);
};

process = onePole, onePole;
