// 04: 4-channel parallel Cytomic ZDF State-Variable Filter (lowpass output).
import("stdfaust.lib");

cutoff = hslider("cutoff", 900.0, 60.0, 12000.0, 0.1);
res = hslider("res", 0.35, 0.08, 2.0, 0.01);

w0 = ma.PI / ma.SR;
g0 = tan(min(max(cutoff * 0.75 * w0, 0.001), 1.2));
g1 = tan(min(max(cutoff * 1.0  * w0, 0.001), 1.2));
g2 = tan(min(max(cutoff * 1.333 * w0, 0.001), 1.2));
g3 = tan(min(max(cutoff * 1.75 * w0, 0.001), 1.2));

svfLp(g, k, x) = (step ~ si.bus(2)) : (!, !, _)
with {
  a1 = 1.0 / (1.0 + g * (g + k));
  a2 = g * a1;
  a3 = g * a2;
  step(ic1, ic2) = nextIc1, nextIc2, v2
  with {
    v3 = x - ic2;
    v1 = a1 * ic1 + a2 * v3;
    v2 = ic2 + a2 * ic1 + a3 * v3;
    nextIc1 = 2.0 * v1 - ic1;
    nextIc2 = 2.0 * v2 - ic2;
  };
};

process = svfLp(g0, res),
          svfLp(g1, res * 1.05),
          svfLp(g2, res * 1.1),
          svfLp(g3, res * 1.15);
