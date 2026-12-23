"""Test data for the wake-word spike (everything synthetic or public, nothing recorded).

Subcommands (run in this order):
  win-jobs   write the job list for scripts/tts_windows.ps1 (local OneCore voices)
  piper      synthesise phrases with Piper voices (local ONNX TTS)
  streams    mix the clean clips into long positive test streams with noise/reverb + event JSON
  lists      negative playlists (MLS German test, DEMAND noise, FLEURS) and confusable-phrase streams
  cpu        2-minute WAVs for the real-time CPU measurement (speech / quiet room)

Usage: python -I scripts/prepare_data.py <subcommand> [--root testdata]
"""

import argparse
import json
import pathlib
import random

import numpy as np
import soundfile as sf
from scipy.signal import fftconvolve, resample_poly

SR = 16000
PHRASES = {"jarvis": "Hey Jarvis", "pilo": "Hey Pilo",
           # Freely typed phrases for the ASR-based detector (Windows voices only).
           "lumo": "Okay Lumo", "rechner": "Hallo Rechner"}
# Follow-up commands: a wake word is usually followed by speech without a long pause.
COMMANDS = {"de": "wie wird das Wetter morgen?", "en": "what's the weather like tomorrow?"}
WIN_VOICES = {
    "Hedda": "de", "Katja": "de", "Stefan": "de",
    "David": "en", "Mark": "en", "Zira": "en", "George": "en", "Hazel": "en", "Susan": "en",
    "Frank": "nl", "Paul": "fr", "Julie": "fr", "Pablo": "es", "Laura": "es", "Cosimo": "it",
}
RATES = [0.85, 1.0, 1.2]
PITCHES = ["-10%", "+0%", "+10%"]
# Piper voices used only for testing (never for the custom-word training).
PIPER_TEST = ["de_DE-karlsson-low", "de_DE-ramona-low", "de_DE-pavoque-low"]
# German Piper voices that may be used in training "Hey Pilo"; for the
# pretrained "Hey Jarvis" they are unseen test voices as well.
PIPER_DE_TRAIN = ["de_DE-kerstin-low", "de_DE-eva_k-x_low", "de_DE-thorsten_emotional-medium"]
CONFUSABLE = {
    "jarvis": ["Hey Travis", "Hey Davis", "Hey Charlie", "Jarvis", "Hey Harvey", "Service", "Hey Jakob",
               "Jahresbericht", "Hey, war das alles?", "Hey Jens"],
    "pilo": ["Hey Milo", "Hey Pablo", "Pilot", "Hey Philipp", "Hey Kilo", "Hey Paula", "Pillow", "Hey Pirlo",
             "Hey Lilo", "Heilpraktiker", "Hey, wie viel kostet das Kilo?", "Peter Pan"],
    "lumo": ["Okay Luna", "Okay Lumi", "Okay Nemo", "Okay Bruno", "Okay Polo", "Okay Google", "Lumo", "Hey Lumo",
             "Okay, du Mops", "Okay, wo bleibt sie?", "Okay Lukas", "Ottomotor"],
    "rechner": ["Hallo Rainer", "Hallo Rechnung", "Hallo Rentner", "Rechner", "Hallo Rechte", "Halle Rechner",
                "Hallo Recher", "Taschenrechner", "Hallo, rechnen wir?", "Hallo Recknagel", "Hallo Leckner",
                "Also, rechne"],
}
CONF_VOICES = ["Hedda", "Katja", "Stefan", "David", "Zira", "George"]


def load(path):
    x, sr = sf.read(str(path), dtype="float32", always_2d=False)
    if x.ndim > 1:
        x = x.mean(axis=1)
    if sr != SR:
        g = np.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g).astype(np.float32)
    return x


def trim(x, rel_db=-35.0):
    """Cut leading/trailing silence (10 ms frames below peak + rel_db)."""
    f = 160
    n = len(x) // f
    if n == 0:
        return x
    e = 10 * np.log10(np.mean(x[: n * f].reshape(n, f) ** 2, axis=1) + 1e-12)
    on = np.where(e > e.max() + rel_db)[0]
    if len(on) == 0:
        return x
    return x[max(0, on[0] * f - 480): min(len(x), (on[-1] + 1) * f + 480)]


def active_rms(x):
    f = 160
    n = len(x) // f
    e = np.mean(x[: n * f].reshape(n, f) ** 2, axis=1)
    act = e[e > e.max() * 10 ** (-35 / 10)]
    return float(np.sqrt(act.mean() + 1e-12))


def rir(rng, rt60=0.4):
    """Synthetic room impulse response: direct path + exponentially decaying noise."""
    n = int(rt60 * SR)
    t = np.arange(n) / SR
    h = rng.standard_normal(n) * np.exp(-6.9 * t / rt60) * 0.3
    h[:int(0.002 * SR)] = 0
    h[0] = 1.0
    return (h / np.sqrt((h ** 2).sum())).astype(np.float32)


class NoiseBed:
    def __init__(self, files, rng):
        self.noise = [load(f) for f in files]
        self.rng = rng

    def take(self, n):
        x = self.noise[self.rng.randrange(len(self.noise))]
        start = self.rng.randrange(0, len(x) - n) if len(x) > n else 0
        seg = x[start:start + n]
        if len(seg) < n:
            seg = np.pad(seg, (0, n - len(seg)), mode="wrap")
        return seg / (np.sqrt(np.mean(seg ** 2)) + 1e-9)


# ------------------------------------------------------------------ win-jobs

def cmd_win_jobs(root, words):
    out = root / "tts" / "win"
    jobs = []
    for word, phrase in PHRASES.items():
        if word not in words:
            continue
        for voice, lang in WIN_VOICES.items():
            d = out / word
            d.mkdir(parents=True, exist_ok=True)
            for r in RATES:
                for p in PITCHES:
                    jobs.append({"voice": voice, "text": phrase, "rate": r, "pitch": p,
                                 "out": str((d / f"{voice}_{r}_{p}.wav").resolve())})
    # Follow-up commands once per voice and rate.
    d = out / "cmd"
    if "cmd" in words:
        d.mkdir(parents=True, exist_ok=True)
    else:
        d = None
    for voice, lang in WIN_VOICES.items() if d else []:
        text = COMMANDS["de" if lang == "de" else "en"]
        for r in RATES:
            jobs.append({"voice": voice, "text": text, "rate": r, "pitch": "+0%",
                         "out": str((d / f"{voice}_{r}.wav").resolve())})
    for word, phrases in CONFUSABLE.items():
        if word not in words:
            continue
        d = out / f"conf_{word}"
        d.mkdir(parents=True, exist_ok=True)
        for i, text in enumerate(phrases):
            for voice in CONF_VOICES:
                for r in (0.9, 1.1):
                    jobs.append({"voice": voice, "text": text, "rate": r, "pitch": "+0%",
                                 "out": str((d / f"{i:02d}_{voice}_{r}.wav").resolve())})
    (root / "tts").mkdir(parents=True, exist_ok=True)
    (root / "tts" / "win_jobs.json").write_text(json.dumps(jobs, indent=0), encoding="utf-8")
    print(len(jobs), "jobs")


# ------------------------------------------------------------------ piper

def piper_synth(voice_path, text, speaker, length, noise, noise_w):
    from piper import PiperVoice, SynthesisConfig
    key = str(voice_path)
    if key not in piper_synth.cache:
        piper_synth.cache[key] = PiperVoice.load(key)
    v = piper_synth.cache[key]
    cfg = SynthesisConfig(speaker_id=speaker, length_scale=length, noise_scale=noise, noise_w_scale=noise_w)
    chunks = list(v.synthesize(text, syn_config=cfg))
    x = np.concatenate([c.audio_float_array for c in chunks]).astype(np.float32)
    sr = chunks[0].sample_rate
    if sr != SR:
        g = np.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g).astype(np.float32)
    return x


piper_synth.cache = {}


def cmd_piper(root, models):
    """Test clips from Piper voices: 3 held-out German voices for both words,
    plus the German training voices for "Hey Jarvis" only."""
    out = root / "tts" / "piper"
    rng = random.Random(1)
    for word, phrase in PHRASES.items():
        voices = PIPER_TEST + (PIPER_DE_TRAIN if word == "jarvis" else [])
        d = out / word
        d.mkdir(parents=True, exist_ok=True)
        for v in voices:
            cfg = json.loads((models / f"{v}.onnx.json").read_text(encoding="utf-8"))
            speakers = range(cfg.get("num_speakers", 1)) if cfg.get("num_speakers", 1) > 1 else [None]
            for spk in speakers:
                for length in (0.85, 1.0, 1.2):
                    for k in range(2):
                        name = d / f"{v}_{spk}_{length}_{k}.wav"
                        if name.exists():
                            continue
                        x = piper_synth(models / f"{v}.onnx", phrase, spk, length, rng.uniform(0.5, 0.9), rng.uniform(0.6, 1.0))
                        sf.write(str(name), x, SR, subtype="PCM_16")
        print(word, len(list(d.glob("*.wav"))))


# ------------------------------------------------------------------ streams

CONDS = ["clean", "snr20", "snr10", "snr5", "reverb"]


def build_stream(clips, bed, rng, out_wav, follow=None):
    """clips: list of (path, labels). Writes a continuous stream with one
    event per clip and condition."""
    pieces, events = [], []
    pos = 0
    np_rng = np.random.default_rng(rng.randrange(1 << 30))
    for path, labels in clips:
        x = trim(load(path))
        x = x / (active_rms(x) + 1e-9) * 10 ** ((-26 + rng.uniform(-4, 4)) / 20)
        for cond in CONDS:
            y = x
            if cond == "reverb":
                y = fftconvolve(y, rir(np_rng, rng.uniform(0.3, 0.6)))[: len(y) + SR // 4].astype(np.float32)
                y = y / (active_rms(y) + 1e-9) * active_rms(x)
            tail = np.zeros(0, np.float32)
            if follow is not None and rng.random() < 0.5:
                cmd = follow(labels)
                if cmd is not None:
                    c = trim(load(cmd))
                    c = c / (active_rms(c) + 1e-9) * active_rms(x)
                    tail = np.concatenate([np.zeros(int(0.15 * SR), np.float32), c])
                    labels = {**labels, "follow": "cmd"}
            else:
                labels = {**labels, "follow": "none"}
            pre, post = int(1.5 * SR), int(1.5 * SR)
            seg = np.concatenate([np.zeros(pre, np.float32), y, tail, np.zeros(post, np.float32)])
            speech_rms = active_rms(x)
            if cond == "clean":
                noise = np_rng.standard_normal(len(seg)).astype(np.float32) * 10 ** (-65 / 20)
            else:
                snr = {"snr20": 20, "snr10": 10, "snr5": 5, "reverb": 20}[cond]
                noise = bed.take(len(seg)) * speech_rms * 10 ** (-snr / 20)
            seg = seg + noise
            events.append({"start": pos + pre, "end": pos + pre + len(y),
                           "labels": {**labels, "cond": cond}})
            pieces.append(seg)
            pos += len(seg)
    audio = np.concatenate(pieces)
    peak = np.abs(audio).max()
    if peak > 0.99:
        audio = audio / peak * 0.99
    sf.write(str(out_wav), audio, SR, subtype="PCM_16")
    pathlib.Path(out_wav).with_suffix(".json").write_text(json.dumps({"events": events}), encoding="utf-8")
    print(out_wav, len(events), f"{len(audio) / SR / 60:.1f} min")


def cmd_streams(root, words, src):
    rng = random.Random(7)
    bed = NoiseBed(sorted((src / "noise" / "test").glob("*.wav")), rng)
    sdir = root / "streams"
    sdir.mkdir(parents=True, exist_ok=True)
    win = root / "tts" / "win"
    cmd_dir = src / "tts" / "win" / "cmd"
    for word in PHRASES:
        if word not in words:
            continue
        clips = []
        for f in sorted((win / word).glob("*.wav")):
            voice, rate, pitch = f.stem.split("_")
            clips.append((f, {"src": "win", "voice": voice, "lang": WIN_VOICES[voice], "rate": rate, "pitch": pitch}))
        for f in sorted((root / "tts" / "piper" / word).glob("*.wav")):
            v = f.stem.split("_")
            voice = "_".join(v[:-3])
            held_out = voice in PIPER_TEST
            clips.append((f, {"src": "piper" if held_out else "piper_de_train", "voice": voice, "lang": "de", "rate": v[-2]}))

        def follow(labels):
            if labels["src"] != "win":
                return None
            cands = sorted(cmd_dir.glob(f"{labels['voice']}_*.wav"))
            return rng.choice(cands) if cands else None

        build_stream(clips, bed, rng, sdir / f"pos_{word}.wav", follow)


# ------------------------------------------------------------------ lists

def cmd_lists(root, fleurs_dir, words, src):
    ldir = root / "lists"
    ldir.mkdir(parents=True, exist_ok=True)
    if (root / "mls").exists():
        mls = [json.loads(l) for l in (root / "mls" / "test" / "manifest.jsonl").read_text(encoding="utf-8").splitlines()]
        (ldir / "mls_test.txt").write_text("\n".join(str((root / "mls" / "test" / r["audio"]).resolve()) for r in mls), encoding="utf-8")
        (ldir / "noise_test.txt").write_text("\n".join(str(p.resolve()) for p in sorted((root / "noise" / "test").glob("*.wav"))), encoding="utf-8")
    if fleurs_dir and pathlib.Path(fleurs_dir).exists():
        (ldir / "fleurs.txt").write_text("\n".join(str(p.resolve()) for p in sorted(pathlib.Path(fleurs_dir).glob("*.wav"))), encoding="utf-8")
    # Confusable phrases as one stream per word, with gaps of low noise.
    rng = np.random.default_rng(3)
    for word in CONFUSABLE:
        if word not in words:
            continue
        parts, events, pos = [], [], 0
        cdir = root / "tts" / "win" / f"conf_{word}"
        if not cdir.exists():
            cdir = src / "tts" / "win" / f"conf_{word}"
        files = sorted(cdir.glob("*.wav"))
        for f in files:
            x = trim(load(f))
            x = x / (active_rms(x) + 1e-9) * 10 ** (-26 / 20)
            gap = rng.standard_normal(int(2.0 * SR)).astype(np.float32) * 10 ** (-65 / 20)
            parts += [gap, x]
            idx, voice, rate = f.stem.split("_")
            events.append({"start": pos + len(gap), "end": pos + len(gap) + len(x),
                           "labels": {"phrase": CONFUSABLE[word][int(idx)], "voice": voice, "rate": rate}})
            pos += len(gap) + len(x)
        parts.append(np.zeros(2 * SR, np.float32))
        (root / "streams").mkdir(parents=True, exist_ok=True)
        out = root / "streams" / f"conf_{word}.wav"
        sf.write(str(out), np.concatenate(parts), SR, subtype="PCM_16")
        out.with_suffix(".json").write_text(json.dumps({"events": events}), encoding="utf-8")
        (ldir / f"conf_{word}.txt").write_text(str(out.resolve()), encoding="utf-8")
        print(out, len(files), "phrases")
    for p in sorted(ldir.glob("*.txt")):
        print(p.name, len(p.read_text(encoding="utf-8").splitlines()), "files")


# ------------------------------------------------------------------ cpu

def cmd_cpu(root):
    out = root / "cpu"
    out.mkdir(parents=True, exist_ok=True)
    mls = sorted((root / "mls" / "test").rglob("*.wav"))
    speech = []
    for f in mls[::37]:
        speech.append(load(f))
        if sum(len(s) for s in speech) > 125 * SR:
            break
    sp = np.concatenate(speech)[: 125 * SR]
    sf.write(str(out / "speech.wav"), sp, SR, subtype="PCM_16")
    q = load(root / "noise" / "test" / "DLIVING.wav")[: 125 * SR]
    q = q / (np.sqrt(np.mean(q ** 2)) + 1e-9) * 10 ** (-50 / 20)
    sf.write(str(out / "quiet.wav"), q, SR, subtype="PCM_16")
    print("cpu wavs written")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd")
    ap.add_argument("--root", default="testdata")
    ap.add_argument("--models", default="models/piper")
    ap.add_argument("--fleurs", default="")
    ap.add_argument("--words", default="jarvis,pilo,cmd")
    # Shared inputs (noise, command clips) when writing new data elsewhere.
    ap.add_argument("--src", default="")
    a = ap.parse_args()
    root = pathlib.Path(a.root)
    words = set(a.words.split(","))
    src = pathlib.Path(a.src) if a.src else root
    if a.cmd == "win-jobs":
        cmd_win_jobs(root, words)
    elif a.cmd == "piper":
        cmd_piper(root, pathlib.Path(a.models))
    elif a.cmd == "streams":
        cmd_streams(root, words, src)
    elif a.cmd == "lists":
        cmd_lists(root, a.fleurs, words, src)
    elif a.cmd == "cpu":
        cmd_cpu(root)
    else:
        raise SystemExit(f"unknown {a.cmd}")


if __name__ == "__main__":
    main()
