# Prototyp 2: `ocr-paddle` – PaddleOCR PP-OCRv5 in Rust

Stand: 21.12.2026 · Snapdragon X Elite X1E80100, 16 GB, Windows 11 ARM64 · ONNX Runtime 1.32.0 (CPU) über `ort` 2.0.0-rc.15

## Kurzfazit

- **Funktioniert und ist sehr genau.** Getestet wurden PP-OCRv5 mobile det mit dem Latin-mobile-rec-Modell. Auf synthetischem deutschem Bildschirmtext liegt die Zeichenfehlerrate (CER) bei 0,2–0,6 %, auf Scans bei 0,06–0,09 %.
- **Umlaute und ß sind kein Problem.** 1782 von 1790 Wörtern mit ä/ö/ü/ß/Ä/Ö/Ü wurden exakt erkannt. Alle 8 Fehler liegen im ui100-Set (11–16-px-UI-Schrift bei 100 % Skalierung).
- **Wortboxen aus den CTC-Zeitschritten taugen für die Wortauswahl.** Die mittlere horizontale IoU mit der Ground Truth liegt bei 0,91. 97–98 % der Wörter erreichen IoU ≥ 0,7, 99,4–99,8 % erreichen IoU ≥ 0,5.
- **RAM während der OCR:** Mit der empfohlenen Konfiguration liegt der Peak bei rund **260 MiB private** (2560×1600-Vollbild). Die PaddleOCR-typische Konfiguration braucht **1180 MiB**. Nach dem Lauf beendet sich der Prozess, im Ruhezustand bleibt also nichts übrig.
- **Engpass ist die Erkennung (rec), nicht die Detektion.** Detektion des Vollbilds: ~0,5–0,7 s. Die Erkennung skaliert mit der Textmenge: auf dem leeren Rechner von 0,36 s (Ausschnitt mit 25 Zeilen) bis ~5–6 s (dicht beschriebener 2560×1600-Bildschirm mit 257 Zeilen). Deshalb empfehle ich für die App: **Boxen sofort zeigen und die Zeilen unter der Auswahl zuerst erkennen.**
- **Mehr Kerne helfen der Erkennung kaum.** Laufen 3 Sessions parallel, wird jede einzelne Inferenz etwa 2× langsamer. Die CPU-Variante ist also durch eine geteilte Ressource begrenzt (Speicherbandbreite, Cache oder Allkern-Takt). Größere Sprünge sind nur noch über NPU oder int8 zu erwarten.

> Hinweis zu den Zeiten: Es gibt zwei Messreihen.
> - **„unter Last“:** Während der ersten Reihe liefen parallel andere Benchmarks (u. a. `stt-bench` mit 4–6 Kernen dauerhaft). Gesamt-CPU-Last vor den Messreihen: **36–73 %**. Mediane aus 3 frischen Prozessen (Ausschnitt: 5).
> - **„Rechner leer“:** Die zweite Reihe lief ohne andere Agents. CPU-Last vor jedem Block 0–19 %, gemessen mit `Win32_PerfFormattedData_PerfOS_Processor`; die Abfrage selbst erzeugt kurz einige Prozent. Mediane aus 5 frischen Prozessen.
>
> Auch auf dem leeren Rechner schwankt dieselbe Konfiguration von Prozess zu Prozess um ±10–15 %. Beispiel: Rec auf dem dichten Bildschirm mit 3 × 4 lag in 6 Messungen (je Median aus 5 Prozessen) bei 5,0–6,3 s. Unterschiede unter ~15 % sind daher nicht belastbar. RAM-Werte hängen von der Last nicht ab.

## Modelle

| Modell | Quelle | Lizenz | Größe |
|---|---|---|---|
| PP-OCRv5_mobile_det | `PaddlePaddle/PP-OCRv5_mobile_det_onnx` (offizieller ONNX-Export, HF) | Apache-2.0 | 4,8 MB |
| latin_PP-OCRv5_mobile_rec | `PaddlePaddle/latin_PP-OCRv5_mobile_rec_onnx` (offiziell, HF) | Apache-2.0 | 8,0 MB |
| PP-OCRv5_server_det (Vergleich) | `PaddlePaddle/PP-OCRv5_server_det_onnx` | Apache-2.0 | 88 MB |
| PP-OCRv5_server_rec (Vergleich) | `PaddlePaddle/PP-OCRv5_server_rec_onnx` | Apache-2.0 | 84,5 MB |

- **Wörterbuch:**
  - Es steckt in `inference.yml` unter `PostProcess.character_dict`; eine `dict.txt` gibt es nicht.
  - Der Code liest die Liste direkt aus (nur einfache und `'…'`-Skalare, kein YAML-Crate).
  - Latin: 836 Einträge, mit Blank und angehängtem Leerzeichen 838 Klassen. Das passt genau zur Modellausgabe `[N, T, 838]`.
- **Deutsche Zeichen im Latin-Wörterbuch:**
  - Enthalten: ä ö ü ß Ä Ö Ü, außerdem € „ “ … — § ° @.
  - **Fehlen:** der Halbgeviertstrich `–` (wird zu `-` oder entfällt) und das große `ẞ`.
  - Griechische Buchstaben und Mathe-Symbole sind enthalten. Das führt gelegentlich zu Verwechslungen, z. B. `.docx` → `.doα`.
- `monkt/paddleocr-onnx` (RapidOCR-Stil) wäre die Alternative gewesen, war aber nicht nötig.

## Testdaten (lokal generiert, keine echten Screenshots)

`tools/gen-testdata.ps1` (PowerShell 5.1 + System.Drawing, deterministisch) rendert jedes Wort einzeln. Dadurch ist die Ground Truth (Zeilen- und Wortboxen) exakt. Der Korpus `tools/corpus_de.txt` ist selbst geschrieben und enthält viele Umlaute, ß, Zahlen, Preise, URLs und Code.

| Set | Inhalt | Zeilen / Zeichen |
|---|---|---|
| ui100 | 6 UI-Panels 1200×800: Segoe UI, Arial, Consolas, 11–16 px; hell und dunkel; ClearType und Graustufen | 363 / 8939 |
| ui150 | dieselben Panels bei 150 % (1800×1200) | 363 / 8939 |
| screen | zwei 2560×1600-Mock-Screenshots: 100 % hell (dicht, 257 Zeilen) und 150 % dunkel (133 Zeilen) | 390 / 20350 |
| scan_clean | A4-Seiten: 300 dpi Times 11 pt und 200 dpi Arial 10 pt | 96 / 7847 |
| scan | die Scan-Seiten mit −3…+1,5° Drehung, Unschärfe σ 0,6–1,0, Rauschen σ 5–10, Kontrastverlust, JPEG q50–75 (`ocr-paddle scan`) | 192 / 15694 |
| crop | Auswahl-Ausschnitte 900×300 und 1000×400 aus den Screens (nur für Zeitmessungen) | – |

## Genauigkeit (empfohlene Konfiguration)

Die CER wird pro Ground-Truth-Zeile berechnet. Dazu werden OCR-Zeilen über ihren Mittelpunkt zugeordnet. Fehlende, verschmolzene und halluzinierte Zeilen zählen als Fehler, abweichende Lesereihenfolge bei mehrspaltigen Layouts dagegen nicht.

Die Wort-IoU wird entlang der Zeilenrichtung gemessen. Grund: Die Höhe der Ground Truth ist die Zeilenhöhe der Schrift, und die reproduziert kein Detektor exakt.

| Testset | CER | CER ohne Leerzeichen | Wörter exakt | Umlaut-Wörter exakt | Wort-IoU | IoU ≥ 0,7 | Fehlzeilen |
|---|---|---|---|---|---|---|---|
| ui100 | 0,56 % | 0,56 % | 97,0 % | 215/223 | 0,916 | 97,6 % | 0 |
| ui150 | 0,20 % | 0,17 % | 99,0 % | 223/223 | 0,915 | 97,9 % | 1 |
| screen | 0,18 % | 0,15 % | 99,1 % | 612/612 | 0,910 | 97,4 % | 0 |
| scan_clean | 0,09 % | 0,09 % | 99,7 % | 244/244 | 0,912 | 98,1 % | 0 |
| scan | 0,06 % | 0,06 % | 99,7 % | 488/488 | 0,911 | 98,0 % | 0 |

- **Typische Restfehler:**
  - `–` fehlt (nicht im Wörterbuch); `…` wird zu `...`.
  - In Code verschwinden `{` am Zeilenende und `//`.
  - `0x…` wird zu `Ox…`, `50.000` zu `50.ooo`.
  - 11-px-Segoe: `.txt` wird zu `.bt`.
  - Verluste von Doppelbuchstaben (`Bitte` → `Bite`) gab es in frühen Läufen; in der finalen Auswertung kommen sie nicht mehr vor.
- **Wortkanten:** Im Mittel pro Bild liegt die linke Kante der OCR-Wortboxen −0,1…+3,2 px und die rechte +0,3…−1,7 px gegenüber der Ground Truth. Die Boxen sind also etwas schmaler, aber nicht verschoben. Für die Hervorhebung im Overlay 1–2 px Rand addieren.
- **Mehrspaltige Mock-Screens:** Die Zeilenzahl stimmt (257/257 bzw. 133/132); es gab keine Verschmelzung über Spalten hinweg.

### Varianten

| Variante | Ergebnis |
|---|---|
| `max-side` 1920 bei 2560×1600 (Skalierung 0,75) | gleiche CER (screen 0,18 %), Det-Peak −45 MiB |
| `max-side` 1280 (0,5) | screen-CER **9,9 %**, 100-%-Text mit 11–14 px wird zu klein |
| `max-side` 960 | screen-CER 19 % |
| `min-width` 320 (PaddleOCR-Padding) vs. 32 | gleiche CER, 32 spart 20–25 % Rec-Zeit |
| `box-thresh` 0,6 (PaddleOCR) vs. 0,5 | 0,6 verliert Zeilen mit Score 0,58–0,62 (farbiger Terminaltext), sobald in Streifen gerechnet wird; 0,5 erzeugt keine zusätzlichen Fehlzeilen |
| Det-Streifen 512 / 384 / 256 Zeilen | 512 und 384 genauso genau wie ohne Streifen; 256 ui150 0,34 % statt 0,20 % |
| **Server-det** + Latin-rec | nicht besser (scan 0,29 %, zerreißt Zeilen), Det 10× langsamer, Peak 1040 MiB |
| **Server-rec** | unbrauchbar für Deutsch: keine Leerzeichen, lange Zeilen werden zu Buchstabensalat (screen-CER 14 %), 4× langsamer, +300 MiB |
| **int8** (statisch QDQ, MinMax, 164 Kalibrier-Crops) | Rec ~1,5× schneller, −15 MiB, aber CER 2–3× schlechter (ui100 1,54 %, screen 0,48 %; Ä→A, Groß-/Kleinschreibung) |
| fp16 (`onnxconverter-common`) | Rec nicht schneller (Opset 7, viele Casts), Det-Peak 571 statt 305 MiB → verworfen |
| **Zeichenmaske** beim CTC-Dekodieren (`--charset all/latin/de`, siehe `dict::Charset`) | CER auf allen Sets **identisch**. Ohne Maske enthielten nur 2 von 1476 OCR-Zeilen ein Zeichen außerhalb von `de` (`.doα`, `.doαx`); mit Maske wird daraus `.doo` bzw. `.dox`. Das Modell verliest das 11-px-`c` also ohnehin, die Maske tauscht nur den falschen Buchstaben. Kostet nichts und hält Griechisch, Mathe, römische Ziffern und Kreisziffern aus kopiertem Text heraus → Standard `latin` |

## Tempo und RAM

Gemessen wird ein frischer Prozess, der lädt und einmal erkennt, also genau der spätere Arbeitsprozess. „Laden“ umfasst DLL, Environment und alle Sessions. Der Screenshot ist vorher dekodiert und wird über den Basiswert mitgezählt.

### Basis (PaddleOCR-typisch) vs. Empfehlung

Basis bedeutet: ganzes Bild auf einmal, Arena pro Session, 1 Rec-Session, 4 Threads, Crops auf 320 px gepaddet, `box_thresh` 0,6.

- **Rechner leer** (`out/matrix_idle.md`): Mediane aus 5 Prozessen; CPU-Last vor den Blöcken 3–17 %, danach 3 %.
- **Unter Last** (`out/matrix_final.md`): Mediane aus 3 Prozessen; CPU-Last 36 % / 64 %.

| Bild | Zeilen | Variante | Laden (leer) | **1. Lauf, Rechner leer** (Det + Rec) | 1. Lauf unter Last (Det + Rec) | WS Peak | **Private Peak** |
|---|---|---|---|---|---|---|---|
| Ausschnitt 900×300 | 25 | Basis | 75 ms | 845 ms (34 + 811) | 1038 ms (42 + 995) | 174 MiB | 180 MiB |
| | | **Empfehlung** | 113 ms | **392 ms** (33 + 359) | 548 ms (41 + 507) | 166 MiB | **148 MiB** |
| Bildschirm 150 %, 2560×1600 | 133 | Basis | 74 ms | 4848 ms (510 + 4338) | 6028 ms (620 + 5408) | 764 MiB | 1181 MiB |
| | | **Empfehlung** | 113 ms | **2670 ms** (467 + 2204) | 3279 ms (694 + 2585) | 277 MiB | **259 MiB** |
| Bildschirm 100 % dicht, 2560×1600 | 257 | Basis | 73 ms | 10032 ms (453 + 9579) | 13491 ms (618 + 12873) | 764 MiB | 1182 MiB |
| | | **Empfehlung** | 179 ms | **5708 ms** (694 + 5013) | 6823 ms (708 + 6115) | 277 MiB | **259 MiB** |
| Scan 300 dpi, 2480×3508 | 45 | Basis | 73 ms | 2912 ms (616 + 2295) | 3691 ms (686 + 3005) | 898 MiB | 1195 MiB |
| | | **Empfehlung** | 163 ms | **2202 ms** (875 + 1327) | 2685 ms (963 + 1723) | 241 MiB | **223 MiB** |

Auf dem leeren Rechner ist alles 15–30 % schneller als unter Last. Das Verhältnis zwischen Basis und Empfehlung bleibt gleich: Die Empfehlung ist 1,3–2,2× schneller und braucht bei Vollbildern ein Fünftel des RAM.

- **Nach dem Laden:** ~96–107 MiB Working Set (3 Rec-Sessions; mit einer Session 68–78 MiB). Davon sind ~40 MiB privat.
- **Nach dem Freigeben der Engine:** 40–60 MiB privat. Diese Zahl ist irrelevant, weil sich der Prozess beendet.

### Auswahl zuerst (`ocr-paddle select`)

Ablauf: das ganze Bild detektieren, dann die Zeilen unter einem Auswahlrechteck zuerst erkennen, danach den Rest. Alle Zeiten zählen ab Prozessstart, inklusive Laden; der Screenshot ist bereits dekodiert.

**Rechner leer** (`out/select_idle.txt`): Median, in Klammern Min–Max aus 5 Läufen; CPU-Last vorher 4 %.

| Bild | Laden | Boxen da | Auswahl lesbar | Alles fertig | Private Peak |
|---|---|---|---|---|---|
| 100 % dicht, Auswahl 900×300 (29 Zeilen) | 187 ms (111–497) | 0,91 s (0,58–1,30) | **1,72 s** (1,17–2,24) | 5,75 s (5,17–7,88) | 259 MiB |
| 150 %, Auswahl 1000×400 (20 Zeilen) | 152 ms (150–191) | 0,82 s (0,80–1,01) | **1,10 s** (1,08–1,37) | 3,10 s (2,93–3,67) | 259 MiB |

**Unter Last** (3 bzw. 2 Läufe):

| Bild | Laden | Boxen da | Auswahl lesbar | Alles fertig | Private Peak |
|---|---|---|---|---|---|
| 100 % dicht, Auswahl 900×300 (29 Zeilen) | 106–115 ms | 0,78–0,83 s | 1,6–1,8 s | 7,1–7,3 s | 272 MiB |
| 150 %, Auswahl 1000×400 (20 Zeilen) | 113 ms | 0,84–0,87 s | 1,2 s | 3,5 s | 270 MiB |

Bis die Auswahl lesbar ist, ist der leere Rechner kaum schneller. Diese Strecke besteht aus vielen kurzen Schritten (Laden, Detektion, wenige Rec-Batches) und schwankt stark. Nur „alles fertig“ profitiert deutlich.

### Einzelne Stellschrauben (Vollbild 100 % dicht)

**Threads, 1 Rec-Session, ohne Streifen** (unter Last, CPU-Last 36 %).

| Threads | 2 | 4 | 8 | 12 |
|---|---|---|---|---|
| Det | 1198 ms | 747 ms | 605 ms | 609 ms |
| Rec | 22,6 s | 17,1 s | 14,4 s | 14,5 s |

Mikro-Benchmark eines einzelnen Rec-Laufs 1×3×48×3200 (geringere Last): 1 Thread 277 ms, 2 Threads 149 ms, 4 Threads 99 ms, 8 Threads 71 ms, 12 Threads 104 ms. Intra-Op-Threads skalieren also nur bis ~4. Batching bringt keinen Durchsatz: 8×320 kostet so viel wie 8 einzelne Läufe.

**Rec-Worker × Threads, Rechner leer** (`out/matrix_layout_idle.md`).
- Rest wie Empfehlung, also geteilte Arena und Streifen 384.
- Mediane aus 5 Prozessen; beim 150-%-Bildschirm aus 3.
- CPU-Last vor den Blöcken 3–19 %, danach 5 %.
- Angegeben ist jeweils die Rec-Zeit.

| Worker × Threads | Ausschnitt 900×300 | Bildschirm 150 % | Bildschirm 100 % dicht | WS geladen | Private Peak Vollbild | Private Peak Ausschnitt |
|---|---|---|---|---|---|---|
| 1 × 4 | 650 ms | 3391 ms | 8155 ms | 77 MiB | 231 MiB | 94 MiB |
| 1 × 8 | 490 ms | 3244 ms | 7173 ms | 79 MiB | 233 MiB | 95 MiB |
| 2 × 4 | 405 ms | 2563 ms | 5653 ms | 93 MiB | 245 MiB | 115 MiB |
| 2 × 6 | 359 ms | 2355 ms | 6925 ms | 90 MiB | 242 MiB | 116 MiB |
| 3 × 3 | 463 ms | 2361 ms | 5738 ms | 106 MiB | 259 MiB | 147 MiB |
| **3 × 4** (Standard) | 374 ms (353–374 in 5 Reihen) | 2709 ms (2080–2709) | 6318 ms (5013–6318) | 106 MiB | 259 MiB | 143 MiB |
| 4 × 2 | 398 ms | 2152 ms | 5500 ms | 127 MiB | 280 MiB | 178 MiB |
| 4 × 3 | 400 ms | 2082 ms | 6296 ms | 127 MiB | 280 MiB | 178 MiB |
| 6 × 2 | 346 ms | 2748 ms | 6338 ms | 160 MiB | 314 MiB | 257 MiB |
| 12 × 1 | 561 ms | 2086 ms | 6446 ms | 269 MiB | 427 MiB | 441 MiB |

- **Ab 8 Threads insgesamt liegen alle Aufteilungen innerhalb der Messschwankung.** 1 × 4 ist 1,4–1,8× langsamer, 12 × 1 kostet +170–300 MiB.
- **Warum es nicht besser skaliert** (`bench`, Summe der reinen Inferenzzeiten über alle Worker, dichter Bildschirm):
  - 1 × 4: 7,3–7,7 s
  - 3 × 4: 13,3–16,9 s
  - 12 × 1: 76 s

  Die Worker sind voll ausgelastet (Summe/Wandzeit ≈ Anzahl Worker), und die Vorverarbeitung kostet zusammen nur ~0,2 s. Trotzdem wird jede einzelne Inferenz mit 3 parallelen Sessions etwa 2× langsamer, mit 12 Sessions etwa 3,5× (gemessen an 1 Thread ≈ 2,8× der 4-Thread-Zeit). Grenze ist also eine geteilte Ressource (Speicherbandbreite, L2 pro 4-Kern-Cluster oder Allkern-Takt), nicht die Aufteilung.
- **EcoQoS ist es nicht.** `--high-qos 1` (`power::opt_out_of_power_throttling`) schaltet die Drosselung per `SetProcessInformation(ProcessPowerThrottling)` ab. Im A/B-Test (`out/matrix_qos_idle.md`, 2×2 Reihen × 5 Prozesse) gab es keinen Unterschied jenseits der Schwankung.
- **Empfehlung bleibt 3 × 4.** Unter Last war 3 × 4 klar vor 2 × 4 (2,7 s vs. 3,6 s, siehe unten), auf dem leeren Rechner sind beide gleichauf. Wer 15–30 MiB sparen will, nimmt 2 × 4.

**Rec-Worker × Threads, unter Last.** Bildschirm 150 %, geteilte Arena, Streifen 384. CPU-Last 36–80 % vor, 42 % nach der Messung.

| Worker × Threads | Laden | Rec | WS geladen | Private Peak |
|---|---|---|---|---|
| 1 × 4 | 102 ms | 5757 ms | 78 MiB | 232 MiB |
| 1 × 8 | 99 ms | 6127 ms | 79 MiB | 233 MiB |
| 2 × 4 | 126 ms | 3554 ms | 99 MiB | 253 MiB |
| **3 × 4** | 120 ms | **2694 ms** | 117 MiB | 272 MiB |
| 4 × 3 | 159 ms | 3111 ms | 133 MiB | 287 MiB |
| 6 × 2 | 141 ms | 2533 ms | 173 MiB | 327 MiB |

Bei dieser Messung wurden alle Sessions gleichzeitig gebaut. Seitdem wird die erste Rec-Session vor den übrigen gebaut, damit sie die vorgepackten Gewichte teilen. Das spart rund 10–20 MiB; die Tabelle oben zeigt daher etwas zu hohe Werte.

**Arena.** Rest wie Empfehlung, CPU-Last 66 %.

| Arena | Det + Rec | Private Peak |
|---|---|---|
| pro Session (ORT-Standard) | 12,3 s | 440 MiB |
| **geteilt** (eine Env-Arena, `kSameAsRequested`) | 11,7 s | **249 MiB** |
| aus | 13,5 s (mit 1 Rec-Session: **2,4× langsamer**) | 206 MiB |

Memory-Pattern (Arena pro Session, ohne Streifen): +63 MiB Peak, kein messbarer Gewinn → aus.

**Det-Streifen.** Geteilte Arena, CPU-Last 73 %.

| Streifen | ganz | 512 | **384** | 256 |
|---|---|---|---|---|
| Private Peak | 800 MiB | 308 MiB | **249 MiB** | 191 MiB |
| Det-Zeit | 830 ms | 933 ms | 1123 ms | 1242 ms |

Ohne Streifen braucht der Detektor selbst mit geteilter Arena 800 MiB, denn die Aktivierungen wachsen mit der Bildfläche. Bei der Empfehlung bestimmt der Detektor den Peak: Det allein erreicht schon 248 MiB. Die Erkennung läuft danach im selben Arena-Speicher.

**Det-Threads** (nur Detektion, Streifen 384):
- Unter Last (CPU-Last 70 %): 2 → 1959 ms, 4 → 1256 ms, 8 → 1003 ms, 12 → 851 ms.
- Rechner leer (5 Prozesse): 4 → 719 ms, 8 → **463 ms**, 12 → 701 ms.

Auf dem leeren Rechner sind 8 Threads am schnellsten; 12 lohnen nur, wenn ohnehin andere Last die Kerne teilt.

## Empfehlung (= Standardwerte in `DetParams`, `RecParams`, `RuntimeOptions`)

| Einstellung | Wert | Warum |
|---|---|---|
| Modelle | PP-OCRv5_mobile_det + latin_PP-OCRv5_mobile_rec (fp32, offizielle ONNX-Exporte) | genau, klein (13 MB), Server-Modelle bringen nichts |
| `max_side` | 2560, d. h. 2560×1600 in voller Auflösung | darunter geht kleiner UI-Text verloren. Für die App: Det-Skalierung ≥ 0,75 / DPI-Skalierung, also bei 150 % auch 0,5 möglich |
| `box_thresh` / `thresh` / `unclip` | 0,5 / 0,3 / 1,5 | siehe oben; Rec-Konfidenz ≥ 0,5 filtert Nicht-Text |
| Det-Streifen | 384 Zeilen, Überlappung 128 | Peak 249 statt 800 MiB, keine Genauigkeitseinbuße |
| Arena | **eine geteilte Env-Arena** (`kSameAsRequested`, `session.use_env_allocators`) | so schnell wie mit Arena, Peak fast so niedrig wie ohne |
| Memory-Pattern | aus | mehr RAM, kein Gewinn bei wechselnden Formen |
| Threads | Det 8, Rec **3 Worker × 4 Threads**, kein Spinning | Rec skaliert pro Lauf nur bis ~4 Threads; parallele Sessions nutzen mehr Kerne. Auf dem leeren Rechner ist 2 × 4 gleich schnell (−15…−30 MiB), unter Last ist 3 × 4 robuster. Für noch weniger RAM: 1 × 4 (−30…−50 MiB, 1,4–1,8× langsamer) |
| Zeichenmaske | `Charset::Latin` | kostenlos, keine CER-Änderung auf den Testsets, hält Griechisch/Mathe aus kopiertem Text heraus. `German` würde auch polnische/tschechische Namen verbiegen |
| Rec-Crops | `min_width` 32, Batches ≤ 8 Crops bzw. ≤ 2048 px Gesamtbreite | Padding auf 320 kostet nur Zeit; kleine Batches halten den RAM klein |
| Laden | Det und erste Rec-Session parallel, dann die übrigen | ~110–150 ms bei warmem Dateicache |

**Erwartung im echten Arbeitsprozess:**
- Ruhezustand: 0 MB (Prozess beendet).
- Peak: ~250–270 MiB privat (Vollbild); Ausschnitt ~150 MiB.
- Zeit auf dem leeren Rechner:
  - Laden ~0,1–0,2 s.
  - Boxen ~0,6–0,9 s nach Prozessstart; ausgewählte Zeilen nach ~1,1–1,7 s.
  - Ausschnitt komplett in ~0,4 s.
  - Vollbild je nach Textmenge 2,7–5,7 s.

**Für die App (Phase 3):**
1. Screenshot an den Arbeitsprozess übergeben und `detect` ausführen. Die Zeilenboxen sind nach ~0,8 s da, damit kann das Overlay Textbereiche schon zeigen.
2. Nach dem Einkreisen bzw. beim ersten Ziehen `recognize_boxes` für die Zeilen im Auswahlbereich aufrufen (~0,5–1 s). Danach den Rest im Hintergrund erkennen.
3. `ImageView` nimmt BGRA direkt aus der Aufnahme; es gibt keine Kopie.

## Was funktioniert hat

- **`ort` 2.0.0-rc.15 mit `load-dynamic`, `api-31`, ORT-1.32-DLL von `third_party/`.**
  - Neuere DLL-Versionen sind ABI-kompatibel; `ort` loggt nur einen Versionshinweis.
  - Der explizite Pfad verhindert, dass eine andere `onnxruntime.dll` aus dem DLL-Suchpfad geladen wird.
  - Zum Bauen ist keine ORT-Installation nötig, und es gibt keinen Download beim Build (`default-features = false`).
- **Vorverarbeitung wie Paddle:**
  - BGR-Reihenfolge; ImageNet-Mittelwerte auf B, G, R in dieser Reihenfolge.
  - Rec auf [−1, 1] normalisiert, Padding mit 0 (= Mittelgrau).
  - Det-Größe auf ein Vielfaches von 32 gerundet.
- **DB-Nachbearbeitung ohne OpenCV:**
  - Run-Length-Zusammenhangskomponenten, konvexe Hülle, Min-Area-Rect (Rotating Calipers).
  - Unclip analytisch: Rechteck um `Fläche·1,5/Umfang` vergrößern.
  - Rotierte Scans (±3°) funktionieren ohne Sonderbehandlung.
- **Crop in einem Schritt:** Eine Homographie (Einheitsquadrat → Quad) samplet direkt ins normalisierte Tensor-Format, ohne Zwischenbilder. Bei starker Verkleinerung (300-dpi-Scans) wird übersampelt. Dieselbe Abbildung rechnet Wortgrenzen auf Bildschirmkoordinaten zurück.
- **Wortboxen:**
  - Jede CTC-Emission merkt sich ihren Zeitschritt; Wörter sind Läufe ohne Leerzeichen-Klasse.
  - Grenzen: erster bzw. letzter Peak ± halber Zeichenabstand. Der Abstand ist der Median der Peak-Abstände in der Zeile.
  - Die Peaks liegen nicht systematisch versetzt (`ctc_peak_offset` = 0).

## Stolpersteine

1. **Die BFC-Arena verdoppelt den Peak:** Wachstum in Zweierpotenzen, je Session eine eigene. Ohne Arena ist die Erkennung aber 2,4× langsamer, weil sie bei jedem Lauf VirtualAlloc aufruft und Seitenfehler auslöst. Die Lösung ist die geteilte Env-Arena. `ort` hat dafür keine Hülle, deshalb läuft das über die rohe C-API (`CreateArenaCfgV2` + `CreateAndRegisterAllocator`).
2. **Der Detektor in voller Auflösung braucht ~530 MiB (ohne Arena) bzw. 1,1 GiB (mit Arena).** Abhilfe sind Streifen. Dabei gilt:
   - Eine Zeile genau auf der Streifengrenze kann in beiden Streifen auf der jeweils „falschen“ Seite landen, je nach Kontext um ±0,1 px. Das führt entweder zu doppelten oder zu fehlenden Zeilen.
   - Lösung: Toleranzband plus Duplikat-Zusammenführung im eigenen Koordinatensystem der Box. Achsparallele Bounding-Boxen hätten bei gedrehten Scans Nachbarzeilen gelöscht (CER 48 % im ersten Versuch).
3. **`box_thresh` 0,6 ist auf Bildschirmen knapp:** Farbiger Terminaltext erreicht Scores um 0,6, und Streifen verschieben den Score leicht. Deshalb 0,5.
4. **Nur eine ORT-Umgebung pro Prozess.** Benchmarks laufen deshalb je Konfiguration in eigenen Kindprozessen; das passt ohnehin zum Arbeitsprozess-Modell. Builder-Fehler (`Error<SessionBuilder>`) sind nicht `Send` und müssen vor `anyhow` in `ort::Error` umgewandelt werden.
5. **Das Paddle-Wörterbuch hat Lücken:** `–` fehlt, Griechisch ist dabei. Die Zeichenmaske (`Charset`) unterdrückt das Griechische beim Dekodieren. Sie verbessert die CER aber nicht, weil das Modell an diesen Stellen ohnehin falsch liest.
6. **int8-Quantisierung:**
   - Paddle2ONNX speichert Gewichte als `Constant`-Knoten, und der ORT-Quantisierer ignoriert sie. Zuerst müssen sie in Initializer umgewandelt werden, außerdem IR ≥ 7 und Opset 13 für per-channel (`tools/quant/const_to_init.py`).
   - Ergebnis: 1,5× schneller, aber spürbar ungenauer. Ohne bessere Kalibrierung (mehr und echte Daten, Entropie/Perzentil, sensible Schichten in fp32 lassen) lohnt es sich nicht.
7. **Server-Rec** ist ein chinesisch zentriertes Modell. Es gibt keine Leerzeichen aus, und lange Zeilen zerfallen. Für Deutsch ungeeignet.
8. **Messbedingungen:** Andere Agents haben parallel gebaut und gebenchmarkt. Zeiten schwanken dadurch um ±30 %, deshalb nur Mediane aus frischen Prozessen.
9. **PowerShell-Generator:** System.Drawing misst kleine, hinted Schrift schmaler, als sie gezeichnet wird. Der Generator vereinigt deshalb Messbox und tatsächliche Tinte (Details im Skript).

## Offene Punkte

- **Echte Screenshots:** Echte Bildschirme sind nicht getestet. Offen sind z. B. Browser-Subpixel-Rendering, Icons neben Text und Text auf Bildern.
- **Tempo der Erkennung** ist der wichtigste Hebel. Mehr CPU-Threads bringen nichts mehr (siehe Rec-Worker-Messung); Kandidaten sind:
  - NPU über QNN EP: Rec mit festen Breiten-Buckets.
  - Bessere int8-Kalibrierung; int8 halbiert auch den Speicherverkehr, der hier begrenzt.
  - Nur sichtbare bzw. ausgewählte Zeilen erkennen, wie oben beschrieben.
- **Kaltstart:** Laden bei leerem Dateicache (nach dem Booten) ist nicht gemessen. 13 MB Modelle plus 20 MB DLL sollten aber unkritisch sein.
- **Mehrere Monitore / 4K:** `max_side` sollte dann aus der DPI-Skalierung abgeleitet werden statt fest 2560 zu sein.

## Ausführen

```powershell
# Modelle (einmalig, nach models\ocr\, gitignored)
foreach ($r in 'PP-OCRv5_mobile_det_onnx','latin_PP-OCRv5_mobile_rec_onnx') {
  New-Item -ItemType Directory -Force "models\ocr\$r" | Out-Null
  foreach ($f in 'inference.onnx','inference.yml') {
    curl.exe -sL -o "models\ocr\$r\$f" "https://huggingface.co/PaddlePaddle/$r/resolve/main/$f" } }

cd spikes\ocr-paddle
cargo build --release
powershell -NoProfile -ExecutionPolicy Bypass -File tools\gen-testdata.ps1   # testdata\ui100, ui150, screen, scan_clean
bash tools/make-derived.sh                                                   # testdata\scan, testdata\crop

$E = ".\target\release\ocr-paddle.exe"
& $E run testdata\screen\screen150_dark.png --draw out\draw.png     # Text + Zeiten + RAM, Boxen einzeichnen
& $E eval testdata\ui100 testdata\ui150 testdata\screen testdata\scan_clean testdata\scan --worst 5 --draw-dir out\draw
& $E select testdata\screen\screen100_light.png --rect 280,300,900,300   # Auswahl-zuerst-Ablauf
& $E bench testdata\screen\screen100_light.png                    # eine JSON-Zeile (Laden, Zeiten, RAM-Schnappschüsse)
& $E matrix testdata\screen\screen150_dark.png --runs 3 --vary arena=1,shared,0   # Varianten in eigenen Prozessen
& $E dict                                                          # Wörterbuch prüfen (Umlaute, Klassen je --charset)
bash tools/bench-matrix.sh 3                                       # komplette Messreihe -> out\matrix.md
```

Alle Engine-Optionen stehen im Kopf von `src/bin/ocr-paddle.rs`; die Standardwerte entsprechen der Empfehlung.
Neu sind `--charset all|latin|de` (Standard `latin`) und `--high-qos 0|1` (Standard 0).
Pfade zu Modellen und ORT-DLL lassen sich mit `--models` bzw. `--ort` ändern; Standard ist relativ zum Repo.

## Code (für die Übernahme in die `ocr`-Crate)

| Datei | Inhalt | übernehmen? |
|---|---|---|
| `src/engine.rs` | `OcrEngine`-Trait, `TextLine`/`Word`/`Quad`, `ImageView` (RGB/BGRA, mit Stride) | ja |
| `src/paddle.rs` | `PaddleOcr`: Sessions, geteilte Arena, Streifen-Detektion, parallele Rec-Worker, `detect` / `recognize_boxes` / `recognize` | ja |
| `src/det.rs` | Eingabegröße, Streifenplanung, DB-Nachbearbeitung, Streifen-Zusammenführung | ja |
| `src/rec.rs` | Crops, Batching, CTC-Greedy, Wortboxen, Lesereihenfolge | ja |
| `src/geom.rs`, `src/imgops.rs`, `src/dict.rs` | Hülle/Min-Area-Rect/Homographie, Sampling und Normalisierung, Wörterbuch aus `inference.yml` | ja |
| `src/mem.rs` | `GetProcessMemoryInfo` | für Diagnose |
| `src/power.rs` | EcoQoS-Opt-out für den Arbeitsprozess (ohne messbaren Effekt im Test, schadet aber nicht) | optional |
| `src/eval.rs`, `src/synth.rs`, `src/bin/ocr-paddle.rs` | Auswertung, Scan-Simulation, CLI | nur Werkzeug |
| `tools/` | Testdaten-Generator, Korpus, Messreihe, Quantisierungs-Skripte (`quant/`, brauchen `onnx`, `onnxconverter-common`, `onnxruntime` in einem venv) | Werkzeug |

Der Kern hängt nur von `ort`, `anyhow` und `serde` ab. Das `image`-Crate braucht nur die CLI bzw. die Werkzeugmodule und kann in der echten Crate hinter ein Feature.
