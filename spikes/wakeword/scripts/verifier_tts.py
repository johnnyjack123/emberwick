"""Weak extra test for "only my voice", on TTS voices (Windows OneCore):
does a per-user check reject *other* voices saying the same wake phrase?

For every target voice: enrol with 3 of its 9 "Hey Jarvis" variants (rate 1.0,
three pitches) plus its follow-up command clips as negative speech, then
score all other clips. Compared:
  - openWakeWord custom verifier (logistic regression on the 16x96 features,
    exactly openwakeword.custom_verifier_model.train_verifier_model)
  - speaker embedding (sherpa-onnx model, cosine to the enrolment centroid;
    identical numbers to the Rust implementation, checked with ref_spk.py)

TTS voices vary far less within a voice and more between voices than real
people, so this only shows the mechanism, not real-world error rates.

Usage: python -I scripts/verifier_tts.py <tts/win dir> <models/oww> <speaker model.onnx> [spk threshold]
"""
import collections
import pathlib
import sys

import numpy as np
import sherpa_onnx
import soundfile as sf
from openwakeword.custom_verifier_model import train_verifier_model
from openwakeword.model import Model

win, oww_dir, spk_model = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]), sys.argv[3]
spk_th = float(sys.argv[4]) if len(sys.argv) > 4 else 0.5


def new_oww():
    return Model(wakeword_models=[str(oww_dir / "hey_jarvis_v0.1.onnx")], inference_framework="onnx",
                 melspec_model_path=str(oww_dir / "melspectrogram.onnx"),
                 embedding_model_path=str(oww_dir / "embedding_model.onnx"))


def pad(x):
    z = np.zeros(16000, np.int16)
    return np.concatenate([z, z, x, z])


def best_features(m, x):
    """Base score and the 16x96 features at the chunk with the highest score."""
    m.reset()
    best = (0.0, None)
    for i in range(0, len(x) - 1280 + 1, 1280):
        s = float(m.predict(x[i:i + 1280])["hey_jarvis_v0.1"])
        if s > best[0]:
            best = (s, m.preprocessor.get_features(16)[0].copy())
    return best


def all_features(m, x):
    m.reset()
    out = []
    for i in range(0, len(x) - 1280 + 1, 1280):
        m.predict(x[i:i + 1280])
        out.append(m.preprocessor.get_features(16)[0].copy())
    return out[5:]


ext = sherpa_onnx.SpeakerEmbeddingExtractor(sherpa_onnx.SpeakerEmbeddingExtractorConfig(model=spk_model, num_threads=1))


def trim(x16):
    x = x16.astype(np.float32)
    n = len(x) // 160
    e = 10 * np.log10(np.mean(x[: n * 160].reshape(n, 160) ** 2, axis=1) + 1e-3)
    on = np.where(e > e.max() - 35)[0]
    return x16[max(0, on[0] * 160 - 320): (on[-1] + 1) * 160 + 320]


def eer(pairs):
    s = np.array([p[0] for p in pairs])
    y = np.array([p[1] for p in pairs])
    best = (2.0, 0.5, 0.0)
    for th in np.unique(s):
        far = np.mean(s[y == 0] >= th)
        frr = np.mean(s[y == 1] < th)
        if abs(far - frr) < best[0]:
            best = (abs(far - frr), (far + frr) / 2, th)
    return best[1], best[2]


def emb(x16):
    s = ext.create_stream()
    s.accept_waveform(16000, x16.astype(np.float32) / 32768)
    s.input_finished()
    e = np.array(ext.compute(s))
    return e / np.linalg.norm(e)


clips = {}
for f in sorted((win / "jarvis").glob("*.wav")):
    voice, rate, pitch = f.stem.split("_")
    x, _ = sf.read(str(f), dtype="int16")
    clips[(voice, rate, pitch)] = x
cmds = collections.defaultdict(list)
for f in sorted((win / "cmd").glob("*.wav")):
    x, _ = sf.read(str(f), dtype="int16")
    cmds[f.stem.split("_")[0]].append(x)

m = new_oww()
base = {k: best_features(m, pad(x)) for k, x in clips.items()}
# Only the phrase itself, as the app would cut it out around the detection.
embs = {k: emb(trim(x)) for k, x in clips.items()}
voices = sorted({k[0] for k in clips})
res = {"verifier": [], "speaker": []}
trials = {"verifier": [], "speaker": []}
for v in voices:
    enrol = [k for k in clips if k[0] == v and k[1] == "1.0"]
    pos_feats = [base[k][1] for k in enrol if base[k][0] >= 0.5]
    if len(pos_feats) < 2:
        print(f"{v}: base model fires on {len(pos_feats)}/3 enrolment clips, skipped for the verifier")
    else:
        neg_feats = [f for c in cmds[v] for f in all_features(m, pad(c))]
        X = np.stack(pos_feats * 5 + neg_feats)
        y = np.array([1] * (len(pos_feats) * 5) + [0] * len(neg_feats))
        clf = train_verifier_model(X, y)
        own = [k for k in clips if k[0] == v and k not in enrol and base[k][0] >= 0.5]
        other = [k for k in clips if k[0] != v and base[k][0] >= 0.5]
        score = lambda k: float(clf.predict_proba(base[k][1][None])[0][-1])
        acc = lambda ks: float(np.mean([score(k) >= 0.5 for k in ks])) if ks else float("nan")
        res["verifier"].append((v, acc(own), acc(other)))
        trials["verifier"] += [(score(k), 1) for k in own] + [(score(k), 0) for k in other]
    c = np.mean([embs[k] for k in enrol], axis=0)
    c /= np.linalg.norm(c)
    own = [k for k in clips if k[0] == v and k not in enrol]
    other = [k for k in clips if k[0] != v]
    res["speaker"].append((v, float(np.mean([embs[k] @ c >= spk_th for k in own])), float(np.mean([embs[k] @ c >= spk_th for k in other]))))
    trials["speaker"] += [(float(embs[k] @ c), 1) for k in own] + [(float(embs[k] @ c), 0) for k in other]

for name, rows in res.items():
    print(f"== {name}: target voice accepted / other voices accepted")
    for v, a, b in rows:
        print(f"  {v:8s} own {a:.2f}  others {b:.3f}")
    a = np.nanmean([r[1] for r in rows])
    b = np.nanmean([r[2] for r in rows])
    print(f"  mean     own {a:.3f}  others {b:.3f}  ({len(rows)} target voices)")

for name, pairs in trials.items():
    e, th = eer(pairs)
    print(f"{name}: EER {e:.1%} at threshold {th:.3f} ({sum(p[1] for p in pairs)} target / {sum(1 - p[1] for p in pairs)} impostor trials)")
