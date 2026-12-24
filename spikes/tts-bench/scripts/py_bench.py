"""Measures TTS engines that only have Python reference implementations.

Writes the same run.json/WAV layout as `tts-bench run`, so `tts-bench asr`
scores them with Parakeet exactly like the Rust engines. The texts come from
`tts-bench texts --lang de|en` (same segmentation and normalisation).

    python -X utf8 -I py_bench.py --engine kokoro:af_heart --jobs jobs_en.json \
        --data <main checkout>/spikes/tts-bench --label kokoro_af_heart

Engines (models under <data>/models):
    kokoro:<voice>[:q]     Kokoro-82M v1.0 English (misaki G2P), q = int8 graph
    kokoro-de:df_kerstin   German Kokoro fine-tune (crane), espeak-ng phonemes
    kitten:<voice>         Kitten TTS 2 mini int8 (German via espeak-ng)
    kitten-nano:<voice>    Kitten TTS 2 nano int8, one small model per language
    supertonic:<style>     Supertonic 3 (graphemes)
    chatterbox:<ref.wav>   Chatterbox Multilingual ONNX (q4 LM), reference voice
"""

from __future__ import annotations

import argparse
import ctypes
import ctypes.wintypes as wt
import json
import os
import sys
import time
from pathlib import Path

import numpy as np


class PMC(ctypes.Structure):
    _fields_ = [
        ("cb", wt.DWORD),
        ("PageFaultCount", wt.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
        ("PrivateUsage", ctypes.c_size_t),
    ]


def mem() -> dict:
    c = PMC()
    c.cb = ctypes.sizeof(PMC)
    k32 = ctypes.WinDLL("kernel32")
    psapi = ctypes.WinDLL("psapi")
    k32.GetCurrentProcess.restype = wt.HANDLE
    psapi.GetProcessMemoryInfo.argtypes = [wt.HANDLE, ctypes.POINTER(PMC), wt.DWORD]
    psapi.GetProcessMemoryInfo(k32.GetCurrentProcess(), ctypes.byref(c), c.cb)
    mb = 1024 * 1024
    return {
        "private_mb": c.PrivateUsage / mb,
        "working_set_mb": c.WorkingSetSize / mb,
        # PeakPagefileUsage is the peak of the private commit charge.
        "peak_private_mb": c.PeakPagefileUsage / mb,
        "peak_working_set_mb": c.PeakWorkingSetSize / mb,
    }


def session(path, threads):
    import onnxruntime as ort

    so = ort.SessionOptions()
    so.intra_op_num_threads = threads
    so.inter_op_num_threads = 1
    # Same as the Rust runs: no arena, so the memory figures show what the model needs.
    so.enable_cpu_mem_arena = False
    return ort.InferenceSession(str(path), so, providers=["CPUExecutionProvider"])


# ---------------------------------------------------------------------------
# Engines: load(threads) in __init__, synth(text) -> (float32 audio, sr).
# `phonemes` holds the last G2P output for the report.


class Kokoro:
    """Kokoro-82M v1.0: input_ids [1,T] (0-padded), style = voice[T-2], speed."""

    def __init__(self, models, voice, lang, threads, quantized=False, german=False):
        if german:
            root = models / "kokoro-de"
            model = root / "onnx" / "model.onnx"
            vocab = json.load(open(root / "tokenizer.json", encoding="utf-8"))["model"]["vocab"]
        else:
            root = models / "kokoro"
            model = root / "onnx" / ("model_quantized.onnx" if quantized else "model.onnx")
            vocab = json.load(open(root / "tokenizer.json", encoding="utf-8"))["model"]["vocab"]
        self.vocab = vocab
        self.sess = session(model, threads)
        self.voice = np.fromfile(root / "voices" / f"{voice}.bin", dtype=np.float32).reshape(-1, 1, 256)
        self.lang = lang
        if german:
            from misaki.espeak import EspeakG2P

            self.g2p = EspeakG2P(language="de")
        else:
            from misaki import en

            fallback = None
            self.g2p = en.G2P(trf=False, british=voice[0] == "b", fallback=fallback)
        self.phonemes = ""

    def synth(self, text):
        ps, _ = self.g2p(text)
        self.phonemes = ps
        ids = [self.vocab[c] for c in ps if c in self.vocab][:510]
        style = self.voice[min(len(ids), self.voice.shape[0] - 1)]
        tokens = np.array([[0, *ids, 0]], dtype=np.int64)
        names = [i.name for i in self.sess.get_inputs()]
        feed = {names[0]: tokens, "style": style.astype(np.float32), "speed": np.array([1.0], dtype=np.float32)}
        out = self.sess.run(None, feed)[0]
        return np.asarray(out, dtype=np.float32).reshape(-1), 24000


class Kitten:
    def __init__(self, models, voice, lang, threads, weights="int8", repo="kitten-mini", lex=None):
        from kittenml.kittentts2_tiny.model import KittenTTS2Tiny

        self.bart_misses = []
        if lang == "en":
            # The BART fallback for words missing from misaki and CMUdict needs torch,
            # which has no wheel here. Such words are dropped and listed instead.
            import re

            from kittenml.kittentts2_tiny.frontend import english

            misses = self.bart_misses

            def init(fb, model_dir, cmu_lexicon):
                cfg = json.load(open(os.path.join(model_dir, "config.json"), encoding="utf-8"))
                with open(cmu_lexicon, encoding="utf-8") as f:
                    fb.cmu = json.load(f)
                fb.g2i = {c: i for i, c in enumerate(cfg["grapheme_chars"]) if i > 3}
                fb._pieces = re.compile(rf"(\d+)|([{re.escape(''.join(fb.g2i))}]+)|(.)", re.S)
                fb._memo, fb.used, fb.skipped = {}, [], []

            english.Fallback.__init__ = init
            english.Fallback._bart = lambda fb, w: (misses.append(w), "")[1]

        self.m = KittenTTS2Tiny(str(models / repo), weights=weights, threads=threads)
        self.voice = voice
        self.lang = lang
        self.phonemes = ""
        self.lex = json.load(open(lex, encoding="utf-8")) if lex else None
        # Load the session and the G2P now, so load time and memory include them.
        self.m._session(lang)
        self.m.frontend.g2p(lang)

    def synth(self, text):
        if self.lex is not None:
            # Lexicon phonemes (tts-bench lexphon) instead of espeak-ng, mapped
            # to the symbols Kitten's espeak front end produces.
            ps = self.lex[text]
            for a, b in (("aɪ", "I"), ("aʊ", "W"), ("ts", "ʦ"), ("dʒ", "ʤ")):
                ps = ps.replace(a, b)
            self.phonemes = ps
            lang, key = self.m.resolve_voice(self.voice, self.lang)
            return self.m._chunk(lang, key, ps, 1.0, keep_start=True), 24000
        self.phonemes = " | ".join(self.m.phonemize(text, self.lang))
        return self.m.generate(text, voice=self.voice, language=self.lang), 24000


class Supertonic:
    """Supertonic 3: Unicode code points in, flow matching over a latent, vocoder.

    Follows the published inference steps (duration predictor, text encoder,
    `steps` denoising passes, vocoder) with the reference defaults: 8 steps,
    speed 1.05. Text clean-up is reduced to what our normaliser leaves over.
    """

    def __init__(self, models, voice, lang, threads, steps=8):
        root = models / "supertonic" / "onnx"
        cfg = json.load(open(root / "tts.json", encoding="utf-8"))
        self.sr = cfg["ae"]["sample_rate"]
        self.chunk = cfg["ae"]["base_chunk_size"] * cfg["ttl"]["chunk_compress_factor"]
        self.ldim = cfg["ttl"]["latent_dim"] * cfg["ttl"]["chunk_compress_factor"]
        self.indexer = json.load(open(root / "unicode_indexer.json", encoding="utf-8"))
        self.dp, self.enc, self.est, self.voc = (session(root / f"{n}.onnx", threads) for n in ("duration_predictor", "text_encoder", "vector_estimator", "vocoder"))
        st = json.load(open(models / "supertonic" / "voice_styles" / f"{voice}.json", encoding="utf-8"))
        self.ttl = np.array(st["style_ttl"]["data"], dtype=np.float32).reshape(st["style_ttl"]["dims"])
        self.sdp = np.array(st["style_dp"]["data"], dtype=np.float32).reshape(st["style_dp"]["dims"])
        self.lang, self.steps = lang, steps
        self.rng = np.random.default_rng(0)
        self.phonemes = ""

    def _ids(self, text):
        import re
        import unicodedata

        text = unicodedata.normalize("NFKD", text)
        for a, b in {"\u2013": "-", "\u2014": "-", "_": " ", "\u201c": '"', "\u201d": '"', "\u2018": "'", "\u2019": "'", "[": " ", "]": " ", "|": " ", "/": " ", "#": " "}.items():
            text = text.replace(a, b)
        text = re.sub(r"\s+", " ", text).strip()
        if not re.search(r"[.!?;:,'\")\]}\u2026]$", text):
            text += "."
        text = f"<{self.lang}>{text}</{self.lang}>"
        ids = [self.indexer[ord(c)] if ord(c) < len(self.indexer) else -1 for c in text]
        # Characters outside the model's table (-1) would index out of range.
        ids = [i for i in ids if i >= 0]
        return np.array([ids], dtype=np.int64)

    def synth(self, text):
        ids = self._ids(text)
        mask = np.ones((1, 1, ids.shape[1]), dtype=np.float32)
        dur = self.dp.run(None, {"text_ids": ids, "style_dp": self.sdp, "text_mask": mask})[0] / 1.05
        emb = self.enc.run(None, {"text_ids": ids, "style_ttl": self.ttl, "text_mask": mask})[0]
        n_wav = int(float(dur[0]) * self.sr)
        n_lat = (n_wav + self.chunk - 1) // self.chunk
        x = self.rng.standard_normal((1, self.ldim, n_lat)).astype(np.float32)
        lmask = np.ones((1, 1, n_lat), dtype=np.float32)
        total = np.array([self.steps], dtype=np.float32)
        for k in range(self.steps):
            x = self.est.run(None, {"noisy_latent": x, "text_emb": emb, "style_ttl": self.ttl, "text_mask": mask, "latent_mask": lmask,
                                    "current_step": np.array([k], dtype=np.float32), "total_step": total})[0]
        wav = self.voc.run(None, {"latent": x})[0]
        return wav.reshape(-1)[:n_wav].astype(np.float32), self.sr


class Chatterbox:
    START, STOP = 6561, 6562

    def __init__(self, models, ref, lang, threads):
        from tokenizers import Tokenizer
        import soundfile as sf
        from scipy.signal import resample_poly

        root = models / "chatterbox"
        self.tok = Tokenizer.from_file(str(root / "tokenizer.json"))
        # tokenizers 1.0 encodes through a compiled tokenizer.
        if hasattr(self.tok, "compile"):
            self.tok = self.tok.compile()
        self.enc = session(root / "onnx" / "speech_encoder.onnx", threads)
        self.emb = session(root / "onnx" / "embed_tokens.onnx", threads)
        self.lm = session(root / "onnx" / "language_model_q4.onnx", threads)
        self.dec = session(root / "onnx" / "conditional_decoder.onnx", threads)
        a, sr = sf.read(str(ref), dtype="float32", always_2d=True)
        a = a.mean(axis=1)
        if sr != 24000:
            g = np.gcd(sr, 24000)
            a = resample_poly(a, 24000 // g, sr // g).astype(np.float32)
        # The speaker conditioning depends only on the reference, so compute it once
        # (the pill would cache it per voice).
        self.cond = self.enc.run(None, {"audio_values": a[None, :]})
        self.lang = lang
        self.phonemes = ""
        self.lm_inputs = [i.name for i in self.lm.get_inputs()]

    def synth(self, text, max_new=800):
        cond_emb, prompt_token, ref_x_vector, prompt_feat = self.cond
        ids = np.array([self.tok.encode(f"[{self.lang}]{text}").ids], dtype=np.int64)
        pos = np.where(ids >= self.START, 0, np.arange(ids.shape[1])[None, :] - 1)
        feed = {"input_ids": ids, "position_ids": pos.astype(np.int64), "exaggeration": np.array([0.5], dtype=np.float32)}
        gen = np.array([[self.START]], dtype=np.int64)
        past = None
        for i in range(max_new):
            x = self.emb.run(None, feed)[0]
            if i == 0:
                x = np.concatenate((cond_emb, x), axis=1)
                past = {f"past_key_values.{l}.{kv}": np.zeros([1, 16, 0, 64], dtype=np.float32) for l in range(30) for kv in ("key", "value")}
                mask = np.ones((1, x.shape[1]), dtype=np.int64)
            logits, *present = self.lm.run(None, dict(inputs_embeds=x, attention_mask=mask, **past))
            logits = logits[:, -1, :]
            # Repetition penalty 1.2 as in the reference implementation.
            sc = np.take_along_axis(logits, gen, axis=1)
            sc = np.where(sc < 0, sc * 1.2, sc / 1.2)
            logits = logits.copy()
            np.put_along_axis(logits, gen, sc, axis=1)
            nxt = np.argmax(logits, axis=-1, keepdims=True).astype(np.int64)
            gen = np.concatenate((gen, nxt), axis=-1)
            if nxt[0, 0] == self.STOP:
                break
            feed["input_ids"] = nxt
            feed["position_ids"] = np.full((1, 1), i + 1, dtype=np.int64)
            mask = np.concatenate([mask, np.ones((1, 1), dtype=np.int64)], axis=1)
            for j, k in enumerate(past):
                past[k] = present[j]
        tokens = gen[:, 1:]
        if tokens.shape[1] and tokens[0, -1] == self.STOP:
            tokens = tokens[:, :-1]
        tokens = np.concatenate([prompt_token, tokens], axis=1)
        wav = self.dec.run(None, {"speech_tokens": tokens, "speaker_embeddings": ref_x_vector, "speaker_features": prompt_feat})[0]
        self.n_tokens = gen.shape[1]
        return np.squeeze(wav, axis=0).astype(np.float32).reshape(-1), 24000


def load(spec, models, lang, threads):
    kind, _, rest = spec.partition(":")
    parts = rest.split(":") if rest else []
    if kind == "kokoro":
        return Kokoro(models, parts[0], lang, threads, quantized="q" in parts[1:])
    if kind == "kokoro-de":
        return Kokoro(models, parts[0] if parts else "df_kerstin", lang, threads, german=True)
    if kind in ("kitten", "kitten-nano", "kitten-nano-lex"):
        repo = "kitten-mini" if kind == "kitten" else "kitten-nano"
        # kitten-nano-lex: phonemes from the lexicon (`tts-bench lexphon`), not espeak-ng.
        lex = models.parent / "out" / "jobs" / f"lex_{lang}.json" if kind.endswith("-lex") else None
        return Kitten(models, parts[0], lang, threads, weights=parts[1] if len(parts) > 1 else "int8", repo=repo, lex=lex)
    if kind == "supertonic":
        return Supertonic(models, parts[0], lang, threads, steps=int(parts[1]) if len(parts) > 1 else 8)
    if kind == "chatterbox":
        return Chatterbox(models, Path(rest), lang, threads)
    raise SystemExit(f"unknown engine {spec}")


def write_wav(path, a, sr):
    import soundfile as sf

    peak = float(np.max(np.abs(a))) if a.size else 0.0
    if peak > 1.0:
        a = a / peak
    sf.write(str(path), a, sr, subtype="PCM_16")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--engine", required=True)
    ap.add_argument("--jobs", required=True, help="output of `tts-bench texts --lang ..`")
    ap.add_argument("--data", required=True)
    ap.add_argument("--label", required=True)
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--sets", default="first,wer,text,samples")
    args = ap.parse_args()

    jobs = json.load(open(args.jobs, encoding="utf-8"))
    lang = jobs["lang"]
    data = Path(args.data)
    out_dir = data / "out" / args.label
    sample_dir = data / "samples" / args.label
    out_dir.mkdir(parents=True, exist_ok=True)

    # Import the runtime before the baseline, so it is not counted as model memory.
    import onnxruntime  # noqa: F401
    import soundfile  # noqa: F401

    mem_start = mem()
    t = time.perf_counter()
    e = load(args.engine, data / "models", lang, args.threads)
    load_ms = (time.perf_counter() - t) * 1e3
    mem_loaded = mem()
    print(f"{args.engine}: loaded in {load_ms:.0f} ms, private +{mem_loaded['private_mb'] - mem_start['private_mb']:.1f} MB", file=sys.stderr)

    first = {}
    if "first" in args.sets:
        def measure(text, n=5):
            t = time.perf_counter()
            a, sr = e.synth(text)
            cold = (time.perf_counter() - t) * 1e3
            warm = []
            for _ in range(n):
                t = time.perf_counter()
                e.synth(text)
                warm.append((time.perf_counter() - t) * 1e3)
            warm.sort()
            return cold, warm, len(a) / sr

        # Slow engines get fewer warm runs; the median stays comparable.
        n = 2 if args.engine.startswith("chatterbox") else 5
        cold, warm, dur = measure(jobs["first"], n)
        _, warm_p, dur_p = measure(jobs["first_part"], n)
        med, med_p = warm[len(warm) // 2], warm_p[len(warm_p) // 2]
        print(f"first audio: cold {cold:.0f} ms, warm {med:.0f} ms for {dur:.2f} s; up to the comma {med_p:.0f} ms for {dur_p:.2f} s", file=sys.stderr)
        first = {"text": jobs["first"], "chars": len(jobs["first"]), "audio_s": dur, "cold_ms": cold, "warm_ms": warm, "warm_median_ms": med,
                 "part_text": jobs["first_part"], "part_audio_s": dur_p, "part_warm_median_ms": med_p}

    items = []
    sets = args.sets.split(",")
    for j in jobs["jobs"]:
        if not any(j["set"] == s or j["set"].startswith(s + "_") for s in sets):
            continue
        audio, ms, sr, phon = [], 0.0, 24000, []
        for k, seg in enumerate(j["segments"]):
            t = time.perf_counter()
            a, sr = e.synth(seg)
            ms += (time.perf_counter() - t) * 1e3
            if e.phonemes:
                phon.append(e.phonemes)
            if k:
                audio.append(np.zeros(int(sr * j["pause_ms"] / 1000), dtype=np.float32))
            audio.append(a)
        a = np.concatenate(audio) if audio else np.zeros(0, dtype=np.float32)
        name = f"{j['id']}.wav"
        if j["sample"]:
            sample_dir.mkdir(parents=True, exist_ok=True)
            path = sample_dir / name
            wav = str(path)
        else:
            path = out_dir / name
            wav = name
        write_wav(path, a, sr)
        items.append({"set": j["set"], "id": j["id"], "text": " ".join(j["segments"]), "reference": j["reference"], "lang": j["lang"], "wav": wav,
                      "audio_s": len(a) / sr, "synth_ms": ms, "g2p_ms": 0.0, "segments": len(j["segments"]), "phonemes": " | ".join(phon)})
        print(f"  {j['id']}: {len(a) / sr:.1f} s in {ms:.0f} ms", file=sys.stderr)
    w = [i for i in items if i["set"] == "wer"]
    if w:
        a, ms = sum(i["audio_s"] for i in w), sum(i["synth_ms"] for i in w)
        print(f"wer set: {a:.1f} s audio in {ms:.0f} ms, RTF {ms / 1e3 / a:.3f}", file=sys.stderr)
    end = mem()
    run = {"engine": args.engine, "label": args.label, "lang": lang, "threads": args.threads, "load_ms": load_ms, "mem_start": mem_start,
           "mem_loaded": mem_loaded, "mem_end": end, "first_audio": first, "items": items, "unknown_phonemes": {}, "oov": []}
    json.dump(run, open(out_dir / "run.json", "w", encoding="utf-8"), indent=2, ensure_ascii=False)
    print(f"{args.label}: private +{mem_loaded['private_mb'] - mem_start['private_mb']:.1f} MB loaded, peak private +{end['peak_private_mb'] - mem_start['private_mb']:.1f} MB, peak WS {end['peak_working_set_mb']:.1f} MB", file=sys.stderr)


if __name__ == "__main__":
    main()
