# Prototyp 3: `stt-bench` – lokale Spracherkennung (Whisper vs. Parakeet, mit Silero VAD)

## Kurzfazit

- **Parakeet TDT 0.6B v3 lohnt sich klar als Standard.** Es erkennt Deutsch fast so gut wie Whisper large-v3-turbo
  (WER 5,1 % gegenüber 3,8 % auf FLEURS), ist aber auf der CPU 15–30× schneller. Der fertige Text steht ~0,2 s nach
  Sprechende bereit, plus 0,64 s Stille-Erkennung, also ~0,8 s insgesamt. Dafür belegt es während des Diktats
  ~0,8 GB RAM.
- **Wenn Whisper, dann `small-q8_0`** (WER 10 %, ~0,45 GB, Final ~1,2 s + 0,64 s). `base` macht zu viele Fehler, und
  `medium`/`turbo` brauchen auf der CPU 5–9 s pro Satz, weil Whisper immer ein 30-s-Fenster rechnet.
- **VAD und ASR:** Silero entscheidet, *wann* gesprochen wird (0,1–0,16 ms Rechenzeit pro 32 ms Audio). Whisper oder
  Parakeet erkennt, *was* gesagt wird, und läuft nur auf den Stücken, die der VAD freigibt.
- Die NEON-, dotprod- und i8mm-Pfade von whisper.cpp sind aktiv. Dafür braucht es allerdings Clang (siehe Stolpersteine).

## Messumgebung

Snapdragon X Elite X1E80100 (12 Kerne), 16 GB, Windows 11 ARM64, Netzbetrieb, Energiemodus „Ausbalanciert“. Alle Builds
sind Release (whisper.cpp 1.8.3 über `whisper-rs` 0.16 mit clang-cl 23, ONNX Runtime 1.32 über `ort` 2.0.0-rc.15). Whisper
dekodiert greedy mit Sprache `de` fest und ohne Temperatur-Fallback; Parakeet ebenfalls greedy (TDT).

**Die Maschine war nicht frei.** Gleichzeitig liefen Builds und Benchmarks anderer Prototypen, vor allem `ocr-paddle`
mit 4–7 Kernen Dauerlast. Der freie RAM lag zeitweise nur bei 1,6–2,4 GB, die Speicherkompression war aktiv. Deshalb:

- WER/CER und RAM stammen aus einem vollen Lauf pro Modell (beides hängt nicht von der Last ab).
- Zeiten stammen aus 3 verschachtelten Durchgängen pro Konfiguration (Teilmenge: 6 FLEURS- + 8 Hedda-Sätze,
  Prozesspriorität „höher als normal“). Angegeben ist der Median, in Klammern das Minimum. Im ersten Durchgang lag die
  Fremdlast bei 5–57 % der Gesamt-CPU, im zweiten und dritten nur bei 2–8 %. Auf einer freien Maschine liegen die
  Zeiten eher beim Minimum.
- Ohne höhere Priorität brechen die whisper.cpp-Zeiten unter Fremdlast um das 3- bis 6-Fache ein: ggml-Threads warten
  aktiv aufeinander, und ein verdrängter Thread bremst alle anderen. Diese Läufe liegen zum Vergleich in
  `out/timing-normalprio/`.

## Ergebnisse

### Qualität und Speicher

Testdaten: **FLEURS de_de**, 25 verschiedene Sätze aus dem Test-Split, zusammen 379 s, echte Sprecher, schwierige
Eigennamen. Dazu 8 Assistenten-Sätze mit der Stimme **Hedda** (TTS), zusammen 39 s, die leichte Menge. WER und CER sind
korpusweit nach Normalisierung berechnet: klein geschrieben, Zahlen als Wörter, ß → ss, ohne Satzzeichen. RAM ist der
Zuwachs gegenüber dem Prozessstart in MB (WS = Working Set, also physisch belegt; privat = Commit). 8 Threads.

| Modell | Datei | WER FLEURS | WER FLEURS ≤ 30 s¹ | CER FLEURS | WER / CER Hedda | Laden² | WS nach Laden | WS im Diktat³ | WS max. (46-s-Satz) | privat nach Laden⁴ |
|---|---|---|---|---|---|---|---|---|---|---|
| Whisper base-q8_0 | 78 MB | 22,2 % | 20,7 % | 9,1 % | 10,1 % / 1,4 % | 0,13 s | 120 | 205 | 205 | 670 |
| Whisper small-q8_0 | 252 MB | 10,3 % | 10,1 % | 3,9 % | 2,2 % / 0,2 % | 0,40 s | 344 | 451 | 445 | 913 |
| Whisper medium-q5_0⁵ | 514 MB | 4,9 % | – | 1,7 % | 0,0 % / 0,0 % | 1,0 s | – | – | – | ~1320 |
| Whisper large-v3-turbo-q5_0 | 547 MB | 29,4 %⁶ | 3,8 % | 29,5 %⁶ | 0,0 % / 0,0 % | 0,94 s | 611 | – | 747 | 1218 |
| Whisper large-v3-turbo-q8_0 | 834 MB | **3,8 %** | **3,8 %** | **1,4 %** | 0,0 % / 0,0 % | 1,3 s | 898 | 1042 | 1040 | 1505 |
| **Parakeet TDT 0.6B v3 int8** | 630 MB | 5,1 % | 5,1 % | 1,8 % | 2,2 % / 0,2 % | 1,0 s | 727 | 812 | 1225 | 716 |
| Silero VAD (zusätzlich) | 2 MB | | | | | 0,01–0,11 s | | +20 (ORT-DLL + Sitzung), mit Parakeet +2 | | |

¹ Ohne die beiden Sätze über 30 s. Diktat-Segmente sind kürzer, und Whisper gerät bei mehreren 30-s-Fenstern ohne
Fallback in Wiederholungsschleifen.
² Median, Datei im Windows-Cache. Ein Kaltstart von der SSD dauert länger.
³ Höchstwert während der Diktat-Simulation (4 Sätze, 2–7 s) inklusive VAD.
⁴ Bei Whisper sind 400–600 MB davon reserviert, aber nie benutzt (siehe Stolpersteine). Physisch zählt das WS.
⁵ Der Lauf wurde wegen Zeitmangels abgebrochen; WER und CER stammen aus dem Log eines vollständigen FLEURS-Durchgangs.
⁶ Wiederholungsschleife im zweiten 30-s-Fenster des 46-s-Satzes (WER dieses Satzes 269 %); sonst so gut wie q8_0.

Fehlerbilder: Alle Modelle scheitern an Eigennamen wie „Lakkha Singh … Chhappan Bhog Bhajan“ (Whisper small macht
daraus „Japan-Bogbayan“). Whisper small verhört sich bei normalen Wörtern („Strände“ → „Schränke“,
„isoliert“ → „insudiert“). Parakeet und turbo machen fast nur noch Fehler bei Namen und Zusammensetzungen
(„über morgen“, „Darm“ statt „Damm“).

### Tempo (Median, in Klammern Minimum, in ms)

„Partial“ ist ein Live-Vorschau-Durchlauf über ein wachsendes Fenster: Whisper mit verkleinertem `audio_ctx`, Parakeet
in voller Qualität. „Voll“ ist ein normaler Durchlauf. „Sprechende → Final“ läuft vom letzten gesprochenen Laut bis zum
fertigen Text und enthält 640 ms Stille-Erkennung. „PTT“ (Push-to-Talk) ist die Zeit bis zum fertigen Text, wenn der
Nutzer die Aufnahme per Taste beendet (Satz mit 6,6 s).

| Modell | Thr | RTF (Teilmenge) | 1. Decode (2,9 s) | Partial 3 / 6 / 10 s | Voll 3 / 6 / 10 s | Sprechende → Final (davon Rechnen) | PTT-Final |
|---|---|---|---|---|---|---|---|
| Whisper base | 4 | 0,066 | 763 | 48 / 92 / 196 | 587 / 577 / 620 | 1299 (659) | 605 |
| Whisper base | 8 | 0,037 | 361 | 44 / 74 / 176 | 389 / 393 / 461 | 1095 (455) | 358 |
| Whisper small | 4 | 0,179 | 1947 | 115 / 266 / 536 | 1728 / 1836 / 1846 | 2559 (1892) | 2205 |
| Whisper small | 8 | 0,142 | 1122 | 104 (83) / 322 (203) / 559 (423) | 1045 (954) / 1192 (1010) / 1223 (1141) | 1887 (1220) | 1393 |
| Whisper turbo-q8 | 4 | 0,736 | 8861 | *unbrauchbar*⁷ | 8549 / 8445 / 8884 | 9687 (8296) | 8613 |
| Whisper turbo-q8 | 8 | 0,493 | 4542 | *unbrauchbar*⁷ | 5244 / 5686 / 5498 | 6903 (5488) | 5528 |
| **Parakeet** | 4 | 0,047 | 174 | = voll | 121 / 193 / 298 | 827 (187) | 264 |
| **Parakeet** | 8 | **0,034** | **137** | = voll | 114 (92) / 234 (138) / 368 (279) | **824 (184)** | **193** |

⁷ turbo liefert mit verkleinertem `audio_ctx` nur Müll („ymymym…“, „to you, to you…“) und mit vollem Fenster 5–9 s pro
Partial. Live-Text ist damit nicht möglich.

Was die Tabelle zeigt:

- **Whisper zahlt immer für 30 s Audio.** Ein voller Durchlauf kostet mit 8 Threads bei base ~0,4 s, bei small ~1,1 s
  und bei turbo ~5,3 s, egal ob der Satz 3 oder 10 s lang ist. Parakeet rechnet nur die echte Länge (12,5 Frames/s statt 50) und
  wächst linear: ~0,1 s für 3 s, ~0,3 s für 10 s.
- **Threads:** Bei Whisper bringt 8 statt 4 Threads beim vollen Fenster 35–40 %, bei kurzen Partials nichts. Parakeet
  ist mit 4 Threads praktisch gleich schnell wie mit 8; 4 reichen und lassen dem System Luft.
- **Kaltstart:** Der erste Decode nach dem Laden ist nicht langsamer als die folgenden; das Laden selbst ist der
  Kaltstart.
- **VAD:** 0,10–0,16 ms pro 32-ms-Fenster, also ~0,4 % eines Kerns.
- **`audio_ctx` für Finals?** Gemessen (`--fast-final`, FLEURS ≤ 30 s): small 11,0 % statt 10,1 % WER (Hedda 7,9 % statt
  2,2 %), base 32,6 % statt 20,7 %, turbo 65 %. Für die Vorschau taugt das nur bei base und small, für den Final-Text gar
  nicht.
- **q8_0 schlägt q5_0** auf ARM: Unter vergleichbarer Last war turbo-q8_0 doppelt so schnell wie q5_0 (RTF 0,61 zu 1,18),
  weil die int8-Kerne mit dotprod/i8mm direkt rechnen, während q5_0 erst Bits auspacken muss. q5_0 spart nur ~290 MB.

## Wie VAD und Spracherkennung zusammenarbeiten

Es sind zwei verschiedene Modelle mit verschiedenen Aufgaben – nicht „NVIDIA oder Silero“, sondern beide nacheinander:

| | Silero VAD | Whisper / Parakeet (ASR) |
|---|---|---|
| Frage | *Wird gerade gesprochen?* | *Was wird gesagt?* |
| Größe | 2 MB | 80 MB – 900 MB |
| Kosten | ~0,15 ms pro 32-ms-Schnipsel | 50 ms – mehrere Sekunden pro Durchlauf |
| läuft | ununterbrochen, auf jedem Schnipsel | nur, wenn der VAD Sprache gemeldet hat |

Ablauf in der Pille (so ist es in `src/dictation.rs` umgesetzt und simuliert):

1. Das Mikrofon liefert alle ~30 ms ein Päckchen Audio. Jedes Päckchen geht sofort durch den VAD.
2. Meldet der VAD „Sprache“, beginnt ein **Segment** (200 ms Vorlauf, damit der erste Laut nicht abgeschnitten wird).
3. Solange gesprochen wird, gibt die Schleife alle 500 ms **das ganze bisherige Segment** an die ASR und zeigt das Ergebnis
   als Live-Text an (*Partial*). Ist die ASR noch mit dem vorigen Partial beschäftigt, wird eins ausgelassen – der Text
   hängt dann kurz, die Aufnahme aber nie. Das erste Partial kommt nach 1 s, vorher ist der Text ohnehin Unsinn.
4. Hört der VAD 600 ms Stille, ist das Segment fertig: Es wird **ein letztes Mal in voller Qualität** dekodiert (*Final*).
   Nur dieser Text geht an DeepSeek.
5. Alternativ beendet ein zweiter Tastendruck die Aufnahme sofort (Push-to-Talk) – dann entfällt die Wartezeit von 600 ms.

Warum nicht ohne VAD? Die ASR müsste dann ständig laufen (CPU, Akku), und Whisper erfindet in Stille gern Text
(„Untertitel im Auftrag des ZDF“, Wiederholungsschleifen). Der VAD sorgt dafür, dass die ASR nur echte Sprache sieht.

Beispiel aus dem Lauf (Parakeet, 4 Threads, `out/timing/parakeet-t4-p2.json`, Zeit = Audio-Uhr):

```
     928 ms  speech start
    1771 ms  partial (1.0 s, 61 ms): Wie wird das Wetter?
    2301 ms  partial (1.5 s, 81 ms): Wie wird das Wetter morgen?
    2815 ms  partial (2.0 s, 85 ms): Wie wird das Wetter morgen in München?
    3336 ms  partial (2.5 s, 96 ms): Wie wird das Wetter morgen in München?
    3677 ms  FINAL (2.4 s; wait 640 + queue 0 + decode 93 = 733 ms): Wie wird das Wetter morgen in München?
```

„wait 640“ ist die Stille, die der VAD abwarten muss, „decode“ die eigentliche Rechenzeit. Die Simulation läuft auf
einer virtuellen Audio-Uhr: Päckchen *n* kommt bei *n* × 30 ms an, und eine ASR-Rechnung von *d* ms blockiert die
ASR für *d* ms dieser Uhr. Das liefert dieselben Zeiten wie ein Echtzeitlauf, nur ohne zu warten.

## Audioaufnahme später (WASAPI) – Entwurf

- `IMMDeviceEnumerator::GetDefaultAudioEndpoint(eCapture, eConsole)` → Standardmikrofon des Nutzers.
- `IAudioClient::Initialize` im Shared Mode mit `AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUTOCONVERTPCM | SRC_DEFAULT_QUALITY`
  und Wunschformat **16 kHz, mono, float32**: Windows mischt und resampelt selbst, die App braucht keinen Resampler.
- Optional `IAudioClient2::SetClientProperties` mit `AudioCategory_Speech`: aktiviert auf Copilot+-PCs die
  Sprach-Effekte (Voice Clarity: Rauschunterdrückung, Pegel). Muss getestet werden – starke Rauschunterdrückung kann
  der ASR auch schaden.
- Ein eigener Aufnahme-Thread wartet auf das Event (~10 ms Takt) und schiebt die Samples in einen Kanal; ein zweiter
  Thread macht VAD + ASR (`Dictation::push`). Die Aufnahme blockiert nie auf der ASR.
- **Aufnahme startet sofort beim Tastendruck, parallel zum Modell-Laden.** Das gepufferte Audio wird verarbeitet, sobald
  das Modell bereit ist – der Nutzer kann ohne Wartezeit lossprechen. Ladezeiten siehe Tabelle.
- Ende: VAD-Stille (automatisch) oder zweiter Tastendruck (`Dictation::finish`), danach Prozess beenden → aller Speicher
  ist garantiert zurück.
- Datenschutz-Schalter „Desktop-Apps Zugriff auf das Mikrofon erlauben“ muss an sein, sonst kommt nur Stille an; das
  Mikrofon-Symbol in der Taskleiste erscheint nur, solange die Pille offen ist.
- Umsetzung: Crate `wasapi` oder direkt `windows-rs`, ca. 200 Zeilen. Speicher der Aufnahme selbst: wenige MB
  (die eigentliche Audio-Engine läuft in `audiodg.exe`).

## Empfehlung

1. **Parakeet TDT 0.6B v3 (int8) als Standard-Engine – der Umstieg lohnt sich.** Qualität auf Whisper-medium/turbo-Niveau,
   Live-Text, der praktisch sofort mitläuft (Partials 0,1–0,4 s für 3–10 s Audio), und fertiger Text 0,2 s nach
   Sprechende bzw. Tastendruck. Keine Halluzinationen in Stille beobachtet, keine Schleifen, Satzzeichen und
   Großschreibung inklusive. Kosten: ~0,8 GB RAM während des Diktats (bei sehr langen Segmenten bis 1,2 GB), 1–1,3 s
   Laden. Beides ist vertretbar, weil `lens.exe --assist` sich danach beendet. 4 Threads reichen.
2. **Whisper bleibt als zweite Engine hinter `SpeechEngine`, Standardgröße `small-q8_0` mit 8 Threads** – als Sparmodus
   (0,45 GB) oder für Sprachen, die Parakeet v3 nicht kann (v3 kennt 25 europäische Sprachen). Live-Vorschau mit
   verkleinertem `audio_ctx`, Final immer mit vollem Fenster. Gegen Schleifen helfen das Token-Limit und ein erstes Partial
   erst nach 1 s; Segmente über ~25 s sollte der VAD teilen. `base` ist zu ungenau. `medium` und `turbo` sind auf dieser
   CPU zu langsam für eine Pille (5–9 s pro Satz); turbo wäre nur mit GPU/NPU interessant. Quantisierung immer q8_0.
3. **Stille-Erkennung zweistufig:** 600 ms VAD-Stille schließen ein Segment (schneller Final-Text), abgeschickt an DeepSeek
   wird erst nach ~1,2 s Stille oder per Tastendruck. So zerreißt eine Denkpause den Satz nicht, und der Text ist trotzdem
   schon fertig, wenn gesendet wird.
4. **Prozesspriorität „höher als normal“** für den Assistenz-Prozess, solange diktiert wird. Unter Last bleibt die Latenz
   damit stabil (siehe Messumgebung).
5. NPU (QNN) ist für die Spracherkennung nicht nötig: Parakeet ist auf der CPU schon schnell genug. Höchstens später als
   Experiment, um RAM bzw. Akku zu sparen.

### Offene Punkte

- Test mit der **eigenen Stimme und dem echten Mikrofon** (Raumhall, Nebengeräusche, Umgangssprache). Die FLEURS-Zahlen
  von Parakeet sind wegen des „.x“-Hinweises möglicherweise geschönt; auf Hedda liegen Parakeet und Whisper small gleichauf
  (je 1 Fehler).
- Whisper ohne Fallback ist bei Segmenten über 30 s instabil. Falls Whisper wichtig bleibt: Fallback nur für den Final-Text
  einschalten und die Latenz messen.
- Kaltstart von der SSD (erste Nutzung nach dem Booten) wurde nicht gemessen, alle Ladezeiten kommen aus dem
  Datei-Cache.
- Die Zeitmessungen auf einer freien Maschine wiederholen (`stt-bench timing … --above-normal`), um die Minima zu
  bestätigen.

## Stolpersteine

1. **whisper.cpp baut unter Windows ARM64 nicht mit MSVC.** ggml bricht mit „MSVC is not supported for ARM, use clang“ ab,
   und die VS-Installation hat keine Clang-Komponente. Lösung: portables LLVM 23.1.8
   (`clang+llvm-23.1.8-aarch64-pc-windows-msvc`, nur entpackt, nichts installiert) in `.toolchain/`, angesteuert als
   `clang-cl` über Ninja (`build.ps1`). Nötig waren außerdem `/EHsc` (cmake-rs überschreibt CMakes Standard-Flags) und
   `GGML_NATIVE=OFF` + explizites `-march=armv8.7-a+fp16+dotprod+i8mm`, weil ggmls CPU-Erkennung `/dev/null` benutzt.
   Kontrolle: `stt-bench inspect` zeigt `NEON = 1 | ARM_FMA = 1 | FP16_VA = 1 | MATMUL_INT8 = 1 | DOTPROD = 1`.
   Für Phase 1 gehört das LLVM nach `third_party/`. Das `.tar.zst` braucht einen zstd-Dekoder mit großem Fenster
   (Windows-`tar` scheitert mit „Frame requires too much memory“).
2. **Whisper rechnet immer ein 30-s-Fenster.** Der Encoder verarbeitet 1500 Frames, egal ob 2 s oder 30 s gesprochen
   wurden. Kurze Sätze sind deshalb genauso teuer wie lange, und das dominiert die Latenz. Für Partials wird `audio_ctx`
   auf die echte Länge verkleinert (3–10× schneller, etwas ungenauer).
3. **Whisper-Wiederholungsschleifen** („y y y y …“) bei sehr kurzen Fenstern und reinem Greedy ohne Temperatur-Fallback.
   Abhilfe: erstes Partial erst nach 1 s, Token-Limit von 12 Token/s Audio.
4. **Whisper reserviert viel Speicher, den es nie anfasst** (u. a. Logits-Puffer für 448 Token × 51 865 Vokabeln,
   Scheduler-Puffer). Die *privaten Bytes* (Commit) liegen deshalb 400–600 MB über dem *Working Set*. Physisch belegt ist
   nur das Working Set (das zeigt auch der Task-Manager als „Arbeitsspeicher“); der Commit zählt nur gegen das
   Commit-Limit.
5. **`onnxruntime.dll` gibt es zweimal:** Windows bringt in System32 eine ältere für Windows ML mit. Deshalb
   `load-dynamic` mit absolutem Pfad (`ORT_DYLIB_PATH` überschreibt ihn).
6. **Silero VAD v5/v6** will genau 512 Samples plus 64 Samples Kontext vom vorigen Fenster, `sr` als Skalar (Rang 0).
   30-ms-Päckchen (480 Samples) müssen also umgepuffert werden.
7. **Parakeet-Export:** `targets`/`target_length` sind int32, die Ausgabe hat 8193 Vokabel-Logits + 5 Dauer-Logits
   (0–4 Frames weiter), der Encoder liefert `[B, 1024, T]` (muss transponiert werden), und die gemeldete Länge kann bei
   int8 größer sein als der Tensor (wird begrenzt).
8. **FLEURS:** Die datasets-server-API verweigert `de_de` (Parquet-Zeilengruppen zu groß), deshalb wird das
   Test-Archiv gestreamt und nach 25 Sätzen abgebrochen (~40 MB statt 570 MB). Die WAVs sind float32, einige Referenzen
   enthalten Artefakte (Satzende „.x“, doppelte Anführungszeichen). **Parakeet gibt dieses „.x“ selbst aus** – ein
   Hinweis, dass FLEURS-Material im Training war. Die FLEURS-WER von Parakeet ist daher eher optimistisch; der Test mit
   der eigenen Stimme bleibt der eigentliche Maßstab.
9. **Messen unter Fremdlast:** ggml-Threads warten aktiv aufeinander (Spin-Barrieren). Wird einer verdrängt, warten alle
   anderen mit, und ein 1-s-Decode wird zu 3–6 s. ONNX Runtime (Parakeet) leidet deutlich weniger. Deshalb laufen die
   Zeitmessungen mit `--above-normal` und mehrfach (siehe Messumgebung). WER/CER und Speicher sind davon nicht
   betroffen.

## Ausführen

```powershell
cd spikes\stt-bench
# 1. Testdaten (einmalig): FLEURS de_de (25 Sätze, gestreamt) + 8 Sätze mit der Hedda-Stimme
python -I scripts\fetch_testdata.py --count 25 --out testdata
powershell -ExecutionPolicy Bypass -File scripts\synth_hedda.ps1 -Out testdata
# 2. Modelle nach ..\..\models\stt\ :
#    whisper\ggml-{base,small,large-v3-turbo}-q8_0.bin   (Hugging Face: ggerganov/whisper.cpp)
#    parakeet-tdt-0.6b-v3-int8\                          (Hugging Face: istupakov/parakeet-tdt-0.6b-v3-onnx, *.int8.onnx + nemo128.onnx + vocab.txt)
#    silero-vad\silero_vad.onnx                          (GitHub: snakers4/silero-vad)
# 3. LLVM: clang+llvm-23.1.8-aarch64-pc-windows-msvc nach .toolchain\ entpacken
# 4. Bauen (Release, clang-cl für whisper.cpp; -NoWhisper baut nur VAD + Parakeet ohne Clang)
powershell -ExecutionPolicy Bypass -File build.ps1
# 5. Messen
.\target\release\stt-bench.exe inspect                     # SIMD-Flags von whisper.cpp, Ein-/Ausgänge der ONNX-Modelle
.\target\release\stt-bench.exe stream --engine parakeet    # Live-Diktat-Simulation mit Zeitleiste
.\target\release\stt-bench.exe matrix --threads 8 --skip-partials --skip-stream   # WER/CER/RAM aller Modelle
.\target\release\stt-bench.exe timing --models base-q8_0,small-q8_0,parakeet --threads 4,8 --passes 3 --above-normal
.\target\release\stt-bench.exe bench --engine whisper --model small-q8_0 --fast-final --skip-partials --skip-stream   # Final mit audio_ctx?
.\target\release\stt-bench.exe report                      # -> out\summary.md
.\target\release\stt-bench.exe cpuload                     # vor Zeitmessungen: wie beschäftigt ist die Maschine?
```

Jede Konfiguration läuft in einem eigenen Prozess (so misst `GetProcessMemoryInfo` sauber, und so wird es die App auch
machen). Rohdaten pro Lauf inkl. aller Transkripte: `out\*.json`, `out\timing\*.json`.

## Dateien

| Datei | Inhalt |
|---|---|
| `src/engine.rs` | `SpeechEngine`-Trait (`transcribe`, `transcribe_partial`), Audio-Vertrag 16 kHz mono f32 |
| `src/vad.rs` | Silero VAD über ORT + Hysterese-Zustandsautomat (Start/Ende) |
| `src/dictation.rs` | VAD + ASR in Echtzeit: Partials, Final, Latenz (wandert in die App) |
| `src/whisper.rs` | Whisper über whisper.cpp (`whisper-rs`), `audio_ctx`-Partials, Token-Limit |
| `src/parakeet.rs` | Parakeet TDT 0.6B v3 über ORT inkl. TDT-Greedy-Dekodierung (Port von onnx-asr) |
| `src/ortrt.rs` | ORT laden (load-dynamic, absoluter Pfad), Session-Optionen |
| `src/textnorm.rs` | Normalisierung (Zahlen → Wörter, ß → ss, Satzzeichen) + WER/CER |
| `src/mem.rs` | Working Set / private Bytes, Peak-Sampler pro Phase |
| `src/bin/stt-bench/` | CLI: `bench`, `stream`, `matrix`, `timing`, `report`, `inspect`, `cpuload` |
| `scripts/` | Testdaten holen (FLEURS-Stream, Hedda-TTS) |
| `build.ps1` | Release-Build mit clang-cl für whisper.cpp |
