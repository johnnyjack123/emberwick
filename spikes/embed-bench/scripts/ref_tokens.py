"""Reference tokenizations for the Rust tokenizer check.

For every model folder with a tokenizer.json, encodes the same texts with the
Python `tokenizers` package (the Hugging Face reference) and, where an original
SentencePiece model is available, with `sentencepiece` (an independent C++
implementation). Writes testdata/tok_ref.json.

Run: .venv/Scripts/python -I -X utf8 scripts/ref_tokens.py <spike dir>
"""

import json
import random
import sys
import unicodedata
from pathlib import Path

import sentencepiece as spm
import tokenizers
from tokenizers import Tokenizer

ROOT = Path(sys.argv[1])
MODELS = ROOT / "models"
TESTDATA = ROOT / "testdata"

HANDWRITTEN = [
    "Größe, Maße und Füße: Die Straße ist naß – Äpfel, Öl, Übermut.",
    "GROSSE STRASSE, ẞ als Großbuchstabe, Fußgängerübergangsampelanlage.",
    "Donaudampfschifffahrtsgesellschaftskapitänsmütze und Rindfleischetikettierungsüberwachungsaufgabenübertragungsgesetz",
    "„Anführungszeichen“ und »Guillemets« sowie ‚einfache‘ – Halbgeviertstrich — Geviertstrich…",
    "Preis: 1.234,56 € (inkl. 19 % MwSt.), am 03.10.2025 um 14:30 Uhr; Tel. +49 (0)30 123456-78.",
    "Zerlegte Umlaute (NFD): " + unicodedata.normalize("NFD", "Müller, Bäcker, Öfen, Größe"),
    "Zusammengesetzte Umlaute (NFC): " + unicodedata.normalize("NFC", "Müller, Bäcker, Öfen, Größe"),
    "Fi-Ligatur ﬁnden, ½ Liter, ² hoch, Ⅻ Uhr, ｆｕｌｌｗｉｄｔｈ, café vs. cafe\u0301",
    "Emojis 🙂👍🏽 und 🇩🇪, dazu ein Zero-Width-Joiner 👨‍👩‍👧 und ein nbsp:\u00a0hier.",
    "  Mehrere   Leerzeichen\tTab\r\nWindows-Zeilenende\n\nLeerzeile  ",
    "---\ntitle: Projektnotiz\ntags: [arbeit, ki]\ncreated: 2025-11-02\n---\n# Überschrift\n\n- [ ] Aufgabe mit [[Wikilink|Alias]] und #tag/unter\n- [x] erledigt: ![[bild.png]]",
    "```rust\nfn main() { println!(\"Hallo, Welt! {}\", 42); }\n```\n| Spalte | Wert |\n|---|---|\n| ä | ö |",
    "Siehe https://de.wikipedia.org/wiki/Stra%C3%9Fe?x=1&y=ä und mail@example.org.",
    "The quick brown fox jumps over the lazy dog. It's a well-known pangram, isn't it?",
    "Semantic search with multilingual embeddings: query vs. passage prefixes (e.g. 'query: ').",
    "Mixed: Ich habe das Meeting re-scheduled, weil der Deadline-Push vom Stakeholder kam.",
    "Ελληνικά, Русский, 日本語のテキスト, 中文, العربية, עברית, हिन्दी",
    "",
    "a",
    "ß",
]


def sample(path, n, rng):
    rows = [json.loads(l) for l in open(path, encoding="utf-8")]
    return [r["text"] for r in rng.sample(rows, n)]


def main():
    rng = random.Random(7)
    texts = list(HANDWRITTEN)
    texts += sample(TESTDATA / "corpus_de.jsonl", 200, rng)
    texts += sample(TESTDATA / "corpus_en.jsonl", 50, rng)
    texts += sample(TESTDATA / "q_gq.jsonl", 100, rng)

    out = {"tokenizers_version": tokenizers.__version__, "texts": texts, "models": {}}
    for tj in sorted(MODELS.glob("*/tokenizer.json")):
        name = tj.parent.name
        tok = Tokenizer.from_file(str(tj))
        # Truncation/padding settings in tokenizer.json would hide differences.
        tok.no_truncation()
        tok.no_padding()
        enc = tok.encode_batch(texts, add_special_tokens=True)
        plain = tok.encode_batch(texts, add_special_tokens=False)
        entry = {"ids": [e.ids for e in enc], "ids_plain": [e.ids for e in plain]}
        sp_model = next((p for p in (tj.parent / "sentencepiece.bpe.model", tj.parent / "tokenizer.model") if p.exists()), None)
        if sp_model:
            sp = spm.SentencePieceProcessor(model_file=str(sp_model))
            pieces = [sp.encode(t, out_type=str) for t in texts]
            diff = [i for i, (p, e) in enumerate(zip(pieces, plain)) if p != e.tokens]
            entry["sp_model"] = sp_model.name
            entry["sp_mismatch"] = [{"text": texts[i], "sp": pieces[i], "hf": plain[i].tokens} for i in diff]
            print(f"  {name}: sentencepiece vs tokenizers: {len(texts) - len(diff)}/{len(texts)} identical")
        out["models"][name] = entry
        print(name, "tokens total", sum(len(e.ids) for e in enc), "sp" if sp_model else "")
    with open(TESTDATA / "tok_ref.json", "w", encoding="utf-8") as f:
        json.dump(out, f, ensure_ascii=False)


if __name__ == "__main__":
    main()
