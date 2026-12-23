# Prototyp 8: `photo-search` – Semantische Fotosuche und Verschlagwortung

Frage: Welcher lokale, frei lizenzierte Ansatz findet Fotos am besten über deutsche (und englische) Suchanfragen
wie „Hund am Strand“ und vergibt brauchbare Schlagwörter – zu Kosten, die eine Hintergrund-Indexierung auf diesem
Rechner verträgt? Gemessen in Rust mit ONNX Runtime; Python diente nur zum Aufbereiten der Daten, zum Quantisieren
und für eine Referenzprüfung der Bildvorverarbeitung.

## Kurzfazit

- **Empfehlung: SigLIP 2 B/16 (224 px) mit 4-Bit-Gewichten in beiden Türmen** (Apache-2.0, ~350 MB). Über
  3.600 Fotos findet eine deutsche Beschreibung ihr Foto in 69 % der Fälle auf Platz 1 und in 93 % unter den
  ersten 10 (Englisch 58 % / 88 %). Schlagwörter kommen zero-shot aus demselben Bildvektor und einem von Hand
  übersetzten deutschen Vokabular: mAP 0,85, als Ein-Wort-Suche im Mittel 5 von 10 Treffern geprüft richtig
  (untere Schranke). Die Werte decken sich mit Immichs veröffentlichten Messungen.
- **Die Quantisierung entscheidet**: Mit den verbreiteten int8-Exporten (dynamisch) fällt SigLIP 2 auf 30 % R@1;
  4 Bit (MatMulNBits) ist so gut wie fp32. Die 256k-Tokentabelle des Textturms als int8 spart 590 MB ohne
  Verlust. Text muss kleingeschrieben werden (sonst Deutsch 3 %).
- **Kosten**: 0,45 CPU-s je Foto; 10.000 Handyfotos im Hintergrund mit 2 Threads in ~40 min (8 Threads ~11 min,
  HEIC begrenzt dann auf ~35 min), danach ~0,3 s je neuem Foto. Indexieren ~120 MiB RAM, Anfrage 35–70 ms
  (Textturm ~300 MiB, 1,6 s Laden), Index ~1 KB je Foto.
- **Alternative für schwache Geräte: OpenCLIP XLM-R B/32 (MIT)**: 3× billiger beim Indexieren, auf Deutsch
  etwas schwächer (R@1 0,61–0,63 gegen 0,69), auf Englisch und bei Schlagwörtern deutlicher.
- **Nicht lohnend**: SigLIP 2 So400m (+4,6 Punkte R@1 nur auf Deutsch, 6–7× teurer, 871 MB), 256 px (kein
  Gewinn), **Bildbeschreibung (Florence-2) + EmbeddingGemma** (R@1 0,51 gegen 0,82 auf 1.000 Fotos, 15–18×
  teurer; als Fusion nur +2 Punkte). Fotos und Notizen teilen sich deshalb Datenbank, Abgleich und
  `index.search` (Filter `kind`), aber nicht den Vektorraum.
- **Windows-Schnittstellen** sind kein Ersatz: Image Description liefert nur englischen Text auf Copilot+-PCs,
  App Content Search braucht einen Freischalt-Token, die semantische Suche von Windows hat keine API.
- Ausgeschlossen wegen Lizenz (CC BY-NC): jina-clip-v2 und NLLB-CLIP.

## Messumgebung

- Snapdragon X Elite X1E80100 (12 Oryon-Kerne), 16 GB RAM, Windows 11 Pro 10.0.26300, am Netzteil.
- ONNX Runtime 1.32.0 (arm64, CPU) über `ort` 2.0.0-rc.15 mit `load-dynamic`, Sitzungsoptionen wie in
  embed-bench (`GraphOptimizationLevel::All`, kein Spinning, Arena an, Speichermuster aus). Rust 1.100, Release.
- Bilder über WIC (`windows` 0.101): Decoder → `IWICBitmapScaler` → RGB, so wie es die Laufzeit tun würde.
- RAM über `GetProcessMemoryInfo` (privat und Working Set, Spitzen alle 10 ms abgetastet), CPU-Zeit über
  `GetProcessTimes`, Fremdlast über `GetSystemTimes` (Anteil aller Kerne, den andere Prozesse belegten).
- **Der Rechner war zeitweise stark belastet** (Builds und Prototypen anderer Sitzungen, dazu die eigenen
  Auswertungen): Fremdlast 50–79 % während der Einbettungs- und Beschreibungsläufe. Die Qualitätszahlen hängen
  davon nicht ab. Die Tempo-Tabellen (`bench`) liefen danach einzeln bei 8–22 % Fremdlast; jede nennt ihren Wert.
  CPU-Sekunden je Foto sind robuster als Fotos/s.

## Kandidaten

| Ansatz | Modell | Lizenz | Dateien (wie gemessen) | Größe |
|---|---|---|---|---|
| Dual-Encoder | **SigLIP 2 B/16, 224 px** (`google/siglip2-base-patch16-224`, ONNX von onnx-community) | Apache-2.0 | Bild `vision_model_q4`, Text `text_model_q4` → Tokentabelle int8 (`text_model_q4g8`, selbst erzeugt) | 63 + 253 + 34 MB Tokenizer |
| Dual-Encoder | SigLIP 2 B/16, 256 px | Apache-2.0 | wie oben | 63 + 253 + 34 MB |
| Dual-Encoder | SigLIP 2 So400m/14, 224 px | Apache-2.0 | wie oben | 277 + 560 + 34 MB |
| Dual-Encoder | Multilingual OpenCLIP XLM-R Base + ViT-B/32 (`laion5b_s13b_b90k`, ONNX von Immich) | MIT | fp32 von Immich, selbst quantisiert (int8 dynamisch bzw. 4 Bit) | 88 + 247 + 17 MB (4 Bit) |
| Beschreibung → Text | Florence-2-base-ft (onnx-community) + EmbeddingGemma-300m q4 | MIT + Gemma Terms of Use | `vision_encoder_q4`, `embed_tokens_quantized`, `encoder_model_quantized`, `decoder_model_merged_q4`; Gemma `model_q4` wie in embed-bench | 231 MB + 208 MB |

Ausgeschlossen wegen Lizenz (CC BY-NC 4.0, nicht kommerziell): **jina-clip-v2** (stark mehrsprachig, 89 Sprachen)
und **NLLB-CLIP** (laut Immich-Tabelle auf Deutsch gut). Nicht betrachtet: die großen Bildbeschreiber
(Qwen2.5-VL, SmolVLM, Moondream; ≥ 0,5 Mrd. Parameter, mehrere Sekunden je Bild auf der CPU) und OpenAI-CLIP
(nur Englisch).

SigLIP 2 ist mehrsprachig trainiert (WebLI, Gemma-Tokenizer mit 256k Tokens); OpenCLIP XLM-R hat einen
mehrsprachigen Text-Encoder (XLM-RoBERTa) auf LAION-5B. Beide liefern einen Bild- und einen Textvektor im selben
Raum; die Ähnlichkeit ist das Skalarprodukt der normierten Vektoren. Die Bildvorverarbeitung folgt jeweils der
Vorlage: SigLIP 2 staucht auf 224×224 (Mittelwert/Std 0,5), OpenCLIP skaliert die kurze Seite auf 224 und schneidet
die Mitte aus (CLIP-Mittelwerte). SigLIP 2 erwartet **kleingeschriebenen** Text, auf genau 64 Tokens aufgefüllt
(es nimmt die letzte Position); die OpenCLIP-Datei von Immich nimmt genau `[1, 77]` als int32.

## Testdaten

Öffentliche Daten, keine Dateien des Nutzers:

- **Crossmodal-3600 (XM3600)**, Google: 3.600 Fotos aus Open Images (Flickr, CC BY 2.0, Bildnachweise in
  `image_attributions.csv`) mit Bildbeschreibungen in 36 Sprachen (CC BY 4.0), von Muttersprachlern geschrieben.
  Genutzt: **8.643 deutsche und 7.200 englische Beschreibungen**. Die Fotos liegen bereits aufrecht und mit
  ≤ 640 px vor; für den Prototyp auf ≤ 512 px verkleinert (PIL, Lanczos, JPEG-Qualität 90; 207 MB).
- **Suche (Recall@k, MRR@10):** Jede Beschreibung ist eine Anfrage, gesucht wird unter allen 3.600 Fotos, richtig
  ist genau ihr Foto (Gleichstände zählen gegen das Foto). Die Beschreibungen sind ausführlicher als typische
  Suchanfragen (z. B. „Nahaufnahme, ein Staffordshire Bull Terrier und ein Berner Sennenhund stehen am
  Steinstrand und schauen in die Kamera“); kurze Anfragen deckt die Verschlagwortung ab (ein Schlagwort = eine
  Ein-Wort-Suche). Die deutschen Beschreibungen sind länger als die englischen (im Mittel 11,2 gegen 9,4 Wörter)
  und damit eindeutiger; deshalb liegen die englischen Werte bei allen Modellen niedriger. Vergleichen lassen sich
  die Modelle je Sprache, nicht die Sprachen untereinander.
- **Schlagwörter:** Open Images V7, von Menschen geprüfte Bild-Labels (ja/nein) für dieselben Fotos, aus den
  Dateien für train/validation/test (die train-Datei mit 58,8 Mio. Zeilen wurde nur durchgestreamt und gefiltert).
  Geprüfte Labels gibt es für 2.584 der 3.600 Fotos (test 1.399 Fotos / 21.907 Urteile, validation 456 / 6.623,
  train 729 / nur 1.222); 19.052 der 29.752 Urteile sind „ja“. Bewertet werden die **1.869 Fotos mit mindestens
  5 geprüften Labels**.
- **Deutsches Vokabular (239 Schlagwörter):** alle Labels mit mindestens 10 geprüften Positiven unter den
  XM3600-Fotos (313), ohne abstrakte oder mehrdeutige Labels (z. B. „Multimedia“, „Property“, „Font“,
  „Temple (Body Part)“, „Ancient history“) und ohne Dubletten, die auf Deutsch zusammenfallen (Ocean/Sea → „Meer“,
  Antique/Vintage/Classic car → „Oldtimer“, Airplane/Aircraft/Airliner/Fixed-wing aircraft → „Flugzeug“,
  Monochrome/Black-and-white → „Schwarzweiß“, feine Autoklassen wie „Executive car“). Von Hand übersetzt, ein
  deutsches Wort je Label, wie ein Nutzer es tippen würde (`scripts/vocab.tsv`, mit englischem Namen).
- **Maße:**
  - *mAP* wie bei Open Images: je Schlagwort die Average Precision über die Fotos, für die es ein Urteil gibt
    (ja oder nein); die „nein“-Urteile sind meist Fälle, die ein Klassifikator vorgeschlagen hatte, also schwer.
  - *P@10 (Suche):* das Schlagwort als Suchanfrage, Anteil geprüfter Treffer unter den ersten 10 der 1.869 Fotos.
    Ungeprüfte Treffer zählen als falsch – eine **untere Schranke** (Open Images ist nicht vollständig geprüft).
  - *P@5 / R@5 je Foto:* die 5 besten Schlagwörter eines Fotos; P@5 zählt ungeprüfte als falsch (untere Schranke),
    „geprüft“ zählt nur Schlagwörter mit Urteil. R@5 = Anteil der positiven Vokabular-Labels des Fotos unter den 5.

## Qualität: Dual-Encoder

Alle 3.600 Fotos als Galerie; Suche mit 8.643 deutschen bzw. 7.200 englischen Beschreibungen; Schlagwörter auf
den 1.869 gut geprüften Fotos, je Sprache Mittel aus zwei Vorlagen („{tag}“ und „ein Foto von {tag}“ bzw.
„a photo of {tag}“). Bildvektoren als int8 gespeichert (je Vektor skaliert); das ändert keinen Wert um mehr als
0,003 (Spalten „int8“ in `out/eval/*.json`).

| Modell (Bild / Text) | de R@1 | de R@5 | de R@10 | de MRR@10 | en R@1 | en R@10 | en MRR@10 | Tags de mAP | de P@10 (Suche) | en mAP | en P@10 |
|---|---|---|---|---|---|---|---|---|---|---|---|
| **SigLIP 2 B/16-224, 4 Bit / 4 Bit + Tabelle int8** | **0,686** | **0,890** | **0,933** | **0,774** | **0,577** | **0,882** | **0,679** | **0,848** | **0,506** | 0,856 | **0,591** |
| SigLIP 2 B/16-224, 4 Bit / 4 Bit (Tabelle fp32) | 0,692 | 0,893 | 0,937 | 0,778 | 0,576 | 0,880 | 0,678 | 0,848 | 0,510 | 0,855 | 0,587 |
| SigLIP 2 B/16-224, fp32 / int8 dynamisch | 0,483 | 0,724 | 0,794 | 0,584 | 0,559 | 0,874 | 0,664 | 0,843 | 0,409 | 0,864 | 0,590 |
| SigLIP 2 B/16-224, 4 Bit / int8 dynamisch | 0,481 | 0,722 | 0,793 | 0,583 | 0,546 | 0,866 | 0,652 | 0,843 | 0,421 | 0,860 | 0,596 |
| SigLIP 2 B/16-224, int8 / int8 dynamisch | 0,301 | 0,525 | 0,619 | 0,397 | 0,326 | 0,676 | 0,434 | 0,830 | 0,382 | 0,845 | 0,529 |
| SigLIP 2 B/16-224, int8 / int8, Text **nicht** kleingeschrieben | 0,026 | 0,074 | 0,110 | 0,047 | 0,280 | 0,617 | 0,382 | 0,765 | 0,054 | 0,845 | 0,522 |
| SigLIP 2 B/16-256, 4 Bit / 4 Bit + Tabelle int8 | 0,688 | 0,887 | 0,934 | 0,774 | 0,573 | 0,885 | 0,678 | 0,850 | 0,498 | 0,857 | 0,579 |
| OpenCLIP XLM-R B/32, fp32 / fp32 | 0,631 | 0,872 | 0,920 | 0,733 | 0,487 | 0,841 | 0,603 | 0,825 | 0,483 | 0,833 | 0,549 |
| OpenCLIP XLM-R B/32, int8 / int8 (selbst, je Kanal) | 0,617 | 0,863 | 0,919 | 0,722 | 0,481 | 0,837 | 0,597 | 0,822 | 0,460 | 0,830 | 0,537 |
| OpenCLIP XLM-R B/32, 4 Bit / 4 Bit + Tabelle int8 (selbst) | 0,607 | 0,859 | 0,915 | 0,714 | 0,466 | 0,832 | 0,586 | 0,825 | 0,472 | 0,833 | 0,543 |

- **Die Quantisierung entscheidet mehr als die Modellwahl.** Die `*_quantized`-Exporte von onnx-community sind
  *dynamisch* quantisiert: Gewichte int8, und auch die Aktivierungen werden zur Laufzeit je Tensor auf int8
  gerundet. Das verträgt SigLIP 2 nicht – im Bildturm (R@1 de 0,30 statt 0,48) und noch einmal im Textturm
  (0,48 statt 0,69). Die `*_q4`-Exporte (MatMulNBits: 4-Bit-Gewichte in Blöcken zu 32, Aktivierungen fp32) liegen
  dagegen auf fp32-Niveau (Bildturm 4 Bit gegen fp32: 0,481 gegen 0,483 bei gleichem Textturm). Dieselbe Lehre wie
  in embed-bench: auf der CPU 4 Bit statt int8. XLM-R verträgt int8 besser: Die eigene dynamische Quantisierung
  je Kanal kostet dort nur 0,014 R@1, 4 Bit 0,024.
- **Der Textturm braucht die große Tokentabelle nicht in fp32.** `text_model_q4` ist 843 MB groß, weil die Tabelle
  mit 256.000 × 768 Einträgen fp32 bleibt. Als int8 (`quantize_q4.py gather8`, nur die Gather-Gewichte, je
  Kanal) sind es 253 MB bei praktisch gleicher Qualität (R@1 de 0,686 statt 0,692, MRR 0,774 statt 0,778).
- **Kleinschreibung ist Pflicht.** SigLIP 2 wurde auf kleingeschriebenem Text trainiert (`do_lower_case` in der
  Tokenizer-Konfiguration, der Tokenizer selbst tut es aber nicht). Ohne Kleinschreibung fällt Deutsch auf 0,03 –
  deutsche Substantive sind großgeschrieben und werden dann zu fremden Tokens. Englisch verliert nur 0,05.
- **SigLIP 2 ist auf Deutsch vorn** (R@1 0,69 gegen 0,63 bei XLM-R in fp32, R@10 0,93 gegen 0,92), auf Englisch
  und bei Schlagwörtern deutlicher (P@10 als Ein-Wort-Suche 0,51 gegen 0,48 bzw. 0,59 gegen 0,55).
- **Gegenprobe:** Immich veröffentlicht für dieselben Modelle den Mittelwert aus R@1, R@5 und R@10 auf XM3600
  (Deutsch zusätzlich gemittelt mit XTD-10): SigLIP 2 B/16 84,3, XLM-R B/32 78,4. Hier: 83,6 bzw. 80,8 (fp32).
  Die Pipeline in Rust (WIC, Tokenizer, Pooling) ist also richtig.
- **Schlagwörter:** mAP 0,85 auf Deutsch, kaum schlechter als auf Englisch (0,86) – das von Hand übersetzte
  Vokabular funktioniert. Als Suchanfrage liefert ein deutsches Schlagwort unter den ersten 10 Fotos im Mittel
  5 geprüfte Treffer (die anderen sind oft richtig, aber ungeprüft). „ein Foto von …“ hilft bei der
  Ein-Wort-Suche nicht (P@10 0,48 gegen 0,51), bei den Schlagwörtern je Foto etwas (R@10 0,55 gegen 0,53); das
  Mittel beider Vorlagen ist insgesamt am besten. Zentrieren je Schlagwort (Mittelwert abziehen) hilft nicht.
- **Feste Schwelle statt Top-k:** Ein Foto mit einem Motiv braucht zwei Schlagwörter, eine Marktszene zehn.
  Mit einer festen Kosinus-Schwelle (SigLIP 2 B/16, deutsches Vokabular, Mittel der Vorlagen):

  | Kosinus ≥ | Schlagwörter je Foto | richtig (unter den geprüften) | Recall |
  |---|---|---|---|
  | 0,063 | 20,0 | 0,78 | 0,59 |
  | 0,075 | 8,9 | 0,83 | 0,44 |
  | 0,086 | 3,8 | 0,88 | 0,29 |
  | 0,097 | 1,5 | 0,91 | 0,16 |

  Grundrate der geprüften Labels: 0,66 „ja“ (die „nein“-Urteile sind schwere Fälle). Vorschlag: ab 0,08
  speichern, höchstens 10, mit Wert; anzeigen ab 0,09. Die Schwellen gelten nur für dieses Modell und Vokabular.

### Kurze Anfragen

`demo` zeigt die besten Treffer für kurze deutsche Anfragen (`out/demo/`, SigLIP 2 B/16). Bei „Katze“,
„Fahrrad“, „altes Auto“, „rotes Auto“, „Essen auf einem Teller“, „Sonnenuntergang am Meer“ und „Kinder spielen“
passen die ersten drei Treffer, bei „Kirche“ und „Menschen vor einem Tempel“ zwei, bei „Markt mit Obst“ und
„Hochzeit“ einer (viel mehr passende Fotos gibt es in XM3600 nicht). Kombinationen aus zwei Begriffen sind
schwächer: Das einzige Foto mit Hunden an einem (Stein-)Strand steht für „Hund am Strand“ auf Platz 5, für
„dog on a beach“ auf Platz 3; davor kommen Strände ohne Hund und Hunde ohne Strand. In einer echten Sammlung
mit vielen Hunde- und Strandfotos ist das weniger auffällig, bleibt aber die typische Schwäche von Dual-Encodern.

## Qualität: größere Modelle und Beschreibung → Texteinbettung

Florence-2-base-ft beschreibt jedes Foto (englisch, greedy), EmbeddingGemma bettet die Beschreibung als Dokument
ein, die Anfrage als Query (`task: search result | query: …`). Damit landen Fotos im selben Vektorraum wie Notizen.
Diese Wege und SigLIP 2 So400m sind teuer; gemessen deshalb auf den ersten 1.000 Fotos (Galerie 1.000,
2.571 deutsche / 2.000 englische Anfragen), alle Dual-Encoder zum Vergleich auf derselben Galerie. Die Werte
liegen höher als oben, weil weniger Fotos zur Auswahl stehen.

| System (Galerie 1.000) | de R@1 | de R@5 | de R@10 | de MRR@10 | en R@1 | en R@10 | en MRR@10 |
|---|---|---|---|---|---|---|---|
| **SigLIP 2 B/16-224** (4 Bit + Tabelle int8) | **0,824** | **0,964** | **0,983** | **0,885** | **0,738** | **0,968** | **0,819** |
| SigLIP 2 So400m/14-224 (4 Bit + Tabelle int8) | 0,870 | 0,977 | 0,990 | 0,916 | 0,742 | 0,964 | 0,822 |
| SigLIP 2 B/16-256 (4 Bit + Tabelle int8) | 0,817 | 0,966 | 0,982 | 0,879 | 0,733 | 0,966 | 0,818 |
| OpenCLIP XLM-R B/32 (int8) | 0,786 | 0,952 | 0,981 | 0,858 | 0,680 | 0,950 | 0,775 |
| Florence-2 „more detailed“ (Ø 41 Wörter) → Gemma | 0,507 | 0,773 | 0,849 | 0,621 | 0,464 | 0,821 | 0,578 |
| Florence-2 „caption“ (Ø 10 Wörter) → Gemma | 0,425 | 0,680 | 0,771 | 0,533 | 0,405 | 0,758 | 0,516 |
| Florence-2 „detailed“ (Ø 21 Wörter) → Gemma | 0,292 | 0,525 | 0,629 | 0,393 | 0,293 | 0,650 | 0,396 |
| Fusion SigLIP 2 (0,7) + „more detailed“ (0,3), z-normiert je Anfrage | **0,847** | **0,972** | **0,988** | **0,902** | **0,751** | **0,973** | **0,831** |

- **So400m** (400 Mio. Parameter im Bildturm statt 86 Mio.) bringt auf Deutsch +4,6 Punkte R@1 (0,870 gegen
  0,824), auf Englisch nichts (0,742 gegen 0,738); Schlagwörter gleichauf (mAP de 0,854 gegen 0,850, P@10
  0,37 gegen 0,38). Dafür 6–7× Rechenzeit je Foto (siehe *Tempo*) und 871 MB Download (Bildturm 277 MB,
  Textturm 560 MB). Höchstens als optionale Qualitätsstufe.
- **256 px** statt 224 px bringt nichts (R@1 de 0,817 gegen 0,824; auf allen 3.600 Fotos 0,688 gegen 0,686).
- Beschreibungen allein sind deutlich schlechter als SigLIP 2 (R@1 0,51 gegen 0,82): Sie lassen Details weg, die
  in den Anfragen stehen, und sind nur englisch (Gemma überbrückt die Sprache, verliert aber dabei).
  „detailed“ beginnt fast immer mit „In this image we can see …“ und ist am schwächsten.
- Florence-2 int8 gegen 4 Bit (Galerie 500, „more detailed“): de R@1 0,579 gegen 0,616 – auch hier ist 4 Bit
  besser, und schneller (Bildencoder 1,8 s statt ~2,5 s je Bild unter Last).
- **Fusion bringt wenig:** +2,3 Punkte R@1 auf Deutsch, +1,3 auf Englisch – für die 15- bis 18-fache
  CPU-Zeit je Foto (siehe *Tempo*). Nicht als Standard.
- Schlagwörter aus Beschreibungen (Gemma-Vektor des Schlagworts als Query gegen den Beschreibungsvektor, 696 gut
  geprüfte Fotos der Galerie): mAP de 0,859 gegen 0,850 bei SigLIP 2 – gleichauf –, aber als Ein-Wort-Suche
  schwächer (P@10 0,30 gegen 0,38).

## Tempo und Speicher

Befehl `bench`: ein Prozess je Lauf, Batch 1 (wie beim Indexieren im Hintergrund), 32 Fotos (So400m: 16) aus
XM3600 (≤ 512 px, Dekodieren daher nur 2–4 ms), Median je Foto. Danach wird der Bildturm entladen und der
Textturm geladen; 24 kurze Anfragen. Fremdlast meist 10–22 % (ein Lauf 51 %).

| Modell | Threads | Modell je Foto | CPU-s je Foto | RAM Bildturm (geladen / Spitze) | RAM Textturm (geladen / Spitze beim Laden) | Anfrage | Laden Text | Fremdlast |
|---|---|---|---|---|---|---|---|---|
| **SigLIP 2 B/16-224, 4 Bit** | 2 | **236 ms** | **0,43** | 90 / 120 MiB | 292 / 621 MiB | 68 ms | 1,6 s | 10 % |
| SigLIP 2 B/16-224, 4 Bit | 8 | 67 ms | 0,47 | 91 / 124 MiB | 298 / 599 MiB | 35 ms | 1,8 s | 11 % |
| SigLIP 2 B/16-224, 4 Bit, EcoQoS | 2 | 256 ms | 0,47 | 90 / 120 MiB | 319 / 598 MiB | 75 ms | 1,5 s | 14 % |
| SigLIP 2 B/16-224, int8 dynamisch (Bild) | 2 | 82 ms | 0,16 | 125 / 154 MiB | – | – | – | 51 % |
| SigLIP 2 B/16-256, 4 Bit | 2 | 337 ms | 0,64 | 91 / 121 MiB | 320 / 579 MiB | 69 ms | 1,5 s | 15 % |
| SigLIP 2 So400m/14-224, 4 Bit | 2 | 1.537 ms | 2,90 | 315 / 340 MiB | 609 / 965 MiB | 360 ms | 2,2 s | 21 % |
| SigLIP 2 So400m/14-224, 4 Bit | 8 | 449 ms | 3,21 | 315 / 345 MiB | 603 / 1.008 MiB | 131 ms | 3,3 s | 22 % |
| OpenCLIP XLM-R B/32, 4 Bit | 2 | 73 ms | 0,14 | 113 / 119 MiB | 528 / 769 MiB | 94 ms | 1,1 s | 22 % |
| OpenCLIP XLM-R B/32, 4 Bit | 8 | 21 ms | 0,13 | 114 / 123 MiB | 529 / 771 MiB | 26 ms | 0,9 s | 10 % |

Florence-2 (4 Bit, „more detailed“, Ø 40 Tokens) + EmbeddingGemma (`bench-caption`, 8 Fotos):

| Threads | je Foto | davon Bildencoder | davon Text erzeugen | Gemma | CPU-s je Foto | RAM Spitze | Fremdlast |
|---|---|---|---|---|---|---|---|
| 2 | 3,6 s | 3,06 s | 0,54 s | 52 ms | 6,96 | 991 MiB | 15 % |
| 8 | 1,3 s | 0,92 s | 0,30 s | 64 ms | 8,41 | 1.006 MiB | 8 % |

- **SigLIP 2 B/16 braucht ~0,45 CPU-s je Foto**, egal ob mit 2 oder 8 Threads; 8 Threads sind 3,5× schneller.
  EcoQoS kostet ~8 % Tempo. Der int8-Bildturm wäre 3× billiger, ist aber unbrauchbar (siehe *Qualität*).
- **XLM-R B/32 ist 3× billiger** (0,14 CPU-s): 32er- statt 16er-Bildkacheln, also 49 statt 196 Positionen.
- **So400m kostet 6–7×** so viel wie B/16 (2,9–3,2 CPU-s), Florence-2 + Gemma **15–18×** (7–8 CPU-s).
- **RAM:** Beim Indexieren ist nur der Bildturm geladen: ~120 MiB Spitze. Der Textturm von SigLIP 2 belegt
  ~300 MiB (bei XLM-R ~530 MiB, davon ~275 MiB Tokenizer laut embed-bench) und braucht beim Laden kurz
  ~600 MiB. Nach dem Entladen bleiben ~30 MiB (ONNX Runtime selbst).
- **Anfrage:** 35–70 ms bei SigLIP 2 B/16, dazu einmalig 1,5–1,8 s Laden (davon ~1 s Tokenizer). Die Laufzeit
  sollte den Textturm beim Öffnen der Suche vorladen und nach einigen Minuten ohne Anfrage entladen.

**Hochrechnung für 10.000 Handyfotos** (12 MP; Dekodieren mit TwoStage auf einem eigenen Thread, parallel zum
Modell: JPEG ~50 ms, HEIC ~0,2 s; es zählt das Langsamere):

| Modell | 2 Threads (Hintergrund) | 8 Threads | CPU-Zeit gesamt (JPEG / HEIC) |
|---|---|---|---|
| **SigLIP 2 B/16-224** | **~40 min** | ~11 min (HEIC ~35 min) | ~1,3 h / ~1,8 h |
| OpenCLIP XLM-R B/32 | ~12 min (HEIC ~35 min) | ~8 min (HEIC ~35 min) | ~0,5 h / ~0,9 h |
| SigLIP 2 So400m | ~4,3 h | ~1,3 h | ~8–9 h |
| Florence-2 + Gemma | ~10 h | ~3,7 h | ~20–24 h |

Danach kostet ein neues Foto ~0,3 s. Index: ~1 KB je Foto (siehe *Empfehlung*).

## Bilder laden: WIC, HEIC, RAW, Drehung

Befehl `wic` (`out/wic.json`), Testbilder aus `scripts/make_large.py` (12 und 48 MP, aus XM3600-Fotos
hochskaliert, plus eine HEIC-Datei, die WIC selbst kodiert hat). Zwei Läufe bei mäßiger Last, ein Thread:

| Datei | ganz dekodieren | → 224 px HighQualityCubic | → 224 px Fant | → 224 px TwoStage | → 768 px TwoStage |
|---|---|---|---|---|---|
| JPEG 12 MP (3,3–3,5 MB) | 97–101 ms | 112–116 ms | 45–46 ms | **50 ms** | 88–93 ms |
| JPEG 48 MP (12,9 MB) | 379 ms | 478 ms | 174 ms | **173 ms** | 226 ms |
| HEIC 12 MP (4,0 MB) | 416–516 ms | 305–371 ms | 155–794 ms | **184–231 ms** | 330–412 ms |

Unter der starken Last am Anfang des Prototyps war alles etwa doppelt so langsam (12 MP JPEG ganz: 182–217 ms).
HEIC schwankt zwischen den Läufen stark.

- **Decoder auf diesem Rechner** (`IWICImagingFactory::CreateComponentEnumerator`): BMP, GIF, ICO, JPEG, PNG,
  TIFF, DNG, JPEG XR, DDS, **HEIF/HEIC/AVIF** („Microsoft HEIF Decoder“), WebP, **RAW** („Microsoft Raw Image
  Decoder“: CR2, CR3, NEF, ARW, RAF, ORF, RW2, DNG u. v. m.) und JPEG XL. HEIC braucht zusätzlich die
  HEVC-Erweiterung aus dem Store (0,99 $ oder vom Hersteller vorinstalliert); ohne sie scheitert die Dekodierung
  – die Laufzeit muss das melden und die Datei überspringen, nicht abbrechen. RAW-Dateien dekodiert WIC über die
  Raw-Erweiterung (nicht gemessen). Die meisten Kameras legen ein JPEG in voller oder halber Größe bei, das für
  224 px reicht und viel billiger ist als die RAW-Entwicklung; ob der Raw-Decoder es über
  `IWICBitmapDecoder::GetPreview` herausgibt, ist nicht geprüft.
- **Skalieren:** Der Skalierer sitzt direkt auf dem Frame. Mit **Fant** nutzt der JPEG-Decoder die Verkleinerung
  im DCT-Bereich (dekodiert nur 1/2, 1/4 oder 1/8 der Auflösung) und ist 2,5–3× schneller als HighQualityCubic,
  das immer das volle Bild dekodiert. `Interp::TwoStage` nimmt Fant bis zur doppelten Zielgröße und dann
  HighQualityCubic auf 224 px: so schnell wie Fant und so genau wie HighQualityCubic (siehe Parität).
- **Drehung:** WIC wendet die EXIF-Ausrichtung **nicht** an (`orient6.jpg` kommt mit 480×640 und Ausrichtung 6
  liegend an). Die Laufzeit liest `/app1/ifd/{ushort=274}` (JPEG) bzw. `System.Photo.Orientation` und dreht mit
  `IWICBitmapFlipRotator`, sonst liegen die Hochformatfotos vieler Handys auf der Seite.
- **Parität zur Python-Vorverarbeitung** (`parity` + `scripts/reference.py`, 24 Bilder, Bildturm 4 Bit, PIL
  bilinear wie im Hugging-Face-Prozessor als Referenz): Kosinus der Bildvektoren im Mittel 0,993 (Minimum 0,978)
  mit HighQualityCubic und mit TwoStage, 0,986 mit Fant, 0,973 mit WIC-linear. Die Vorverarbeitung in Rust stimmt;
  die Reste kommen vom Filter. (Mit dem dynamischen int8-Bildturm waren es nur 0,97–0,98 – auch hier rauscht int8.)
- **TwoStage ändert die Suchqualität nicht:** alle 3.600 Fotos damit eingebettet, R@1 de 0,686 / en 0,577 wie mit
  HighQualityCubic. (Die Testfotos haben nur 512 px; bei 12-MP-Fotos verkleinert der Fant-Schritt stärker, der
  letzte Schritt bleibt aber derselbe.)
- Bei echten Handyfotos kostet das Dekodieren so viel wie das Modell selbst (siehe *Tempo*). Das
  EXIF-Vorschaubild (meist 160×120) ist für 224 px zu klein; Fant bzw. TwoStage ist der richtige Hebel.

## Text in Fotos (OCR)

Nicht gemessen, nur bewertet. Die Dual-Encoder lesen Text in Fotos nur grob (Schilder, große Aufschriften).
Für Screenshots, Dokumentfotos, Kassenzettel und Whiteboards ist die vorhandene PP-OCR-Pipeline der Laufzeit
die richtige Ergänzung:

- Wann: nur für Bilder, die nach Text aussehen. Vorfilter: der Textdetektor allein (ohne die teure Erkennung)
  oder, kostenlos, die Zero-Shot-Wertung des Bildvektors gegen „Screenshot“, „Dokument“, „Text“.
  Screenshots erkennt man auch am Ordner (`Bilder\Screenshots`) und an fehlenden EXIF-Kameradaten.
- Was speichern: den erkannten Text als normalen Text-Chunk im selben Index (`kind = "photo_text"`), eingebettet
  mit EmbeddingGemma und im FTS5-Stichwortindex. Damit findet „WLAN-Passwort“ das Foto vom Router-Aufkleber.
- Kosten: nur für Text-Bilder, also einen Bruchteil der Sammlung; je Bild 0,6–3,6 s je nach Textmenge
  (Messwerte der Laufzeit aus `PLAN.md`).

## Windows-Schnittstellen

Recherchiert, nicht programmiert (Stand Dezember 2026):

- **Image Description** (`Microsoft.Windows.AI.Imaging.ImageDescriptionGenerator`, Windows App SDK): erzeugt
  Bildbeschreibungen auf der NPU. Nur auf Copilot+-PCs, braucht Paket-Identität, die Fähigkeit `systemAIModels`
  und Windows ab Build 26200.7309; kein Freischalt-Token nötig. Für Englisch optimiert, mit Inhaltsfilter.
  Liefert nur Text – **keine Vektoren und keine Schlagwörter**. Als Ersatz für Florence-2 denkbar (kostenlos auf
  der NPU), aber nicht als Suchmodell.
- **App Content Search** (`AppContentIndexer`, seit Windows App SDK 2.5.1 stabil): ein semantischer Index für
  Text und Bilder, auch Text→Bild-Anfragen. Aber ein *Limited Access Feature* (Token von Microsoft nötig),
  semantische Treffer nur auf NPU-Geräten, Sprache standardmäßig en-us, Deutsch nicht dokumentiert; Microsoft
  rät ab, persönliche Daten damit zu indexieren.
- **Semantische Suche von Windows** (Explorer und Taskleiste auf Copilot+-PCs): kann Deutsch, aber nur JPG, PNG,
  GIF, BMP und ICO (kein HEIC), und hat keine Programmierschnittstelle (abgesehen vom MCP-Dateikonnektor in der
  Vorschau). Nicht nutzbar.
- Eigenständige Windows-App-SDK-Apps laufen nicht aus Ordnern unter `C:\Users`; für die Laufzeit (die per
  Benutzer installiert wird) wäre das ein Umbau.

Ergebnis: **Eigene Modelle sind der Hauptweg.** Windows bietet höchstens einen optionalen Beschreiber auf der NPU.

## Empfehlung

**Standard: SigLIP 2 B/16 (224 px), beide Türme 4 Bit, Tokentabelle int8** – Apache-2.0, ein Modul
„Fotosuche“ in der Laufzeit mit ~350 MB Download (Bildturm 63 MB, Textturm 253 MB, Tokenizer 34 MB). Beste
Qualität auf Deutsch und Englisch unter den freien Modellen, Suche und Schlagwörter aus einem Vektor.

- Die beiden Dateien selbst erzeugen und auf einem eigenen Release (mit SHA-256) ablegen: `vision_model_q4.onnx`
  von onnx-community unverändert, `text_model_q4g8.onnx` mit `scripts/quantize_q4.py gather8` aus
  `text_model_q4.onnx`. Nie die `*_quantized`/`*_int8`-Exporte nehmen.
- Text immer kleinschreiben, auf 64 Tokens auffüllen (Pad-ID 0), letzte Position (`pooler_output`) nehmen.
- Bild: WIC, `TwoStage` (Fant auf doppelte Größe, dann HighQualityCubic) auf 224×224 gestaucht, EXIF-Drehung selbst.
- **Alternative für schwache Geräte: OpenCLIP XLM-R B/32 (MIT)**, 4 Bit (~350 MB, davon 247 MB Textturm). Auf
  Deutsch nur wenig schlechter (R@1 0,61 mit 4 Bit, 0,62 mit int8 je Kanal, 0,63 in fp32, gegen 0,69), auf
  Englisch und bei Schlagwörtern deutlicher; der Bildturm kostet ein Drittel (0,14 statt 0,45 CPU-s je Foto).
  Die Dateien von Immich sind fp32 mit fester Batchgröße 1; selbst quantisieren (`quantize_q4.py`).
- **Nicht** als Standard: SigLIP 2 B/16-256 (gleiche Qualität, ~50 % teurer), So400m (+4,6 Punkte R@1 nur auf
  Deutsch, 6–7× so teuer, 871 MB), Florence-2 + Gemma (schlechter und 15–18× teurer; höchstens als optionale
  Bildbeschreibung zum Anzeigen oder für den Assistenten, nicht für die Suche).

### Indexieren

Wie bei den Notizen (`PLAN.md`, „Semantische Suche“): kein dauerhafter Wächter. Die Aufgabe der
Aufgabenplanung startet die Laufzeit alle 15 min, liest nur die Verzeichniseinträge der freigegebenen
Fotoordner (Größe, Änderungszeit) und bettet Neues gebündelt ein – **nur am Netzteil**, EcoQoS, 2 Threads,
fortsetzbar, neueste Fotos zuerst (damit ein halb fertiger Index schon die Fotos findet, die man am ehesten sucht).
Erstaufbau für 10.000 Handyfotos: ~40 min mit 2 Threads (Bildturm ~0,24 s je Foto, Dekodieren parallel),
~1,3 h CPU-Zeit. Danach kostet ein neues Foto ~0,3 s.

- Nur der Bildturm wird zum Indexieren geladen (~90 MiB, Spitze ~120 MiB); der Textturm nur für Anfragen.
- Überspringen: Dateien < 64 px Kantenlänge, Codecs, die fehlen (HEIC ohne HEVC-Erweiterung) – mit Grund im
  Status, damit die Verwaltung „1.234 HEIC-Fotos brauchen die HEVC-Erweiterung“ anzeigen kann.
- Fotos liest die Laufzeit nur lesend: Die freigegebenen Fotoordner kommen als **read-only**-Wurzeln in
  **fsguard** (Deny-by-default, wie für alle Dateizugriffe der Projekte vorgesehen), mit Deny-Mustern für
  `.git`, Schlüssel- und Secret-Dateien; schreiben darf das Modul nur in seinen Indexordner unter
  `%LOCALAPPDATA%\Emberwick\index\` (`create` + `modify`). Schlagwörter werden **nicht** in die Fotos
  geschrieben (keine Änderung an Nutzerdateien); ein späteres Opt-in könnte sie als `System.Keywords` setzen.
  Der Prototyp selbst nutzt fsguard nicht: Er liest nur seine eigenen Testdaten und ist Wegwerfcode.

### Gemeinsamer Index und API

Fotos und Notizen liegen in **verschiedenen Vektorräumen** (SigLIP 2 gegen EmbeddingGemma); ein gemeinsamer Raum
ginge nur über Beschreibungen, und die sind deutlich schlechter (siehe oben). Gemeinsam sind deshalb Datenbank,
Abgleich und API, nicht der Vektor:

- Dieselbe SQLite-Datenbank je Ordner, Tabelle der Einträge mit `kind` (`note`, `photo`, `photo_text` für OCR) und
  `model` (Modell-ID, damit ein Modellwechsel gezielt neu einbettet); die Vektoren je Modell in eigenen Spalten
  bzw. Tabellen. FTS5 enthält Notiztext, OCR-Text und die Schlagwörter (deutsch und englisch), sodass auch der
  Stichwortmodus Fotos findet.
- `index.search` bekommt `kind` als Filter (`["photo"]`, `["note"]` oder beides). Die Laufzeit bettet die Anfrage
  mit jedem nötigen Textmodell ein (Gemma und SigLIP-Text, parallel ~35–70 ms je Modell) und sucht je Art. Gemischte
  Listen: Werte je Art z-normieren (wie in `fuse`) und zusammenführen, oder – einfacher für die Oberfläche –
  getrennte Gruppen „Notizen“ und „Fotos“ zurückgeben.
- Zusätzlich `photos.tags` (Schlagwörter eines Fotos) und `photos.similar` (Bild → Bild, der gespeicherte Vektor
  als Anfrage, kostenlos).

### Was je Foto gespeichert wird

| Feld | Größe |
|---|---|
| Pfad, Größe, Änderungszeit, Breite/Höhe, Aufnahmedatum (EXIF) | ~150 B |
| Bildvektor int8, 768 Dim. + Skalierung (f32) | 772 B |
| Schlagwörter: bis zu 10 Vokabular-IDs mit Wert (u16 + u8) | ≤ 30 B |
| optional OCR-Text (nur Text-Bilder) | variabel |

Etwa **1 KB je Foto**: 10.000 Fotos ≈ 10 MB, 100.000 ≈ 100 MB. Brute-Force-Suche über 100.000 int8-Vektoren
dauert nach embed-bench ~3 ms. Vorschaubilder speichert der Index nicht (die liefert der Thumbnail-Cache von
Windows). Die Schlagwort-Vektoren (Vokabular × Sprachen × Vorlagen) rechnet die Laufzeit einmal nach der
Installation und speichert sie (239 × 2 × 768 int8 ≈ 0,4 MB).

## Grenzen

- XM3600 sind vielfältige Reisefotos von Flickr, keine typische Handygalerie (Kinder, Haustiere, Screenshots,
  Dokumente, Essen, viele fast gleiche Fotos). Die Rangfolge der Modelle dürfte halten, die absoluten Werte nicht.
- Die Anfragen sind ganze Beschreibungen; kurze Anfragen sind nur über die Schlagwörter (Ein-Wort-Suche) und
  einige Beispiele geprüft. Kombinationen („Hund am Strand“) sind schwächer als einzelne Begriffe.
- **Personen** findet keines der Modelle namentlich („Mama“, „Paul“): Dafür bräuchte es Gesichtserkennung mit
  Gruppen, die der Nutzer benennt – ein eigenes, datenschutzsensibles Modul, hier nicht betrachtet.
- Orte („Urlaub in Rom“) und Zeiten („letzten Sommer“) kommen aus EXIF (GPS, Datum), nicht aus dem Bild; eine
  Anfrage müsste dafür zerlegt werden (z. B. vom Assistenten).
- Open Images ist nicht vollständig geprüft: P@10 und P@5 sind untere Schranken; das Vokabular (239 Wörter)
  ist auf die Testdaten zugeschnitten und muss für das Produkt erweitert werden (Open Images hat ~20.000 Klassen;
  ein paar Hundert alltägliche, von Hand übersetzt, reichen).
- Die Tempo-Tabellen liefen bei 8–22 % Fremdlast (ein Lauf 51 %), die Einbettungs- und Beschreibungsläufe
  bei 50–79 %; auf einem ruhigen Rechner ist alles etwas schneller. Die Qualität ist davon unabhängig.
- Florence-2 beschreibt nur englisch; seine Werte hängen an Gemma als Brücke.

## Nachmachen

```
# Daten (Python nur zum Aufbereiten): XM3600-Bilder und -Beschreibungen, Open-Images-Labels
python -I scripts/prepare_data.py images|captions|labels ...
# Modelle (models.tsv) und eigene Quantisierungen
MODELS_DIR=... bash scripts/download-models.sh [dir]
python -I scripts/quantize_q4.py gather8 text_model_q4.onnx text_model_q4g8.onnx
python -I scripts/quantize_q4.py q4 visual_fp32.onnx visual_q4.onnx        # XLM-R, ebenso textual,
python -I scripts/quantize_q4.py gather8 textual_q4.onnx textual_q4g8.onnx  # dann dessen Tokentabelle
# Rust
cargo build --release -j 4
photo-search embed --model siglip2-b16-224-q4g8          # Bildvektoren aller Fotos
photo-search eval  --model siglip2-b16-224-q4g8 [--subset 1000] [--text FILE] [--lower 0|1]
photo-search caption --task caption,detailed,more --limit 1000 --vision vision_encoder_q4.onnx --decoder decoder_model_merged_q4.onnx --name q4-
photo-search eval-captions --name q4-more --subset 1000
photo-search fuse --a siglip2-b16-224-q4g8-sub1000 --b cap-q4-more-sub1000 --subset 1000
photo-search bench --model siglip2-b16-224-q4g8 --threads 2 [--eco 1]
photo-search bench-caption --threads 2 --task more --vision vision_encoder_q4.onnx --decoder decoder_model_merged_q4.onnx
photo-search wic | parity | demo
python -I scripts/summarize.py <out>                      # Tabellen
```

Daten, Modelle und Ergebnisse liegen außerhalb des Repos unter `spikes/photo-search/{testdata,models,out}` im
Haupt-Checkout (`.gitignore`).
