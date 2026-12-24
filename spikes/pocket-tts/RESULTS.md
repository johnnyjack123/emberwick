# Pocket TTS: eigene Stimmen für die Sprachausgabe

Ziel: Vorlesen mit natürlicheren Stimmen als OneCore, lokal auf der CPU, in Deutsch und Englisch, ohne Python zur
Laufzeit. Ergebnis: Pocket TTS von Kyutai (6 Schichten, flow LM int8, Mimi-Decoder fp32) über ONNX Runtime in
`emberwick-tts` (Feature `pocket`), nur im Modul `tts` der Laufzeit. Standardstimme george.

## Quelle und Lizenz

- Modelle aus `kyutai/pocket-tts-without-voice-cloning` (ungesperrt, CC BY 4.0), Ordner `languages/german`
  (Revision `1e08e6a23401048648a9fdcfde2f89348215c2a7`) und `languages/english` (Revision
  `a7056f505a4a8ca72d8b5fb1440071d6f1a35739`). Die Gewichte des flow LM und des Mimi-Decoders sind mit dem
  gesperrten Repository identisch; dort ist nur der Mimi-Encoder (für Stimmklonen) zusätzlich gefüllt. Den
  brauchen wir nicht.
- Stimmen: george (VCTK p315) und vera (VCTK p229), CC BY 4.0; caro_davy und bill_boerst (Voice-Zero/LibriVox),
  CC0. Herkunft aus `kyutai/tts-voices`.
- Jedes Paket trägt `NOTICE.md` (Urheber, Quelle mit Revision, was geändert wurde, Stimmen, kein
  Gewährleistungs- und Billigungsanspruch) und `LICENSE.txt` (CC BY 4.0 legalcode). Namensnennung zusätzlich auf
  den Modellkarten der App und der Laufzeit-Verwaltung, unter Allgemein › Modelle und Lizenzen und in der README.
- Kyutais Modellkarte nennt untersagte Nutzungen (u. a. Stimmen ohne Einwilligung nachahmen, Täuschung); in
  `docs/runtime-api.md` zur Information wiedergegeben. Emberwick klont keine Stimmen.
- **Noch nicht veröffentlicht.** Die Pakete stehen im Katalog mit `published: false`; der Download meldet das,
  die Karten zeigen „noch nicht veröffentlicht“. Veröffentlichen erst nach der Lizenzprüfung durch den Nutzer.

## Export (`build.ps1`, `scripts/`)

`build.ps1 -Work <Ordner außerhalb des Repos>` lädt die beiden Revisionen und den Lizenztext, exportiert und baut
die drei Pakete in `<Work>\pkg` (Python 3.13, pocket-tts 4.0.1, torch 2.16 CPU, onnx 1.24, onnxruntime 1.32).

- `flow_lm.onnx`: Text → nächstes Latent und EOS-Logit; KV-Cache je Schicht als Ein- und Ausgang
  (`past_key_<i>`/`past_value_<i>`), Prompt und erster Schritt in einem Aufruf, das Rauschen als Eingang (die
  Laufzeit hält den Zufallsgenerator), Ent-Normierung im Graphen. Danach `quantize.py int8`: dynamisches int8 für
  alle MatMul.
- `mimi_decoder.onnx`: Latents → 24 kHz, Streaming-Zustand als feste Ein- und Ausgänge, fp32. Für de und en
  bitgleich, deshalb ein gemeinsames Paket.
- Stimmen: der KV-Cache nach dem Stimm-Prompt, umsortiert, auf die Prompt-Länge gekürzt, float16.
- `token_ids` der Größe `[1, 0]` nach dem ersten Schritt funktionieren (geprüft in Python und Rust).

## Messungen der Phase 1 (Python + ONNX Runtime, 2 Threads)

Paritätsprüfung gegen PyTorch (Teacher Forcing): fp32 mittlere Abweichung 8,5e-7, EOS im selben Frame; Mimi
SNR 116 dB. int8 weicht im freien Lauf ab (anderes Rauschen ab dem ersten Unterschied), klingt aber gleich gut:

| Variante | WER (Parakeet) | UTMOS | RTF | TTFA (Median) | privat geladen |
|---|---|---|---|---|---|
| 6 Schichten fp32 | 0,3 % | 3,44 | 0,19–0,22 | 38 ms | 481 MB |
| **6 Schichten int8** | 0,3 % | 3,43 | 0,11–0,15 | 18–21 ms | 218–240 MB |
| 6 Schichten int4 | 1,0 % | – | 0,13 | – | – |
| 24 Schichten fp32 | 1,7 % | 3,38 | 0,48 | – | – |
| 24 Schichten int8 | 0,3 % | 3,41 | 0,25 | 51 ms | 492 MB |

- 2 Intra-Threads ohne Spinning sind am schnellsten (4 Threads mit Spinning: RTF 0,28–0,58). Die Laufzeit nutzt
  2 Threads, `intra_op_spinning` aus.
- Die 24-Schichten-Variante ist nicht besser, nur doppelt so langsam und groß.
- Stimmen (deutscher Text, int8, WER/UTMOS): george 1,3 %/3,88, vera 0 %/3,94, caro_davy 0 %/3,92, bill_boerst
  0 %/3,77. Hörprobe des Nutzers: george klingt am besten.
- Englisch: `languages/english` (Stand 2026-10) WER 0,0 %, gegenüber `english_2026-09` 0,39 % und
  `english_2026-04` 0,0 % (langsamer). Gewählt: `english`.
- Prüfung der fertigen Pakete (alle vier Stimmen, de und en): WER 0–1,27 %.

## Englische Wörter im deutschen Text

Das deutsche Modell spricht englische Lehnwörter meist richtig. Geprüft mit je vier Läufen und Parakeet:
Settings, Meeting, E-Mail, Download, Windows, Browser und Feedback 4/4 wie geschrieben; Update 3/4, „Apdeit“ 4/4;
Copilot 1/4, „Co-Pilot“ 3/4; Emberwick in keiner Schreibung besser als 1/4. Die Umschreibungen stehen in
`crates/tts/data/pocket-respell-de.txt` (nur ganze Wörter, nur was nachweislich hilft).

## Rust-Engine (`crates/tts/src/pocket/`)

- Tokenizer über die Crate `tokenizers` (1.0, `tokenizer.json` des Originals): 52 Texte idsgleich mit dem
  Original (Umlaute, typografische Zeichen, Emoji über Byte-Fallback, Leerzeichenfolgen).
- Text wie Kyutais `prepare_text_prompt`, lange Sätze an Kommas, sonst an Wörtern auf ≤ 50 Tokens geteilt.
- Abtastung und EOS aus `config.json`: Temperatur 0,3, EOS-Logit > −4 nach ≥ 6 Frames, danach 1 bis 3 Frames
  weiter, höchstens (Tokens/3 + 2) × 12,5 Frames.
- Streaming in Blöcken zu 80 ms (ein Mimi-Schritt), abbrechbar nach jedem Block.
- Sprechtempo: WSOLA (`crates/tts/src/stretch.rs`), Tonhöhe bleibt; bei 100 % unverändert durchgereicht.
- Sprache je Satz (`crates/tts/src/lang.rs`): zuerst häufige Wörter, dann whatlang (MIT, nur de/en, nur ab
  Konfidenz 0,9, weil es kurze englische Sätze sonst für deutsch hält); kurze Sätze behalten die Sprache davor.
  Jeder Satz spricht mit dem Modell seiner Sprache und demselben Stimmnamen.
- Engine-Test (Pakete aus einem Testordner, warm): de erster Block nach 14 ms, RTF 0,13; en 13 ms, RTF 0,12.

## Messungen über die Laufzeit

`emberwick-runtime.exe` (Profil `ci`) mit den Paketen aus einem Testordner, Ausgabe in die Null-Senke,
`[runtime.tts] idle_s = 5`, Client über die Pipe:

| | |
|---|---|
| Erster Ton, Modul und Modell kalt (deutscher Satz) | 363 ms |
| Erster Ton, erste englische Ausgabe danach (lädt das englische Modell) | 218 ms |
| Erster Ton, warm (fünf Sätze de/en) | 17–23 ms, Median 21 ms |
| RTF beim Schreiben einer WAV, warm (je 13–18 s Audio, vier Stimmen) | 0,11–0,12 |
| RTF gemischte Antwort de/en, beide Modelle kalt (12,5 s Audio) | 0,16 |
| RTF mit Tempo 150 % / 75 % | 0,17 / 0,09 |
| privat / Working Set vor dem ersten Vorlesen | 2,2 MB / 12,4 MB |
| privat beim Vorlesen, nur Deutsch geladen (Spitze) | 251 MB |
| privat / Working Set beim Vorlesen, de und en geladen (Spitze) | 409 MB / 417 MB |
| privat / Working Set 5,8 s nach dem Ende (entladen) | 19,5 MB / 51,2 MB |

- Abspielen und WAV-Dateien teilen sich die geladenen Stimmen (`Speaker::with_engine`). Vorher baute jede Datei
  ihre eigene Engine: jede Datei lud die Modelle neu (RTF 0,13–0,14 statt 0,11–0,12) und hielt eine zweite Kopie.
- Verständlichkeit der WAVs aus der Laufzeit (Parakeet): Deutsch mit allen vier Stimmen und beiden Tempi 4,8 %
  WER, nur weil Parakeet „acht“ und „zwölf“ als Ziffern schreibt; Englisch 0 %; die gemischte Antwort
  (de, de, en, de mit george) 0 %.
- Nach dem Entladen bleiben rund 20 MB privat (u. a. die geladene ONNX Runtime). Ohne Clients und ohne geladene
  Modelle beendet sich die Laufzeit nach etwa 10 s ohnehin.

## Offen

- Veröffentlichen der drei Pakete (GitHub-Releases `models-pocket-tts-{mimi,de,en}-v1`) nach der Lizenzprüfung;
  danach `published: true` im Katalog.
- „Emberwick“ selbst spricht das deutsche Modell in keiner Schreibung zuverlässig.
