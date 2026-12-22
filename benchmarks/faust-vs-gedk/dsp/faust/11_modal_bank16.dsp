// 11: 16-mode parallel ZDF bandpass modal resonator bank.
import("stdfaust.lib");

baseFreq = hslider("baseFreq", 220.0, 40.0, 1200.0, 0.1);
damping = hslider("damping", 0.7, 0.05, 0.99, 0.01);
stretch = hslider("stretch", 0.02, 0.0, 0.15, 0.002);

f0 = baseFreq / ma.SR;

modalModeBp(idx, x) = (step ~ si.bus(2)) : (!, !, _)
with {
  fNorm = f0 * float(idx + 1) * (1.0 + stretch * float(idx));
  f = min(max(fNorm, 0.0005), 0.45);
  q = 20.0 + (damping * 400.0) / (1.0 + 0.15 * float(idx));
  g = tan(ma.PI * f);
  r = 1.0 / q;
  h = 1.0 / (1.0 + r * g + g * g);
  step(ic1, ic2) = nextIc1, nextIc2, bp
  with {
    hp = (x - (r + g) * ic1 - ic2) * h;
    bp = g * hp + ic1;
    nextIc1 = g * hp + bp;
    lp = g * bp + ic2;
    nextIc2 = g * bp + lp;
  };
};

modalBank(inL, inR) = 0.25 * oddSum, 0.25 * evenSum
with {
  exc = 0.25 * (inL + inR);
  oddSum = sum(k, 8, modalModeBp(2 * k, exc));
  evenSum = sum(k, 8, modalModeBp(2 * k + 1, exc));
};

process = modalBank;
