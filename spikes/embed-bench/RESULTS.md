# Prototyp 7: `embed-bench` – Einbettungsmodell und Index für die semantische Notizsuche

Frage: Welches Einbettungsmodell und welcher Index taugen für die semantische Suche der lokalen KI-Laufzeit
über Markdown-Notizen (Obsidian-Tresor, überwiegend Deutsch, etwas Englisch), bevor etwas davon nach `crates/` wandert?
Alle Zahlen, die zählen, kommen aus Rust mit ONNX Runtime auf diesem Rechner; Python diente nur für
Referenz-Tokenisierungen und das Aufbereiten der Datensätze.

## Kurzfazit

- **Modell: embeddinggemma-300m als 4-Bit-ONNX** (207 MiB mit Tokenizer). Beste Qualität aller Kandidaten auf
  Deutsch, Englisch und sprachübergreifend (GermanQuAD MRR@10 0,839, englische Fragen über deutsche Texte 0,917),
  besser als das dreimal größere bge-m3, und zugleich der sparsamste beim RAM (120 MiB nach dem Laden, Spitze
  ~230 MiB beim Indexieren). Preis: viel CPU – 2.000 Notizen brauchen einmalig ~24 min bei 4 Threads
  (2.600 CPU-s), eine Anfrage 20–35 ms. Lizenz: Gemma Terms of Use.
- **Kleine Alternative: multilingual-e5-small** (int8 je Kanal, MIT, 129 MB): 5–7-mal weniger CPU (2.000 Notizen
  in 3 min, Anfrage 4 ms), Qualität 0,794 bzw. 0,824, aber ~400 MiB RAM, davon 275 MiB für den Tokenizer.
- **Tokenizer: `tokenizers` 1.0** (reines Rust, Feature `regex`, kein Clang) liefert für alle sieben Tokenizer
  und 370 Testtexte dieselben IDs wie die Python-Referenz, Umlaute in NFC/NFD und ß/ẞ eingeschlossen. kitoken
  ebenso, mit viel weniger RAM beim XLM-R-Tokenizer (77 statt 275 MiB).
- **Vektoren als int8 je Vektor** (772 Bytes bei 768 Dimensionen): verlustfrei gegenüber f32. Binär taugt nur bei
  Gemma und ist unnötig; Gemma lässt sich ohne Verlust auf 512 Dimensionen kürzen.
- **Chunks ~256 Tokens** mit Überschriftenpfad, ohne Überlappung; der Titel kommt ins Dokumentformat des Modells.
- **SQLite und Brute Force genügen**: 2.000 Notizen → ~7.000 Chunks, 17 MiB Datenbank mit FTS5, Abgleich ohne
  Änderung 80–200 ms, Durchsuchen < 1 ms; 100.000 Chunks in 2,6 ms bei 74 MiB.
- **Hybrid mit BM25** hilft gleichsprachigen Fragen etwas und schadet sprachübergreifend stark → Option, nicht
  Standard.
- **Im Hintergrund**: Erstaufbau nur am Netzteil, EcoQoS, 2 Threads, Batch 1, fortsetzbar; kein dauerhafter
  Dateiwächter, Abgleich auf Anstoß des Clients.

## Messumgebung

- Snapdragon X Elite X1E80100 (12 Oryon-Kerne, 3,4 GHz), 16 GB RAM, Windows 11 Pro 10.0.26300, am Netzteil.
- ONNX Runtime 1.32.0 (arm64, CPU-Ausführung) über `ort` 2.0.0-rc.15 mit `load-dynamic`, wie im Workspace.
  Sitzung: `GraphOptimizationLevel::All`, `intra_threads` = 2 oder 8, `inter_threads` = 1, kein Spinning,
  Arena an, Speichermuster aus.
- Rust 1.100, Release-Build. RAM über `GetProcessMemoryInfo` (private Bytes und Working Set), ein Hilfsthread
  tastet alle 10 ms die Spitzen ab; CPU-Zeit über `GetProcessTimes`.
- **Der Rechner war nicht leer**: Parallel liefen Builds und Prototypen anderer Sitzungen (rustc, clippy,
  ein Wakeword-Prototyp) und Vivaldi/Obsidian des Nutzers. Jede Tempomessung schreibt deshalb die
  *Fremdlast* mit (Anteil aller Kerne, den andere Prozesse während der Messung belegt haben, aus
  `GetSystemTimes` minus eigene CPU-Zeit). CPU-Sekunden je Chunk sind robuster als Chunks/s.
  Die Qualitätsläufe (8 Threads, Batch 8) liefen teils parallel zueinander; ihre Docs/s sind nur grob.

## Kandidaten

| Modell (Kurzname) | Quelle (Revision in `scripts/models.tsv`) | ONNX-Datei | Platte (Modell + Tokenizer) | Lizenz | Dim. | Pooling | Präfixe |
|---|---|---|---|---|---|---|---|
| multilingual-e5-small (`e5-small`) | Xenova/multilingual-e5-small | `onnx/model_int8.onnx` (int8, je Tensor) | 113 + 16 MB | MIT | 384 | Mittelwert | `query: ` / `passage: ` |
| ″ (`e5-small-q`) | Xenova/multilingual-e5-small | `onnx/model_quantized.onnx` (int8, je Kanal) | 113 + 16 MB | MIT | 384 | Mittelwert | ″ |
| ″ (`e5-small-fp32`) | intfloat/multilingual-e5-small | `onnx/model.onnx` | 449 + 16 MB | MIT | 384 | Mittelwert | ″ |
| paraphrase-multilingual-MiniLM-L12-v2 (`minilm-l12`) | sentence-transformers (offiziell) | `onnx/model_qint8_arm64.onnx` | 113 + 9 MB | Apache-2.0 | 384 | Mittelwert | keine; nur 128 Tokens |
| granite-embedding-97m-multilingual-r2 (`granite-97m-r2`) | onnx-community/…-ONNX | `onnx/model_int8.onnx` | 93 + 24 MB | Apache-2.0 | 384 | CLS | keine |
| ″ (`granite-97m-r2-avx2`, `-fp32`) | ibm-granite (offiziell) | `onnx/model_quint8_avx2.onnx`, `onnx/model.onnx` | 94 / 372 + 24 MB | Apache-2.0 | 384 | CLS | keine |
| embeddinggemma-300m (`embeddinggemma-300m`) | onnx-community/embeddinggemma-300m-ONNX | `onnx/model_quantized.onnx` (+ `.onnx_data`, int8 über DequantizeLinear) | 295 + 19 MB | Gemma Terms of Use | 768 (MRL 512/256/128) | im Modell (`sentence_embedding`) | `task: search result \| query: ` / `title: {Titel\|none} \| text: ` |
| ″ (`embeddinggemma-300m-q4`) | ″ | `onnx/model_q4.onnx` (+ `.onnx_data`, 4 Bit, MatMulNBits) | 188 + 19 MB | ″ | 768 (MRL) | ″ | ″ |
| EmbeddingGemma 2 (`embeddinggemma-2`, `-q4`) | onnx-community/embeddinggemma-2-ONNX, Tokenizer google/embeddinggemma-2 | `onnx/model_quantized.onnx` / `onnx/model_q4.onnx` (+ `.onnx_data`) | 299 / 166 + 31 MB | Apache-2.0 | 768 (MRL) | ″ | ″ |
| gte-multilingual-base (`gte-ml-base`) | onnx-community (Modell), Alibaba-NLP (Tokenizer) | `onnx/model_int8.onnx` | 325 + 16 MB | Apache-2.0 | 768 | CLS | keine |
| bge-m3 (Referenz, `bge-m3`) | Xenova/bge-m3 (Modell), BAAI (Tokenizer) | `onnx/model_int8.onnx` | 542 + 16 MB | MIT | 1024 | CLS | keine |

- Alle Dateien kommen aus den offiziellen Repos oder den bekannten Hugging-Face-Konvertierungen
  (Xenova, onnx-community), mit fester Revision; SHA-256 aller Dateien in `models/SHA256SUMS`
  (nicht im Repo), Kurzform unten unter *Quellen*. Die ONNX-Dateien stimmen mit den LFS-Prüfsummen von
  Hugging Face überein.
- Gewählt wurde je Modell die int8-Variante, die es gibt; fp32 zum Vergleich für e5-small und granite.
  Für die Gemma-Modelle gibt es zusätzlich 4-Bit-Varianten (`model_q4`), die sich als wichtig erwiesen.
- granite-embedding-97m-multilingual-r2 (IBM, Apache-2.0) kam als zusätzlicher kleiner Kandidat dazu.
  Qwen3-Embedding-0.6B wurde nicht geladen: bge-m3 reicht als Obergrenze, und Platz ist knapp.
- EmbeddingGemma 2 ist multimodal; die ONNX-Datei erwartet neben Text auch Bild-, Video- und Audio-Merkmale
  (`[-1, 512]`). Für reinen Text werden leere Tensoren mit 0 Zeilen übergeben.
- Lizenzen: Die Gemma Terms of Use (embeddinggemma-300m) erlauben Nutzung und Weitergabe, verlangen aber,
  die Nutzungsbeschränkungen (Prohibited Use Policy) weiterzugeben; sie sind keine OSI-Lizenz.
  EmbeddingGemma 2 steht unter Apache-2.0. Alle anderen sind MIT oder Apache-2.0.

## Testdaten

Öffentliche Daten, keine Dateien des Nutzers:

- **GermanQuAD** (deepset, CC BY 4.0): 2.204 Fragen aus dem Testteil, gesucht wird in allen 3.014
  Absätzen aus Train und Test plus 240 XQuAD-de-Absätzen (zusammen 3.254, Ø 293 Tokens bei e5;
  347 davon über 512 Tokens und gekürzt).
- **XQuAD** (Google DeepMind, CC BY-SA 4.0): 1.190 Fragen auf Deutsch über denselben deutschen Korpus,
  dieselben Fragen auf Englisch über 2.067 englische Absätze (SQuAD-dev v1.1, CC BY-SA 4.0) und
  **englische Fragen über den deutschen Korpus** (en→de, sprachübergreifend).
- Je Frage gibt es genau einen richtigen Absatz. Recall@k = Anteil der Fragen mit dem richtigen Absatz unter
  den ersten k; MRR@10 = Mittel von 1/Rang (0 ab Rang 11). Gleichstände zählen pessimistisch.
- **Synthetischer Tresor** (`vault`-Befehl, fester Seed): 2.000 Notizen, 5,2 MiB, aus den öffentlichen
  Absätzen zusammengesetzt, mit Frontmatter (Tags, Aliase, Datum), Überschriften, Listen, Aufgaben, Tabellen,
  Code, Wikilinks (`[[…]]`, `[[…|…]]`, `[[…#…]]`), Tagebuchnotizen (6 %) und englischen Notizen (14 %);
  Median 2,1 KB, größte 37 KB, Ordner wie in einem echten Tresor.
- Für das Chunking: 388 GermanQuAD-Artikel als Markdown-Notizen (Überschrift je Abschnitt), 2.204 Fragen.

## Qualität

`eval`-Befehl, alle Modelle mit max. 512 Tokens (MiniLM 128), Präfixe laut Modellkarte, f32-Vektoren, Kosinus.
Sortiert nach GermanQuAD-MRR@10:

| Modell | GermanQuAD R@1 / R@5 / R@10 / MRR@10 | XQuAD-de R@5 / MRR@10 | XQuAD-en R@5 / MRR@10 | XQuAD en→de R@5 / MRR@10 |
|---|---|---|---|---|
| embeddinggemma-300m (int8) | 0,782 / 0,931 / 0,953 / **0,848** | 0,960 / 0,913 | 0,958 / 0,870 | 0,969 / **0,921** |
| **embeddinggemma-300m-q4** | 0,770 / 0,928 / 0,952 / **0,839** | 0,958 / 0,910 | 0,954 / 0,867 | 0,966 / **0,917** |
| bge-m3 (int8, Referenz) | 0,763 / 0,923 / 0,951 / **0,833** | 0,951 / 0,905 | 0,943 / 0,844 | 0,945 / 0,879 |
| EmbeddingGemma 2 (int8) | 0,745 / 0,919 / 0,949 / **0,821** | 0,958 / 0,909 | 0,908 / 0,798 | 0,955 / 0,887 |
| e5-small fp32 | 0,710 / 0,921 / 0,951 / **0,800** | 0,950 / 0,880 | 0,949 / 0,843 | 0,936 / 0,834 |
| **e5-small-q** (int8 je Kanal) | 0,705 / 0,917 / 0,947 / **0,794** | 0,944 / 0,871 | 0,945 / 0,843 | 0,931 / 0,824 |
| e5-small (int8 je Tensor) | 0,697 / 0,908 / 0,942 / **0,787** | 0,934 / 0,867 | 0,938 / 0,829 | 0,919 / 0,815 |
| granite-97m-r2 fp32 | 0,689 / 0,887 / 0,922 / **0,773** | 0,908 / 0,822 | 0,874 / 0,751 | 0,909 / 0,815 |
| gte-ml-base (int8) | 0,683 / 0,875 / 0,915 / **0,769** | 0,900 / 0,811 | 0,930 / 0,809 | 0,928 / 0,839 |
| granite-97m-r2 (int8) | 0,599 / 0,828 / 0,876 / **0,696** | 0,833 / 0,747 | 0,814 / 0,685 | 0,838 / 0,732 |
| granite-97m-r2 (uint8 „avx2“) | 0,580 / 0,821 / 0,876 / **0,682** | 0,835 / 0,732 | 0,819 / 0,683 | 0,834 / 0,735 |
| minilm-l12 (int8) | 0,508 / 0,765 / 0,834 / **0,615** | 0,763 / 0,654 | 0,782 / 0,637 | 0,803 / 0,684 |

- **embeddinggemma-300m ist in allen vier Sätzen vorn**, sprachübergreifend am deutlichsten (en→de MRR 0,921
  gegen 0,824 bei e5-small). Die 4-Bit-Fassung verliert nur ~0,01 und liegt damit noch über bge-m3, das
  dreimal so groß ist.
- **e5-small** ist das beste der kleinen Modelle; die int8-Variante je Kanal liegt fast auf fp32.
- EmbeddingGemma 2 (neuer, Apache-2.0) ist auf Text schwächer als embeddinggemma-300m, vor allem auf Englisch,
  und deutlich langsamer (siehe unten). Seine 4-Bit-Fassung wurde nur auf Tempo gemessen.
- gte-multilingual-base und granite (mit den vorhandenen int8-Dateien) fallen ab. MiniLM ist auf 128 Tokens
  begrenzt (96 % der deutschen Absätze gekürzt) und für Notizen ungeeignet.
- GermanQuAD ist schwerer als XQuAD-de: Es hat viele Absätze aus denselben Artikeln, die sich ähneln.

## Tempo und Speicher

`bench`-Befehl, ein Prozess je Modell und Threadzahl, deutsche Absätze mit ~250 bzw. ~400 Tokens (je 32,
bei den großen Modellen je 12), Batch 1 und 8, Anfrage = Median über 24 kurze Fragen. „nach Laden“ umfasst
Tokenizer und Sitzung. Platte = ONNX-Dateien + `tokenizer.json`.

| Modell | Platte | nach Laden privat / WS | Laden Tokenizer + Sitzung | Anfrage t2 / t8 | Chunks/s ~250 Tok. t2 / t8 | Chunks/s ~400 Tok. t2 / t8 | CPU-s je Chunk (~250) t2 / t8 | Spitze privat: ~250 Batch 1 / ~400 Batch 8 | Fremdlast t2 / t8 |
|---|---|---|---|---|---|---|---|---|---|
| minilm-l12 (128 Tok.) | 122 MiB | 375 / 392 MiB | 0,63 + 0,36 s | 4,2 / 5,2 ms | 40,4 / 56,7 | 41,0 / 56,6 | 0,045 / 0,056 | 390 / 422 MiB | 44 / 21 % |
| **e5-small-q** | 129 MiB | 407 / 425 MiB | 0,50 + 0,23 s | 3,8 / 4,3 ms | 26,4 / 53,4 | 14,4 / 32,3 | **0,071** / 0,114 | 431 / 916 MiB | 15 / 26 % |
| e5-small | 129 MiB | 406 / 424 MiB | 0,54 + 0,26 s | 4,4 / 4,0 ms | 20,7 / 52,0 | 13,6 / 31,5 | 0,094 / 0,104 | 414 / 916 MiB | 20 / 35 % |
| granite-97m-r2 | 117 MiB | 152 / 171 MiB | 0,83 + 0,26 s | 4,5 / 4,3 ms | 17,2 / 35,7 | 10,9 / 21,6 | 0,105 / 0,134 | 192 / 685 MiB | 34 / 26 % |
| e5-small-fp32 | 465 MiB | 715 / 732 MiB | 0,73 + 1,04 s | 7,3 / 4,7 ms | 10,4 / 35,3 | 6,7 / 18,5 | 0,184 / 0,173 | 740 / 1252 MiB | 30 / 34 % |
| granite-97m-r2-fp32 | 396 MiB | 436 / 455 MiB | 0,80 + 1,02 s | 15,2 / 5,6 ms | 7,2 / 25,9 | 4,5 / 12,8 | 0,244 / 0,229 | 462 / 964 MiB | 40 / 28 % |
| gte-ml-base | 341 MiB | 600 / 617 MiB | 0,61 + 0,69 s | 9,1 / 8,5 ms | 6,0 / 11,4 | 3,5 / 6,3 | 0,305 / 0,349 | 662 / 1651 MiB | 62 / 33 % |
| **embeddinggemma-300m-q4** | 207 MiB | **120 / 152 MiB** | 1,12 + 0,52 s | 30,2 / 34,4 ms | 2,7 / 3,4 | 1,8 / 2,5 | **0,493** / 0,677 | **135** / 389 MiB | 29 / 64 % |
| embeddinggemma-300m (int8) | 315 MiB | 1200 / 1248 MiB | 1,04 + 0,18 s | 101,6 / 79,3 ms | 2,1 / 4,3 | 1,4 / 2,5 | 0,861 / 1,124 | 1182 / 1186 MiB | 35 / 50 % |
| bge-m3 | 558 MiB | 825 / 842 MiB | 0,67 + 1,64 s | 26,7 / 14,2 ms | 2,6 / 9,4 | 1,6 / 4,4 | 0,708 / 0,704 | 881 / 1876 MiB | 28 / 16 % |
| EmbeddingGemma 2 q4 | 197 MiB | 129 / 166 MiB | 1,11 + 0,23 s | 55,4 / 21,2 ms | 2,1 / 5,9 | 1,2 / 3,2 | 0,935 / 1,082 | 188 / 1188 MiB | 30 / 30 % |
| EmbeddingGemma 2 (int8) | 330 MiB | 59 / 228 MiB | 1,18 + 0,14 s | 338,9 / 297,8 ms | 1,1 / 2,2 | 0,7 / 1,7 | 1,701 / 2,919 | 152 / 1150 MiB | 70 / 44 % |

Varianten bei 2 Threads, Batch 1, ~250 Tokens:

| Modell | Variante | Chunks/s | CPU-s je Chunk | Spitze privat (~250 / ~400) | Fremdlast |
|---|---|---|---|---|---|
| e5-small-q | normal | 26,4 | 0,071 | 431 / 518 MiB¹ | 14 % |
| e5-small-q | EcoQoS | 19,9 | 0,093 | 399 / 452 MiB | 22 % |
| e5-small-q | ohne Arena | 24,9 | 0,078 | 394 / 436 MiB | 18 % |
| embeddinggemma-300m-q4 | normal | 2,7 | 0,493 | 135 / 254 MiB¹ | 13 % |
| embeddinggemma-300m-q4 | EcoQoS | 3,1 | 0,454 | 135 / 154 MiB | 6 % |

¹ nach einem vorherigen Lauf mit Batch 8; die Arena behält, was sie einmal belegt hat.

- **CPU-Kosten**: embeddinggemma-300m-q4 braucht je Chunk ~7-mal so viel CPU wie e5-small-q
  (0,45–0,49 gegen 0,07 CPU-s bei ~250 Tokens). Das ist der Preis der Qualität: Sein Transformer
  (24 Schichten, 768 breit) ist etwa fünfmal so groß wie der von e5-small (12 Schichten, 384 breit).
- **RAM**: Umgekehrt ist Gemma-q4 der sparsamste Kandidat (120 MiB nach dem Laden, 135–154 MiB beim
  Einbetten mit Batch 1). Bei e5-small sind zwei Drittel der 407 MiB der Tokenizer (siehe unten).
- **Die int8-Exporte der Gemma-Modelle taugen auf der CPU nicht**: Bei embeddinggemma-300m faltet ONNX Runtime
  die DequantizeLinear-Knoten beim Laden zu fp32-Gewichten (1,2 GB privat) und ist trotzdem langsamer als
  4 Bit. Bei EmbeddingGemma 2 bleiben die Gewichte quantisiert und werden bei jedem Lauf entpackt (59 MiB privat,
  aber 0,3 s je Anfrage). Die q4-Exporte (MatMulNBits, in ONNX Runtime für ARM64 eigens optimiert) sind schneller und kleiner.
- **Batch**: Batch 8 bringt bei 8 Threads höchstens 30 % (e5, MiniLM), bei Gemma nichts, und verdoppelt bis
  verdreifacht die Speicherspitze. Für das Indexieren im Hintergrund: Batch 1.
- **Threads**: 8 statt 2 Threads bringen bei e5 nur das Doppelte; die CPU-Sekunden je Chunk steigen um 60 %.
  Für Hintergrundarbeit sind 2 Threads am effizientesten.
- **EcoQoS** (niedrigerer Takt) kostet bei e5 ~25 % Tempo; bei Gemma war kein Unterschied messbar (die
  Fremdlast schwankte stärker als der Effekt). Energie je Chunk lässt sich hier nicht direkt messen; bei
  niedrigerem Takt sinkt sie üblicherweise, obwohl die CPU-Sekunden steigen.
- **Ohne Arena** spart bei Batch 1 nur ~40 MiB und kostet ~5 % Tempo; nicht nötig.
- **Laden**: Der Tokenizer dominiert (0,5 s bei XLM-R, 1,0–1,4 s bei Gemma), die Sitzung 0,2–0,5 s.
- Die Fremdlast lag zwischen 4 und 70 %; einzelne Werte (Gemma-q4 bei 8 Threads: 64 %) sind deshalb zu
  niedrig. Die CPU-Sekunden je Chunk lagen bei Wiederholungen innerhalb von ~25 %, die Rangfolge blieb gleich.

## int8 gegen fp32

| Modell | Variante | GermanQuAD MRR@10 | XQuAD en→de MRR@10 | Kosinus zu fp32 (Mittel / Minimum, deutscher Korpus) |
|---|---|---|---|---|
| e5-small | fp32 | 0,800 | 0,834 | – |
| e5-small | int8 je Kanal (`model_quantized`) | 0,794 | 0,824 | 0,996 / 0,992 |
| e5-small | int8 je Tensor (`model_int8`) | 0,787 | 0,815 | 0,983 / 0,964 |
| granite-97m-r2 | fp32 | 0,773 | 0,815 | – |
| granite-97m-r2 | int8 (onnx-community) | 0,696 | 0,732 | 0,941 / 0,881 |
| granite-97m-r2 | uint8 „avx2“ (IBM) | 0,682 | 0,735 | – |

- Bei e5 kostet int8 wenig, und die Variante **je Kanal** (`model_quantized.onnx`, gleiche Größe) halbiert
  den Verlust. Sie ist die richtige Datei.
- granite verträgt die vorhandenen int8-Dateien schlecht (−0,08 MRR, Kosinus zu fp32 im Mittel nur 0,94).
  Die fp32-Datei gibt das Beispiel der Modellkarte exakt wieder (0,8869 / 0,9577 / 0,9112), die Pipeline ist
  also richtig; es liegt an der Quantisierung. fp32 ist mit 372 MB und viermal langsamer keine Lösung.
- Die Gemma-Modelle gibt es nicht als handliches fp32; dort ist der Vergleich int8 (DequantizeLinear) gegen
  4 Bit (MatMulNBits), siehe *Qualität* und *Tempo und Speicher*.

## Tokenizer in Rust ohne Clang

Geprüft (`tok`-Befehl, jede Kombination in einem frischen Prozess):

- **`tokenizers` 1.0.0** (Hugging Face, seit 15.12.2026; jetzt aufgeteilt in `tk-encode`, `tk-serialize`,
  `tk-convert`): reines Rust, kein C, kein Clang. Ohne Zusatz-Feature lädt es die XLM-R-Tokenizer
  (e5, MiniLM, gte, bge-m3) nicht („no system-regex backend compiled“), weil deren Normalisierer ein
  `Replace` mit Regex enthält. Mit Feature **`regex`** (fancy-regex, reines Rust) geht alles. Das
  Split-Regex von granite deckt der eingebaute Pre-Tokenizer ab.
- **`tokenizers` 0.22.2** mit `onig` (C-Bibliothek Oniguruma, über `cc` mit cl.exe gebaut, ohne Clang)
  und mit `fancy-regex`: beide bauen mit MSVC.
- **`kitoken` 0.11.1**: reines Rust, liest `tokenizer.json`, SentencePiece- und tiktoken-Dateien.
  Klein und von einer Person gepflegt (~60 000 Downloads gegen 59 Mio. bei `tokenizers`).
- Im Standard-Build des Prototyps ruft nur `libsqlite3-sys` (rusqlite, `bundled`) den C-Compiler auf.

Referenz: Python `tokenizers` 0.23.3 (`scripts/ref_tokens.py`), 370 Texte: 20 Sonderfälle (Umlaute als
NFC und NFD, ß und ẞ, Emoji, CRLF, Frontmatter, Wikilinks, Code, URLs, Kyrillisch/Chinesisch/Arabisch,
leerer Text), 200 deutsche und 50 englische Absätze, 100 Fragen.

**Ergebnis: Alle drei Implementierungen liefern für alle sieben Tokenizer dieselben IDs wie die Referenz
(370/370), auch bei Umlauten in NFD und bei ß/ẞ.** Einzige Abweichung: kitoken bei MiniLM 144/370, weil
kitoken die in dessen `tokenizer.json` hinterlegte Kürzung auf 128 Tokens anwendet – kein echter Fehler.
Gegenprobe mit SentencePiece in Python: e5 stimmt in 367/370 Fällen mit dem Original-`sentencepiece.bpe.model`
(+ fairseq-Versatz) überein; die drei Abweichungen sind ein zusätzliches `▁` bei Leerzeichen am Textende
(bekannte Eigenheit der HF-Konvertierung, egal, weil Texte getrimmt werden). EmbeddingGemma 2: 370/370.

| Implementierung | Tokenizer | Laden | RAM privat nach Laden | kalt / warm (Mio. Tokens/s) |
|---|---|---|---|---|
| tokenizers 1.0 | XLM-R (e5, MiniLM, gte, bge-m3; 250k Unigram) | 0,62–0,64 s | **275 MiB** | 1,0 / 7,3 |
| tokenizers 1.0 | granite (BPE) | 0,94 s | 116 MiB | 6,1 / 21,5 |
| tokenizers 1.0 | embeddinggemma-300m (262k BPE) | 1,51 s | 120 MiB | 2,1 / 25,8 |
| tokenizers 1.0 | EmbeddingGemma 2 | 1,23 s | 116 MiB | 2,3 / 52,7 |
| tokenizers 1.0, kanonische Datei¹ | e5 / granite / EmbeddingGemma 2 | 0,54 / 0,74 / 0,72 s | 275 / 96 / 132 MiB | 0,9 / 6,0 / 2,7 kalt |
| tokenizers 0.22 (onig) | XLM-R | 0,48–0,52 s | 333 MiB | 0,4–0,6 / 0,7–1,0 |
| tokenizers 0.22 (onig) | granite / Gemma | 0,55 / 0,76–0,88 s | 208 / 278–286 MiB | 1,0–1,1 / 1,1–1,2 |
| tokenizers 0.22 (fancy-regex) | e5 / granite / EmbeddingGemma 2 | 0,59 / 0,66 / 0,92 s | 333 / 209 / 279 MiB | 0,4 / 0,6 / 0,8 kalt |
| kitoken | XLM-R | 0,23–0,26 s | **77 MiB** | 1,7–2,1 / 1,9–2,4 |
| kitoken | granite | 0,43 s | 97 MiB | 3,8 / 4,6 |
| kitoken | Gemma (beide) | 0,64–0,75 s | 162–172 MiB | 1,9–2,0 / 2,2–2,3 |

¹ `tokenizers::canonicalize_file` schreibt die Datei einmal in die kanonische Form von 1.0; sie lädt schneller.

„Kalt“ ist der erste Durchgang über alle Texte, „warm“ der dritte. Der hohe Warm-Wert von tokenizers 1.0
kommt aus seinem Wort-Cache und gilt nur für wiederholte Texte; für das Indexieren zählt der kalte Wert.
Selbst der langsamste kalte Wert (0,4 Mio. Tokens/s) ist hundertfach schneller als das Modell; der Tokenizer
bremst nie. Er kostet aber **RAM und Ladezeit**: Bei e5 belegt der XLM-R-Tokenizer in tokenizers 1.0 mehr
Speicher (275 MiB, vor allem der Unigram-Trie) als das int8-Modell selbst. kitoken braucht für dieselbe
Datei 77 MiB und lädt in einem Drittel der Zeit, ist aber ein kleines Ein-Personen-Projekt.

Empfehlung: **`tokenizers` 1.0 mit `features = ["regex"]`** (die Standard-Features bleiben an) – korrekt,
ohne C, breit gepflegt. Beim Gemma-Tokenizer ist es auch beim RAM vorn. Sollte der Standard ein XLM-R-Modell
werden, lohnt kitoken als Alternative (−200 MiB); die Vergleichsdatei `tok_ref.json` und der `tok`-Befehl
machen den Wechsel prüfbar.

## Vektorformate

`vecfmt` bewertet dieselben Einbettungen in verschiedenen Speicherformen (R@10 / MRR@10):

| Format | Bytes je Vektor (e5 / Gemma) | e5-small: GermanQuAD | XQuAD-de | XQuAD en→de | embeddinggemma-300m: GermanQuAD | XQuAD-de | XQuAD en→de |
|---|---|---|---|---|---|---|---|
| f32 | 1536 / 3072 | 0,942 / 0,787 | 0,961 / 0,867 | 0,947 / 0,815 | 0,953 / 0,848 | 0,976 / 0,913 | 0,981 / 0,921 |
| **int8, je Vektor skaliert** | 388 / 772 | 0,942 / 0,786 | 0,961 / 0,869 | 0,946 / 0,815 | 0,953 / 0,848 | 0,976 / 0,913 | 0,981 / 0,921 |
| binär (Vorzeichen-Bits, Hamming) | 48 / 96 | 0,460 / 0,268 | 0,424 / 0,263 | 0,218 / 0,102 | 0,939 / 0,809 | 0,965 / 0,877 | 0,968 / 0,884 |
| binär, vorher um den Mittelwert zentriert | 48 / 96 | 0,830 / 0,591 | 0,876 / 0,720 | 0,785 / 0,575 | 0,935 / 0,802 | 0,966 / 0,884 | 0,967 / 0,890 |
| binär zentriert, beste 100 mit int8 nachbewertet | 436 / 868 | 0,928 / 0,781 | 0,952 / 0,869 | 0,924 / 0,806 | 0,953 / 0,848 | 0,976 / 0,913 | 0,981 / 0,921 |
| int8, gekürzt auf 512 Dim. | – / 516 | – | – | – | 0,952 / 0,842 | 0,972 / 0,916 | 0,981 / 0,924 |
| int8, gekürzt auf 256 Dim. | 260 / 260 | 0,921 / 0,738 | 0,938 / 0,833 | 0,903 / 0,759 | 0,943 / 0,831 | 0,965 / 0,893 | 0,973 / 0,896 |
| int8, gekürzt auf 128 Dim. | 132 / 132 | 0,850 / 0,634 | 0,880 / 0,731 | 0,783 / 0,599 | 0,930 / 0,804 | 0,948 / 0,852 | 0,950 / 0,851 |
| BM25 allein (FTS5, `unicode61 remove_diacritics 2`) | 0 | 0,906 / 0,744 | 0,935 / 0,857 | 0,498 / 0,345 | ″ | ″ | ″ |
| hybrid, RRF, BM25-Gewicht 0,5 | | 0,960 / **0,810** | 0,977 / 0,911 | 0,931 / 0,673 | 0,971 / 0,848 | 0,984 / 0,927 | 0,978 / 0,755 |
| hybrid, RRF, BM25-Gewicht 0,25 | | 0,955 / 0,807 | 0,976 / 0,906 | 0,950 / 0,740 | 0,965 / **0,858** | 0,981 / 0,926 | 0,983 / 0,827 |

- **int8 je Vektor** (4 Byte Skala + 1 Byte je Dimension, symmetrisch) ist bei allen Modellen verlustfrei
  (±0,002) und spart 75 %. Das ist das Format für die Datenbank.
- **Binär** taugt nur bei Modellen, die dafür trainiert sind: EmbeddingGemma verliert ~4 Punkte MRR, e5 und
  granite brechen ein (e5 ohne Zentrieren auf ein Drittel; seine Vektoren liegen alle in einem engen Kegel).
  Als Vorfilter mit int8-Nachbewertung ist es bei Gemma verlustfrei, bei e5 fast. Lohnt erst ab einigen
  100.000 Chunks (siehe Brute-Force-Suche).
- **Kürzen (Matryoshka)**: Die Gemma-Modelle sind darauf trainiert; 512 Dim. kosten nichts, 256 Dim. ~0,017
  MRR. e5, granite und gte sind es nicht und verlieren deutlich mehr (e5 bei 256: −0,05).
- **Hybrid** (BM25 aus FTS5 + Vektor, Reciprocal Rank Fusion mit k = 60): hilft bei gleichsprachigen Fragen
  (e5 GermanQuAD 0,787 → 0,810, XQuAD-en 0,829 → 0,876), **schadet aber sprachübergreifend stark**
  (en→de 0,815 → 0,673), weil englische Suchwörter in deutschen Texten zufällige Treffer liefern. BM25 nur
  die dichten Top 20/50 umordnen zu lassen (`hybrid`-Befehl, `out/vecfmt/*-hybrid.json`) behebt das nicht
  (en→de 0,70 bzw. 0,68). Beim besseren Modell ist der Gewinn klein (Gemma +0,01) und der Verlust groß (−0,09).
- BM25 allein ist für gleichsprachige Fragen erstaunlich stark (0,744; Fragen enthalten oft Namen) und
  braucht kein Modell: ein guter Notbehelf, solange der Index noch nicht eingebettet ist.

Weitere Modelle (int8 je Vektor gegenüber f32, jeweils GermanQuAD MRR@10): granite 0,694 / 0,696,
gte 0,769 / 0,769, EmbeddingGemma 2 0,821 / 0,821. EmbeddingGemma 2 bei 256 Dim.: 0,810.

## Chunking

Der Chunker (`src/chunk.rs`) arbeitet auf Markdown-Blöcken:

- Frontmatter wird gelesen (`title`, `tags`, `aliases`) und nicht eingebettet; Tags und Aliase taugen als
  Filter. Fehlt `title`, gilt der Dateiname.
- Inline-Syntax wird bereinigt: `![[…]]` fällt weg, `[[Ziel|Alias]]` → Alias, `[[Ziel#Abschnitt]]` → Ziel,
  `[Text](URL)` → Text, `%%…%%` und HTML-Kommentare fallen weg; Aufgaben-Kästchen werden zu `- `,
  Tabellen-Trennzeilen fallen weg. Links werden zusätzlich als Liste gesammelt (für spätere Verknüpfungen).
- Schnitt an Überschriften. Jeder Chunk beginnt mit dem **Überschriftenpfad** (`H2 › H3`; eine H1, die dem
  Titel gleicht, entfällt); der Titel steht im Dokumentformat des Modells (`passage: Titel\n…` bzw.
  `title: Titel | text: …`).
- Abschnitte über dem Budget werden an Satzgrenzen geteilt, Listen/Tabellen/Code an Zeilen, notfalls an
  Wörtern; Abschnitte unter 48 Tokens werden mit dem nächsten zusammengelegt. Tokens zählt der Tokenizer
  des Modells.

Messung (`chunkeval`, e5-small, 4 Threads): 388 GermanQuAD-Artikel als Notizen, 2.204 Fragen. „Notiz“ wertet
die beste Trefferstelle je Notiz (die richtige Notiz finden), „Antwort-Chunk“ zählt, ob ein Chunk mit dem
Antworttext unter den ersten k Chunks ist (die richtige Stelle finden).

| max. Tokens | Überlappung | Kopfzeile | Chunks | Ø Tokens | Notiz R@1 / MRR@10 | Antwort-Chunk @1 / @5 / @10 | Einbetten |
|---|---|---|---|---|---|---|---|
| 128 | 0 | ja | 9.942 | 98 | **0,946** / 0,965 | 0,683 / 0,909 / 0,938 | 168 s |
| **256** | 0 | ja | 5.278 | 181 | 0,937 / 0,958 | 0,729 / 0,937 / 0,965 | 159 s |
| 384 | 0 | ja | 3.903 | 243 | 0,925 / 0,949 | 0,732 / 0,941 / 0,971 | 146 s |
| 512 | 0 | ja | 3.311 | 285 | 0,920 / 0,945 | 0,727 / **0,949** / 0,969 | 164 s |
| 256 | 0 | **nein** | 5.174 | 180 | 0,938 / 0,959 | 0,711 / 0,909 / 0,953 | 154 s |
| 256 | **1 Satz** | ja | 5.441 | 185 | 0,936 / 0,957 | 0,736 / 0,941 / 0,966 | 169 s |

- Kleinere Chunks finden die richtige Notiz etwas öfter, größere enthalten die Antwort öfter (ein großer
  Chunk enthält naturgemäß mehr). **~256 Tokens** ist der Kompromiss: kaum schlechter als 128 bei der Notiz,
  fast so gut wie 384–512 bei der Stelle, und die Treffer bleiben als Ausschnitt lesbar.
- Die Einbettzeit hängt kaum von der Chunkgröße ab (gleiche Gesamttokens); 128 Tokens verdoppeln nur die
  Zahl der Vektoren.
- Der **Überschriftenpfad hilft** der Stelle deutlich (@5 0,937 statt 0,909), kostet ~2 % Tokens.
- **Überlappung lohnt nicht**: +3 % Chunks, Ergebnis im Rauschen.

## Index in SQLite

`index`-Befehl (`src/index.rs`), rusqlite 0.40 mit `bundled` wie `pilotlight-store` (FTS5 ist enthalten):

- Tabellen `meta` (Modell, Format, Chunk-Parameter; ändert sich etwas davon, muss neu eingebettet werden),
  `files` (Pfad, mtime, Größe, SHA-256 des Inhalts, Titel), `chunks` (Datei, Reihenfolge, Zeile, Überschrift,
  Text, Hash, Vektor als BLOB) und optional `chunks_fts` (FTS5 mit externem Inhalt, per Trigger gepflegt).
  WAL, `synchronous=NORMAL`, Fremdschlüssel mit `ON DELETE CASCADE`.
- **Abgleich**: Ordner ablaufen (Punktordner wie `.obsidian`, `.trash` überspringen) → mtime und Größe
  vergleichen → nur bei Abweichung lesen und hashen → gleicher Hash: nur mtime nachtragen → sonst neu zerlegen.
  Jeder Chunk hat einen Hash über Modellname und Eingabetext; **Vektoren gleicher Chunks werden aus der
  ganzen Datenbank wiederverwendet** (Anhängen an eine Notiz bettet nur den letzten Chunk neu ein,
  verschobene Abschnitte gar nichts). Alle Änderungen eines Abgleichs in einer Transaktion.
- Suche: Vektoren einmal in den RAM laden, linear durchsuchen, die besten 10 per Join nachladen.

Synthetischer Tresor mit 2.000 Notizen (5,2 MiB), Chunks mit max. 256 Tokens, int8-Vektoren, Batch 1:

| | e5-small-q, 4 Threads | embeddinggemma-300m-q4, 4 Threads |
|---|---|---|
| Chunks / Tokens | 6.960 / 1,33 Mio. | 7.060 / 1,39 Mio. |
| Erstaufbau gesamt | **170 s** (einbetten 159 s, Dateien lesen 9,3 s¹, zerlegen 1,0 s, SQLite 0,6 s) | **1.456 s = 24 min** (einbetten 1.451 s, lesen 3,9 s, zerlegen 0,5 s, SQLite 0,5 s) |
| CPU-Zeit | 524 s | 2.640 s |
| Speicher (nach Laden / Spitze, privat) | 402 / 502 MiB | 164 / 226 MiB |
| Fremdlast während des Aufbaus | 33 % | 19 % |
| Datenbank int8 / int8 + FTS5 | 10,0 / 13,0 MiB | 14,1 / 17,1 MiB |
| Datenbank f32 / f32 + FTS5 | 27,1 / 30,1 MiB | 31,8 / 34,8 MiB |
| Abgleich ohne Änderung (2.000 × stat) | 83 ms | 207 ms |
| Abgleich nach Änderungen² | 1,4 s: 81 Chunks neu, 100 wiederverwendet | 12,3 s: 82 Chunks neu, 104 wiederverwendet |
| Suche: Anfrage einbetten / durchsuchen³ / Top 10 lesen | 3,1 / 1,05 / 0,08 ms | 20,7 / 2,08 / 0,13 ms |
| FTS5-Anfrage (BM25) | 1,6 ms | 1,7 ms |
| Vektoren im RAM | 2,6 MiB | 5,2 MiB |

¹ Die Dateien waren gerade kopiert worden; der Großteil ist vermutlich der Virenscanner beim ersten Lesen.
Der Abgleich danach liest dieselben Dateien in 72 ms.
² 50 Dateien nur berührt (mtime neu, Inhalt gleich → kein Einbetten), 20 mit angehängtem Absatz, 10 mit
einem geänderten Wort, 10 umbenannt, 10 gelöscht, 10 neu.
³ noch mit der ersten, nicht vektorisierten int8-Schleife gemessen; mit der verbesserten (siehe
Brute-Force-Suche) sind es für ~7.000 Vektoren ~0,2 ms.

- Gemma-q4 braucht für den Erstaufbau gut 8-mal so lange wie e5-small-q (5-mal so viel CPU-Zeit; bei
  4 Threads nutzt es im Mittel nur 1,8 Kerne). Die Speicherspitze bleibt dafür bei 226 MiB.
- Die Datenbank ist mit int8 klein (~1,5–2 KiB je Chunk mit Text; der Text ist der größte Posten). FTS5 kostet
  ~3 MiB und lohnt sich für den Stichwortmodus.
- **Umbenennen** bettet die Notiz komplett neu ein, weil der Titel im Eingabetext steht. Abhilfe für später:
  verschwundene und neue Dateien mit gleichem Inhaltshash als Umbenennung erkennen und nur Pfad und Titel
  ändern (der Titel im Vektor ist dann veraltet, bis sich die Notiz ändert).

## Brute-Force-Suche

`search`-Befehl: zufällige Einheitsvektoren am Stück im RAM, Top 10 je Anfrage, Mittel nach einem Aufwärmlauf;
bei 4 Threads ist das Starten der Threads je Anfrage eingerechnet.

| Vektoren | Dim. | f32: 1 / 4 Threads | int8: 1 / 4 Threads | binär + int8-Nachbewertung der besten 200 (1 Thread) | RAM f32 / int8 |
|---|---|---|---|---|---|
| 10.000 | 384 | 0,41 / 0,32 ms | 0,23 / 0,19 ms | 0,05 ms | 14,6 / 3,7 MiB |
| 100.000 | 384 | 2,84 / 1,62 ms | 1,44 / 0,71 ms | 0,36 ms | 146,5 / 37,0 MiB |
| 10.000 | 768 | 0,66 / 0,47 ms | 0,31 / 0,28 ms | 0,05 ms | 29,3 / 7,4 MiB |
| 100.000 | 768 | 5,02 / 3,04 ms | **2,63** / 1,09 ms | 0,48 ms | 293,0 / **73,6 MiB** |

| Vektoren | Dim. | SQLite-Datei f32 / int8 (nur Vektoren) | alle Vektoren lesen f32 / int8 | Suche direkt aus SQLite f32 / int8 |
|---|---|---|---|---|
| 10.000 | 768 | 39,2 / 7,8 MiB | 24 / 5 ms | 25 / 6 ms |
| 100.000 | 768 | 391,6 / 78,3 MiB | 263 / 52 ms | 256 / 55 ms |

- **Brute Force reicht**: 100.000 Chunks (≈ 30.000 Notizen) mit 768 Dimensionen in int8 durchsucht ein Thread
  in 2,6 ms bei 74 MiB RAM. Ein ANN-Index (HNSW o. ä.) lohnt erst weit darüber und kostet Bauzeit und Speicher.
- Die int8-Schleife war in der ersten Fassung 5-mal *langsamer* als f32 (29 ms bei 100.000 × 768), weil
  Indexzugriffe mit Bereichsprüfung das Vektorisieren verhinderten. Mit vorab geschnittenen 16er-Blöcken und
  der Dot-Product-Erweiterung (`SDOT`, zur Laufzeit per `is_aarch64_feature_detected!("dotprod")` gewählt)
  ist sie 11-mal schneller und doppelt so schnell wie f32.
- Ohne die Vektoren im RAM zu halten, geht es auch direkt aus SQLite (int8: 55 ms bei 100.000) – eine
  Möglichkeit, die Laufzeit zwischen Suchen schlank zu halten.
- Binär mit Nachbewertung wäre noch 5-mal schneller, lohnt bei diesen Größen aber nicht (siehe Vektorformate).

## Empfehlung

### Modell

- **Standard: embeddinggemma-300m als 4-Bit-Export** (`onnx-community/embeddinggemma-300m-ONNX`:
  `onnx/model_q4.onnx`, `onnx/model_q4.onnx_data`, `tokenizer.json`; zusammen 207 MiB).
  - Beste Qualität aller Kandidaten, auch sprachübergreifend (GermanQuAD MRR 0,839, en→de 0,917), über bge-m3.
  - Wenigster RAM: 120 MiB nach dem Laden, 135–155 MiB beim Einbetten (Batch 1), ~230 MiB Spitze beim Indexieren.
  - Matryoshka: Vektoren lassen sich später ohne Neuberechnung auf 512 oder 256 Dimensionen kürzen.
  - Preis: 5–7-mal so viel CPU je Chunk wie e5-small, Anfrage 20–35 ms, Laden ~1,5 s.
  - Präfixe: Anfrage `task: search result | query: {Frage}`, Dokument
    `title: {Titel} | text: {Überschriftenpfad}\n{Text}` (Titel `none`, wenn keiner da ist).
  - Lizenz: Gemma Terms of Use. Beim Herunterladen (`pilotlight-models`) anzeigen und verlinken.
- **Kleine Alternative: multilingual-e5-small, `onnx/model_quantized.onnx`** (Xenova, MIT, 113 + 16 MB).
  - 5–7-mal weniger CPU, Anfrage ~4 ms; Qualität ~0,045 MRR schlechter, sprachübergreifend ~0,09.
  - ~400 MiB RAM, davon 275 MiB für den XLM-R-Tokenizer (mit kitoken ~200 MiB weniger).
  - Für schwächere Geräte, häufige große Neuaufbauten oder wenn eine MIT-Lizenz nötig ist.
- Nicht empfohlen: EmbeddingGemma 2 (auf Text schwächer und doppelt so teuer wie embeddinggemma-300m,
  aber Apache-2.0 – nur falls die Gemma-Lizenz ein Problem wird), gte-multilingual-base und bge-m3 (groß,
  viel RAM), granite (int8-Dateien zu ungenau), MiniLM (128 Tokens).

### Vektoren, Chunks, Index

- **Vektoren**: int8 je Vektor (f32-Skala + 1 Byte je Dimension), volle 768 Dimensionen (772 Bytes).
  Kürzen auf 256 Dimensionen erst bei sehr großen Sammlungen. Kein Binärformat, kein ANN-Index.
- **Chunks**: ~256 Modell-Tokens einschließlich Überschriftenpfad, keine Überlappung, Abschnitte unter
  48 Tokens zusammenlegen, Titel im Dokumentformat des Modells, Frontmatter nicht einbetten (Tags und Aliase
  als Filter), Links bereinigen.
- **Index**: eine SQLite-Datei je Ordner unter `%LOCALAPPDATA%\Pilotlight\index\` (nicht im Tresor, damit
  Sync-Dienste und Obsidian sie nicht sehen), Schema wie im Prototyp. `meta` hält Modell, Revision und
  Chunk-Parameter; ändern sie sich, wird neu eingebettet. FTS5 mitführen: Der Stichwortmodus geht sofort nach
  dem Einlesen, noch bevor alles eingebettet ist, und braucht kein Modell.
- **Suche**: Vektoren beim ersten Suchen in den RAM laden und linear durchsuchen; bis 100.000 Chunks reicht
  das (siehe Brute-Force-Suche). Treffer je Notiz bündeln (bester Chunk zählt). Standard ist rein semantisch;
  „hybrid“ (BM25-Gewicht 0,25–0,5) als Option für gleichsprachige Fragen, weil es sprachübergreifend schadet.

### Erwartung für ~2.000 Notizen (gemessen am synthetischen Tresor, ~7.000 Chunks)

| | embeddinggemma-300m-q4 | e5-small-q |
|---|---|---|
| Erstaufbau, 4 Threads | 24 min (2.640 CPU-s) | 170 s (524 CPU-s) |
| Erstaufbau im Hintergrund (2 Threads, EcoQoS), hochgerechnet | ~25–35 min | ~5 min |
| RAM beim Aufbau (privat, Spitze) | ~230 MiB | ~500 MiB |
| Abgleich ohne Änderung | 80–200 ms | 80–200 ms |
| eine geänderte Notiz (2–4 Chunks), Modell geladen | ~0,3–0,6 s | ~0,05 s |
| eine Suche (Anfrage einbetten + durchsuchen + Top 10) | 20–35 ms + < 1 ms | ~4 ms + < 1 ms |
| Datenbank mit FTS5 | 17 MiB | 13 MiB |
| Laden des Modells vor der ersten Suche | ~1,5 s | ~0,7 s |

### Schnittstelle der Laufzeit

JSON-RPC wie die übrigen Dienste (Phase 7 in `PLAN.md`). Das Modell bleibt hinter der Schnittstelle: Clients sagen
`kind`, die Laufzeit setzt die passenden Präfixe.

| Methode | Parameter | Ergebnis |
|---|---|---|
| `embed.texts` | `texts[]`, `kind`: `query` \| `document`, `titles[]?`, `dims?` (768/512/256/128) | `model`, `dims`, `vectors[][]` (oder Base64-f32), `truncated[]` |
| `index.add_folder` | `path`, `include[]?` (Standard `**/*.md`), `exclude[]?` (Standard Punktordner), `name?` | `index` (stabile ID); Erstaufbau läuft im Hintergrund |
| `index.sync` | `index`, `paths[]?` (geänderte Dateien, sonst ganzer Ordner per stat) | Zähler: neu, geändert, entfernt, unverändert, Chunks eingebettet/wiederverwendet, Dauer |
| `index.search` | `index`, `query`, `k?` (10), `mode?`: `semantic` \| `hybrid` \| `keyword`, `filter?` (Ordner, Tags), `per_note?` (true) | Treffer: Pfad, Titel, Überschrift, Zeile, Ausschnitt, Wert; `stale` (noch nicht eingebettete Dateien) |
| `index.status`, `index.list`, `index.remove` | `index` | Dateien, Chunks, Modell, letzter Abgleich, ausstehend |
| Notification `index.progress` | – | `index`, Phase (`scan`, `embed`), erledigt, gesamt |

- Das Obsidian-Plugin kennt Änderungen aus den Tresor-Ereignissen (`modify`, `rename`, `delete`) und schickt
  sie gesammelt per `index.sync { paths }` – die Laufzeit braucht keinen eigenen Dateiwächter.
- `index.search` gleicht vorher per stat ab (80–200 ms bei 2.000 Dateien), wenn der letzte Abgleich älter als
  einige Sekunden ist; wenige geänderte Notizen bettet es sofort ein, viele meldet es als `stale` und gleicht
  im Hintergrund ab.

### Akku und CPU

- **Kein dauerhafter Dateiwächter** in der Laufzeit: Sie soll sich beenden können, und der Hintergrundprozess
  bleibt unter 5 MB. Abgleich nur auf Anstoß (Plugin, Suche, `index.sync`).
- **Erstaufbau und große Abgleiche nur am Netzteil** (`GetSystemPowerStatus`; im Akkubetrieb pausieren,
  Stichwortsuche bleibt verfügbar), mit EcoQoS und niedriger Priorität (`PROCESS_MODE_BACKGROUND_BEGIN`, senkt
  auch die E/A-Priorität), 2 Threads, Batch 1. Alle ~50 Dateien committen, damit ein Abbruch wenig verliert und
  der Aufbau fortgesetzt werden kann. EcoQoS und Hintergrundmodus gelten für den ganzen Prozess (die Threads
  von ONNX Runtime erzeugt die Bibliothek selbst); läuft im selben Laufzeit-Prozess gleichzeitig OCR oder Diktat,
  gehört der Aufbau in einen eigenen, kurzlebigen Arbeitsprozess.
- Kleine Abgleiche (eine Handvoll Chunks, wenige CPU-Sekunden) auch im Akkubetrieb sofort.
- Größenordnung: Der Erstaufbau von 2.000 Notizen kostet mit Gemma-q4 ~2.600 CPU-Sekunden (einmalig), mit
  e5-small ~520. Danach kostet jede geänderte Notiz wenige CPU-Sekunden.
- Modell nach 2–5 Minuten ohne Anfrage freigeben; ohne Clients beendet sich die Laufzeit (wie in Phase 7 geplant).

### Abgelegte Modelle

Nach dem Prototyp liegen nur noch die beiden empfohlenen Modelle auf dem Rechner, jeweils mit `SHA256SUMS`
(Prüfsumme, Datei, Quell-URL mit Revision):

- `%LOCALAPPDATA%\Pilotlight\models\embed\embeddinggemma-300m\`: `model_q4.onnx`, `model_q4.onnx_data`,
  `tokenizer.json` (208 MB). Die beiden ONNX-Dateien müssen ihre Namen behalten (externe Daten).
- `%LOCALAPPDATA%\Pilotlight\models\embed\multilingual-e5-small\`: `model_quantized.onnx`, `tokenizer.json`
  (130 MB).

Alle anderen Modelle, das venv, die Einbettungs-Caches und der Build sind gelöscht. Hinweis: `pilotlight-models` kennt
`embed\` noch nicht; die Modellseite der Client-App listet die Dateien deshalb als Dateien ohne Paket
(`extra_files()`), bis der Katalog sie aufnimmt.

## Stolpersteine

- **tokenizers 1.0 ohne Regex-Backend**: Der Standard-Build lädt XLM-R-Tokenizer nicht („no system-regex
  backend compiled“) → Feature `regex`. `TruncationParams` ist `#[non_exhaustive]` → `default()` und Felder setzen.
- **Tokenizer-RAM nur in frischen Prozessen messen**: Nacheinander im selben Prozess geladen, ergaben sich
  negative Differenzen (der Heap behält Freigegebenes).
- **Warm-Durchsatz von tokenizers 1.0** ist durch seinen Wort-Cache geschönt; für das Indexieren zählt kalt.
- **HF-Tokenizer von e5** hängt bei Leerzeichen am Textende ein `▁` an (SentencePiece nicht) → Texte trimmen.
- **`ort`-Builder-Fehler** sind nicht `Send + Sync`; `?` in `anyhow` scheitert → Sitzungsaufbau in einer
  Funktion mit `ort::Result` kapseln.
- **EmbeddingGemma 2** erwartet in ONNX auch Bild-, Video- und Audio-Merkmale → leere Tensoren `[0, 512]`.
- **int8-Exporte der Gemma-Modelle** (DequantizeLinear): entweder 1,2 GB fp32 nach dem Laden (300m) oder
  Entpacken bei jedem Lauf (EmbeddingGemma 2, 0,3 s je Anfrage) → die q4-Exporte nehmen.
- **granite int8** verliert viel Qualität; die Prüfung gegen das Beispiel der Modellkarte (`check`-Befehl)
  zeigt, ob die Pipeline oder die Quantisierung schuld ist.
- **Xenova `model_int8` gegen `model_quantized`**: gleich groß, aber je Tensor gegen je Kanal; je Kanal ist
  genauer und hier nicht langsamer.
- **Arena-Spitzen**: ONNX Runtime gibt Arena-Speicher nicht zurück; wer erst Batch 8 und dann Batch 1 misst,
  sieht bei Batch 1 die alte Spitze.
- **e5-Vektoren liegen in einem engen Kegel** (alle Kosinuswerte hoch): Binärquantisierung ohne Zentrieren
  ist unbrauchbar, und feste Schwellen („Ähnlichkeit > 0,8“) taugen nicht – nur die Rangfolge zählt.
- **Umbenennen bettet neu ein**, weil der Titel (Dateiname) Teil des Eingabetexts ist (siehe Index).
- **rusqlite** `prepare_cached` gibt es nur mit Feature `cache`; ohne reicht `prepare`.
- **Die Maschine war geteilt**: siehe Messumgebung; Fremdlast steht in jeder Tempo-JSON.

## Reproduzieren

`scripts/run-all.sh` enthält die Befehle in der benutzten Reihenfolge (Git Bash):

1. `scripts/download-models.sh` lädt die Modelle aus `scripts/models.tsv` (Repo, Revision, Datei) nach
   `models/` und schreibt `models/SHA256SUMS`.
2. Rohdaten nach `testdata/raw/` laden (URLs unter *Quellen*), dann in einem venv (`.venv`, Python 3.11 mit
   `tokenizers`, `sentencepiece`, `pyarrow`, `transformers`) `scripts/prepare_data.py` und `scripts/ref_tokens.py`.
3. `cargo build --release` (Tokenizer-Vergleich zusätzlich mit `--features tk022-onig,kitoken` bzw.
   `tk022-fancy`), dann die Befehle `tok`, `eval`, `vecfmt`, `hybrid`, `agree`, `bench`, `vault`, `chunkeval`,
   `index`, `search` des Programms `embed-bench`. Ergebnisse als JSON in `out/`.
4. `python -X utf8 scripts/tables.py .` erzeugt die Tabellen.

Die ONNX-Runtime-DLL sucht das Programm in `third_party\` des Checkouts, aus einem Worktree heraus im
Haupt-Checkout (`--ort <Pfad>` überschreibt das); Modelle liegen in `models/` (`--models <Ordner>`).

## Quellen

Modelle (volle Revisionen in `scripts/models.tsv`, volle SHA-256 in `models/SHA256SUMS`; URL-Schema
`https://huggingface.co/<Repo>/resolve/<Revision>/<Datei>`):

| Datei | Repo @ Revision | SHA-256 (Anfang) |
|---|---|---|
| e5-small `onnx/model_quantized.onnx` | Xenova/multilingual-e5-small @ 761b726d | `f80102d3f2a1229f` |
| e5-small `onnx/model_int8.onnx` | Xenova/multilingual-e5-small @ 761b726d | `4d24e2bc01a44795` |
| e5-small `onnx/model.onnx` (fp32) | intfloat/multilingual-e5-small @ 614241f6 | `ca456c06b3a9505d` |
| e5-small `tokenizer.json` | intfloat/multilingual-e5-small @ 614241f6 | `0b44a9d7b51c3c62` |
| MiniLM `onnx/model_qint8_arm64.onnx`, `tokenizer.json` | sentence-transformers/paraphrase-multilingual-MiniLM-L12-v2 @ e8f8c211 | `783fea82d71a5817`, `2c3387be76557bd4` |
| granite `onnx/model_int8.onnx` | onnx-community/granite-embedding-97m-multilingual-r2-ONNX @ 536a9f24 | `704c1ebca5fbb7cd` |
| granite `onnx/model_quint8_avx2.onnx`, `onnx/model.onnx`, `tokenizer.json` | ibm-granite/granite-embedding-97m-multilingual-r2 @ d0638e6c | `a6022dd8220ea6f6`, `68e592b160673d30`, `4f2842d568e27243` |
| embeddinggemma-300m `onnx/model_q4.onnx` + `_data` | onnx-community/embeddinggemma-300m-ONNX @ 5090578d | `ad1dfee81a70f794`, `599962c3143b040d` |
| embeddinggemma-300m `onnx/model_quantized.onnx` + `_data` | ″ | `172efde319fe1542`, `705626e28e4c23c8` |
| embeddinggemma-300m `tokenizer.json` | ″ | `4dda02faaf32bc91` |
| EmbeddingGemma 2 `onnx/model_q4.onnx` + `_data` | onnx-community/embeddinggemma-2-ONNX @ daa72c51 | `f9eeba97acddf139`, `c3975f2d1ab7a187` |
| EmbeddingGemma 2 `onnx/model_quantized.onnx` + `_data`, `tokenizer.json` | ″ | `d06edd601f851c63`, `278a7ff1248c3618`, `4d777ef5bdc1aa36` |
| EmbeddingGemma 2 `tokenizer.model` | google/embeddinggemma-2 @ f9972ac2 | `e594c8a90eb08d8b` |
| gte `onnx/model_int8.onnx` | onnx-community/gte-multilingual-base @ 2edbf5e6 | `ab2bd164ebd8ca90` |
| gte `tokenizer.json` | Alibaba-NLP/gte-multilingual-base @ 6dde5e2e | `f59925fcb90c92b8` |
| bge-m3 `onnx/model_int8.onnx` | Xenova/bge-m3 @ 4de13258 | `a206e10e995aa2a8` |
| bge-m3 `tokenizer.json` | BAAI/bge-m3 @ 5617a9f6 | `21106b6d7dab2952` |

Datensätze (`testdata/raw/`, nicht im Repo):

| Datei | Quelle | Lizenz | SHA-256 (Anfang) |
|---|---|---|---|
| `germanquad-train.parquet`, `germanquad-test.parquet` | `https://huggingface.co/datasets/deepset/germanquad`, Zweig `refs/convert/parquet` | CC BY 4.0 | `319334092605ed9a`, `c154513e016e73e4` |
| `xquad.de.json`, `xquad.en.json` | `https://github.com/google-deepmind/xquad` (master, `xquad.de.json`/`xquad.en.json`) | CC BY-SA 4.0 | `990b5d746746ed65`, `e4c57d1c9143aaa1` |
| `squad-dev-v1.1.json` | `https://rajpurkar.github.io/SQuAD-explorer/dataset/dev-v1.1.json` | CC BY-SA 4.0 | `95aa6a52d5d6a735` |
