// 03: Stereo 4-band cascaded RBJ parametric EQ (LowShelf -> Peak1 -> Peak2 -> HighShelf, TDF-II).
import("stdfaust.lib");

lowGain  = hslider("lowGain",  3.0,  -18.0, 18.0, 0.1);
mid1Gain = hslider("mid1Gain", -2.5, -18.0, 18.0, 0.1);
mid2Gain = hslider("mid2Gain", 4.0,  -18.0, 18.0, 0.1);
highGain = hslider("highGain", -2.0, -18.0, 18.0, 0.1);

biquadTdf2(b0, b1, b2, a1, a2, x) = (step ~ (si.bus(2))) : (!, !, _)
with {
  step(s1, s2) = nextS1, nextS2, y
  with {
    y = b0 * x + s1;
    nextS1 = b1 * x - a1 * y + s2;
    nextS2 = b2 * x - a2 * y;
  };
};

lowShelf(fc, gainDb, x) = biquadTdf2(b0, b1, b2, a1, a2, x)
with {
  a = pow(10.0, gainDb * 0.025);
  w0 = (2.0 * ma.PI * fc) / ma.SR;
  cw = cos(w0);
  sw = sin(w0);
  alpha = sw * 0.5 * sqrt(2.0);
  twoSqrtAAlpha = 2.0 * sqrt(a) * alpha;
  invA0 = 1.0 / (a + 1.0 + (a - 1.0) * cw + twoSqrtAAlpha);
  b0 = a * (a + 1.0 - (a - 1.0) * cw + twoSqrtAAlpha) * invA0;
  b1 = 2.0 * a * (a - 1.0 - (a + 1.0) * cw) * invA0;
  b2 = a * (a + 1.0 - (a - 1.0) * cw - twoSqrtAAlpha) * invA0;
  a1 = -2.0 * (a - 1.0 + (a + 1.0) * cw) * invA0;
  a2 = (a + 1.0 + (a - 1.0) * cw - twoSqrtAAlpha) * invA0;
};

peakEq(fc, q, gainDb, x) = biquadTdf2(b0, b1, b2, a1, a2, x)
with {
  a = pow(10.0, gainDb * 0.025);
  w0 = (2.0 * ma.PI * fc) / ma.SR;
  cw = cos(w0);
  alpha = sin(w0) / (2.0 * q);
  invA0 = 1.0 / (1.0 + alpha / a);
  b0 = (1.0 + alpha * a) * invA0;
  b1 = -2.0 * cw * invA0;
  b2 = (1.0 - alpha * a) * invA0;
  a1 = -2.0 * cw * invA0;
  a2 = (1.0 - alpha / a) * invA0;
};

highShelf(fc, gainDb, x) = biquadTdf2(b0, b1, b2, a1, a2, x)
with {
  a = pow(10.0, gainDb * 0.025);
  w0 = (2.0 * ma.PI * fc) / ma.SR;
  cw = cos(w0);
  sw = sin(w0);
  alpha = sw * 0.5 * sqrt(2.0);
  twoSqrtAAlpha = 2.0 * sqrt(a) * alpha;
  invA0 = 1.0 / (a + 1.0 - (a - 1.0) * cw + twoSqrtAAlpha);
  b0 = a * (a + 1.0 + (a - 1.0) * cw + twoSqrtAAlpha) * invA0;
  b1 = -2.0 * a * (a - 1.0 + (a + 1.0) * cw) * invA0;
  b2 = a * (a + 1.0 + (a - 1.0) * cw - twoSqrtAAlpha) * invA0;
  a1 = 2.0 * (a - 1.0 - (a + 1.0) * cw) * invA0;
  a2 = (a + 1.0 - (a - 1.0) * cw - twoSqrtAAlpha) * invA0;
};

eqChain = lowShelf(120.0, lowGain)
        : peakEq(650.0, 1.4, mid1Gain)
        : peakEq(3200.0, 1.8, mid2Gain)
        : highShelf(9500.0, highGain);

process = eqChain, eqChain;
