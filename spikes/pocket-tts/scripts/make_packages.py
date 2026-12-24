"""Assembles the three local packages (tts/pocket-mimi, tts/pocket-de, tts/pocket-en) with
NOTICE.md and LICENSE.txt and prints sizes and sha256 for the catalogue."""
import hashlib
import json
import shutil
import sys
from pathlib import Path

# The work folder (downloads, exports, packages) lies outside the repository: models are
# never committed. Usage: make_packages.py <work folder>
AGENT = Path(sys.argv[1]).resolve()
OUT = AGENT / "pkg"
LICENSE = (AGENT / "dl" / "cc" / "legalcode.txt").read_bytes()
REPO = "https://huggingface.co/kyutai/pocket-tts-without-voice-cloning"
REV = {
    "de": ("languages/german", "1e08e6a23401048648a9fdcfde2f89348215c2a7"),
    "en": ("languages/english", "a7056f505a4a8ca72d8b5fb1440071d6f1a35739"),
}
VOICES = ["george", "vera", "caro_davy", "bill_boerst"]

HEAD = """# Pocket TTS ({what})

Part of the local voices of Emberwick, converted from **Pocket TTS** by Kyutai.

- Original work: Pocket TTS, Kyutai (https://kyutai.org), by Manu Orsini, Simon Rouard,
  Gabriel De Marmiesse, Václav Volhejn, Neil Zeghidour and Alexandre Défossez.
- Source: {source}
- License: Creative Commons Attribution 4.0 International (CC BY 4.0),
  https://creativecommons.org/licenses/by/4.0/ (full text in LICENSE.txt).
  This package is licensed under the same terms.

## Changes made to the original

{changes}
No warranty: the material is provided as-is, as stated in sections 5 and 6 of the license.
Neither Kyutai nor the authors of the voice recordings endorse Emberwick.
"""

VOICE_CREDITS = """
## Voices

The voice files (`voices/*.safetensors`) are the model's state after listening to a short
recording of a speaker. They were taken from the source above (`embeddings/`) and
converted as described under "Changes". The recordings come from Kyutai's `kyutai/tts-voices` collection:

| Voice | Recording | Speaker and license |
|---|---|---|
| george | vctk/p315_023_enhanced.wav | VCTK corpus speaker p315, CC BY 4.0 |
| vera | vctk/p229_023_enhanced.wav | VCTK corpus speaker p229, CC BY 4.0 |
| caro_davy | voice-zero/caro_davy.wav | Voice-Zero (LibriVox), CC0 |
| bill_boerst | voice-zero/bill_boerst.wav | Voice-Zero (LibriVox), CC0 |

- VCTK: CSTR VCTK Corpus: English Multi-speaker Corpus for CSTR Voice Cloning Toolkit,
  Centre for Speech Technology Research, University of Edinburgh,
  https://datashare.ed.ac.uk/handle/10283/3443, CC BY 4.0.
- Voice-Zero: https://github.com/OwenTyme/voice-zero, a selection of LibriVox voices, CC0.
- Recordings: https://huggingface.co/kyutai/tts-voices
"""

LANG_CHANGES = """- `flow_lm_int8.onnx`: the text-to-latent model (flow LM, 6 layers) exported to ONNX with
  its key/value cache as separate inputs and outputs per layer, the text prompt and the first
  step merged into one call, and the latent de-normalisation moved into the graph; the
  weights of the matrix multiplications quantised to 8 bit (dynamic int8).
- `config.json`: written from the original configuration (text preparation, sampling
  temperature, end-of-speech rule, decoder states) for the conversion; not part of the source.
- `tokenizer.json`: the original SentencePiece tokenizer in Hugging Face `tokenizers` format,
  unchanged.
- `voices/*.safetensors`: the key/value cache of each layer rearranged to the layout of the
  ONNX model (`past_key_<i>`, `past_value_<i>`), cut to the length of the voice prompt and
  stored as float16 instead of float32.
"""

MIMI_CHANGES = """- `mimi_decoder.onnx`: the decoder half of the Mimi audio codec (the `mimi.*` weights of
  {source_file}, identical in the German and English models) exported to ONNX with its
  streaming state as explicit inputs and outputs; float32, not quantised. The encoder is not
  included.
"""


def sha(p: Path) -> str:
    h = hashlib.sha256()
    with p.open("rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def write(dst: Path, text: str):
    dst.write_bytes(text.replace("\r\n", "\n").encode("utf-8"))


def main():
    if OUT.exists():
        shutil.rmtree(OUT)
    mimi = OUT / "tts" / "pocket-mimi"
    mimi.mkdir(parents=True)
    shutil.copyfile(AGENT / "onnx" / "free_de" / "mimi_decoder.onnx", mimi / "mimi_decoder.onnx")
    assert sha(mimi / "mimi_decoder.onnx") == sha(AGENT / "onnx" / "free_en" / "mimi_decoder.onnx")
    folder, rev = REV["de"]
    write(mimi / "NOTICE.md", HEAD.format(
        what="audio decoder",
        source=f"{REPO}, `{folder}/model.safetensors`, revision {rev}",
        changes=MIMI_CHANGES.format(source_file=f"`{folder}/model.safetensors`")))
    (mimi / "LICENSE.txt").write_bytes(LICENSE)

    for lang, name in (("de", "German"), ("en", "English")):
        folder, rev = REV[lang]
        src = AGENT / "onnx" / f"free_{lang}"
        dl = AGENT / "dl" / f"rev-{lang}" / Path(folder)
        dst = OUT / "tts" / f"pocket-{lang}"
        (dst / "voices").mkdir(parents=True)
        shutil.copyfile(src / "flow_lm_int8.onnx", dst / "flow_lm_int8.onnx")
        shutil.copyfile(dl / "tokenizer.json", dst / "tokenizer.json")
        cfg = json.loads((src / "config.json").read_text(encoding="utf-8"))
        cfg["source"] = f"{REPO}, {folder}, revision {rev} (CC BY 4.0)"
        cfg["voices"] = [v for v in cfg["voices"] if v["id"] in VOICES]
        write(dst / "config.json", json.dumps(cfg, ensure_ascii=False, indent=1) + "\n")
        for v in VOICES:
            shutil.copyfile(src / "voices" / f"{v}.safetensors", dst / "voices" / f"{v}.safetensors")
        write(dst / "NOTICE.md", HEAD.format(
            what=f"{name}",
            source=f"{REPO}, `{folder}/` (model.safetensors, tokenizer, embeddings/), revision {rev}",
            changes=LANG_CHANGES) + VOICE_CREDITS)
        (dst / "LICENSE.txt").write_bytes(LICENSE)

    rows = []
    for p in sorted(OUT.rglob("*")):
        if p.is_file():
            rel = p.relative_to(OUT).as_posix()
            rows.append({"path": rel, "size": p.stat().st_size, "sha256": sha(p)})
    (AGENT / "results").mkdir(exist_ok=True)
    (AGENT / "results" / "packages.json").write_text(json.dumps(rows, indent=1), encoding="utf-8")
    for r in rows:
        print(f'{r["size"]:>11} {r["sha256"]} {r["path"]}')
    for pkg in ("pocket-mimi", "pocket-de", "pocket-en"):
        print(pkg, sum(r["size"] for r in rows if r["path"].startswith(f"tts/{pkg}/")))


if __name__ == "__main__":
    sys.exit(main())
