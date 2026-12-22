// 07: 4x4 Hadamard Feedback Delay Network (FDN) reverb with 1-pole HF damping.
import("stdfaust.lib");

decay = hslider("decay", 0.48, 0.0, 0.85, 0.01);
damp = hslider("damp", 0.30, 0.0, 0.85, 0.01);
mix = hslider("mix", 0.40, 0.0, 1.0, 0.01);

keep = 1.0 - damp;
dry = 1.0 - mix;

fdnReverb(inL, inR) = (inL * dry + wetL * mix), (inR * dry + wetR * mix)
with {
  mono = 0.5 * (inL + inR);
  step(y0, y1, y2, y3, p4, p5, p6, p7) = d0, d1, d2, d3, lp0, lp1, lp2, lp3
  with {
    t0 = y0 + y1;
    t1 = y0 - y1;
    t2 = y2 + y3;
    t3 = y2 - y3;
    m0 = 0.5 * (t0 + t2);
    m1 = 0.5 * (t1 + t3);
    m2 = 0.5 * (t0 - t2);
    m3 = 0.5 * (t1 - t3);

    lp0 = p4 * damp + m0 * keep;
    lp1 = p5 * damp + m1 * keep;
    lp2 = p6 * damp + m2 * keep;
    lp3 = p7 * damp + m3 * keep;

    d0 = (inL + decay * lp0) @ 149;
    d1 = (inR + decay * lp1) @ 211;
    d2 = (mono + decay * lp2) @ 263;
    d3 = (mono + decay * lp3) @ 317;
  };
  fdn = step ~ si.bus(8);
  wetL = fdn : (_, !, _, !, !, !, !, !) : + : *(0.5);
  wetR = fdn : (!, _, !, _, !, !, !, !) : + : *(0.5);
};

process = fdnReverb;
