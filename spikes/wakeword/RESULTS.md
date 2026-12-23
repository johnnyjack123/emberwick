# Prototyp 6: `wakeword` – lokales Weckwort („Hey …“) und „nur meine Stimme“

## Kurzfazit

- **Ein lokales Weckwort geht und ist billig.** openWakeWord in Rust (`ort`, wie die App) erkennt „Hey Jarvis“ bei
  deutschen und englischen Stimmen zu **97 %** – auch mit Störgeräusch, Hall und direkt angehängtem Befehl –, ~60 ms
  nach dem Wort. In **5 h deutscher Sprache eine Fehlauslösung** (0,2 / h; mit Silero-Gate oder Schwelle 0,8 keine),
  bei 40 min Geräusch keine. Kosten mit Silero-Gate: **2–5 % eines Kerns (0,2–0,4 % des Rechners), ~27 MB RAM** in
  einem eigenen Prozess. Nichts verlässt das Gerät; Windows zeigt dabei dauerhaft das Mikrofon-Symbol.
- **Aber das Wort muss passen.** Ein englisches Wort muss englisch ausgesprochen werden (deutsch gelesenes „Jarvis“:
  11–29 %), und die vortrainierten Wörter sind nur nicht-kommerziell lizenziert (CC BY-NC-SA). Ein eigenes Wort
  („Hey Pilo“) im Spike-Maßstab (50 min CPU, 2 GB) ist **nicht gut genug** (16 Fehlauslösungen pro Stunde Sprache,
  120 pro Stunde Geräusch). Ein Produktwort braucht die volle openWakeWord-Pipeline auf einer GPU (~1 h, 20–40 GB
  vorübergehend) und danach eine Prüfung mit diesem Spike.
- **KWS mit offenem Vokabular** (sherpa-onnx, ohne Training) läuft in Rust ohne Clang, hat aber kein deutsches Modell
  und ist zu taub (35–46 %). Verworfen.
- **„Nur meine Stimme“ geht als Komfortfilter, nicht als Sicherheit.** Sprecher-Embedding (CAM++, Apache 2.0, 30 MB,
  ~0,1 s pro Prüfung, nur nach einer Auslösung): **EER 5 % mit 1 s Audio, 2 % mit 3 s**. Den Fernseher oder
  Mitbewohner filtert das meistens weg; eine Aufnahme oder ein Stimmklon kommt durch. openWakeWords eigener
  „Verifier“ taugt dafür nicht (EER 18 %).
- **Empfehlung:** optionales Laufzeit-Modul (eigener Prozess, Silero-Gate, nur in entsperrter Sitzung, Pause bei
  Anrufen, optional nur am Netzteil), Sprecherprüfung in der Pille, Produktwort mit der vollen Pipeline trainieren.
- **Nachtrag: frei wählbares Weckwort ohne Training geht** (Abschnitt „Frei wählbares Weckwort“ unten). Zwei Wege:
  - Phrase 3× einsprechen (Vorlagen + DTW auf dem openWakeWord-Merkmalteil): 96–98 % für die eigene Stimme bei
    ≤ 0,2 Fehlauslösungen / h, Kosten wie openWakeWord, nur synthetische Stimmen geprüft.
  - Nur eintippen (Lautmodell ZIPA + Keyword-Spotting): 69–91 %, ~140 MB, ~0,4 s Latenz.

  Ein Produktwort zu trainieren ist damit nicht mehr nötig.

## Was getestet wurde

| Baustein | Modell | Größe | Lizenz |
|---|---|---|---|
| openWakeWord (Merkmale, für alle Wörter gleich) | `melspectrogram.onnx` + `embedding_model.onnx` | 1,1 + 1,3 MB | Embedding aus Googles `speech_embedding` (Apache 2.0); openWakeWord nennt für alle mitgelieferten Modelle pauschal CC BY-NC-SA 4.0 → vor Weitergabe klären |
| openWakeWord (Wort) | `hey_jarvis_v0.1.onnx` (vortrainiert; Englisch) | 1,3 MB | **CC BY-NC-SA 4.0** (nicht kommerziell, Weitergabe unter gleicher Lizenz) |
| openWakeWord (eigenes Wort) | `hey_pilo_spike.onnx`, hier trainiert | 0,4 MB | siehe „Eigenes Weckwort“ |
| Offenes Vokabular (KWS) | sherpa-onnx `kws-zipformer-gigaspeech-3.3M-2024-01-01` (int8: Encoder 4,8 MB, Decoder 0,3 MB, Joiner 0,2 MB) | 5,3 MB | Apache 2.0 |
| Sprecherprüfung | 3D-Speaker CAM++ VoxCeleb | 29,6 MB | Apache 2.0 |
| Sprecherprüfung | 3D-Speaker ERes2Net VoxCeleb | 26,5 MB | Apache 2.0 |
| Sprecherprüfung | WeSpeaker ResNet34-LM VoxCeleb | 26,5 MB | CC BY 4.0 |
| Sprach-Gate | Silero VAD (wie in der App) | 2 MB | MIT |

Alles läuft in Rust über ONNX Runtime 1.32 (`ort` 2.0.0-rc.15, `load-dynamic`, `api-31`, wie `crates/ort`), CPU,
ein Thread pro Sitzung, ohne Arena. Python dient nur zum Erzeugen der Testdaten, zum Training und als Referenz.

**Ohne sherpa-onnx-Build:** Die KWS-Kette (Kaldi-Fbank, Zipformer-Encoder mit 38 Zustands-Tensoren, Decoder,
Joiner, Beam Search mit Aho-Corasick-Graph der Schlüsselwörter) ist in ~550 Zeilen Rust nachgebaut (`src/kws.rs`,
`src/fbank.rs`). Sie liefert dieselben Treffer zur selben Zeit wie das sherpa-onnx-Python-Paket
(`scripts/ref_kws.py`); die Sprecher-Embeddings stimmen auf 4 Nachkommastellen überein (`scripts/ref_spk.py`),
openWakeWord ebenso (`scripts/ref_oww.py`, Abweichung nur in den ersten 16 Blöcken wegen des zufälligen
Startpuffers der Referenz). Clang wird nicht gebraucht, nur `rustfft` (reines Rust). sherpa-onnx bietet zusätzlich
fertige Windows-ARM64-DLLs (v2.0.4, `sherpa-onnx-v2.0.4-win-arm64-shared-*`), die man über eine handgeschriebene
C-FFI ohne bindgen ansprechen könnte; sie bringen aber eine eigene `onnxruntime.dll` mit. Der Nachbau ist schlanker.

## Messumgebung und Testdaten

Snapdragon X Elite X1E80100 (12 Kerne), 16 GB, Windows 11 ARM64, Netzbetrieb. **Die Maschine war die ganze Zeit
stark belegt** (andere Agenten bauten und rechneten, Gesamt-CPU 70–100 %, zeitweise nur 3–6 GB RAM frei). Erkennungs-
und Fehlerraten hängen davon nicht ab; CPU-Anteile sind als eigene Prozess-CPU-Zeit gemessen und unter Last eher zu hoch.

Kein Mikrofon, keine Aufnahme: alle Daten sind synthetisch oder öffentlich.

- **Positive (gesprochenes Weckwort):** je Phrase ein langer Strom mit Ereignisliste (`prepare_data.py streams`).
  - Windows-OneCore-Stimmen (lokal, WinRT): 3 deutsche (Hedda, Katja, Stefan), 6 englische (David, Mark, Zira,
    George, Hazel, Susan), 6 andere (nl, fr ×2, es ×2, it, also mit Akzent) × Tempo 0,85/1,0/1,2 × Tonhöhe −10/0/+10 %
    = 135 Clips. Bei der Hälfte folgt nach 150 ms ein Befehl („wie wird das Wetter morgen?“ bzw. englisch), wie im echten Gebrauch.
  - Piper-Stimmen (deutsch): karlsson, ramona, pavoque (nie im Training); für „Hey Jarvis“ zusätzlich kerstin, eva_k und
    thorsten_emotional (8 Sprecher).
  - Jeder Clip in 5 Bedingungen: sauber (Mikrofonrauschen −65 dBFS), SNR 20/10/5 dB mit DEMAND-Geräuschen (Küche,
    Wohnzimmer, Waschmaschine, Büro, Besprechung, Kantine, Straße, Auto; CC BY 4.0) und Hall (synthetische
    Raumimpulsantwort RT60 0,3–0,6 s + 20 dB). Sprache bei −26 dBFS ± 4 dB, 1,5 s Geräusch davor und danach.
  - „Hey Jarvis“: 1065 Ereignisse (80 min), „Hey Pilo“: 765 Ereignisse (58 min).
  - Treffer = Auslösung zwischen Beginn der Phrase und 1,5 s nach ihrem Ende. Latenz = Audio-Position, an der die
    Auslösung vorliegt, minus Ende der Phrase (ohne Rechenzeit, die ist ≪ 10 ms).
- **Negative (darf nicht auslösen):**
  - Multilingual LibriSpeech Deutsch, Test-Split: 30 Sprecher, 1200 Äußerungen, **5,06 h** vorgelesene Sprache
    (CC BY 4.0, über den Hugging-Face-Datasets-Server einzeln als Opus geladen).
  - DEMAND, 8 Umgebungen × 5 min = 40 min Geräusch; FLEURS de (6 min, aus `stt-bench`).
  - Verwechslungsphrasen, je Weckwort 10–12 Phrasen × 6 Stimmen × 2 Tempi („Hey Travis“, „Jarvis“, „Hey Charlie“,
    „Jahresbericht“ … bzw. „Hey Milo“, „Pilot“, „Hey Pablo“, „Hey Kilo“, „Heilpraktiker“ …).
  - Fehlauslösungen mit 2 s Entprellung gezählt.
- **Sprecherprüfung:** MLS Deutsch Test, 30 Sprecher × 40 Äußerungen aus verschiedenen Kapiteln; 5 je Sprecher für
  die Anmeldung, 35 zum Testen; jeder Testclip gegen alle 30 angemeldeten Sprecher (1050 Ziel-, 30 450 Fremdversuche
  je Konfiguration).

## Ergebnisse

### Überblick (Schwelle, wie sie ein Produkt nehmen würde)

Recall = Anteil erkannter Weckwörter. „de+en Windows“ = die 9 deutschen und englischen Windows-Stimmen über alle
Tempi, Tonhöhen und Störbedingungen (405 Ereignisse) – das kommt einem deutschen Nutzer, der das Wort so ausspricht,
wie es gemeint ist, am nächsten. Fehlauslösungen auf 5,06 h deutscher Sprache (MLS) und 40 min Geräusch.

| Engine, Wort | Einstellung | Recall de+en Windows | Recall alle (1065 bzw. 765) | Fehlauslösungen Sprache | Geräusch | Verwechsler | Latenz nach Phrasenende p50 / p90 |
|---|---|---|---|---|---|---|---|
| openWakeWord „Hey Jarvis“ (vortrainiert) | 0,5 | **97,3 %** | 53,6 % | 0,2 / h (1 in 5 h) | 0 | 12 / 120 | 60 / 280 ms |
| | 0,3 | 99,5 % | 69,7 % | 0,2 / h | 0 | 16 / 120 | 30 / 260 ms |
| | 0,8 | 95,8 % | 49,7 % | **0** | 0 | 8 / 120 | 70 / 280 ms |
| | 0,5 + Silero-Gate | 97,3 % (de 91,9 %, en 100 %) | 53,0 % | **0** | – | – | |
| KWS gigaspeech „HEY JARVIS“ | Standard (0,25 / Boost 1,0) | 34,6 % | 13,5 % | 0 | 0 | 0 / 120 | 370 / 500 ms |
| | empfindlich (0,10 / Boost 2,0) | 46,4 % | 18,7 % | 0 | 0 | 0 / 120 | 310 / 450 ms |
| KWS gigaspeech „HEY PILO“ | Standard | 15,1 % | 8,0 % | 0 | – | 0 / 144 | 340 / 440 ms |
| openWakeWord „Hey Pilo“ (hier trainiert, Spike-Maßstab) | 0,5 | 63,7 % | 52,8 % | **16 / h** | **120 / h** | 47 / 144 | −50 / 150 ms |
| | 0,95 | 58,0 % | 46,8 % | 7,3 / h | 53 / h | 37 / 144 | |

Rechenzeit in diesen Läufen (Dateien so schnell wie möglich, ein Thread, unter Fremdlast): openWakeWord 0,039 s,
KWS 0,031 s, Silero allein 0,005 s je Sekunde Audio. Echtzeit-Messung siehe „CPU und RAM“.

### openWakeWord „Hey Jarvis“ im Detail

Recall bei Schwelle 0,5 nach Gruppe:

| Gruppe | Recall | |
|---|---|---|
| Windows Englisch (6 Stimmen) | 99,3 % | |
| Windows Deutsch (Hedda 82 %, Katja 98 %, Stefan 100 %) | 93,3 % | bei 0,3: 98,5 % |
| Windows andere Sprachen (nl, fr, es, it) | 44,1 % | bei 0,3: 81,1 % |
| Piper Deutsch, nie gesehen (karlsson 33 %, ramona 53 %, pavoque 0 %) | 28,9 % | |
| Piper Deutsch (kerstin 3 %, eva_k 0 %, thorsten 13 %) | 10,7 % | |

- **Aussprache entscheidet.** Die Piper-Stimmen sprechen „Jarvis“ deutsch aus (Phoneme `j a ɾ v ɪ s`, also
  „Jarwis“ statt „Dschar-wis“) – das englische Modell erkennt das kaum. Ein englisches Weckwort funktioniert für
  Deutsche nur, wenn sie es englisch aussprechen. Ein deutsches Wort braucht ein eigenes Modell.
- **Störungen kosten wenig:** de+en Windows sauber 98,8 %, SNR 20 dB 98,8 %, 10 dB 96,3 %, 5 dB 98,8 %, Hall 93,8 %.
- **Direkt weitersprechen geht:** mit anschließendem Befehl 97,6 %, allein 97,0 %. Die Auslösung kommt im Median
  60 ms nach dem Ende von „Jarvis“, also während der Befehl schon läuft → der Audiopuffer muss an die Pille übergeben
  werden, sonst fehlt der Satzanfang.
- **Fehlauslösungen:** In 5,06 h deutscher Sprache genau eine (Score 0,77, bei ≥ 0,8 keine), in Geräuschen und
  FLEURS keine. Bei Verwechslern löst es aus: „Jarvis“ allein (6 von 12), „Hey Travis“ (3/12), „Hey Charlie“ (3/12);
  „Hey Davis“, „Hey Harvey“, „Service“, „Hey Jakob“, „Jahresbericht“, „Hey, war das alles?“, „Hey Jens“ nie.
- **Silero-Gate davor** ändert den Recall nicht (53,0 % gegenüber 53,6 %; en 100 %, de 91,9 %) und hat die eine
  Fehlauslösung auf MLS beseitigt. Gate: öffnen ab p ≥ 0,5 mit 1,5 s Vorlauf, schließen nach 1 s unter 0,35.

### Offenes Vokabular (sherpa-onnx KWS)

- Es gibt nur drei KWS-Modelle: Englisch (gigaspeech, 3,3 M Parameter), Chinesisch (wenetspeech) und
  Chinesisch+Englisch. **Kein Deutsch.** Ein beliebiges Wort wird als BPE-Folge eingetragen
  (`▁HE Y ▁PI LO`), ohne Training.
- Ergebnis: sehr wenige Fehlauslösungen (0 in 5 h, 0 Verwechsler), aber **zu taub**: „Hey Jarvis“ 35–46 % bei
  deutschen/englischen Windows-Stimmen, mit Hall 10–26 %, „Hey Pilo“ 15 % (deutsche Stimmen 1,5 %). Schreibvarianten
  für deutsche Aussprache („HEY PEELO“, „HEY PELO“, „HEY PILLO“, „HI PILO“, „HEY BILO“, „HEY PEALO“) erkennen jeweils
  andere Stimmen, keine davon zuverlässig. Latenz 300–500 ms nach Phrasenende.
- Nützlich höchstens zum schnellen Ausprobieren eines Wortes, nicht als Produkt-Weckwort.

### Eigenes Weckwort „Hey Pilo“ (openWakeWord-Training im Kleinen)

Nachgebaut nach `openwakeword/train.py`, aber in Spike-Größe (`scripts/train_custom.py`):

| Schritt | hier | offizielle Pipeline |
|---|---|---|
| Positive | 4000 Piper-Clips (libritts_r 55 %, vctk 20 %, thorsten_emotional, kerstin, eva_k je ~8 %), 2 Augmentierungs-Runden (Geräusch der Trainings-Umgebungen 0–25 dB, synthetischer Hall 40 %, Pegel, Endversatz) | 20 000–100 000 Clips, echte Raumimpulsantworten (MIT), AudioSet/FMA-Hintergrund |
| Verwechsler | 2000 Clips aus 30 ähnlichen Phrasen („Hey Milo“, „Pilot“, „Hey Pablo“ …) | automatisch erzeugte phonetische Nachbarn |
| Negative | 117 h Ausschnitt der ACAV100M-Merkmale (1 GB von 17,3 GB), MLS-Dev Deutsch (2,5 h, 30 andere Sprecher als im Test), Trainings-Geräusche | ~2000 h ACAV100M-Merkmale (17,3 GB) + Validierung 11 h |
| Modell | MLP 1536 → 64 → 64 → 1 (0,4 MB), numpy, 20 000 Schritte, Negativ-Gewicht bis 200 | gleiche Bauart, PyTorch, Gewicht bis ~1500 |
| Zeit | Piper 19 min (2 Prozesse, CPU), Merkmale 7 min, Training 20 min → **~50 min** (Python x64 unter Emulation, Maschine voll belegt) | ~1 h auf einer Colab-GPU; auf CPU viele Stunden |
| Platz | Piper-Stimmen 0,5 GB, Clips 0,2 GB, ACAV-Ausschnitt 1,0 GB, Merkmale 0,15 GB → **~1,9 GB** | 20–40 GB |

Ergebnis (Tabelle oben): Die nie gesehenen deutschen Piper-Stimmen erkennt es fast immer (97,8 %), deutsche
Windows-Stimmen zu 78 %, englische zu 57 % (die sprechen „Pailo“). Aber **16 Fehlauslösungen pro Stunde deutscher
Sprache und 120 pro Stunde Geräusch** (z. B. 18-mal in 5 min Küche – Umgebungen, die es im Training nie gehört hat),
und jede dritte Verwechsler-Phrase löst aus („Hey Milo“, „Hey Kilo“, „Hey Pablo“, „Pilot“). Auf zurückgehaltenen
Fenstern derselben MLS-Dev-Sprecher war es fehlerfrei (0 von 6477) – es hat die Negativ-Daten gelernt, die es kannte,
und verallgemeinert nicht auf neue Sprecher und Geräusche.

**Schluss:** Der Ablauf funktioniert, die Qualität kommt aus der Datenmenge. Ein brauchbares eigenes Wort braucht die
volle Pipeline (GPU, 17 GB Negativ-Merkmale, ≥ 20 000 Clips mit vielen deutschen *und* englischen Stimmen, echte
Raum- und Hintergrundgeräusche) und danach eine Prüfung mit diesem Spike (`wakeword eval`). Aufwand: ein Nachmittag
auf einer geliehenen GPU. Lizenzfalle: Mit den ACAV100M-Merkmalen (CC BY-NC-SA 4.0) trainiert, ist das Modell
praktisch auch NC-SA. Für eine saubere Lizenz eigene Negative nehmen (Common Voice CC0, MLS CC BY 4.0, DEMAND, MUSAN).
Das Wort selbst sollte 3–4 Silben und seltene Lautfolgen haben; „Hey Pilo“ ist kurz und hat viele Nachbarn.

### Silero-VAD als Vorfilter

Wie lange das Gate den Detektor laufen lässt (Anteil der Zeit, mit Vor- und Nachlauf):

| Umgebung (DEMAND, je 5 min) | Gate offen |
|---|---|
| Auto, Straße | 0 % |
| Waschmaschine, Büro | 1–2 % |
| Wohnzimmer | 6 % (leise, −50 dBFS: 20 %) |
| Küche, Kantine | 12–16 % |
| Besprechung (Stimmengewirr) | 100 % |
| Sprache (FLEURS) | 90 % |

Das Gate spart also nur in ruhigen Phasen; wo gesprochen wird (Besprechung, Fernseher, Telefonat), läuft der
Detektor ohnehin. Silero allein kostet etwa ein Viertel von openWakeWord (Messung unten).

### Sprecherprüfung („nur meine Stimme“)

MLS Deutsch, 30 Sprecher, ein Embedding je Clip, Cosinus zum Mittelwert der Anmeldeclips. EER = Fehlerrate,
bei der Fremde genauso oft durchkommen wie man selbst abgewiesen wird. „FRR @ FAR 1 %“ = wie oft man selbst
abgewiesen wird, wenn nur 1 % der Fremdversuche durchkommen dürfen. „Ähnlichster Fremder“ = je Testclip nur der
ähnlichste der 29 anderen Sprecher (worst case).

| Modell | Anmeldung → Test | EER | FRR @ FAR 1 % | EER ähnlichster Fremder |
|---|---|---|---|---|
| CAM++ (512-dim) | 3 × 1,2 s → 1,2 s | 5,6 % | 16,5 % | 18,2 % |
| | 5 × 1,2 s → 1,2 s | 5,0 % | 13,3 % | 16,3 % |
| | 3 × 1,2 s → 3 s | 2,2 % | 5,0 % | 11,1 % |
| | 3 × 4 s → 3 s | 1,4 % | 2,2 % | 5,5 % |
| ERes2Net (192-dim) | 3 × 1,2 s → 1,2 s | 6,0 % | 16,7 % | 18,6 % |
| | 5 × 1,2 s → 1,2 s | 5,1 % | 14,1 % | 16,7 % |
| | 3 × 1,2 s → 3 s | 2,5 % | 5,5 % | 9,4 % |
| | 3 × 4 s → 3 s | 1,6 % | 1,9 % | 5,1 % |
| WeSpeaker ResNet34-LM (256-dim) | 3 × 1,2 s → 1,2 s | 5,7 % | 17,1 % | 19,2 % |
| | 5 × 1,2 s → 1,2 s | 4,9 % | 15,4 % | 17,3 % |
| | 3 × 1,2 s → 3 s | 1,9 % | 4,9 % | 9,6 % |
| | 3 × 4 s → 3 s | 1,1 % | 1,2 % | 4,5 % |

| Modell | Datei | Laden | Embedding 1,2 s (p50 / p90) | Embedding 3 s (p50) | RAM privat geladen → nach Lauf |
|---|---|---|---|---|---|
| CAM++ | 29,6 MB | 0,3–1,0 s | 104 / 156 ms | 239 ms | 66 → 80 MB |
| ERes2Net | 26,5 MB | 0,4 s | 175 / 362 ms | 441 ms | 55 → 73 MB |
| ResNet34-LM | 26,5 MB | 0,2 s | 137 / 225 ms | 329 ms | 53 → 66 MB |

(ein Thread, unter Fremdlast; RAM des ganzen Prozesses inkl. ORT.)

Die drei Modelle sind praktisch gleich gut. Entscheidend ist die Länge: Ein Weckwort allein (~1 s) reicht nur für
„grob“ (jeder 6. eigene Versuch scheitert, wenn Fremde nur in 1 % der Fälle durchkommen sollen); nimmt man die ersten
~2 s des folgenden Befehls dazu (3 s), wird es brauchbar. MLS sind Hörbuchaufnahmen verschiedener Kapitel und
Mikrofone; mit immer demselben Mikrofon und demselben Satz (textabhängig) ist es eher besser.

**openWakeWord-„Custom Verifier“ im Vergleich** (`scripts/verifier_tts.py`, 15 Windows-Stimmen, je Stimme Anmeldung mit
3 „Hey Jarvis“-Clips, getestet gegen alle anderen Clips derselben Phrase): Der Verifier (logistische Regression auf
den openWakeWord-Merkmalen, wie `openwakeword.custom_verifier_model`) kommt auf **EER 18,4 %**, das Sprecher-Embedding
(CAM++, nur der Phrasenausschnitt) auf **EER 1,0 %**. Der Verifier lernt eher „so klingt das Wort in dieser
Aufnahmesituation“ als die Stimme; die openWakeWord-Doku sagt selbst, dass er keine echte Sprecherprüfung ist.
TTS-Stimmen schwanken innerhalb einer Stimme kaum, die absoluten Zahlen sind daher zu optimistisch, der Abstand nicht.

**Einordnung:** Das ist ein Komfortfilter gegen „der Fernseher / die Mitbewohnerin hat Hey … gesagt“, keine
Sicherheit. Eine Aufnahme der eigenen Stimme, ein Stimmklon oder ein ähnlich klingender Mensch kommen durch, und
der ähnlichste von 29 Fremden schafft es schon bei 1 s Audio in jedem 5.–6. Fall. Hinter dem Weckwort darf also
nichts passieren, was man nicht auch per Tastenkürzel jedem erlauben würde.

### CPU und RAM im Dauerbetrieb

Echtzeit-Takt wie bei einer WASAPI-Aufnahme: 20-ms-Pakete, 120 s, ein Thread (`wakeword cpu`). „Sprache“ = 2 min
MLS am Stück (Gate immer offen), „Ruhe“ = leises Wohnzimmer (DEMAND, −50 dBFS; Gate 21 % der Zeit offen). RAM des
ganzen Prozesses (ORT eingeschlossen); die 8 MB der Testdatei sind abgezogen. Gesamtlast der Maschine während der
Messungen 19–67 % durch andere Prozesse.

| Konfiguration | CPU bei Sprache | CPU bei Ruhe | RAM privat (Dauer) | Working Set | Laden |
|---|---|---|---|---|---|
| leerer Prozess | 0,03 % eines Kerns | – | 0,8 MB | 5,6 MB | – |
| Silero allein | 1,0 % | 1,1 % | 21 MB | 42 MB | 0,07 s |
| openWakeWord | 3,7 % (0,30 % des Rechners) | 3,6 % | 21 MB | 41 MB | 0,2–0,3 s |
| **Silero + openWakeWord** | 4,5 % (0,37 % des Rechners) | **2,4 %** (0,20 %) | **27 MB** | 49 MB | 0,2 s |
| KWS | 2,9 % | 2,8 % | 40 MB | 62 MB | 0,4 s |
| Silero + KWS | 4,0 % | 2,0 % | 47 MB | 70 MB | 0,5 s |

- openWakeWord rechnet alle 80 ms ~3 ms (p99 eines 20-ms-Pakets 3,6–5,4 ms), KWS alle 320 ms ~10 ms. Das „Hey
  Pilo“-Modell kostet dasselbe wie „Hey Jarvis“ (3,6–3,9 %).
- Das Gate spart nur in Ruhe (2,4 % statt 3,7 %); bei Sprache kostet es 0,8 % zusätzlich. Silero hört nie auf.
- Ein großer Teil des RAMs ist ONNX Runtime selbst (Silero allein, 2 MB Modell: 21 MB privat). Ein zweites Modell im
  selben Prozess kostet nur noch wenige MB.
- **Sprecherprüfung** nur nach einer Auslösung: ~0,1–0,15 s auf einem Kern für 1,2 s Audio. Dauerhaft geladen
  kostet CAM++ ~45 MB mehr; besser in der Pille rechnen, die ohnehin startet und das Parakeet-Modell lädt
  (1–1,3 s) – dann kostet die Prüfung weder Wartezeit noch Dauer-RAM.
- Leistungsaufnahme nicht gemessen. Ein Kern wacht alle 80 ms für ~3 ms auf, dazu die Audio-Engine; am Akku
  vermutlich messbar, aber klein gegen z. B. eine laufende Videokonferenz.

## Empfehlung

1. **Engine: openWakeWord-Bauart**, in Rust mit `ort` wie hier (`src/oww.rs`, ~180 Zeilen). Gemeinsamer Merkmal-Teil
   (2,4 MB) plus ein winziges Modell pro Wort (0,4–1,3 MB). Zuverlässig, wenn das Wort so gesprochen wird wie im
   Training: 97 % bei deutschen/englischen Stimmen, ~0,2 Fehlauslösungen pro Stunde Gespräch, Auslösung 60–280 ms
   nach dem Wort. KWS ohne Training ist zu taub und kann kein Deutsch.
2. **Wort:** Für den Start (und zum Ausprobieren durch den Nutzer) „Hey Jarvis“ – nur privat, wegen CC BY-NC-SA, und
   nur englisch ausgesprochen. Für das Produkt ein eigenes Wort mit der vollen openWakeWord-Pipeline auf einer GPU
   trainieren (ein Nachmittag, 20–40 GB vorübergehend), mit vielen deutschen und englischen Stimmen und deutschen
   Verwechslern, und mit `wakeword eval` gegen dieselben Daten prüfen. Ziel: ≥ 95 % de+en, ≤ 0,5 / h auf MLS, 0 auf
   Geräusch. Die Mini-Version aus diesem Spike reicht dafür nicht (16 / h).
3. **Sensitivität** als Einstellung: Schwelle 0,3 / 0,5 / 0,8 („empfindlich / normal / streng“), Standard 0,5.
4. **Silero-Gate davor: ja.** Gleicher Recall, weniger Fehlauslösungen, CPU nur bei Sprache. Silero ist ohnehin
   schon in der App.
5. **„Nur meine Stimme“: optional, als Komfort, mit klarer Ansage.** Nach der Auslösung in der Pille das Embedding
   der letzten ~1,5 s (Weckwort) mit CAM++ berechnen (Apache 2.0, ~100–150 ms auf einem Kern, parallel zum Laden von
   Parakeet) und mit dem Profil vergleichen. Anmeldung: Weckwort 5× sagen plus ein Satz von ~4 s. Bei Ablehnung
   nichts tun. Schwelle so, dass man selbst selten abgewiesen wird (z. B. FRR ≈ 5 %); Fremde kommen dann in ~5–15 %
   der Fälle durch. Wer mehr will, prüft zusätzlich die ersten 2 s des Befehls nach (3 s gesamt: EER ~2 %), bevor
   die Anfrage an die KI geht.
   Nicht der openWakeWord-Verifier (EER 18 % gegenüber 1 % beim Embedding).
6. **Zweite Stufe ohne Zusatzkosten (Idee, nicht getestet):** Die Pille transkribiert den übergebenen Puffer
   ohnehin mit Parakeet. Beginnt der Text nicht mit dem Weckwort (unscharf verglichen), schließt sie sich, bevor sie
   sichtbar wird. Das fängt die meisten Fehlauslösungen ab, kostet aber pro Auslösung ~1 s Modellstart.

## So sollte das Modul arbeiten

- **Eigener Prozess, nicht im Hintergrundprozess.** Der Hintergrundprozess bleibt unter 5 MB; das Weckwort-Modul ist
  ein optionaler, dauerhaft laufender Prozess der Laufzeit (~27 MB privat, 2–5 % eines Kerns). Das gehört in die
  Einstellungen („Weckwort an: ~30 MB RAM, ~0,3 % der CPU“).
- **Aufnahme:** WASAPI im geteilten Modus (nie exklusiv, sonst blockiert es andere Apps), 16 kHz mono über
  `AUTOCONVERTPCM`, ereignisgesteuert in 20-ms-Paketen. Ringpuffer ~2 s nur im RAM.
- **Bei Auslösung:** Puffer (ab ~1,5 s vor der Auslösung) und den laufenden Strom an die Pille übergeben, damit der
  direkt angeschlossene Befehl nicht verloren geht; dann 2 s Sperre und Zustand zurücksetzen.
- **Nur zuhören, wenn es Sinn hat:**
  - nur in der entsperrten, aktiven Sitzung (`WTSRegisterSessionNotification`: bei `WTS_SESSION_LOCK` Mikrofon
    schließen, bei `WTS_SESSION_UNLOCK` wieder öffnen) und bei eingeschaltetem Bildschirm
    (`GUID_CONSOLE_DISPLAY_STATE`), nicht im Standby;
  - Einstellung „nur am Netzteil“ (`GUID_ACDC_POWER_SOURCE`); im Energiesparmodus (`GUID_ENERGY_SAVER_STATUS`)
    immer pausieren. Standard-Vorschlag: am Akku aus, am Netz an;
  - pausieren, solange eine andere App das Mikrofon benutzt (Anruf, Aufnahme): andere Aufnahme-Sitzungen über
    `IAudioSessionManager2` auf dem Capture-Endpunkt erkennen (im echten Modul prüfen). Ebenso, solange die eigene
    Pille diktiert;
  - nach Gerätewechsel (Headset ein/aus) dem Standard-Kommunikationsgerät folgen (`IMMNotificationClient`).
- **Deaktivieren** beendet den Prozess und schließt das Mikrofon; Modelle und Stimmprofil bleiben.
  **Deinstallieren** löscht zusätzlich das Wortmodell, den Merkmal-Teil, das Sprechermodell und das Stimmprofil.
  Größe des Moduls: ~4 MB (ohne Sprecherprüfung) bzw. ~34 MB (mit CAM++). Silero teilt es sich mit der Spracherkennung.

## Datenschutz

- **Alles lokal.** Merkmale, Erkennung und Sprecherprüfung laufen auf der CPU des Geräts; das Modul braucht keinen
  Netzzugang und schickt nichts an Microsoft oder sonst wen. Audio wird nie auf die Platte geschrieben, nur der
  ~2-s-Ringpuffer liegt im RAM. Erst nach einer Auslösung geht der Befehl den normalen Weg der Pille
  (Spracherkennung lokal, Text an den eingestellten KI-Dienst).
- **Windows zeigt das Mikrofon-Symbol in der Taskleiste die ganze Zeit**, solange das Modul zuhört, und listet die
  App unter Einstellungen → Datenschutz → Mikrofon als „wird gerade verwendet“. Das ist gewollt und lässt sich (und
  soll sich) nicht unterdrücken; deshalb das Pausieren in Sperre, Standby und bei Anrufen.
- Das **Stimmprofil** (ein Vektor aus 512 Zahlen) ist ein biometrisches Merkmal: nur lokal speichern, die
  Anmelde-Aufnahmen nach dem Berechnen verwerfen, beim Deinstallieren löschen.
- Die Sprecherprüfung ist **keine Sicherheitsfunktion** (siehe oben): Aufnahme oder Stimmklon kommen durch.

## Lizenzen

| Teil | Lizenz | Folge |
|---|---|---|
| openWakeWord-Code | Apache 2.0 | frei |
| openWakeWord-Wortmodelle (hey_jarvis …) | CC BY-NC-SA 4.0 | nur nicht kommerziell, Weitergabe unter gleicher Lizenz |
| openWakeWord-Merkmalmodelle | Embedding aus Googles `speech_embedding` (Apache 2.0), Repo nennt pauschal CC BY-NC-SA | vor Weitergabe klären oder aus dem TF-Hub-Original selbst konvertieren |
| ACAV100M-Merkmale (Training) | CC BY-NC-SA 4.0 | damit trainierte Wörter praktisch NC-SA |
| sherpa-onnx + KWS-Modelle | Apache 2.0 | frei |
| 3D-Speaker CAM++ / ERes2Net (VoxCeleb) | Apache 2.0 | frei |
| WeSpeaker ResNet34-LM (VoxCeleb) | CC BY 4.0 | Namensnennung |
| Silero VAD | MIT | frei |
| Piper (Werkzeug) | GPL 3.0 (`piper1-gpl`) | nur zum Erzeugen von Trainingsdaten, wird nicht ausgeliefert |
| Piper-Stimmen | thorsten, kerstin CC0; libritts_r, vctk CC BY 4.0; eva_k, karlsson, ramona M-AILABS (BSD-artig); pavoque CC BY-NC-SA (nur Test) | |
| Testdaten | MLS CC BY 4.0, DEMAND CC BY 4.0, FLEURS CC BY 4.0 | nicht im Repo |

## Grenzen dieser Messung

- Keine echte Stimme, kein echtes Mikrofon (bewusst). Die Windows- und Piper-Stimmen sind sauber artikuliert; echte
  Menschen nuscheln, sprechen leiser, weiter weg. Vor einer Entscheidung für ein Produktwort einmal mit eigener Stimme
  und dem Laptop-Mikrofon prüfen (z. B. 50× sagen, 1 h normaler Alltag) – mit `wakeword eval` auf eigenen Aufnahmen.
- MLS ist vorgelesene Sprache. Fernsehen, Musik und Gespräche im Raum sind abwechslungsreicher; die 0,2 / h sind
  eher eine Untergrenze.
- CPU-Werte unter Fremdlast gemessen (s. o.). Die Leistungsaufnahme (Akku) wurde nicht gemessen; die Aufnahme selbst
  (Audio-Engine `audiodg.exe`) kostet zusätzlich etwas und hält das Audio-Subsystem wach.

## Dateien und Reproduktion

- `src/` – Bibliothek: `oww.rs` (openWakeWord-Kette), `kws.rs` + `fbank.rs` (sherpa-KWS nachgebaut), `spk.rs`
  (Sprecher-Embedding), `vad.rs` (Silero), `ortrt.rs`, `sys.rs` (RAM/CPU), `audio.rs`.
- `src/bin/wakeword/` – `eval` (Recall/Fehlauslösungen/Latenz), `cpu` (Echtzeit-Takt, CPU/RAM), `spk-eval`,
  `oww-trace`, `kws-trace`, `spk-embed`, `inspect`.
- `scripts/` – Datenbeschaffung (`fetch_mls.py`, `fetch_noise.py`), TTS (`tts_windows.ps1`, `prepare_data.py`),
  Referenzen (`ref_*.py`), `verifier_tts.py`, `train_custom.py`, `summarize.py`.
- Modelle unter `models/`, Daten unter `testdata/`, Ergebnisse unter `out/` – alles git-ignoriert.
- **Nach dem Aufräumen liegt noch da** (~1,1 GB, löschbar): `models/oww` (Merkmal-Teil + hey_jarvis, 3,7 MB),
  `models/spk` (nur CAM++, 30 MB), `testdata/` (MLS-Test 560 MB, Geräusche 129 MB, Ströme 278 MB, TTS-Clips 35 MB) –
  genug, um ein künftiges Produktwort mit `wakeword eval` gegen dieselben Daten zu prüfen. Gelöscht: Python-Umgebung,
  Piper-Stimmen, Trainingsdaten (ACAV-Ausschnitt, Clips, Merkmale), MLS-Dev, das Mini-Modell „Hey Pilo“, KWS- und die
  beiden anderen Sprechermodelle. Neu laden: `scripts/fetch_*.py`, Modelle aus den Releases von openWakeWord
  (v0.5.1) und sherpa-onnx (`kws-models`, `speaker-recongition-models`).

```powershell
# ONNX Runtime: im Haupt-Checkout automatisch aus ..\..\third_party, sonst $env:ORT_DYLIB_PATH setzen
cmd /c "cargo build --release 2>&1"
.\target\release\wakeword.exe eval --engine oww --pos testdata\streams\pos_jarvis.wav --neg mls=testdata\lists\mls_test.txt --out out\x.json
.\target\release\wakeword.exe cpu --engine oww --vad --wav testdata\cpu\speech.wav --seconds 120
.\target\release\wakeword.exe spk-eval --model models\spk\3dspeaker_speech_campplus_sv_en_voxceleb_16k.onnx --manifest testdata\mls\test\manifest.jsonl
```

## Frei wählbares Weckwort (ohne Training)

Frage: Geht ein Weckwort, das der Nutzer selbst wählt (ein oder mehrere Wörter, deutsch oder englisch), ganz ohne
Training und ohne festes Produktwort? Zwei Wege wurden gemessen, dazu ihre Kombination:

- **Text:** Die Phrase wird eingetippt. Silero-Gate → kleines Lautmodell (CTC) auf überlappenden Fenstern →
  Keyword-Spotting der Phrase direkt in den Laut-Posteriors (beste Ausrichtung, keine Transkription). Zum Vergleich
  ein Buchstabenmodell und Textabgleich auf Parakeet-Transkripten.
- **Aufnahmen (Query-by-Example):** Der Nutzer spricht die Phrase 3–5×; die Laufzeit vergleicht den Live-Ton mit
  diesen Vorlagen (openWakeWord-Merkmalteil + DTW). Alternativ ergänzen die Aufnahmen den Text als zusätzliche
  Aussprache-Varianten.

Gleiche Ströme, Negativdaten und Zählweise wie oben (Treffer bis 1,5 s nach Clip-Ende, 2 s Sperre). Neu sind zwei
Phrasen mit denselben 15 Windows-Stimmen, Tempi, Tonhöhen und Störungen: „Okay Lumo“ und „Hallo Rechner“ (je 675
Ereignisse, davon 405 de+en; je 144 Verwechsler von 6 Stimmen). Kommandos: `asr-dump`, `asr-eval`,
`asr-eval-enroll`, `qbe-dump`, `qbe-eval`.

### Kurzfazit

- **Ja, ohne Training geht es, auf zwei Wegen.** Zusammen decken sie alles ab, was eine App oder die API braucht.
- **Aufnahmen sind der bessere Standard, solange die Messung mit echter Stimme hält.** 3× sprechen, Vergleich der
  openWakeWord-Merkmale (Googles `speech_embedding`) per DTW. Ergebnis für die angemeldete Stimme:
  - Recall **96–98 %** bei ≤ 0,2 Fehlauslösungen / h Sprache, 0 bei Geräusch und FLEURS.
  - Eine Schwelle für alle Phrasen (≈ 0,5).
  - Auslösung schon am Wortende.
  - **Kosten wie openWakeWord** (~27 MB, 2–5 % eines Kerns).
  - Andere Stimmen erkennt es zu 34–79 % (schwacher Personenfilter). Mitbewohner sprechen also selbst ein.
  - Ähnliche Phrasen derselben Stimme gehen oft durch.
  - Achtung: Synthetische Stimmen schwanken von Aufnahme zu Aufnahme viel weniger als Menschen. Vor der Entscheidung
    mit echter Stimme prüfen.
- **Text geht mit einem Lautmodell, nicht mit Buchstaben oder Transkripten.** ZIPA-CR small (mehrsprachige
  IPA-Lauterkennung, 64 M Parameter, int8 71 MB, CC BY 4.0) plus Spotting über eine regelbasierte Aussprache
  (deutsche und englische Lesart je Wort).
  - Ergebnis bei deutschen und englischen Stimmen: „Hey Jarvis“ 88 %, „Okay Lumo“ 91 %, „Hallo Rechner“ 87 %,
    „Hey Pilo“ 69 %. Dabei 0–1 Fehlauslösung in 2,5 h Sprache, 0 bei Geräusch und FLEURS.
  - Empfindlicher eingestellt: 98,5 / 92 / 90 / 74 %.
  - Vorteil: sprecherunabhängig.
  - Nachteile: teuer (~140 MB, ~5 % eines Kerns in Ruhe, ~18 % bei Sprache), Auslösung ~0,4 s nach dem Wortende.
  - Die Schwelle muss je Phrase kalibriert werden (0,14–0,41). Das macht die Laufzeit beim Anmelden selbst, in ~7 s
    gegen ~5 MB mitgelieferte Posteriors.
- **Text plus Aufnahmen:**
  - Die gehörten Laute aus 3 Aufnahmen als zusätzliche Varianten → 90–95 % für die angemeldete Stimme.
  - Oder Text-Kandidaten, die die Aufnahmen bestätigen müssen → 84–99,5 % bei 0 Fehlauslösungen in 5 h.
  - Beides kostet so viel wie der Text-Weg.
- **Grenzen beider Wege:** ähnlich klingende Phrasen (Verwechsler deutlich häufiger als bei openWakeWord), kurze
  Wörter („Pilo“ allein ist kaum brauchbar) und beim Text englische Namen mit unregelmäßiger Schreibung („Siri“,
  „Alexa“). Dagegen helfen: Warnung bei der Eingabe, zwei Wörter, Aufnahmen.
- **Nicht tauglich:**
  - Buchstaben-CTC (zipfa-de) hört kurze Phrasen nicht.
  - Parakeet + Textvergleich ist keine Obergrenze, sondern schlechter: 57–76 %, 2,7 s Latenz, 0,7–1,1 GB RAM. Es
    macht aus Fantasiewörtern echte Wörter („Hey Pillow“, „Okay Lomo“, „Hello Reckner“).
  - Audio-Fingerprinting wie bei der Song-Erkennung (siehe unten).
- **Ein festes, trainiertes Produktwort ist nicht nötig.** Fertige, frei lizenzierte Wortmodelle gibt es praktisch
  keine (siehe unten).

### Was getestet wurde

| Baustein | Modell | Größe | Lizenz | Ergebnis |
|---|---|---|---|---|
| Vorlagen (QbE) | openWakeWord-Merkmalteil (Googles `speech_embedding`, 96 Werte je 80 ms) + Subsequenz-DTW, Kosinus-Abstand | 2,4 MB | Apache 2.0 (TF-Hub-Original; s. Lizenzen oben) | **bester Recall, billig** |
| Lautmodell (Text) | ZIPA-CR small 300k (`anyspeech/zipa-small-crctc-300k`): Zipformer, CTC über 127 IPA-Zeichen, 50 Bilder/s, mehrsprachig (IPAPack++) | int8 71 MB | CC BY 4.0 (Code MIT; die `ns`-Varianten sind CC BY-NC-SA) | **gewählt für Text** |
| Buchstabenmodell | zipfa-german / zipfa-english (`aloudreader`): Zipformer, CTC über a–z | je 19 MB | Apache 2.0 | taub für kurze Phrasen, verworfen |
| „Obergrenze“ | Parakeet TDT 0.6B v3 int8 (wie in der App) + Textvergleich (Levenshtein über Buchstaben bzw. Kölner Phonetik) | 660 MB | CC BY 4.0 | schlechter und teuer |
| Gate | Silero VAD | 2 MB | MIT | wie oben |

Nicht geladen:
- Weitere CTC-Modelle mit BPE- oder Wort-Token (NeMo FastConformer, Vosk de): Ein Lautmodell passt direkter zu
  Fantasiewörtern und braucht keine Sprachzuordnung je Wort.
- Whisper tiny/base: Seq2seq auf 30-s-Fenstern, zum Spotten ungeeignet und so „korrigierend“ wie Parakeet.

### Verfahren

**Text (ZIPA-Spotter):**

1. **Gate:** Silero wie oben (1,5 s Vorlauf, 1 s Nachlauf).
2. **Lautmodell auf Fenstern:** ZIPA ist nicht streamend.
   - Fenster von 1,5 s: 0,8 s Kontext links, 0,4 s neu, 0,3 s rechts.
   - Behalten werden nur die Bilder der neuen 0,4 s. So entsteht ein lückenloser Strom von Laut-Posteriors (50 / s)
     bei 3,75-facher Überlappung.
   - Mit 0,8 s Schritt sinkt die CPU um ~40 % (Qualität nicht gemessen, im Mittel 0,2 s mehr Latenz).
3. **Aussprache aus Text** (`src/g2p.rs`):
   - Regeln für Deutsch und Englisch je Wort plus eine kleine Ausnahmeliste (hey, hallo, hello, ok/okay, computer).
   - Jede Kombination der Lesarten ist eine Variante, höchstens 8. „Hey Jarvis“ → `ha(ɪ)ja(ʁ)fis`,
     `he(ɪ)dʒɑ(ɹ)vɪs` …
   - Jeder Laut lässt ähnliche Laute zu: Gewicht 0,6 für die gleiche Klasse, 0,25 für benachbarte Vokale.
   - Längenzeichen, Glottisschlag usw. zählen wie Pause. r nach Vokal und zweite Diphthonghälften sind optional.
4. **Spotting** (`src/kwspot.rs`): Viterbi über die Laute der Phrase mit freiem Start.
   - Je Bild zählt der absolute Log-Posterior des Lauts.
   - Pausen zählen relativ zum besten Token, langsames Sprechen kostet also nichts.
   - Ein eingeschobener fremder Laut kostet höchstens 2 nats.
   - Danach müssen 0,12 s Pause folgen, sonst löst „Pilot“ für „Pilo“ aus.
   - Sicherheit = geometrisches Mittel je Laut.
   - Verworfen:
     - Rein relative Wertung: Flache Posteriors von Geräusch bekommen 0,4–0,6, das gibt 39 Fehlauslösungen / h.
     - Mindest-Spitzenwert je Laut: Der Recall bricht ein.
     - Ausgelassener Laut gegen Strafe: kein Gewinn.
   - Option „schwächstes Wort statt Mittel“: halbiert die Verwechsler bei „Okay Lumo“ (46 → 20), kostet aber 5–25
     Punkte Recall.
5. **Schwelle je Phrase:**
   - **normal**: niedrigste Schwelle ohne Treffer auf der ersten Hälfte von MLS (2,5 h) und Geräusch (20 min).
   - **empfindlich**: ein Treffer erlaubt.
   - **streng**: normal + 0,05.
   - Gemessen wird auf der zweiten Hälfte (2,5 h MLS, 20 min Geräusch) und FLEURS (7 min).

**Aufnahmen (QbE, `src/bin/wakeword/qbe.rs`):**

1. openWakeWord-Merkmalteil wie oben: ein 96er-Vektor je 80 ms, der die letzten ~0,8 s beschreibt.
2. Die Vektoren werden um den Mittelwert eines Sprachkorpus verschoben und auf Länge 1 gebracht. Ohne die
   Verschiebung sind alle Kosinus-Werte hoch, und alles passt.
3. **Vorlage** = die Vektoren einer Aufnahme, vom Clipanfang + 0,2 s bis Clipende + 0,3 s (~15–20 Vektoren).
4. **Subsequenz-DTW** jeder Vorlage gegen den Strom: freier Anfang und freies Ende, Schritte diagonal, Strom allein
   oder Vorlage allein, Vorgänger nach mittleren Kosten gewählt.
5. Sicherheit = 1 − mittlere Kosten der besten Vorlage. Rechenaufwand je 80 ms und Vorlage: ~20 × 96
   Multiplikationen, also vernachlässigbar.
6. Getestet je Windows-Stimme (de+en, 9 Stimmen):
   - Anmeldung: 3 saubere Aufnahmen in normalem Tempo (drei Tonhöhen); bzw. 5 Aufnahmen, dazu 0,85 und 1,2 bei
     normaler Tonhöhe.
   - Gemessen auf den übrigen 40–42 Aufnahmen derselben Stimme (andere Tempi, Tonhöhen, Störungen, mit und ohne
     Befehl).
   - Zusätzlich auf allen Aufnahmen der anderen Stimmen und auf den Verwechslern.
   - Fehlauslösungen: jede Stimme gegen alle Negativdaten, angegeben je „Nutzer-Stunde“.

### Ergebnisse

„de+en“ = die 9 Windows-Stimmen über alle Tempi, Tonhöhen und Störungen (405 Ereignisse), wie oben.
Fehlauslösungen:
- ZIPA-Text: auf den ungesehenen 2,5 h MLS bzw. 20 min Geräusch + 7 min FLEURS.
- openWakeWord und Aufnahmen: auf allen 5,06 h.
- Aufnahmen und Kombination: je Nutzer gerechnet, also über alle angemeldeten Stimmen gemittelt.

Latenz: Abstand zum Clip-Ende, das noch etwas Stille der Sprachsynthese enthält; negativ = schon davor. openWakeWord
ist genauso gemessen.

**Text, Laut-Spotting (ZIPA):**

| Phrase | Einstellung | Recall de+en | Recall alle | Fehlausl. Sprache | Geräusch / FLEURS | Verwechsler | Latenz p50 / p90 |
|---|---|---|---|---|---|---|---|
| openWakeWord „Hey Jarvis“ (fest trainiert, Vergleich) | 0,5 | **97,3 %** | 53,6 % | 0,2 / h | 0 / – | 12 / 120 | 60 / 280 ms |
| „Hey Jarvis“ | normal (0,41) | 87,7 % | 41,8 % | 0 | 0 / 0 | 6 / 120 | 450 / 650 ms |
| | empfindlich (0,25) | **98,5 %** | 70,4 % | 0 | 0 / 0 | 38 / 120 | 420 / 630 ms |
| | streng (0,46) | 79,8 % | 34,4 % | 0 | 0 / 0 | 0 / 120 | 440 / 650 ms |
| „Okay Lumo“ | normal (0,20) | 90,6 % | 93,2 % | 0,4 / h (1) | 0 / 0 | 46 / 144 | 390 / 590 ms |
| | empfindlich (0,19) | 91,6 % | 93,8 % | 0,8 / h (2) | 0 / 0 | 53 / 144 | 390 / 580 ms |
| | streng (0,25) | 83,2 % | 87,0 % | 0,4 / h (1) | 0 / 0 | 29 / 144 | 420 / 600 ms |
| „Hey Pilo“ | normal (0,35) | 68,6 % | 58,0 % | 0 | 0 / 0 | 30 / 144 | 380 / 600 ms |
| | empfindlich (0,32) | 74,1 % | 66,4 % | 0 | 0 / 0 | 35 / 144 | 370 / 590 ms |
| | streng (0,40) | 58,8 % | 43,9 % | 0 | 0 / 0 | 26 / 144 | 400 / 610 ms |
| „Hallo Rechner“ | normal (0,14) | 87,2 % | 72,0 % | 0 | 0 / 0 | 107 / 144 | 370 / 560 ms |
| | empfindlich (0,13) | 90,4 % | 77,2 % | 0 | 3 / h (1) / 0 | 110 / 144 | 370 / 570 ms |
| | streng (0,19) | 64,2 % | 51,4 % | 0 | 0 / 0 | 87 / 144 | 350 / 550 ms |

Vergleichswege, Text:

| Verfahren | Einstellung | Recall de+en (Jarvis / Lumo / Pilo / Rechner) | Fehlausl. | Verwechsler | Latenz |
|---|---|---|---|---|---|
| Parakeet + Textvergleich (Buchstaben) | MLS ≤ 0,2 / h | 75,8 / 70,1 / 64,4 / 57,0 % | ≤ 0,2 / h, 0 / 0 | 13–30 / 144 | 2,7 / 7,7 s |
| Parakeet + Kölner Phonetik | MLS ≤ 0,2 / h | 63,2 / 62,0 / – / 75,1 % | ≤ 0,2 / h | 0–19 | 2,7 s |
| zipfa-de (Buchstaben-CTC) | ohne Fehlausl. auf Geräusch | – / 0 / 0,5 / – % | | | |
| openWakeWord „Hey Pilo“ (Mini-Training, oben) | 0,5 | – / – / 63,7 / – % | 16 / h, 120 / h | 47 / 144 | |

**Aufnahmen (QbE), 3 Aufnahmen, Schwelle bei ≤ 0,2 Fehlauslösungen / h Sprache und 0 bei Geräusch und FLEURS:**

| Phrase | Schwelle | eigene Stimme | andere Stimmen de+en | andere Sprachen | Verwechsler eigene Stimme | Verwechsler andere | Fehlausl. MLS | Latenz p50 / p90 |
|---|---|---|---|---|---|---|---|---|
| „Hey Jarvis“ | 0,525 | **97,9 %** | 78,7 % | 21,2 % | 75 / 120 | 233 / 960 | 0,11 / h | −200 / −50 ms |
| „Okay Lumo“ | 0,525 | **98,4 %** | 52,1 % | 59,2 % | 109 / 144 | 321 / 1152 | 0 | −180 / −30 ms |
| „Hey Pilo“ | 0,525 | **96,0 %** | 34,4 % | 27,2 % | 71 / 144 | 179 / 1152 | 0,20 / h | −150 / −20 ms |
| „Hallo Rechner“ | 0,475 | **98,4 %** | 37,8 % | 14,0 % | 136 / 144 | 380 / 1152 | 0,11 / h | −240 / −90 ms |

Varianten der Aufnahmen:

| Variante | eigene Stimme (Jarvis / Lumo / Pilo / Rechner) | andere de+en | Verwechsler eigene Stimme |
|---|---|---|---|
| 5 statt 3 Aufnahmen | 97,5 / 96,9 / 95,3 / 97,8 % | 32–75 % | ähnlich |
| ohne Mittelwert-Verschiebung (Schwelle 0,83–0,88) | 88,6 / 93,7 / 83,6 / 96,3 % | **13–28 %** | 26 / 72 / 30 / 121 |
| Vorlage nur bis Clipende + 0,1 s | 99,2 / 96,6 / 89,9 / 96,8 % | 23–79 % | 64 / 107 / 38 / 120 |

**Text plus Aufnahmen:**

| Verfahren | eigene Stimme (Jarvis / Lumo / Pilo / Rechner) | andere de+en | Fehlausl. | Verwechsler eigene Stimme | Latenz | Kosten |
|---|---|---|---|---|---|---|
| ZIPA, gehörte Laute aus 3 Aufnahmen als weitere Varianten (`asr-eval-enroll`, Schwelle 0,41 / 0,23 / 0,32 / 0,20) | 93,7 / 94,7 / 89,9 / 95,2 % | wie Text | ≤ 0,2 / h, 0 / 0 | wie Text | ~0,4 s | wie ZIPA |
| ZIPA-Kandidaten (empfindlich: 0,20 / 0,15 / 0,25 / 0,10), Aufnahmen bestätigen (QbE ≥ 0,40–0,45) | 99,5 / 95,8 / 84,4 / 95,2 % | 96 / 76 / 55 / 46 % | **0 in 5 h**, 0 / 0 | 45 / 74 / 46 / 121 | ~0,36 s | ZIPA + Merkmalteil |

### Details

- **Störungen (Text, normal, alle Stimmen):**
  - „Okay Lumo“: sauber 99 %, SNR 20 dB 99 %, 10 dB 96 %, 5 dB 87 %, Hall 86 %.
  - „Hey Pilo“ leidet unter Hall: sauber 67 %, Hall 47 %.
  - „Hallo Rechner“ (sauber 74 %, Hall 76 %) und „Hey Jarvis“ kaum.
- **Direkt angehängter Befehl** schadet nicht: Lumo 92 % mit, 94,5 % ohne; Rechner 72,6 / 71,3 %.
- **Stimmen und Sprachen (Text):**
  - Eine lautschriftlich eindeutige Phrase klappt auch mit fremdem Akzent: „Okay Lumo“ nl/fr/es/it 93–98 %.
  - Englische Namen nicht: „Hey Jarvis“ fr/es 0–1 %, it 24 %, Windows-Deutsch 69–78 %.
  - Piper (deutsch gelesen) 3–20 % bei normal, 57 % bei empfindlich (openWakeWord: 29 %). Hier hilft, dass die
    deutsche Lesart eine eigene Variante ist.
  - Schwächste Stimmen bei „Hey Pilo“: Katja und Frank 20 %, Julie 11 %, George 44 %. Katja sagt hörbar
    `hɛjipilajot`. Genau hier helfen Aufnahmen: Katja 95 % mit Lauten aus 3 Aufnahmen.
- **Verwechsler:** Ohne Negativbeispiele urteilen beide Wege nur nach Ähnlichkeit.
  - Text:
    - „Okay Lumo“ nimmt „Hey Lumo“ und „Lumo“ allein immer (12/12); das fehlende „Okay“ verschwindet im Mittel.
    - „Hallo Rechner“ nimmt „Hallo Rainer / Rechnung / Rentner / Recher“ und „Halle Rechner“ fast immer.
    - „Hey Pilo“ nimmt „Hey Pablo / Paula / Pirlo“ in ~10 von 12 Fällen.
    - „Hey Jarvis“ (normal) nur „Hey Travis“ (6/12).
  - Aufnahmen: Dieselbe Stimme mit ähnlicher Phrase geht meist durch.
  - Abhilfe: „streng“, die Kombination, längere oder ungewöhnlichere Phrasen. Im Alltag sind solche Fast-Treffer
    selten (MLS: 0–1 Treffer in 2,5 h).
- **Kurze Wörter (Text):** nur Fehlauslösungen gemessen, keine Positivdaten. Kalibrierte Schwelle und
  Fehlauslösungen / h bei 0,3. Zweiwortige Phrasen liegen bei 0,14–0,41:

  | Phrase | Laute | kalibriert | MLS bei 0,3 | Geräusch bei 0,3 |
  |---|---|---|---|---|
  | „Hallo Pilotlight“ | 13 | 0,15 | 0 | 0 |
  | „Okay Rechner bitte“ | 12 | 0,16 | 0 | 0 |
  | „Computer“ | 8 | 0,24 | 0 | 0 |
  | „Lumo“ | 4 | 0,27 | 0,2 / h | 0 |
  | „Alexa“ | 6 | 0,35 | 0,8 / h | 0 |
  | „Hey Siri“ | 6 | 0,41 | 3,6 / h | 1,5 / h |
  | „Jarvis“ | 5–6 | 0,51 | 0,2 / h | 1,5 / h |
  | „Pilo“ | 4 | 0,54 | 3,8 / h | 4,5 / h |

  - Faustregel: Ab ~8 Lauten oder zwei Wörtern unproblematisch, darunter warnt die App.
  - Die Regeln lesen englische Namen mit unregelmäßiger Schreibung falsch: „Siri“ `sə(ɹ)a(ɪ)`, „Alexa“ `e(ɪ)likse(ɪ)`,
    „Pilotlight“ deutsch `pilotligt`. Abhilfe: Ausnahmeliste bzw. englisches Aussprachelexikon (CMUdict, BSD-artig),
    oder Aufnahmen.
- **Latenz:**
  - Text ~0,4 s nach dem Clipende. Das sind 0,3 s rechter Kontext, im Mittel die Hälfte des 0,4-s-Schritts, 0,12 s
    Pause und ~25 ms Rechnen je Fenster.
  - Aufnahmen lösen am Wortende aus, also 0,15–0,25 s vor dem Clipende und rund 0,2 s früher als openWakeWord.
  - In beiden Fällen holt die App den Satzanfang über `wakeword.take_audio`.
- **Parakeet (Text):**
  - Transkribiert wird jeder Gate-Abschnitt in Stücken bis 10 s (3 s Überlappung). Verglichen werden Buchstaben
    (Levenshtein über aufeinanderfolgende Wörter) oder die Kölner Phonetik.
  - Die Transkripte sind gut, aber das Modell schreibt echte Wörter: „Hey Pillow“, „Hey Pelo“, „Okay Lomo“, „Okay,
    Luno“, „Hello Reckner“, „Hello Regna“, „Herr Ijavis“.
  - Latenz = Ende des Gate-Abschnitts (p50 2,7 s).
  - Kosten: Echtzeitfaktor 0,15–0,20 mit 2 Threads, 0,7–1,1 GB privat.
- **Aufnahmen als Personenfilter:** Andere Stimmen erkennt QbE zu 34–79 % (de+en) bzw. 13–28 % ohne
  Mittelwert-Verschiebung. Das ist Komfort, keine Sicherheit; für „nur meine Stimme“ bleibt CAM++ besser (EER 5 %).
  Umgekehrt muss jede Person, die das Wort benutzen soll, selbst einsprechen. Das ist billig: ~20 kB je Vorlage.
- **Warum die Aufnahmen hier so gut abschneiden:** Je Stimme unterscheiden sich die Testaufnahmen nur in Tempo
  (0,85–1,2), Tonhöhe (±10 %) und Störungen. Sprachsynthese spricht sonst jedes Mal gleich. Echte Menschen variieren
  Betonung, Lautstärke, Abstand zum Mikrofon und Mikrofon. Das trifft QbE (Vorlagen) stärker als den Text-Weg (Modell
  über Tausende Sprecher). Nächster Schritt vor einer Entscheidung: 3 Anmeldeaufnahmen plus 30–50 Testaufnahmen
  echter Personen am Laptop-Mikrofon (auch leise, weiter weg, mit Musik), dazu 1 h Alltagsaudio, mit `qbe-eval` und
  `asr-eval` auswerten.

### Warum keine „Song-Erkennung“ (Audio-Fingerprinting)

- **So arbeitet ein Audio-Fingerprint:** Er (Shazam-Art) hasht Konstellationen von Spektral-Spitzen (Frequenz, Zeit,
  Abstand) **einer bestimmten Aufnahme**. Das ist robust gegen Rauschen und Kompression, weil dieselbe Aufnahme immer
  dieselben Spitzen hat.
- **Warum das bei Sprache nicht trägt:** Zwei Aussprachen desselben Worts haben nie dieselben Spitzen. Grundton
  (Lage der Harmonischen), Formanten, Dauer und Timing ändern sich schon bei derselben Person von Mal zu Mal und
  erst recht zwischen Personen. Die Hashes passen dann nicht.
- **In anderer Form trägt die Idee doch:** Sprache braucht Merkmale, die gegen diese Unterschiede unempfindlich
  sind (gelernte Embeddings oder Laut-Wahrscheinlichkeiten), und eine elastische Zeitachse (DTW) statt exakter
  Zeitabstände. Genau das ist der QbE-Weg oben: Vorlagen statt Hashes. Snips' „Personal Wake Word“ und Rhasspy Raven
  (MFCC + DTW, ≥ 3 Vorlagen) arbeiten ebenso.
- **Echte Fingerprints helfen an anderer Stelle: gegen bekannte Aufnahmen.** Amazon fingerprintet eigene
  Werbespots, in denen „Alexa“ fällt, und ignoriert passende Auslösungen (nach eigener Angabe bleiben 80–90 % der
  Geräte still). Für uns wäre das Gegenstück, die eigene Sprachausgabe nicht als Weckwort zu nehmen. Das löst man
  aber besser mit Echounterdrückung bzw. Pausieren während der Ausgabe.

### Fertige Wortmodelle und eigenes Training

Frei lizenzierte (nicht NC), fertige Weckwort-Modelle gibt es kaum:

| Quelle | Wörter | Lizenz | Haken |
|---|---|---|---|
| openWakeWord | hey_jarvis, alexa, hey_mycroft, hey_rhasspy … | **CC BY-NC-SA 4.0** | nicht kommerziell; laut README wegen Trainingsdaten mit unklarer/einschränkender Lizenz |
| microWakeWord (ESPHome, `micro-wake-word-models`) | okay_nabu, hey_jarvis, hey_mycroft, alexa | Repo Apache 2.0 („gilt für den ganzen Inhalt“) | trainiert mit Negativ-Merkmalen, die als **CC BY-NC 4.0** veröffentlicht sind (u. a. FMA, FSD50K, WHAM, LibriSpeech, VOiCES, CHiME-6, DiPCo) → Lizenzkette fraglich; TFLite Micro für ESP32, nur Englisch |
| Picovoice Porcupine | eingebaute Wörter und eigene über die Konsole | proprietär, AccessKey | nicht offen, Konto nötig |
| Snowboy (Kitt.ai) | alexa, jarvis, computer, snowboy … | Apache 2.0, Kern nur als Binärbibliothek | 2020 eingestellt, kein Windows/ARM64 |
| Mycroft Precise | hey mycroft | Apache 2.0 | eingestellt, TensorFlow 1 |
| Google Speech Commands (Datensatz, CC BY 4.0) | 35 Einzelwörter („marvin“, „sheila“ …) | Modelle je nach Quelle | Befehlswort-Erkennung, nicht für Dauerbetrieb gebaut |

**Ein eigenes festes Wort trainieren** (openWakeWord-Pipeline, siehe oben):
- Positive: ~20–50 Tsd. synthetische Clips (Piper-Sample-Generator, MIT; Stimmen mit sauberer Lizenz: thorsten und
  kerstin CC0, libritts_r CC BY 4.0) plus Verwechsler.
- Negative: ein paar tausend Stunden Sprache, Geräusch und Musik.
- Training ~1 h auf einer GPU, 20–40 GB vorübergehend. Merkmale für ~2000 h Negative: auf der CPU ~80 h (Merkmalteil
  RTF 0,04), auf einer GPU 1–2 h.
- Mietkosten im einstelligen Euro-Bereich, Aufwand 1–2 Tage mit Prüfung.
- **Die Lizenz des Ergebnisses hängt an den Negativdaten:**
  - Die fertigen ACAV100M-Merkmale von openWakeWord sind NC-SA, die microWakeWord-Merkmale NC.
  - Sauber wäre ein eigener Satz aus Common Voice (CC0), MLS und LibriSpeech (CC BY 4.0), MUSAN (CC BY 4.0, Musikteil
    je Stück prüfen), DEMAND und den CC0/CC-BY-Clips von FSD50K.
  - Ohne FMA-NC-Stücke, WHAM und CHiME.
  - Dann sind die Gewichte unter eigener Lizenz (z. B. MIT/Apache) mit Namensnennung verteilbar.
- Nach den Ergebnissen oben ist das nur noch nötig, wenn ein festes Wort für alle Nutzer ohne Aufnahme gewünscht
  ist.

### CPU und RAM

Echtzeit-Takt wie oben (`wakeword cpu --engine ctc --vad`, 20-ms-Pakete). Die Maschine war durch andere Prozesse zu
95–99 % ausgelastet; die CPU-Werte sind deshalb eher zu hoch. RAM ohne die 8 MB der Testdatei.

| Konfiguration | CPU bei Sprache | CPU in Ruhe | RAM privat | Laden |
|---|---|---|---|---|
| Silero allein | 2,0 % eines Kerns | – | 21 MB | 0,1 s |
| **Silero + Aufnahmen (QbE)** = Silero + openWakeWord-Merkmalteil (oben gemessen) + DTW | **~4,5 %** | **~2,4 %** | **~27 MB** (+ ~20 kB je Vorlage) | 0,2 s |
| **Silero + ZIPA-Spotter, 1 Phrase** | **18,0 %** (1,5 % des Rechners) | **4,8 %** (Gate 21 % offen) | **~140 MB** | 3,3–4,4 s |
| Silero + ZIPA-Spotter, 4 Phrasen | 19,9 % | – | ~146 MB | 3,5 s |
| Silero + ZIPA, 0,8-s-Schritt | 11,3 % | – | ~148 MB | 3,4 s |
| Text + Aufnahmen (Kombination), geschätzt als Summe | ~21 % | ~6 % | ~165 MB | 3–4 s |

- **ZIPA-Fenster:** Ein Fenster (1,5 s) kostet ~25 ms ohne Fremdlast. Unter Last lag das 99. Perzentil eines
  20-ms-Pakets bei 150 ms. Das Modell rechnet also in einem eigenen Thread hinter einem Puffer, nie im
  Aufnahme-Callback.
- **ZIPA-RAM:**
  - Zusammensetzung: 71 MB Gewichte, ~20 MB ONNX Runtime, der Rest Puffer.
  - Ohne „Prepacking“ der int8-Gewichte 13 MB weniger, aber 35 % mehr CPU – lohnt nicht.
  - Ziel ≤ 100 MB verfehlt. Ein kleineres Lautmodell bietet ZIPA nicht an.
- **Kalibrieren einer Text-Phrase:**
  - Der Spotter läuft über gespeicherte Posteriors: ~2,5 s je Stunde Daten unter Last, also ~7 s für 2,8 h.
  - Speicher: Als u8 (−log p × 10) kosten die Posteriors 23 MB je Stunde. Mit Untergrenze 6 nats und lzma sind es
    **~1,7 MB je Stunde**.
  - Das Ergebnis bleibt praktisch gleich: Recall 88,1 / 90,1 / 72,3 / 85,4 % statt 87,7 / 90,6 / 68,6 / 87,2 %.
  - QbE braucht keine Kalibrierung: Die Schwelle lag für alle vier Phrasen bei 0,475–0,525.

### Empfehlung

1. **Ein Weckwort-Modul, zwei Wege, ein gemeinsamer Ablauf:** Gate, Ringpuffer, Anmeldungen, Notification und
   `take_audio` sind für beide Wege gleich.
   - **Aufnahmen (Standard in der App):**
     - Der Nutzer tippt die Phrase (für Anzeige und Prüfung) und spricht sie 3×.
     - Erkannt wird per QbE auf dem openWakeWord-Merkmalteil.
     - Kosten wie openWakeWord: ~27 MB, 2–5 % eines Kerns; Auslösung am Wortende.
     - Weitere Personen sprechen selbst ein.
   - **Nur Text** (API-Apps ohne Aufnahme, oder wer nicht einsprechen will):
     - ZIPA-Spotter mit beim Anmelden kalibrierter Schwelle.
     - ZIPA lädt nur, solange es eine solche Anmeldung gibt: ~140 MB, ~5 % eines Kerns in Ruhe, ~18 % bei Sprache.
   - **„streng“ / gegen Fehlauslösungen:**
     - Text und Aufnahmen kombinieren (0 in 5 h).
     - Oder billiger: Die Pille prüft den übergebenen Puffer ohnehin mit Parakeet und schließt sich, wenn der Text
       nicht mit dem Weckwort beginnt (unscharfer Vergleich; nicht gemessen).
2. **Vor der Festlegung des Standards mit echten Stimmen prüfen** (siehe „Warum die Aufnahmen hier so gut
   abschneiden“). Fällt QbE dort deutlich ab, wird der Text-Weg mit Lauten aus den Aufnahmen der Standard (90–95 %,
   sprecherunabhängig, aber ~140 MB).
3. **Eingabe prüfen** (`wakeword.check`):
   - Warnen bei weniger als ~8 Lauten oder einem einzelnen kurzen Wort.
   - Warnen bei hoher kalibrierter Schwelle („klingt wie viele Alltagswörter“).
   - Lautschrift der Varianten anzeigen.
4. **Sensitivität:**
   - Text: je Phrase kalibriert; normal = kein Treffer auf ~3 h Kalibrierdaten, empfindlich = einer, streng =
     normal + 0,05.
   - Aufnahmen: 0,45 / 0,5 / 0,55.
   - Standard: normal.
5. **Am Akku** standardmäßig aus (wie oben), beim Text-Weg erst recht.
6. **„Nur meine Stimme“** bleibt CAM++ in der Pille. QbE filtert nur schwach.
7. **Kein Produktwort trainieren.** Erst wenn ein festes Wort ohne Aufnahme für alle gewünscht ist: eigene
   openWakeWord-Pipeline mit sauber lizenzierten Negativdaten (siehe oben).
8. **Nächste Arbeiten im echten Modul:**
   - Merkmalteil aus dem TF-Hub-Original selbst nach ONNX konvertieren (Lizenz).
   - Englisches Aussprachelexikon für Namen.
   - Kalibrier-Posteriors aus MLS + Geräusch erzeugen und dem Modul beilegen (~5 MB).
   - Dateizugriffe des Moduls (Vorlagen, Kalibrierdaten) über fsguard.

### Vorschlag: Laufzeit-API `wakeword`

- **Ein gemeinsamer Detektor** in der Laufzeit: ein Mikrofonstrom, ein Silero-Gate, ein Ringpuffer von ~10 s nur im
  RAM.
- **Die Wege werden nur bei Bedarf geladen:** der Merkmalteil (QbE), sobald eine Anmeldung Aufnahmen hat; ZIPA,
  sobald eine Anmeldung nur Text hat.
- **Weitere Anmeldungen kosten fast nichts:** Jede ist nur eine weitere Phrase im Spotter bzw. ein paar Vorlagen.
  Gleiche Phrasen mehrerer Apps teilen sich die Rechnung, jede App hat ihre eigene Schwelle.
- **Laufzeit:** Die Laufzeit hört nur, solange mindestens eine Anmeldung besteht, und beendet sich wie bisher, wenn
  keine mehr da ist.
- **Anmeldungen hängen an der Verbindung:** Schließt die App die Pipe, ist ihre Anmeldung weg.
  - Bei der eigenen App hält der Hintergrundprozess (läuft ohnehin, < 5 MB) die Verbindung.
  - Eine App, die nicht dauerhaft läuft, bräuchte später eine dauerhafte Anmeldung mit Startbefehl. Das ist bewusst
    nicht in Version 1: Ein per API hinterlegter Startbefehl ist ein Angriffspunkt.

| Methode | Parameter | Ergebnis |
|---|---|---|
| `wakeword.check` | `phrase`, optional `languages` (`["de","en"]`) | `variants` (Lautschrift je Lesart), `phones`, `threshold` (kalibriert), `warnings` (`too_short`, `single_word`, `sounds_common`) – für die Eingabe im UI, meldet nichts an |
| `wakeword.subscribe` | `phrase` (Text, optional, wenn `samples` da sind), `samples` (optional: 1–5 Aufnahmen, je wie `audio` bei `stt.transcribe`), `sensitivity` (`low` / `normal` / `high` oder Zahl 0–1), `mode` (`auto` / `samples` / `text` / `both`), optional `languages` | `subscription`, `mode` (gewählter Weg), `variants`, `warnings` |
| `wakeword.add_samples` | `subscription`, `samples` | `{"templates": n}`; z. B. weitere Personen |
| `wakeword.unsubscribe` | `subscription` | `{}` |
| `wakeword.pause` / `wakeword.resume` | optional `ms` | `{}`; z. B. solange die Pille selbst aufnimmt oder spricht |
| `wakeword.take_audio` | `detection`, optional `pre_ms` (Standard 1000), `max_ms` (Standard 10000) | Audio von `word_end − pre_ms` bis jetzt (`pcm16_base64`, 16 kHz mono) und `end_ms` (Wanduhr); einmalig und nur bis ~10 s nach der Auslösung |

- `mode: auto` nimmt die Aufnahmen, wenn es welche gibt, sonst den Text. `both` ist die strenge Kombination.

Notification bei Auslösung, nur an die Verbindung, die die Phrase angemeldet hat (keine Audiodaten):

```json
{"jsonrpc":"2.0","method":"wakeword.detected","params":{"subscription":"w1","detection":"d17","phrase":"Okay Lumo",
 "mode":"samples","confidence":0.58,"word_end_ms":1766500000123,"latency_ms":40}}
```

- **Zeiten:** `word_end_ms` ist die Wanduhrzeit (Unix-ms) des geschätzten Wortendes, `latency_ms` der Abstand bis
  zur Notification.
- **Satzanfang ohne Lücke:**
  1. Die App startet zuerst ihre eigene Aufnahme.
  2. Dann holt sie mit `take_audio` die Zeit seit kurz vor dem Wortende (`pre_ms`, Standard 1 s, weil die
     Wortende-Schätzung um ±0,2 s schwankt).
  3. Die Überlappung schneidet sie über `end_ms` ab.
  Die Laufzeit nimmt dafür nicht länger auf; der Ringpuffer läuft ohnehin.
- **Aufnahmen werden nicht gespeichert:** Die Laufzeit behält nur die Vorlagen (Merkmale, ~20 kB, ohne Audio). Sie
  liegen im Datenordner der Laufzeit und werden beim Abmelden bzw. Deinstallieren gelöscht.

### Lizenzen (Ergänzung)

| Teil | Lizenz | Folge |
|---|---|---|
| ZIPA-CR small 300k (Gewichte) | CC BY 4.0 | Namensnennung in den Lizenzhinweisen |
| ZIPA-Code (`lingjzhu/zipa`) | MIT | wird nicht gebraucht (nur das ONNX-Modell) |
| zipfa-german / zipfa-english | Apache 2.0 | verworfen, gelöscht |
| Parakeet TDT 0.6B v3 | CC BY 4.0 | nur Vergleich |
| Googles `speech_embedding` (QbE) | Apache 2.0 | aus dem TF-Hub-Original selbst konvertieren (siehe oben) |
| Kalibrier-Posteriors | abgeleitet aus MLS (CC BY 4.0) und DEMAND | Namensnennung; keine Audiodaten im Modul |

### Dateien und Reproduktion

- `src/ctc.rs` – CTC-Modell (Kaldi-Fbank → `log_probs`) und gefensterter Betrieb (`ChunkedCtc`).
- `src/kwspot.rs` – Spotter (Viterbi über Laut-Slots, Pause danach, Wortminimum als Option).
- `src/g2p.rs` – Aussprache-Regeln de/en, Lautklassen, Text-Abgleich (Levenshtein, Kölner Phonetik).
- `src/parakeet.rs` – Parakeet-TDT-Dekoder mit Wortzeiten (nur Vergleich).
- `src/bin/wakeword/asr.rs` – `asr-dump` (Posteriors bzw. Parakeet-Transkripte speichern), `asr-eval`,
  `asr-eval-enroll`, `asr-debug`, `ctc-trace`; Detektor `cpu --engine ctc`.
- `src/bin/wakeword/qbe.rs` – `qbe-dump` (Merkmale speichern), `qbe-eval` (QbE, mit `--zipa` die Kombination).
- `scripts/prepare_data.py` – neue Phrasen „Okay Lumo“, „Hallo Rechner“ mit Verwechslern (`--words`, `--src`).
- Umgebungsvariablen nur für Messungen:
  - `WAKEWORD_MODELS`: Modellordner, z. B. der des Haupt-Checkouts aus einem Worktree.
  - `WAKEWORD_CLAMP`: Untergrenze der Posteriors.
  - `WAKEWORD_SPARSE`: nur die k besten Token. Ändert die Wertung selbst, verworfen.
  - `WAKEWORD_PREPACK=0`.
  - `WAKEWORD_OPT`: Optimierungsstufe.
- **Behalten** (git-ignoriert, unter `models/` des Haupt-Checkouts):
  - `asr/zipa-s/` (`model.int8.onnx` + `tokens.txt`, 68 MB), von
    `https://huggingface.co/anyspeech/zipa-small-crctc-300k`.
  - `vad/silero_vad.onnx` (2,2 MB, eigene Kopie). Quelle: `snakers4/silero-vad`,
    `src/silero_vad/data/silero_vad.onnx`, Commit `63d4a2a`, wie im Modellkatalog der App.
  - Der Merkmalteil liegt schon in `models/oww`.
- **Gelöscht:** zipfa-de/-en, alle Dumps unter `out/`, Python-Umgebung.
- **Parakeet** (nur für `--parakeet`) nicht kopiert. Quelle: `istupakov/parakeet-tdt-0.6b-v3-onnx` (Commit
  `2b137cc`, Dateien `nemo128.onnx`, `encoder-model.int8.onnx`, `decoder_joint-model.int8.onnx`, `vocab.txt`), wie
  im Modellkatalog.
- Neue Testdaten (TTS-Clips und Ströme für Lumo/Rechner, Verwechsler-Ströme) mit `scripts/tts_windows.ps1` und
  `prepare_data.py --words lumo,rechner` neu erzeugen.

```powershell
$env:ORT_DYLIB_PATH = "…\third_party\onnxruntime-win-arm64-1.32.0\lib\onnxruntime.dll"
# Text: Posteriors einmal speichern (immer hinter dem Silero-Gate), dann beliebig auswerten
.\target\release\wakeword.exe asr-dump --model models\asr\zipa-s --pos testdata\streams\pos_lumo.wav --out out\dumps\zipa-s\pos_lumo
.\target\release\wakeword.exe asr-dump --model models\asr\zipa-s --list testdata\lists\mls_test.txt --out out\dumps\zipa-s\mls
.\target\release\wakeword.exe asr-eval --dumps out\dumps\zipa-s --phrases "lumo=Okay Lumo;jarvis=Hey Jarvis" --neg mls,noise,fleurs --alpha 0 --ins 2 --thresholds 0.1,0.15,0.2,0.3 --out out\eval\zipa.json
.\target\release\wakeword.exe asr-eval-enroll --dumps out\dumps\zipa-s --phrases "lumo=Okay Lumo" --alpha 0 --ins 2
# Aufnahmen (QbE): Merkmale speichern, auswerten (mit --zipa die Kombination)
.\target\release\wakeword.exe qbe-dump --pos testdata\streams\pos_lumo.wav --out out\emb\pos_lumo
.\target\release\wakeword.exe qbe-eval --emb out\emb --phrases "lumo=Okay Lumo" --neg mls,noise,fleurs --center --takes 3 --thresholds 0.45,0.5,0.55
# Echtzeit-CPU/RAM
.\target\release\wakeword.exe cpu --engine ctc --vad --model models\asr\zipa-s --phrase "Okay Lumo" --wav testdata\cpu\speech.wav --seconds 120
```
