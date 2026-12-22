// 01: Stateless stereo hyperbolic-tangent waveshaper (exp-based exact tanh) + wet/dry mix.
import("stdfaust.lib");

drive = hslider("drive", 3.5, 0.5, 12.0, 0.05);
mix = hslider("mix", 0.8, 0.0, 1.0, 0.01);

softTanh(x) = (sgn * (1.0 - e)) / (1.0 + e)
with {
  c = min(max(x, -20.0), 20.0);
  e = exp(-2.0 * abs(c));
  sgn = select2(c >= 0.0, -1.0, 1.0);
};

chan(x) = x * (1.0 - mix) + softTanh(x * drive) * mix;

process = chan, chan;
