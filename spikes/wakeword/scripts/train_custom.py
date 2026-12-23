"""Mini version of openWakeWord's custom-word training for "Hey Pilo".

The official pipeline (openwakeword/train.py) generates 20k-100k Piper clips
with a PyTorch sample generator, augments them with room impulse responses and
background audio, and trains against ~2000 h of precomputed negative features
(17 GB). This script keeps the same idea at spike scale:

  gen       Piper clips (multi-speaker English voices + German voices) of the
            wake phrase and of confusable phrases
  features  augment (noise, synthetic reverb, gain, end jitter) and compute
            openWakeWord embeddings (16 x 96 per 1.28 s window)
  train     small MLP (1536 -> 64 -> 64 -> 1) with Adam, rising negative weight
  export    ONNX with the same interface as the released models ([1,16,96] -> [1,1])

Negatives: a 330k-row slice (~117 h) of openWakeWord's ACAV100M features
(CC BY-NC-SA 4.0), German MLS dev speech, training noise environments and
the confusable phrases. Test data (MLS test, test noise environments,
Windows voices, held-out Piper voices) is never used here.

Usage: python -I scripts/train_custom.py gen|features|train|export [--root testdata/train]
"""

import argparse
import json
import pathlib
import random
import sys
import time
from multiprocessing import Pool

import numpy as np
import soundfile as sf
from scipy.signal import fftconvolve, resample_poly

SR = 16000
WIN = 32000  # 2 s per training example -> exactly 16 embeddings
PHRASE = ["hey pilo", "hey, pilo", "hey pilo!", "hey pilo?"]
CONFUSABLE = ["hey milo", "hey pablo", "pilot", "hey kilo", "hey lilo", "pillow", "hey paula", "hey pilot",
              "hey", "pilo", "hey bill", "hey billy", "hi below", "hey willow", "hey polo", "hey pino",
              "hey pillow", "hey peter", "hallo", "die pille", "pilotprojekt", "hey philipp", "hey lino",
              "hey kilo", "hey pina", "hey biro", "eh hello", "hey pedro", "hey pia", "hey nilo"]
VOICES = {  # weight, sample rate handled on load
    "en_US-libritts_r-medium": 0.55,
    "en_GB-vctk-medium": 0.2,
    "de_DE-thorsten_emotional-medium": 0.1,
    "de_DE-kerstin-low": 0.075,
    "de_DE-eva_k-x_low": 0.075,
}

_voices = {}


def synth(job):
    # Other jobs on the machine can exhaust memory for a moment; retry, then skip.
    for attempt in range(3):
        try:
            return _synth(job)
        except Exception as e:  # onnxruntime raises plain Fail/RuntimeException
            print(f"retry {attempt}: {e}", file=sys.stderr)
            time.sleep(5)


def _synth(job):
    from piper import PiperVoice, SynthesisConfig
    models, voice, spk, text, ls, ns, nw, out = job
    if out.exists():
        return
    if voice not in _voices:
        _voices[voice] = PiperVoice.load(str(models / f"{voice}.onnx"))
    v = _voices[voice]
    chunks = list(v.synthesize(text, syn_config=SynthesisConfig(speaker_id=spk, length_scale=ls, noise_scale=ns, noise_w_scale=nw)))
    x = np.concatenate([c.audio_float_array for c in chunks]).astype(np.float32)
    sr = chunks[0].sample_rate
    if sr != SR:
        g = np.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g).astype(np.float32)
    sf.write(str(out), x, SR, subtype="PCM_16")


def cmd_gen(root, models, n_pos, n_adv, procs):
    rng = random.Random(11)
    speakers = {}
    for v in VOICES:
        cfg = json.loads((models / f"{v}.onnx.json").read_text(encoding="utf-8"))
        speakers[v] = cfg.get("num_speakers", 1)
    jobs = []
    for kind, n, texts in (("pos", n_pos, PHRASE), ("adv", n_adv, CONFUSABLE)):
        d = root / kind
        d.mkdir(parents=True, exist_ok=True)
        for i in range(n):
            v = rng.choices(list(VOICES), weights=list(VOICES.values()))[0]
            spk = rng.randrange(speakers[v]) if speakers[v] > 1 else None
            jobs.append((models, v, spk, rng.choice(texts), rng.uniform(0.75, 1.3), rng.uniform(0.4, 1.0),
                         rng.uniform(0.5, 1.1), d / f"{i:05d}_{v}_{spk}.wav"))
    t = time.time()
    with Pool(procs) as p:
        for i, _ in enumerate(p.imap_unordered(synth, jobs, chunksize=16)):
            if i % 500 == 0:
                print(f"{i}/{len(jobs)} {time.time() - t:.0f} s", file=sys.stderr)
    print(f"generated {len(jobs)} clips in {time.time() - t:.0f} s")


# ------------------------------------------------------------------ features

def load(path):
    x, sr = sf.read(str(path), dtype="float32")
    if x.ndim > 1:
        x = x.mean(axis=1)
    if sr != SR:
        g = np.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g).astype(np.float32)
    return x


def trim(x, rel_db=-35.0):
    f = 160
    n = len(x) // f
    e = 10 * np.log10(np.mean(x[: n * f].reshape(n, f) ** 2, axis=1) + 1e-12)
    on = np.where(e > e.max() + rel_db)[0]
    return x[max(0, on[0] * f - 320): min(len(x), (on[-1] + 1) * f + 320)] if len(on) else x


def rir(rng, rt60):
    n = int(rt60 * SR)
    t = np.arange(n) / SR
    h = rng.standard_normal(n) * np.exp(-6.9 * t / rt60) * 0.3
    h[: int(0.002 * SR)] = 0
    h[0] = 1.0
    return (h / np.sqrt((h ** 2).sum())).astype(np.float32)


def augment(clips, noise, rng, rounds):
    """Places each clip at the end of a 2 s window (with jitter) over background noise."""
    out = []
    for _ in range(rounds):
        for x in clips:
            x = trim(x)[: WIN - 1600]
            if rng.random() < 0.4:
                x = fftconvolve(x, rir(rng, rng.uniform(0.2, 0.7)))[: len(x) + 2400].astype(np.float32)[: WIN - 800]
            rms = np.sqrt(np.mean(x ** 2)) + 1e-9
            x = x / rms * 10 ** (rng.uniform(-35, -18) / 20)
            y = np.zeros(WIN, np.float32)
            end = WIN - int(rng.uniform(0.0, 0.25) * SR)
            start = max(0, end - len(x))
            y[start:end] = x[len(x) - (end - start):]
            if rng.random() < 0.15:
                y += rng.standard_normal(WIN).astype(np.float32) * 10 ** (-65 / 20)
            else:
                nz = noise[rng.integers(len(noise))]
                o = rng.integers(0, len(nz) - WIN)
                seg = nz[o:o + WIN]
                seg = seg / (np.sqrt(np.mean(seg ** 2)) + 1e-9)
                snr = rng.uniform(0, 25)
                y += seg * np.sqrt(np.mean(x ** 2)) * 10 ** (-snr / 20)
            out.append(np.clip(y * 32767, -32768, 32767).astype(np.int16))
    return np.stack(out)


def features_model(oww_dir):
    from openwakeword.utils import AudioFeatures
    return AudioFeatures(melspec_model_path=str(oww_dir / "melspectrogram.onnx"),
                         embedding_model_path=str(oww_dir / "embedding_model.onnx"), ncpu=4, inference_framework="onnx")


def stream_windows(af, x, stride):
    """All 16-embedding windows of a long recording, every `stride` embeddings."""
    x16 = np.clip(x * 32767, -32768, 32767).astype(np.int16)
    emb = af._get_embeddings(x16)
    if emb.ndim == 1 or len(emb) < 16:
        return np.zeros((0, 16, 96), np.float32)
    idx = range(0, len(emb) - 15, stride)
    return np.stack([emb[i:i + 16] for i in idx]).astype(np.float32)


def cmd_features(root, oww_dir, mls_dev, noise_dir, rounds):
    rng = np.random.default_rng(5)
    af = features_model(oww_dir)
    noise = [load(p) for p in sorted(noise_dir.glob("*.wav"))]
    feats = root / "feats"
    feats.mkdir(exist_ok=True)
    for kind in ("pos", "adv"):
        files = sorted((root / kind).glob("*.wav"))
        clips = [load(f) for f in files]
        x = augment(clips, noise, rng, rounds if kind == "pos" else 1)
        t = time.time()
        f = af.embed_clips(x, batch_size=256, ncpu=4).astype(np.float16)
        np.save(feats / f"{kind}.npy", f)
        print(kind, f.shape, f"{time.time() - t:.0f} s")
    # German read speech (MLS dev, speakers disjoint from the test split).
    rows = [json.loads(l) for l in (mls_dev / "manifest.jsonl").read_text(encoding="utf-8").splitlines()]
    out = []
    for i, r in enumerate(rows):
        out.append(stream_windows(af, load(mls_dev / r["audio"]), 3))
    f = np.concatenate(out).astype(np.float16)
    np.save(feats / "speech.npy", f)
    print("speech", f.shape)
    out = [stream_windows(af, n * 0.05, 4) for n in noise]
    f = np.concatenate(out).astype(np.float16)
    np.save(feats / "noise.npy", f)
    print("noise", f.shape)


# ------------------------------------------------------------------ train

class MLP:
    def __init__(self, dims, rng):
        self.W = [rng.standard_normal((a, b)).astype(np.float32) * np.sqrt(2.0 / a) for a, b in zip(dims[:-1], dims[1:])]
        self.b = [np.zeros(b, np.float32) for b in dims[1:]]
        self.m = [np.zeros_like(p) for p in self.W + self.b]
        self.v = [np.zeros_like(p) for p in self.W + self.b]
        self.t = 0

    def forward(self, x):
        hs = [x]
        for i, (W, b) in enumerate(zip(self.W, self.b)):
            z = hs[-1] @ W + b
            hs.append(np.maximum(z, 0) if i < len(self.W) - 1 else z)
        return hs

    def predict(self, x, bs=8192):
        return np.concatenate([1 / (1 + np.exp(-self.forward(x[i:i + bs])[-1][:, 0])) for i in range(0, len(x), bs)])

    def step(self, x, y, w, lr):
        hs = self.forward(x)
        z = hs[-1][:, 0]
        p = 1 / (1 + np.exp(-z))
        g = ((p - y) * w / w.sum())[:, None].astype(np.float32)
        grads_W, grads_b = [], []
        for i in reversed(range(len(self.W))):
            grads_W.insert(0, hs[i].T @ g)
            grads_b.insert(0, g.sum(0))
            if i > 0:
                g = (g @ self.W[i].T) * (hs[i] > 0)
        self.t += 1
        for k, (p_, gr) in enumerate(zip(self.W + self.b, grads_W + grads_b)):
            self.m[k] = 0.9 * self.m[k] + 0.1 * gr
            self.v[k] = 0.999 * self.v[k] + 0.001 * gr * gr
            mh = self.m[k] / (1 - 0.9 ** self.t)
            vh = self.v[k] / (1 - 0.999 ** self.t)
            p_ -= lr * mh / (np.sqrt(vh) + 1e-8)
        eps = 1e-7
        return float(-(w * (y * np.log(p + eps) + (1 - y) * np.log(1 - p + eps))).sum() / w.sum())


def cmd_train(root, steps, max_neg_weight, hidden):
    feats = root / "feats"
    rng = np.random.default_rng(0)
    flat = lambda a: a.reshape(len(a), -1).astype(np.float32)
    pos = flat(np.load(feats / "pos.npy"))
    adv = flat(np.load(feats / "adv.npy"))
    speech = flat(np.load(feats / "speech.npy"))
    noise = flat(np.load(feats / "noise.npy"))
    acav = np.memmap(root / "acav_330k_16x96_f16.raw", dtype=np.float16, mode="r").reshape(-1, 16 * 96)
    # Hold out 10 % of positives/confusables and 20 % of the speech for validation.
    def split(a, frac):
        idx = rng.permutation(len(a))
        k = int(len(a) * frac)
        return a[idx[k:]], a[idx[:k]]
    pos, pos_val = split(pos, 0.1)
    adv, adv_val = split(adv, 0.1)
    speech, speech_val = split(speech, 0.2)
    print("pos", pos.shape, "adv", adv.shape, "speech", speech.shape, "noise", noise.shape, "acav", acav.shape)

    model = MLP([16 * 96, hidden, hidden, 1], rng)
    bs = {"pos": 256, "adv": 64, "speech": 192, "noise": 64, "acav": 512}
    t0 = time.time()
    for step in range(steps):
        # Warm-up, then cosine decay; the negative weight ramps up like openWakeWord's auto_train.
        lr = 1e-3 * min(1.0, step / (steps * 0.1)) * 0.5 * (1 + np.cos(np.pi * step / steps))
        wneg = 1 + (max_neg_weight - 1) * step / steps
        xs = [pos[rng.integers(len(pos), size=bs["pos"])], adv[rng.integers(len(adv), size=bs["adv"])],
              speech[rng.integers(len(speech), size=bs["speech"])], noise[rng.integers(len(noise), size=bs["noise"])]]
        ai = np.sort(rng.integers(len(acav), size=bs["acav"]))
        xs.append(np.asarray(acav[ai], dtype=np.float32))
        x = np.concatenate(xs)
        y = np.concatenate([np.ones(bs["pos"]), np.zeros(len(x) - bs["pos"])]).astype(np.float32)
        w = np.where(y > 0, 1.0, wneg).astype(np.float32)
        loss = model.step(x, y, w, lr)
        if step % 2000 == 0 or step == steps - 1:
            pv = model.predict(pos_val)
            print(f"step {step} loss {loss:.4f} wneg {wneg:.0f} val recall@0.5 {np.mean(pv >= 0.5):.3f} "
                  f"adv FA {np.mean(model.predict(adv_val) >= 0.5):.3f} speech FA {np.sum(model.predict(speech_val) >= 0.5)} "
                  f"/ {len(speech_val)} windows ({time.time() - t0:.0f} s)", flush=True)
    np.savez(root / "mlp.npz", *model.W, *model.b)
    print(f"trained in {time.time() - t0:.0f} s")


def cmd_export(root, out):
    import onnx
    from onnx import TensorProto, helper, numpy_helper
    d = np.load(root / "mlp.npz")
    arrs = [d[f"arr_{i}"] for i in range(len(d.files))]
    n = len(arrs) // 2
    W, b = arrs[:n], arrs[n:]
    nodes = [helper.make_node("Reshape", ["x", "shape"], ["h0"])]
    inits = [numpy_helper.from_array(np.array([1, 16 * 96], np.int64), "shape")]
    for i in range(n):
        inits += [numpy_helper.from_array(W[i].astype(np.float32), f"W{i}"), numpy_helper.from_array(b[i].astype(np.float32), f"b{i}")]
        nodes.append(helper.make_node("Gemm", [f"h{i}", f"W{i}", f"b{i}"], [f"z{i}"]))
        if i < n - 1:
            nodes.append(helper.make_node("Relu", [f"z{i}"], [f"h{i + 1}"]))
        else:
            nodes.append(helper.make_node("Sigmoid", [f"z{i}"], ["score"]))
    g = helper.make_graph(nodes, "hey_pilo", [helper.make_tensor_value_info("x", TensorProto.FLOAT, [1, 16, 96])],
                          [helper.make_tensor_value_info("score", TensorProto.FLOAT, [1, 1])], inits)
    m = helper.make_model(g, opset_imports=[helper.make_opsetid("", 13)])
    m.ir_version = 8
    onnx.checker.check_model(m)
    onnx.save(m, str(out))
    print("saved", out, pathlib.Path(out).stat().st_size, "bytes")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd")
    ap.add_argument("--root", default="testdata/train")
    ap.add_argument("--models", default="models/piper")
    ap.add_argument("--oww", default="models/oww")
    ap.add_argument("--mls-dev", default="testdata/mls/dev")
    ap.add_argument("--noise", default="testdata/noise/train")
    ap.add_argument("--n-pos", type=int, default=4000)
    ap.add_argument("--n-adv", type=int, default=2000)
    ap.add_argument("--procs", type=int, default=6)
    ap.add_argument("--rounds", type=int, default=2)
    ap.add_argument("--steps", type=int, default=20000)
    ap.add_argument("--max-neg-weight", type=float, default=200)
    ap.add_argument("--hidden", type=int, default=64)
    ap.add_argument("--out", default="models/oww/hey_pilo_spike.onnx")
    a = ap.parse_args()
    root = pathlib.Path(a.root)
    if a.cmd == "gen":
        cmd_gen(root, pathlib.Path(a.models), a.n_pos, a.n_adv, a.procs)
    elif a.cmd == "features":
        cmd_features(root, pathlib.Path(a.oww), pathlib.Path(a.mls_dev), pathlib.Path(a.noise), a.rounds)
    elif a.cmd == "train":
        cmd_train(root, a.steps, a.max_neg_weight, a.hidden)
    elif a.cmd == "export":
        cmd_export(root, a.out)
    else:
        raise SystemExit(f"unknown {a.cmd}")


if __name__ == "__main__":
    main()
