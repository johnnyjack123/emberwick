# Prototyp 9: `tts-bench` – Sprachausgabe (TTS) für die Antworten der Pille

**Kurz:** Standard sollten die **Windows-Stimmen** sein (OneCore über `Windows.Media.SpeechSynthesis`): kein
Download, ~20 MB RAM, der Ton beginnt 10–20 ms nach einem fertigen Satz, und sie sind am verständlichsten (WER
Deutsch 1,0–1,7 %, Englisch 0–1,2 %). Sie klingen aber hörbar synthetisch. Als optionales Paket für eine
natürliche Stimme passt **Kitten TTS 2 nano** (Apache-2.0) am besten: 17 MB je Sprache, ~11× schneller als Echtzeit
(erster Ton ~0,3–0,5 s), laut UTMOS deutlich natürlicher als Windows (Deutsch 4,0–4,2 statt 2,9–3,1, Englisch 4,4
statt 3,8–4,0) und gut verständlich (WER Deutsch 2,1 %, Englisch 0 %). Deutsch braucht dafür eine Lautschrift ohne
espeak-ng (GPL): mit dem eigenen Lexikon aus dem Spike 2,4–3,5 % WER. **Piper** ist noch schneller, auf Deutsch aber
schwächer (WER 5,2 %, verschluckt r in Konsonantenfolgen) und schlechter bewertet. **Chatterbox** ist auf dieser
CPU ~5× *langsamer* als Echtzeit (erster Ton ~15 s), 1,5 GB groß und erfindet bei kurzen Sätzen Wörter:
ungeeignet. Supertonic 3 und Kokoro klingen gut, sind aber 3–5× langsamer als Kitten nano und 5–20× größer.

## Was getestet wurde

| Engine | Stimmen | Download | Lizenz (Code / Gewichte) | Lauf im Spike |
|---|---|---|---|---|
| **Windows OneCore** (`Windows.Media.SpeechSynthesis`, WinRT) | de: Katja, Hedda, Stefan; en: Zira, David, Mark (US), Hazel, George, Susan (GB) | 0 (Teil von Windows, Sprachpaket „Sprachausgabe“) | Windows-API, nichts wird weitergegeben | Rust (`windows` 0.101) |
| **Piper** (VITS, eigene Rust-Ausführung mit `ort`) | de: thorsten-medium, thorsten-high, kerstin-medium, thorsten_emotional (neutral), mls-medium, eva_k-x_low, ramona-low; en: cori-high, ljspeech-high, kristin-medium, joe-medium, northern_english_male-medium, lessac-medium (nur Vergleich, NC) | 20–114 MB je Stimme | Stimme: je Datensatz (siehe „Lizenzen“); Phonemizer espeak-ng: **GPL-3.0** | Rust; espeak-ng 1.52 als DLL nur für die Messung |
| Piper und Kitten nano mit **eigenem Lexikon** statt espeak-ng | Piper thorsten-medium; Kitten Anna, Mia, Lukas, Paul | + 12 MB Lexikon | Lexikon gruut/voicegarden `de` (CC BY-SA 4.0 + MIT) | Rust (`src/lexicon.rs`) |
| **Kokoro-82M** v1.0 (StyleTTS2) | en: af_heart (fp32 und int8), bf_emma | 326 MB fp32 / 92 MB int8 | Apache-2.0; G2P misaki (Apache-2.0) | Python (ORT 1.32 ARM64) |
| **Kokoro Deutsch** (crane-local-ai, Feinabstimmung auf Kerstin) | df_kerstin | 337 MB | Apache-2.0 (Kerstin-Datensatz CC0); trainiert mit espeak-ng-Lautschrift | Python, Lautschrift von espeak-ng |
| **Kitten TTS 2** mini / nano | mini de: Lena, Jonas; mini en: Eleanor; nano de: Anna, Mia, Lukas, Paul; nano en: Eleanor | mini 83 MB int8 (alle Sprachen), nano 17 MB int8 (8,8 MB int4) je Sprache + Stimmen 2–5 MB | Apache-2.0; Deutsch über espeak-ng (GPL) oder eigenes Lexikon | Python (`kittenml` 0.9.9); nano Deutsch auch in Rust (`src/kitten.rs`) |
| **Supertonic 3** | M1, F1 (de), F1 (en) | 398 MB | Code MIT, Gewichte **OpenRAIL-M**; Projekt archiviert | Python, eigene Umsetzung der vier ONNX-Schritte |
| **Chatterbox Multilingual** (0,5B, ONNX, Sprachmodell q4) | Referenzstimme `default_voice.wav` (de, en), MLS-Sprecher 140 (de) | 1,55 GB | MIT; seit Aug. 2026 nicht mehr gepflegt | Python, Ablauf wie das Referenzskript |

Nicht gemessen:

- **Kyutai Pocket TTS** (CC BY 4.0, Deutsch, ohne G2P) wäre ein interessanter Kandidat. Das offizielle
  Repository ist aber zugangsbeschränkt (Bedingungen akzeptieren, Konto); der Lauf über einen ungeschützten
  Spiegel wurde im Spike nicht ausgeführt. Nachholen, wenn der Nutzer die Bedingungen akzeptiert hat.
- **Natürliche Windows-Stimmen** (Narrator, „Andrew HD“ usw.): keine offizielle Schnittstelle (siehe unten).
- **Ausgeschlossen wegen Lizenz:** XTTS v2 (Coqui Public Model License, nicht kommerziell), F5-TTS (Gewichte
  CC BY-NC 4.0), MMS-TTS (CC BY-NC 4.0), Fish Speech / OpenAudio (CC BY-NC-SA), Spark-TTS (CC BY-NC-SA, ohne
  Deutsch), IndexTTS-2 (bilibili-Lizenz), Higgs Audio v2 (Nutzerobergrenze), NeuTTS Nano (nur unter 1 Mio. $
  Umsatz), VibeVoice (nur Forschung), Kani-TTS (Lizenz „other“, ungeprüft). Ohne Deutsch: MeloTTS, Kyutai TTS
  1.6B. Zu schwer für die CPU: Orpheus (3B), Zonos (1,6B), Parler-TTS, CosyVoice, Qwen3-TTS (langsamer als
  Echtzeit).

## Messumgebung und Verfahren

Snapdragon X Elite X1E80100 (12 Kerne), 16 GB, Windows 11 ARM64, Netzbetrieb, ONNX Runtime 1.32 auf der CPU,
4 Threads, ohne Arena. Andere Prozesse liefen nebenher (Gesamt-CPU meist 35–45 %, zeitweise bis 85 %); Zeiten sind
eher zu hoch, stark betroffene Werte sind markiert.

- **Rust-Engines** (WinRT, Piper, Kitten nano) laufen in `tts-bench run`, die übrigen in `scripts/py_bench.py` mit
  denselben Texten (`tts-bench texts` exportiert sie), demselben Ausgabeformat und derselben Speichermessung
  (`GetProcessMemoryInfo`, privat und Working Set, Differenz zum Prozess vor dem Laden). Jede Engine läuft in
  einem eigenen Prozess. Bei Python zählt die G2P-Bibliothek (misaki mit spaCy, kittenml) mit; ein Rust-Port
  käme mit weniger aus.
- **Tempo:** RTF = Rechenzeit / Audiodauer über 24 Sätze (de) bzw. 20 (en). **Erstes Audio:** Rechenzeit für
  einen typischen ersten Satz (de: „Morgen wird es in München überwiegend sonnig, am Nachmittag können einzelne
  Schauer aufziehen.“, ~5–6 s Audio), einmal kalt direkt nach dem Laden, dann Median aus 5 warmen Läufen; dazu
  derselbe Satz nur bis zum Komma. Die Engines liefern einen Satz am Stück (kein Streaming innerhalb des Satzes).
- **Verständlichkeit:** Parakeet TDT 0.6B v3 int8 (die Spracherkennung der App) schreibt jede Aufnahme mit;
  Wortfehlerrate (WER) gegen den Text. Damit Schreibweisen nicht zählen („Dr.“, „14.30 Uhr“, „2,4 GB“), laufen
  Referenz und Erkennung durch dieselbe Normalisierung (`normalize::for_speech`, dann Kleinschreibung, Zahlen
  ausgeschrieben, ß → ss). Sätze:
  - `wer`: 24 deutsche bzw. 20 englische Antwortsätze ohne Zahlen und Abkürzungen (reine Aussprache);
  - `text roh`: 12 deutsche bzw. 6 englische Sätze voller Zahlen, Daten, Einheiten, Abkürzungen, URL, Emoji,
    unverändert an die Engine (was sie selbst daraus macht);
  - `text norm`: dieselben Sätze nach unserer Normalisierung;
  - `Proben`: die Hörproben (Markdown-Antworten), getrennt nach normalisiert, roh und „englischer Absatz mit
    deutscher Stimme“.
- **Natürlichkeit:** UTMOS22 strong (ONNX-Export, MIT) sagt die mittlere Hörerbewertung (MOS, 1–5) voraus.
  Trainiert auf englischen Hörtests; für Deutsch nur ein grober Vergleichswert zwischen Engines, kein absoluter
  Wert. Ich kann die Proben nicht selbst anhören; die Rangfolge unten stützt sich auf UTMOS, WER und die
  bekannten Eigenschaften der Modelle und muss vom Nutzer per Gehör bestätigt werden.
- **Streaming:** `tts-bench stream` spielt eine Markdown-Antwort als Token-Strom ab (200 Zeichen/s ≈ 50
  Tokens/s), zerlegt sie wie die Pille in Sätze, synthetisiert sie mit echter Rechenzeit und rechnet auf einer
  virtuellen Uhr aus, wann der erste Ton kommt und ob Lücken entstehen. Es wird nichts abgespielt.

## Ergebnisse

Spalten: **Download** des Modells; **RAM** privat nach dem Laden / Spitze während der Läufe (Differenz zum
leeren Prozess; Python-Läufe enthalten den Python-G2P); **erstes Audio** = Rechenzeit für den ersten Satz (~6 s
Audio) warm, dahinter bis zum Komma (~3 s Audio); **RTF** über den `wer`-Satz; **WER** auf den reinen Sätzen,
dann auf den normalisierten Sätzen mit Zahlen/Abkürzungen (in Klammern: dieselben Sätze roh); **UTMOS** (1–5) auf
den `wer`-Sätzen. Fett: die Empfehlung.

### Deutsch

| Engine, Stimme | Download | RAM MB | Laden | erstes Audio | bis Komma | RTF | WER % | WER Zahlen norm (roh) % | UTMOS |
|---|---|---|---|---|---|---|---|---|---|
| **Windows Katja** | 0 | 5 / 18 | 300 ms | 21 ms | 10 ms | 0,004 | 1,7 | 0,7 (9,5) | 2,85 |
| Windows Hedda | 0 | 5 / 19 | 158 ms | 13 ms | 7 ms | 0,002 | 1,0 | 0,0 (8,8) | 3,14 |
| Windows Stefan | 0 | 5 / 17 | 63 ms | 20 ms | 10 ms | 0,003 | 1,0 | 0,7 (11,5) | 3,04 |
| **Kitten nano Anna**, espeak-ng (Python) | 17 + 2 MB | 77 / 363 | – | 451 ms | 340 ms | 0,087 | 2,1 | 0,7 (23,6) | 4,01 |
| **Kitten nano Anna**, Lexikon (Python) | 17 + 2 + 12 MB | 86 / 363 | – | 541 ms¹ | 372 ms¹ | 0,101¹ | 2,8 | 3,4 | 3,98 |
| **Kitten nano Anna**, Lexikon (Rust) | 17 + 2 + 12 MB | 202² / 308 | 542 ms | 463 ms | 303 ms | 0,083 | 2,4–3,5³ | 3,4 (43,9⁴) | 3,99 |
| Kitten nano Anna, espeak-ng (Rust) | 17 + 2 MB | 55 / 157 | 630 ms | ¹ | ¹ | ¹ | 2,1 | – | 4,00 |
| Kitten nano Mia / Lukas / Paul, Lexikon (Rust) | 17 + 2 + 12 MB | 196–202 / ~310 | | | | ¹ | 3,5 / 4,9 / 3,1 | – | 4,19 / 3,99 / 3,63 |
| Supertonic 3 M1, 8 Schritte | 398 MB | 417 / 452 | 586 ms | 1634 ms | 1065 ms | 0,264 | 1,0 | 0,7 (27,0) | 4,00 |
| Supertonic 3 F1, 8 Schritte | 398 MB | 417 / 451 | 577 ms | 1668 ms | 1083 ms | 0,294 | 2,1 | 0,0 (22,3) | 4,08 |
| Supertonic 3 M1, 4 Schritte | 398 MB | 417 / 453 | 651 ms | 920 ms | 572 ms | 0,145 | 2,1 | – | 3,24 |
| Kitten mini Jonas | 83 MB | 154 / 698 | 816 ms | 1876 ms | 1104 ms | 0,336 | 1,7 | 8,1 (29,7) | 3,75 |
| Kitten mini Lena | 83 MB | 151 / 699 | 1016 ms | 2112 ms | 1152 ms | 0,332 | 2,4 | 2,7 (33,8) | 3,72 |
| Kokoro Deutsch, Kerstin | 337 MB | 394 / 679 | 1355 ms | 1740 ms | 1196 ms | 0,475 | 3,5 | 6,8 (29,7) | 3,67 |
| Piper kerstin-medium | 63 MB | 98 / 289 | 526 ms | 249 ms | 102 ms | 0,050 | 8,0 | 10,1 (26,4) | 3,53 |
| Piper thorsten-medium | 63 MB | 98 / 271 | 517 ms | 272 ms | 92 ms | 0,050 | 5,2 | 10,1 (39,2) | 3,35 |
| Piper thorsten-medium, Lexikon | 63 + 12 MB | 245² / 430 | 817 ms | 268 ms | 88 ms | 0,051 | 6,3 | 14,2 | 3,35 |
| Piper thorsten_emotional (neutral) | 77 MB | 111 / 317 | 470 ms | 236 ms | 86 ms | 0,049 | 6,6 | 10,8 (30,4) | 3,31 |
| Piper eva_k-x_low | 21 MB | 55 / 201 | 447 ms | 189 ms | 73 ms | 0,032 | 6,3 | 14,9 (29,7) | 3,25 |
| Piper thorsten-high (Lizenz ❌) | 114 MB | 151 / 333 | 640 ms | 1737 ms | 555 ms | 0,296 | 3,1 | 7,4 (27,7) | 3,18 |
| Piper mls-medium | 77 MB | 111 / 421 | 486 ms | 426 ms | 260 ms | 0,050 | 10,1 | 25,0 (38,5) | 2,82 |
| Piper ramona-low | 63 MB | 98 / 250 | 482 ms | 204 ms | 81 ms | 0,037 | 18,2 | 13,5 (32,4) | 2,55 |
| Chatterbox, Referenz `default_voice` | 1,55 GB | 1697 / 2778 | 9,6 s | 16,3 s | 11,0 s | 4,08 | 7,7 | – | 4,14 |
| Chatterbox, Referenz MLS-Sprecher 140 (deutsch) | 1,55 GB | 1694 / 2768 | 16,6 s | – | – | 5,24 | 9,1 | – | – |

¹ unter Last durch andere Prozesse gemessen (RTF 0,10–0,15, erstes Audio 0,5–0,8 s); ohne Last gleich schnell wie
die Zeile darüber, das Modell ist dasselbe. ² davon ~150 MB die Lexikon-Tabelle als `HashMap` mit Strings; als
FST oder sortierte Tabelle wären es ~10–20 MB, also ~70 MB geladen. ³ Kitten würfelt (Dauer/Stil): Dieselbe
Stimme lag in drei Läufen bei 2,4, 2,8 und 3,5 %. ⁴ Das Lexikon kennt keine Ziffern; Rohtext gibt es mit ihm
nicht.

### Englisch

| Engine, Stimme | Download | RAM MB | Laden | erstes Audio | bis Komma | RTF | WER % | WER Zahlen norm (roh) % | UTMOS |
|---|---|---|---|---|---|---|---|---|---|
| **Windows Zira** (US) | 0 | 5 / 22 | 61 ms | 13 ms | 7 ms | 0,003 | 0,0 | 0,0 (26,6) | 3,99 |
| Windows Mark (US) | 0 | 5 / 20 | 60 ms | 12 ms | 6 ms | 0,003 | 0,0 | 4,7 (26,6) | 3,82 |
| Windows David (US) | 0 | 5 / 23 | 58 ms | 11 ms | 6 ms | 0,002 | 0,4 | 4,7 (26,6) | 3,80 |
| Windows Susan / Hazel / George (GB) | 0 | 5 / 17–21 | ~60 ms | 11–16 ms | 6–8 ms | 0,003 | 0,4–1,2 | 4,7 | 3,14–3,59 |
| **Kitten nano Eleanor** (Python, misaki) | 17 + 5 MB | 226 / 503 | – | 373 ms | 315 ms | 0,087 | 0,0 | 4,7 (14,1) | 4,44 |
| Kitten mini Eleanor | 83 MB | 294 / 570 | – | 1799 ms | 1194 ms | 0,358 | 0,0 | 3,1 (14,1) | 4,47 |
| Kokoro af_heart fp32 | 326 MB | 469 / 734 | – | 1836 ms | 942 ms | 0,491 | 0,0 | 10,9 (20,3) | 4,50 |
| Kokoro af_heart int8 | 92 MB | 276 / 521 | – | 1406 ms | 703 ms | 0,440 | 0,0 | 10,9 (21,9) | 4,49 |
| Kokoro bf_emma (GB) | 326 MB | 489 / 728 | – | 1645 ms | 996 ms | 0,479 | 0,4 | 6,2 (17,2) | 4,38 |
| Supertonic 3 F1 | 398 MB | 417 / 439 | 722 ms | 1472 ms | 1001 ms | 0,298 | 0,0 | 0,0 (12,5) | 4,47 |
| Piper kristin-medium | 63 MB | 104 / 236 | 562 ms | 211 ms | 88 ms | 0,045 | 2,0 | 7,8 (39,1) | 4,40 |
| Piper ljspeech-high | 114 MB | 157 / 303 | 826 ms | 1425 ms | 549 ms | 0,284 | 0,0 | 6,2 (46,9) | 4,30 |
| Piper cori-high (GB) | 114 MB | 158 / 288 | 650 ms | 1244 ms | 497 ms | 0,281 | 3,5 | 17,2 (46,9) | 4,21 |
| Piper joe-medium | 63 MB | 98 / 229 | 441 ms | 223 ms | 93 ms | 0,044 | 1,6 | 0,0 (28,1) | 4,10 |
| Piper northern_english_male-medium | 63 MB | 98 / 224 | 310 ms | 168 ms | 81 ms | 0,045 | 1,6 | 7,8 (40,6) | 4,05 |
| Piper lessac-medium (nur Vergleich, NC) | 63 MB | 98 / 221 | 395 ms | 184 ms | 78 ms | 0,043 | 0,0 | 4,7 (35,9) | 4,33 |
| Chatterbox, Referenz `default_voice` | 1,55 GB | 1697 / 2729 | 8,3 s | 15,0 s | 10,1 s | 5,02 | 4,3 | – | 4,41 |

Lesart:

- **Windows** ist mit Abstand am billigsten und am verständlichsten, aber laut UTMOS (und erfahrungsgemäß) die
  unnatürlichste Stimme; der Abstand ist auf Deutsch größer als auf Englisch.
- **Kitten nano** liegt beim Klang (UTMOS) gleichauf mit Supertonic, Kokoro und Kitten mini, ist aber 3–5× schneller
  und 5–20× kleiner. Auf Deutsch ist es die einzige natürliche Stimme, die unter ~0,5 s beginnt.
- **Piper** ist am schnellsten (RTF 0,05), deutsch aber schwächer als alle anderen neuronalen Engines, und
  „high“-Stimmen kosten das Sechsfache ohne klaren Gewinn. Englisch sind kristin und joe gut.
- Die Rohtext-Spalte zeigt, was eine Engine ohne unsere Normalisierung aus Zahlen, Einheiten, URLs und Emoji
  macht: Nur Windows kommt damit zurecht (8–12 % statt 22–48 %, Rest: URL und Emoji).
- **Threads:** Piper thorsten-medium mit 1 / 2 / 4 Threads: RTF 0,092 / 0,066 / 0,050, erster Satz 643 / 296 /
  272 ms. 2 Threads reichen für Piper; Kitten nano sollte 4 bekommen.

### Streaming in der Pille

`tts-bench stream`, Antwort mit 200 Zeichen/s (≈ 50 Tokens/s), Sätze sofort an die Engine; Zeit ab dem ersten
Token. In keinem Lauf entstand eine Lücke: Alle Engines unter RTF ~0,3 synthetisieren schneller, als gesprochen
wird.

| Text | Engine | erster Satz fertig | erster Ton | Antwort fertig | Sprache endet |
|---|---|---|---|---|---|
| `de_02_markdown` (Liste, Tabelle, Code) | Windows Katja | 0,22 s | 0,23 s | 3,0 s | 45,8 s |
| | Piper thorsten-medium | 0,22 s | 0,33 s | 3,0 s | 40,8 s |
| | Kitten nano Anna (Rust, Lexikon)⁵ | 0,22 s | 0,61 s | 3,0 s | 48,5 s |
| `de_03_zahlen` (erster Satz 7 s lang, ohne Komma) | Piper thorsten-medium | 0,32 s | 0,74 s | 1,0 s | 17,9 s |
| | Kitten nano Anna (Rust, Lexikon)⁵ | 0,32 s | 0,88 s | 1,0 s | 21,8 s |
| `de_05_gemischt` | Windows Katja | 0,30 s | 0,32 s | 0,9 s | 10,1 s |
| | Piper thorsten-medium | 0,30 s | 0,51 s | 0,9 s | 10,1 s |
| | Kitten nano Anna (Rust, Lexikon)⁵ | 0,30 s | 0,62 s | 0,9 s | 11,4 s |
| `en_02_markdown` | Windows Zira | 0,22 s | 0,24 s | 2,8 s | 42,2 s |
| | Piper joe-medium | 0,22 s | 0,35 s | 2,8 s | 43,8 s |

⁵ Rechner durch andere Prozesse zu 20–35 % ausgelastet; ohne Last ~0,1 s früher (erster Satz ~3 s Audio
braucht ~0,25–0,3 s).

Der erste Ton kommt also bei Windows praktisch mit dem ersten fertigen Satz, bei Piper und Kitten nano 0,1–0,5 s
danach. Ein langer erster Satz ohne Komma (`de_03`) ist der schlechteste Fall; ein Schnitt am ersten Komma nach
60–80 Zeichen (`--first-split`) hilft nur, wenn es eines gibt. Supertonic, Kokoro und Kitten mini lägen bei
1–2 s für einen solchen Satz. Beim Streaming fiel noch ein Fehler auf: „z. B.“ wurde getrennt, wenn der Strom
zwischen „z. B“ und dem letzten Punkt stockte; der Segmenter wartet jetzt, solange eine Abkürzung noch entstehen
kann (Test `abbreviation_split_across_chunks`).

### Deutsche Texte: was schiefgeht

- **Windows** spricht auch Rohtext fast richtig: Daten, Uhrzeiten, Einheiten, °C, Dezimalzahlen, „Dr.“. Fehler nur
  bei URLs (buchstabiert), Emoji (als Namen: „Partyknaller“), „u. a.“ („UA“), „ca.“. Die reinen Sätze sind
  praktisch fehlerfrei; die restliche WER sind Schreibweisen der Erkennung („Hafen City“).
- **Alle neuronalen Engines** brauchen unsere Normalisierung: roh wird „3. Oktober“ zu „drei Oktober“, „z. B.“
  buchstabiert, „km/h“ zu „k m h“, „°C“ zu „Grad C“ oder „OC“, „24.12.“ zu „vierundzwanzig zwölf“, „ca.“ zu „k“,
  „Dr.“ zu „Der“, die URL buchstabiert, Emoji als Namen („Konfettibombe“). Supertonic liest Ziffern teils gar
  nicht („2,299 Euro auf 2,499“). Mit Normalisierung bleiben 0–3,4 % (Kitten nano, Supertonic), 3–8 % (Kitten
  mini, Kokoro) bzw. 10–14 % (Piper).
- **Piper** (espeak-ng-Lautschrift, VITS) verschluckt r in Konsonantenfolgen: Treffen → „Effen“, Prise → „Pise“,
  eintrage → „eintage“, Zieh → „Sieh“, vergraben → „vergaben“. Die Lautschrift ist korrekt (ɾ steht drin); es
  liegt an den Stimmen. Englische Wörter im deutschen Satz werden zu Unsinn („Update & Security“ → „wenn eine
  Updated D und eine Situate D“).
- **Kitten nano** und **Supertonic** machen kaum Aussprachefehler; Reste sind seltene Wörter
  (Quietscheentchen, Elbphilharmonie mit Lexikon) und einzelne Vokale (Prise → „Preise“ bei Supertonic). Kitten mini
  setzt manchmal ein Wort davor („Bitte. Morgen …“, „Sir, leider …“), Kokoro Deutsch dehnt Komposita
  („Kalender Jahr“, „Systemsteuerung“ → „STEMSTROM“).
- **Englischer Absatz mit deutscher Stimme** (`en_04_english`): Windows Hedda/Katja/Stefan 11–19 % WER, Supertonic
  0 % (spricht die Sprache, die man angibt, Akzent ungeprüft), Kitten nano Anna 17 % (mit espeak-ng; mit dem
  deutschen Lexikon 44 %, es kennt die englischen Wörter nicht), Kitten mini 41–48 %, Kokoro
  Deutsch 44 %, Piper 72–89 %. Für gemischte Antworten ist Windows also robust; bei Piper müsste man englische
  Absätze erkennen und mit einer englischen Stimme sprechen.

### Lautschrift ohne GPL: eigenes Lexikon

Piper, Kitten (Deutsch) und Kokoro Deutsch sind mit espeak-ng-Lautschrift trainiert. espeak-ng ist GPL-3.0 (siehe
„Lizenzen“). Der Spike ersetzt es durch ein Aussprachelexikon (voicegarden `de`, aus gruut/Wiktionary,
278.000 Wörter, CC BY-SA 4.0) mit Zerlegung von Komposita, Fugen-s, Betonung auf dem ersten Vokal (nach
unbetonten Vorsilben auf dem zweiten) und einer groben Buchstabenregel für unbekannte Wörter (`src/lexicon.rs`).

- Das Lexikon ist schlechter als gedacht: Bei 33.000 von 42.000 Wörtern mit „ei“ steht `a eː` statt `aɪ̯`, „au“
  als `a oː`, „eu“ als `ɔ ɔʏ̯`, 53.000 Einträge mit doppelten Konsonanten (`l l`), kein einziges Wort mit ß
  (dreißig, groß, heißt fehlen), Beugungen fehlen (dauert, neue). Die ersten vier Fehler repariert der Lader;
  dazu die espeak-Konventionen r am Wortanfang → `r`, vokalisches r nach langem Vokal → `ɾ`.
- **Ergebnis** (WER der reinen Sätze): Piper thorsten 10,1 % (Lexikon roh) → 6,3 % (repariert), mit espeak-ng
  5,2 %. **Kitten nano Anna 2,4–3,5 %** (drei Läufe) mit Lexikon gegen 2,1 % mit espeak-ng; normalisierte
  Zahlensätze 3,4 % gegen 0,7 %. UTMOS gleich (3,98–3,99 gegen 4,00–4,01). Mia, Lukas, Paul mit Lexikon: 3,5 /
  4,9 / 3,1 %.
- Für das Produkt reicht das als Startpunkt, wenn das Lexikon ergänzt wird: ß-Wörter und Beugungen (z. B. aus
  den Wiktionary-Daten neu erzeugt), unbekannte Wörter über ein kleines G2P-Modell statt Buchstabenregel, als FST
  oder sortierte Tabelle statt `HashMap` (~150 MB → ~10–20 MB RAM). Die Lizenz bleibt CC BY-SA 4.0 für die
  Datendatei (Namensnennung, Änderungen unter derselben Lizenz), der Code bleibt MIT/Apache.

### Chatterbox

- Chatterbox Multilingual (0,5B, Sprachmodell in q4, dazu Sprach-Encoder und Decoder; ONNX-Export der
  onnx-community, 1,55 GB) braucht eine Referenzaufnahme der Stimme (Klonen). Auf der CPU mit 4 Threads: Laden
  8–10 s, +1,7 GB privat, Spitze 2,7–2,8 GB. **RTF 4–5**: Eine Sekunde Sprache kostet 4–5 Sekunden Rechnen, der
  erste Satz ~16 s. Für die Pille unbrauchbar, auch mit mehr Threads (das Sprachmodell erzeugt Token für Token).
- Klang laut UTMOS gut (Englisch 4,41, Deutsch 4,14), aber unzuverlässig: Deutsch 7,7 % WER, Englisch 4,3 %. Der
  kurze erste Satz („Gern, ich fasse den Artikel kurz für dich zusammen.“) kam als Stille, vor Sätze setzt es
  erfundene Wörter („HeißesO, im Vergleich …“, „Paten, hier ist …“, „How's a zzz battery? Wait.“), Sätze brechen ab
  („Compared with the previous model.“) oder fehlen in längeren Antworten ganz.
- Mit deutscher Referenzstimme (MLS-Sprecher 140) sprechen 22 von 24 Sätzen fast fehlerfrei (zusammen 4
  Fehler), aber zwei liefen bis zur Höchstlänge: 32 s Audio ohne erkennbares Wort statt ~5 s Satz (WER 9,1 %).
  Das Sprachmodell findet das Ende nicht; ohne Prüfung der Länge hört man dann 30 s Geräusch.
- Das Wasserzeichen (Perth) fügt nur das Python-Paket nach der Synthese hinzu; im ONNX-Export ist keines. Das
  Projekt wird seit August 2026 nicht mehr gepflegt.

### Natürliche Windows-Stimmen

- Windows 11 hat „natürliche“ Stimmen für die Sprachausgabe (Narrator): Deutsch Katja und Conrad, Englisch Aria,
  Jenny, Guy, Sonia, Ryan und mehr, dazu „Andrew (HD)“ und „Ava (HD)“. Sie werden pro Stimme als Store-Paket
  installiert (Einstellungen › Barrierefreiheit › Sprachausgabe › „Natürliche Stimmen hinzufügen“).
- Auf diesem Rechner sind die Pakete en-US Andrew HD und es-ES Elvira installiert, aber **keine** deutsche.
  `SpeechSynthesizer.AllVoices` (WinRT) und SAPI zeigen sie nicht: Sie hängen als App-Erweiterung
  `com.microsoft.voice.model.1` nur am Narrator.
- Es gibt **keine öffentliche Schnittstelle**. Microsofts Windows-AI-APIs (Stand Dezember 2026) enthalten keine
  Sprachausgabe. Der einzige Weg ist ein inoffizieller Adapter (NaturalVoiceSAPIAdapter, MIT), der die
  verschlüsselten Stimmpakete mit Schlüsseln aus Systemdateien öffnet. Das verstößt gegen die Windows-Lizenz
  (§2(c), „technische Beschränkungen umgehen“) und funktioniert seit einem Schlüsselwechsel nur mit alten
  Paketen. Azure Embedded Speech (offline, offiziell) ist „Limited Access“ für von Microsoft betreute Kunden.
- Fazit: Für eine App, die man weitergibt, bleiben nur die OneCore-Stimmen.

## Empfehlung

**Standard (eingebaut, ohne Download): Windows-Stimmen über WinRT.**

- Deutsch: die Standardstimme des Systems, auf deutschem Windows **Katja**; Hedda und Stefan zur Wahl. Hedda hat
  in der Messung leicht bessere Werte (WER 1,0 statt 1,7 %, UTMOS 3,14 statt 2,85); der Unterschied ist klein,
  die Wahl ist eine Frage des Geschmacks.
- Englisch: **Zira** (en-US; WER 0 %, UTMOS 3,99), sonst Mark oder David; Hazel, Susan, George für en-GB.
- Kosten: 0 MB Download, ~5 MB privat geladen, Spitze ~20 MB, 10–20 ms je Satz. Braucht das Sprachpaket
  „Sprachausgabe“ der Sprache (bei der Anzeigesprache meist dabei; Englisch auf deutschem Windows nicht
  unbedingt). Fehlt es, zeigt `tts.voices` die Sprache ohne Windows-Stimme, und die App verweist auf
  Einstellungen › Zeit und Sprache › Sprache.
- SSML geht (`<voice>`, `<prosody>`, `<break>`), Wortgrenzen fürs Mitlesen auch.

**Optionales Paket „Natürliche Stimmen“: Kitten TTS 2 nano.**

- Deutsch **Mia** oder **Anna** (Mia hat den besten UTMOS aller deutschen Stimmen, 4,19; Anna ist am
  verständlichsten, WER 2,1–3,5 %), dazu Lukas und Paul; Englisch **Eleanor** (dazu 9 weitere Stimmen). Laut
  UTMOS so natürlich wie Kokoro und Supertonic, bei einem Drittel bis Fünftel der Rechenzeit und einem
  Zwanzigstel der Größe.
- Tempo: RTF ~0,09 mit 4 Threads, erster Ton 0,3–0,5 s nach dem ersten fertigen Satz, keine Lücken beim
  Streaming.
- Paket: 17 MB Modell je Sprache (int8; int4 mit 8,8 MB ist ungeprüft), 2–5 MB Stimmen, Deutsch dazu das
  Lexikon (~12 MB, komprimiert weniger), Englisch das Lexikon aus Kitten (`cmu_misaki_us.json`, 3,4 MB) und
  ein kleines G2P-Modell für unbekannte Wörter. Zusammen ~35–45 MB für Deutsch und Englisch.
- RAM in Rust: ~55 MB privat geladen, Spitze ~160 MB (mit espeak-ng gemessen); mit dem Lexikon als `HashMap`
  200 / 310 MB, kompakt gespeichert geschätzt ~70 / ~170 MB. Entladen nach der Leerlaufzeit wie bei `stt`.
- Für das Produkt noch nötig: (1) Kitten in Rust (im Spike: `src/kitten.rs`, ~90 Zeilen, Ergebnis gleich wie
  `kittenml`); (2) deutsche Lautschrift ohne espeak-ng: Lexikon ergänzen und kompakt speichern (siehe oben),
  dazu ein G2P für unbekannte Wörter; (3) englische Lautschrift wie Kitten (misaki-Lexikon + BART-G2P, Apache-2.0;
  BART nach ONNX exportieren, oder unbekannte Wörter per Buchstabenregel), (4) int4-Variante prüfen.
- Risiken: Kitten TTS 2 ist neu (Checkpoints laut `config.json` vom November 2026), die Trainingsdaten sind nicht
  offengelegt, und die Ausgabe schwankt leicht von Lauf zu Lauf.

**Nicht empfohlen:**

- **Piper** nur als Ersatz, falls Kitten nicht trägt: deutsch gibt es nur zwei brauchbare, kommerziell saubere
  Stimmen (thorsten-medium, kerstin-medium), beide mit hörbaren Aussprachefehlern; dieselbe espeak-ng-Frage.
- **Supertonic 3** ist die zweitbeste deutsche Stimme und braucht keine Lautschrift, aber 400 MB, erster Ton
  ~1,5 s (mit 4 Schritten ~0,9 s, dann klingt es schlechter), OpenRAIL-M mit weiterzugebenden
  Nutzungsbeschränkungen und ein archiviertes Projekt.
- **Kokoro** (englisch sehr gut, UTMOS 4,50) ist 5× langsamer als Kitten nano ohne messbaren Vorteil; die
  deutsche Feinabstimmung ist schwächer und braucht espeak-ng.
- **Chatterbox**: siehe oben; nur mit GPU/NPU und auch dann wegen 1,5 GB und Halluzinationen fraglich.
- **Natürliche Windows-Stimmen**: nicht erlaubt.

**Lizenzurteil für `MIT OR Apache-2.0`:** Windows-Stimmen ✅ (Systemfunktion). Kitten nano ✅ (Apache-2.0,
Lizenztext und NOTICE mitliefern). Deutsches Lexikon ✅ als getrennte Datendatei unter CC BY-SA 4.0 mit
Namensnennung. espeak-ng ❌ im Prozess; nur als getrenntes Programm mit Quelltext (nicht empfohlen). Details unter
„Lizenzen“.

## So sollte das Modul arbeiten

### Text vorbereiten (für alle Engines)

Die Antwort ist Markdown aus einem LLM. Vorgelesen wird, was ein Mensch vorlesen würde (`src/markdown.rs`,
`src/segment.rs`, `src/normalize.rs`):

- **Absätze und Überschriften** Satz für Satz; fehlt das Satzzeichen am Ende, wird ein Punkt ergänzt, damit die
  Stimme absenkt. Fett, kursiv und Links behalten nur ihren Text.
- **Listen:** jeder Punkt ein eigener Satz; „**Akku:** zehn Stunden“ wird zu „Akku: zehn Stunden.“ (der
  Doppelpunkt gibt eine kleine Pause).
- **Tabellen** zeilenweise, mit der Kopfzeile als Beschriftung: „Surface Laptop 7: Gewicht 1,3 kg, Preis
  1.399 €“. Die Kopfzeile selbst wird nicht vorgelesen. Lange Tabellen (> 5 Zeilen) sollte die Pille kürzen
  („… und 12 weitere Zeilen, siehe Text“).
- **Codeblöcke** werden nicht vorgelesen; stattdessen „Das Codebeispiel steht im Text.“ / „The code example is in
  the text.“. Inline-Code (`Get-CimInstance`) wird als Wort gelesen.
- **Emoji** fallen weg. Windows liest sie sonst als Namen vor („Partyknaller“, „strahlendes Gesicht“), Piper
  ebenso („Konfetti Bombe“).
- **URLs** werden auf den Rechnernamen gekürzt: „support punkt example punkt com“ statt „h t t p s Doppelpunkt
  …“.
- **Normalisierung** (für Piper, Kokoro, Kitten Pflicht, für Windows nur bei URLs, Emoji und Abkürzungen nötig):
  Datum (24.12.2026 → „vierundzwanzigsten Dezember zweitausendsechsundzwanzig“, Endung nach dem Artikel davor),
  Ordinalzahlen (3. Oktober), Uhrzeiten (14:30 Uhr → „vierzehn Uhr dreißig“), Einheiten (°C, km/h, %, €, kWh,
  GB, km, m, kg, Min.), Dezimalzahlen mit Komma, Tausenderpunkte, Jahreszahlen, Versionen (2.0 → „zwei Punkt
  null“), Abkürzungen (z. B., d. h., u. a., usw., ca., Dr., bzw.), Symbole (&, +, =, ~, /). Englisch entsprechend
  (2:30 pm, approx., e.g., etc.). Einige Regeln sind Heuristiken (Kasusendung der Ordinalzahl nach dem Artikel,
  „1“ vor großgeschriebenem Nomen → „ein“); `src/normalize.rs` hat Tests dafür.
- **Satzgrenzen** im Token-Strom: Ein Satz gilt als fertig, sobald nach `.`, `!`, `?` ein Leerzeichen und ein
  Großbuchstabe, eine Ziffer oder ein Anführungszeichen folgt. Nicht bei Abkürzungen (z. B., Dr.), Ordinalzahlen
  („am 3. Oktober“) und Dezimalzahlen. Listenpunkte, Überschriften und Tabellenzeilen enden mit dem
  Zeilenumbruch. Emoji nach dem Satzende verzögern die Grenze nicht. Ist der erste Satz lang, kann er am ersten
  Komma nach ~60–80 Zeichen geteilt werden, damit langsame Stimmen früher anfangen.
- **Fremdsprachige Wörter** im deutschen Text (Settings, Update, Copy Link) liest jede deutsche Stimme deutsch.
  Windows trifft sie meist, Piper verunstaltet sie (siehe unten). Abhilfe wäre, englische Wörter zu erkennen
  und mit der englischen Stimme zu sprechen (bei Windows per SSML `<voice>`), was hörbar die Stimme wechselt;
  für Version 1 nicht nötig.

### Abspielen, Stoppen, andere Audioquellen

- **Ausgabe:** WASAPI im geteilten Modus, ereignisgesteuert, mit `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`, damit
  22,05/24 kHz mono ohne eigenen Resampler auf das Geräteformat kommen. Stream-Kategorie
  `AudioCategory_Speech` (`IAudioClient2::SetClientProperties`). Zwischen Sätzen ~250 ms Pause, zwischen
  Absätzen etwas mehr.
- **Pipeline:** Segmenter → Synthese-Thread (immer höchstens 1–2 Sätze im Voraus) → Wiedergabe-Puffer. Die
  Synthese beginnt, sobald der erste Satz fertig ist, nicht erst am Ende der Antwort.
- **Stopp:** Esc, Schließen der Pille, neue Frage oder Copilot-Taste: Warteschlange verwerfen, 10–20 ms
  ausblenden (kein Knacken), `IAudioClient::Stop` + `Reset`. Die Synthese des laufenden Satzes wird verworfen,
  nicht abgewartet (bei Windows ohnehin nur 10–20 ms, bei Piper bis ~0,3 s).
- **Unterbrechen durch Sprechen** („barge-in“) braucht Echounterdrückung, sonst hört das Mikrofon die eigene
  Stimme. Windows liefert sie im Kommunikationsmodus der Aufnahme (Signalverarbeitung
  `AUDIO_SIGNALPROCESSINGMODE_COMMUNICATIONS`, auf Copilot+-Geräten „Voice Clarity“). Für Version 1 reicht:
  Unterbrechen per Taste; Sprechen unterbricht nur, wenn ein Headset erkannt wird oder die Echounterdrückung
  aktiv ist. Nicht gemessen (kein Mikrofon im Spike).
- **Andere Audioquellen:** Windows dämpft andere Programme nur bei Kommunikations-Streams (Einstellung des
  Nutzers); die Sprachausgabe sollte sich nicht als Kommunikation ausgeben. Besser optional „Medien beim
  Vorlesen pausieren“ über `Windows.Media.Control` (`GlobalSystemMediaTransportControlsSessionManager`:
  laufende Wiedergabe pausieren, danach fortsetzen). Lautstärke fremder Programme absenken
  (`IAudioSessionManager2`) ist möglich, aber übergriffig und bei einem Absturz bleibt sie leise; nicht
  empfohlen.
- **Mitlesen:** Windows liefert auf Wunsch Wortgrenzen (`IncludeWordBoundaryMetadata`); die Pille kann damit das
  gerade gesprochene Wort hervorheben. Piper und Co. liefern Dauern je Laut, das geht dort nur satzweise.

### Vorschlag: Laufzeit-Modul `tts`

- **Ein Modul in der Laufzeit,** wie `stt`: Andere Programme (Skripte, Obsidian-Plugin) bekommen dieselbe
  Sprachausgabe. Die Pille nutzt es ebenfalls. Die Windows-Stimmen gehen dabei ohne Modell-Download: Das Modul
  ist dann nur ein dünner Wrapper um `Windows.Media.SpeechSynthesis`.
- **Engines als Pakete:** `winrt` (eingebaut, 0 MB) und optional `kitten` (Kitten TTS 2 nano, ~20 MB je Sprache
  plus Lexikon). Stimmen sind Modellpakete in `emberwick-models`; ein Paket wird erst geladen, wenn eine seiner
  Stimmen spricht, und nach der Leerlaufzeit (Standard 60 s) wieder entladen.
- **Wiedergabe in der Laufzeit oder beim Client:** Standard ist, dass die Laufzeit selbst abspielt (einfach für
  Skripte, ein `tts.stop` genügt). Wer selbst abspielen oder speichern will, bekommt die Audiodaten als
  Notifications oder als Datei.

| Methode | Parameter | Ergebnis |
|---|---|---|
| `tts.voices` | optional `lang` | Liste: `id` (`winrt:de-DE:Katja`, `kitten:de:mia`), `engine`, `lang`, `name`, `gender`, `installed`, `download_mb`, `ram_mb`, `realtime_factor`, `license` |
| `tts.speak` | `text`; `format` (`markdown` Standard, `text`, `ssml` nur für `winrt`); `lang` (`auto`, `de`, `en`); optional `voice`, `rate` (0,5–2), `volume`; `output` (`play` Standard, `stream`, oder `{"path": "…\\antwort.wav"}`); `open` (true: weiterer Text folgt mit `tts.append`) | `utterance` (z. B. `u3`), `voice`; antwortet sofort, die Ausgabe läuft weiter |
| `tts.append` | `utterance`, `text` (das nächste Stück des LLM-Stroms), optional `final` | `{}`; der Segmenter der Laufzeit schneidet Sätze, sobald sie fertig sind |
| `tts.stop` | optional `utterance` (sonst alle dieser Verbindung) | `{"stopped": n}`; Warteschlange verworfen, Ausgabe blendet in 20 ms aus |
| `tts.pause` / `tts.resume` | optional `utterance` | `{}` |

Notifications, nur an die Verbindung, die gesprochen hat:

```json
{"jsonrpc":"2.0","method":"tts.segment","params":{"utterance":"u3","index":0,
 "text":"Morgen wird es in München überwiegend sonnig.","start_ms":1766500000123,"duration_ms":2840}}
{"jsonrpc":"2.0","method":"tts.chunk","params":{"utterance":"u3","index":0,"sample_rate":24000,
 "pcm16_base64":"…"}}
{"jsonrpc":"2.0","method":"tts.done","params":{"utterance":"u3","reason":"end"}}
```

- `tts.segment` kommt bei `output: play` zum Beginn jedes Satzes (für Mitlesen und Hervorheben; mit `words`
  bei Windows-Stimmen), `tts.chunk` nur bei `output: stream`. `reason` ist `end`, `stopped`, `replaced` oder
  `error`.
- Schließt der Client die Pipe, stoppt seine Ausgabe sofort.
- `lang: auto` nimmt die Sprache aus `general.language` bzw. erkennt sie grob am Text (Umlaute, häufige Wörter);
  die Stimme kommt aus den Einstellungen je Sprache (`[tts] voice_de`, `voice_en`).

## Lizenzen

Für ein Projekt unter `MIT OR Apache-2.0`. Meine Lesart, keine Rechtsberatung.

| Baustein | Lizenz | Urteil |
|---|---|---|
| Windows-Stimmen (OneCore) über WinRT | Teil von Windows, öffentliche API, nichts wird weitergegeben | ✅ |
| Natürliche Windows-Stimmen (Narrator, HD) | keine öffentliche API; Adapter wie NaturalVoiceSAPIAdapter (MIT) entschlüsseln die Stimmpakete mit Schlüsseln aus Systemdateien | ❌ verstößt gegen die Windows-Lizenz §2(c) („work around any technical restrictions“); seit einem Schlüsselwechsel ohnehin kaputt |
| Azure Embedded Speech (offline, offiziell) | Limited Access, nur für von Microsoft betreute Kunden | ❌ nicht erreichbar |
| Piper-Engine | rhasspy/piper MIT (archiviert 6.10.2025), Nachfolger piper1-gpl GPL-3.0 | wir brauchen keines von beiden: Die Stimmen sind normale VITS-ONNX-Dateien, die eigene Rust-Ausführung (`src/piper.rs`, ~120 Zeilen) reicht |
| espeak-ng (Lautschrift für Piper und Kitten Deutsch, Kokoro Deutsch) | GPL-3.0-or-later, Daten ebenso | ❌ im Prozess (DLL oder Rust-Port `espeak-ng`, auch GPL): macht das Programm GPL. ⚠️ als eigenes `espeak-ng.exe`, das nur Text gegen Lautschrift tauscht: nach der FSF-FAQ („mere aggregation“, Pipes und Kommandozeile) vermutlich zulässig, aber Quelltext und Lizenz müssen mitgeliefert werden |
| Eigenes Lexikon statt espeak-ng | gruut/voicegarden `de` (CC BY-SA 4.0, Wiktionary, + MIT) | ✅ als getrennt geladene Datendatei mit Namensnennung; das Lexikon selbst und unsere Korrekturen daran bleiben CC BY-SA. Qualität siehe oben (Kitten 2,4–3,5 % statt 2,1 % WER) |
| Piper-Stimmen Deutsch | thorsten-medium (CC0, Basis rdh CC0), thorsten_emotional (CC0), kerstin-medium (CC0 auf hifi_tts_92 CC BY 4.0 → Namensnennung), mls-medium (CC BY 4.0) | ✅; eva_k/ramona (M-AILABS, Hinweis behalten) vermutlich ✅, von Piper nicht geprüft. ❌ thorsten-high, thorsten-low, kerstin-low, karlsson (Basis Lessac bzw. Ryan, nicht kommerziell), pavoque (NC). Neu trainierte Stimmen (Ende 2026) nur aus der Liste in `COMMERCIAL_USE.md` nehmen; `MODEL_CARD` jeder Stimme mitliefern |
| Piper-Stimmen Englisch | cori (medium CC BY 4.0, high gemeinfrei), ljspeech, kristin (gemeinfrei), joe (CC0), northern_english_male (CC BY-SA 4.0) | ✅; ❌ lessac, ryan, amy, alan |
| Kokoro-82M | Apache-2.0, misaki Apache-2.0 | ✅ (Englisch ohne espeak-ng; misaki nutzt espeak-ng nur optional für unbekannte Wörter) |
| Kokoro Deutsch (crane-local-ai) | Apache-2.0, Datensatz CC0 | ✅ Gewichte; aber mit espeak-ng-Lautschrift trainiert (Problem wie Piper). Crane hat einen eigenen G2P ohne espeak, der Spike hat ihn nicht geprüft |
| Kitten TTS 2 | Apache-2.0 (Modelle, Stimmen, englisches Lexikon und BART-G2P; `kittenml` ebenso) | ✅; Deutsch mit eigenem Lexikon statt espeak-ng. Trainingsdaten nicht offengelegt |
| Supertonic 3 | Code MIT, Gewichte OpenRAIL-M | ⚠️ kommerziell erlaubt, aber die Nutzungsbeschränkungen müssen an die Nutzer weitergegeben werden (Lizenztext beim Download zeigen); Projekt archiviert |
| Chatterbox | MIT (Code und Gewichte) | ✅; nicht mehr gepflegt. Das Wasserzeichen (Perth) steckt nicht in den ONNX-Graphen; ohne Nachbau gibt es keins |
| Kyutai Pocket TTS | CC BY 4.0, Zugang über Bedingungen | ✅ mit Namensnennung, nur Stimmen mit passender Lizenz (CC0/CC BY; Expresso ist NC) |
| UTMOS22 (nur Messung) | MIT | wird nicht ausgeliefert |

## Hörproben

Alle Proben liegen im Haupt-Checkout unter `spikes\tts-bench\samples\<Lauf>\` (WAV, 16 Bit, nicht im Repo).
Jede Stimme spricht dieselben Antworten, so wie die Pille sie vorlesen würde (Markdown → Sätze → Normalisierung):

- Deutsch: `de_01_kurz.wav` (kurze Antwort), `de_02_markdown.wav` (Liste, Tabelle, Code), `de_03_zahlen.wav`
  (Daten, Einheiten, Abkürzungen), `de_05_gemischt.wav` (englische Begriffe, URL, Emoji), dazu `*_roh.wav` ohne
  unsere Normalisierung und `en_04_english.wav` (englischer Absatz mit der deutschen Stimme).
- Englisch: `en_01_short.wav`, `en_02_markdown.wav`, `en_03_numbers.wav` (+ `_roh`), `en_04_english.wav`.

Zum Vergleichen zuerst `de_02_markdown.wav` bzw. `en_02_markdown.wav` dieser Läufe anhören:

| | Deutsch | Englisch |
|---|---|---|
| Standard | `samples\winrt_katja\`, `samples\winrt_Hedda\`, `samples\winrt_Stefan\` | `samples\winrt_Zira\`, `samples\winrt_Mark\` |
| Empfehlung optional | `samples\kitten-lex_Anna\` (Rust, Lexikon), `samples\kitten-nano_Anna\` (Python, espeak-ng), `samples\kitten-nano-lex_Anna\` (Python, Lexikon), `samples\kitten-lex_Mia\`, `samples\kitten-lex_Lukas\`, `samples\kitten-lex_Paul\` | `samples\kitten-nano_Eleanor\` |
| Vergleich | `samples\supertonic_M1_de\`, `samples\supertonic_F1_de\`, `samples\piper_thorsten-medium\`, `samples\piper_kerstin-medium\`, `samples\kokoro-de_df_kerstin\`, `samples\kitten_Lena\`, `samples\chatterbox_default_de\` | `samples\kokoro_af_heart\`, `samples\supertonic_F1_en\`, `samples\piper_en_US-kristin-medium\`, `samples\piper_en_US-joe-medium\`, `samples\chatterbox_default_en\` |

Weitere Läufe im selben Ordner: alle übrigen Piper-Stimmen, Kitten mini Jonas/Eleanor, Kokoro int8 und bf_emma,
Supertonic mit 4 Schritten, Piper mit Lexikon, Windows David/Hazel/George/Susan.

**Meine Rangfolge** (ohne Hören, nach UTMOS, WER und bekannten Eigenschaften; bitte per Gehör prüfen):

- Deutsch: 1. Kitten nano Mia und Anna, 2. Supertonic M1/F1 und Kitten nano Lukas, 3. Kitten mini Jonas/Lena,
  4. Kokoro Kerstin, 5. Piper kerstin-medium, 6. Piper thorsten-medium, 7. Windows Hedda, Stefan, Katja (am
  klarsten, am wenigsten natürlich), 8. Chatterbox (klingt gut, ist aber unzuverlässig und viel zu langsam).
- Englisch: 1. Kokoro af_heart, Supertonic F1, Kitten mini/nano Eleanor (UTMOS 4,44–4,50, kaum unterscheidbar),
  2. Piper kristin, ljspeech-high, 3. Piper joe, northern_english_male, 4. Windows Zira, Mark, David,
  5. Chatterbox (wie oben).

## Grenzen dieser Messung

- Ich kann die Proben nicht anhören. UTMOS ist auf englischen Hörtests trainiert; für deutsche Stimmen ist es nur
  ein Hinweis. Die Entscheidung über den Klang trifft der Nutzer mit den Hörproben.
- Die WER misst Verständlichkeit für eine Maschine, nicht Natürlichkeit: Windows-Stimmen klingen hörbar
  synthetisch und sind trotzdem am verständlichsten.
- Python-Läufe enthalten den Python- und G2P-Overhead im RAM (spaCy für Kokoro Englisch, `kittenml`); Rust
  wäre schlanker. Die Rechenzeit liegt fast ganz in ONNX Runtime und ist vergleichbar.
- Die Texte sind kurz (24 + 12 Sätze Deutsch, 20 + 6 Englisch); 1–2 Fehler ändern die WER um ~0,5 Punkte.
- Die Segmentierung wurde während der Messläufe noch verbessert: Emoji nach dem Satzende (in den Proben von
  Windows und Piper ist `de_05_gemischt` deshalb ein langes Segment) und Abkürzungen im Strom (betrifft nur
  `stream`).
- Der Rechner war zeitweise durch andere Prozesse ausgelastet; Läufe zur selben Engine schwanken deshalb um
  bis zu ±50 % in der Zeit. Für Kitten nano gelten die Werte ohne Last (RTF ~0,085, erster Satz ~0,45 s).

## Dateien und Reproduktion

Code (im Repo):

- `src/winrt.rs` – Windows-Stimmen über `Windows.Media.SpeechSynthesis` (Text → WAV-Stream).
- `src/piper.rs` – Piper-Stimmen ohne Piper: Lautschrift → IDs → ein ONNX-Graph.
- `src/kitten.rs` – Kitten TTS 2 nano ohne `kittenml`; Stimmen vorher mit `scripts/kitten_voices.py` in
  Rohdateien umwandeln.
- `src/espeak.rs` – espeak-ng 1.52 per `libloading`, **nur für die Messung** (GPL, wird nie ausgeliefert).
- `src/lexicon.rs` – Lautschrift aus dem Lexikon (Reparaturen, Komposita, Betonung).
- `src/markdown.rs`, `src/segment.rs`, `src/normalize.rs` – Markdown → Sätze im Token-Strom → sprechbarer Text
  (de/en, mit Tests: `cargo test --release --lib`).
- `src/parakeet.rs`, `src/wer.rs` – Erkennung mit Parakeet und WER; `src/mos.rs` – UTMOS22.
- `src/bin/tts-bench/main.rs` – Befehle `voices`, `phon`, `norm`, `run`, `asr`, `mos`, `stream`, `texts`,
  `lexphon`.
- `scripts/py_bench.py` – Kokoro, Kitten (`kittenml`), Supertonic (eigene Umsetzung), Chatterbox in Python mit
  denselben Texten und Ausgaben; `scripts/run-rust.sh`, `scripts/run-py.sh` – alle Läufe; `scripts/summary.py` –
  Tabelle aus `out/`.
- `texts/` – Testsätze (`*_wer.txt`, `*_text.tsv` mit Referenz) und Markdown-Antworten für die Hörproben.

Reproduzieren (Daten im Haupt-Checkout, `TTS_BENCH_DATA` zeigt darauf; ONNX Runtime aus `third_party\` des
Haupt-Checkouts oder über `ORT_DYLIB_PATH`):

```bash
export TTS_BENCH_DATA=<Haupt-Checkout>/spikes/tts-bench
cargo build --release -j 4
scripts/run-rust.sh                      # Windows, Piper, Kitten (Rust), je Lauf mit Parakeet bewertet
PY=<venv>/Scripts/python.exe scripts/run-py.sh   # Python-Engines (venv: onnxruntime, misaki, kittenml, …)
./target/release/tts-bench.exe mos --label <Lauf>
./target/release/tts-bench.exe stream --engine kitten-lex:Anna --md texts/samples/de_02_markdown.md --cps 200
python -I scripts/summary.py "$TTS_BENCH_DATA/out"
```

Modelle (nicht im Repo; Quellen): Piper `rhasspy/piper-voices`, Kokoro `onnx-community/Kokoro-82M-v1.0-ONNX`,
Kokoro Deutsch `crane-local-ai`, Kitten `KittenML/kitten-tts-2-nano` und `-mini`, Supertonic `Supertone/supertonic-3`,
Chatterbox `onnx-community/chatterbox-multilingual-ONNX`, Lexikon voicegarden-lexicons `de`, UTMOS
`OpenVoiceOS-Model-Exports/utmos-onnx`, espeak-ng aus dem Wheel `espeakng-loader`.

Auf der Platte geblieben (im Haupt-Checkout unter `spikes\tts-bench\`):

- `models\stt\` – Parakeet TDT 0.6B v3 int8 für die WER (630 MB).
- `models\kitten-nano\` – Kitten TTS 2 nano: Modelle de/en (int8), Stimmen (`.npz` und `voices_raw\`),
  Kittens englisches Lexikon und BART-G2P (51 MB).
- `models\lexicon\` – Lexikon `de` mit `NOTICE` (12 MB).
- `samples\` – alle Hörproben (~250 MB).
- `out\` – Messergebnisse als JSON (`run.json`, `asr.json`, `mos.json`, `stream_*.json`) und Logs (~3 MB); die
  WAVs je Satz sind gelöscht.
- Gelöscht: Piper-Stimmen, espeak-ng, Kokoro, Kitten mini, Supertonic, Chatterbox mit Referenzstimmen, UTMOS,
  `target\` und die Python-Umgebung. Neu laden mit den Quellen oben.
