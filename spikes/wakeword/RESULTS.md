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
