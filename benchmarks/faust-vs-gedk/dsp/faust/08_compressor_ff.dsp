// 08: Stereo feed-forward peak compressor (asymmetric env follower + log10/pow gain computer).
import("stdfaust.lib");

threshDb = hslider("threshDb", -18.0, -60.0, 0.0, 0.5);
ratio = hslider("ratio", 4.0, 1.0, 20.0, 0.1);
attackMs = hslider("attackMs", 10.0, 0.5, 200.0, 0.5);
releaseMs = hslider("releaseMs", 120.0, 5.0, 1000.0, 1.0);
makeupDb = hslider("makeupDb", 3.0, -12.0, 24.0, 0.5);

atk = exp(-1000.0 / (attackMs * ma.SR));
rel = exp(-1000.0 / (releaseMs * ma.SR));
slope = 1.0 - 1.0 / ratio;
makeup = pow(10.0, makeupDb * 0.05);

compressor(inL, inR) = inL * gain, inR * gain
with {
  det = max(abs(inL), abs(inR));
  env = step ~ _
  with {
    step(prev) = prev * c + det * (1.0 - c)
    with {
      c = select2(det > prev, rel, atk);
    };
  };
  levelDb = 20.0 * log10(max(env, 1e-7));
  over = max(0.0, levelDb - threshDb);
  grDb = over * slope;
  gain = pow(10.0, -grDb * 0.05) * makeup;
};

process = compressor;
