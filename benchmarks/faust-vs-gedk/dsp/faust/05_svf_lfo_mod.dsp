// 05: Stereo Cytomic ZDF SVF with audio-rate quadrature LFO-modulated cutoff.
import("stdfaust.lib");

baseCutoff = hslider("baseCutoff", 1200.0, 100.0, 12000.0, 0.1);
modDepth = hslider("modDepth", 800.0, 0.0, 4000.0, 1.0);
lfoRate = hslider("lfoRate", 3.5, 0.1, 30.0, 0.05);
res = hslider("res", 0.25, 0.08, 2.0, 0.01);

inc = min(max(lfoRate / ma.SR, 0.0), 0.25);
phase = step ~ _
with {
  step(prev) = select2(adv >= 1.0, adv, adv - 1.0)
  with {
    adv = prev + inc;
  };
};

angle = 2.0 * ma.PI * phase;
fcL = baseCutoff + modDepth * sin(angle);
fcR = baseCutoff + modDepth * cos(angle);

svfModLp(fc, k, x) = (step ~ si.bus(2)) : (!, !, _)
with {
  g = tan(min(max((ma.PI * fc) / ma.SR, 0.001), 1.3));
  a1 = 1.0 / (1.0 + g * (g + k));
  a2 = g * a1;
  a3 = g * a2;
  step(ic1, ic2) = 2.0 * v1 - ic1, 2.0 * v2 - ic2, v2
  with {
    v3 = x - ic2;
    v1 = a1 * ic1 + a2 * v3;
    v2 = ic2 + a2 * ic1 + a3 * v3;
  };
};

process = svfModLp(fcL, res), svfModLp(fcR, res);
