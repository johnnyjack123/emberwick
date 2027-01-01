# Plan: Emberwick – Assistent und Bildschirmsuche für Windows on Snapdragon

Ziel: ein KI-Assistent und eine Bildschirmsuche (Bereich einkreisen, Text erkennen, nachfragen oder an Google Lens
geben), wie man sie von Smartphones kennt, aber als winzige native Windows-App.
Click to Do soll damit ersetzt werden; dessen Stack belegt auf dem Zielgerät ~480 MB privaten RAM.

**Wichtigste Anforderung:** minimaler RAM im Ruhezustand (< 5 MB). Während der Nutzung darf es mehr sein,
danach muss alles wieder freigegeben werden.

Zielgerät: Snapdragon X Elite (X1E80100), 16 GB RAM, Windows 11 ARM64.

## Name und Produkte

Bis Dezember 2026 lief das Projekt unter dem Arbeitsnamen „cts“ und dem Namen einer Google-Funktion; das Repo wird
öffentlich, deshalb heißt es jetzt **Emberwick** (Glut und Docht, passend zur Flamme im Symbol). Der Zwischenname
„Pilotlight“ fiel weg: In Klasse 9 (Software) gab es eine frische US-Anmeldung und eine australische mit
Flammen-Logo. Für „Emberwick“ fand die Markensuche nur einen Eintrag in Klasse 33 (Spirituosen). Zwei Produkte:

- **Emberwick**: die Apps – Hintergrundprozess, Bildschirmsuche, Assistent und Client-App. Ihr Setup bringt die
  Laufzeit mit.
- **Emberwick Runtime**: die lokale KI-Laufzeit aus Phase 7, ein eigenes Produkt für beliebige Programme.

Der Name steht nur in den Konstanten von `crates/core/src/app.rs`, in Crate- und Programmnamen, Manifesten,
`.rc`-Dateien, Packaging-Skripten, CI und Doku; ein weiteres Umbenennen ist Suchen und Ersetzen von `Emberwick`,
`emberwick` und `EMBERWICK`. Daraus folgen Ordner (`%LOCALAPPDATA%\Emberwick`, `%APPDATA%\Emberwick`,
`%LOCALAPPDATA%\Programs\Emberwick`), Registry (`HKCU\Software\Emberwick`, Deinstallationseintrag und Autostart-Wert
`Emberwick`), Sparse-Paket (`Emberwick.App`, Herausgeber `CN=Emberwick`, Protokoll `emberwick-copilotkey`), Link
`emberwick-runtime:`, Pipe (`Emberwick.Runtime.<Hash des Kontos>`) und Umgebungsvariablen (`EMBERWICK_*`). Eine
Installation unter dem alten Namen wird nicht übernommen: vorher deinstallieren, dann neu installieren (Modelle lassen
sich vorher nach `%LOCALAPPDATA%\Emberwick\models\` verschieben).

## Entscheidungen

| Thema | Entscheidung |
|---|---|
| Sprache | Rust (`windows-rs`), Ziel `aarch64-pc-windows-msvc` |
| Overlay + Pille | eigenes UI mit Direct2D / DirectWrite / DirectComposition, kein UI-Framework |
| Markdown | Parser `pulldown-cmark`, eigenes Layout (DirectWrite) für die Pille |
| Client-App | Slint (Fluent-Stil) mit dem Software-Renderer (gemessen, siehe Erkenntnisse); kein Mica, weil der Software-Renderer eine undurchsichtige Fläche zeigt, stattdessen der helle bzw. dunkle Fluent-Hintergrund mit passend gefärbter Titelleiste. Markdown dort über Slint-Elemente bzw. `StyledText` |
| Auslöser | Copilot-Taste, bevorzugt über die offizielle Schnittstelle „Copilot hardware key provider“ (Sparse-Paket, Tippen / Halten-Start / Halten-Ende als Fenstermeldung an den laufenden Hintergrundprozess); Rückfallebene: Low-Level-Hook auf LWin+LShift+F23. Standard: Tippen = Bildschirmsuche, Halten = Assistent mit Push-to-Talk (schickt beim Loslassen ab). Seit Schema 4 hat jede App einen Schalter und eine eigene Liste von Tastenkürzeln (`{assistant,circle,launcher}.shortcuts`, je Eintrag Tasten oder `copilot` und „kurz drücken“/„gedrückt halten“); die Art des Drückens entscheidet nur zwischen zwei Apps auf derselben Taste (`emberwick_core::shortcut`, `docs/ui-plan.md` §14) |
| OCR | PaddleOCR PP-OCRv5 (Erkennung + Latin-Modell für Deutsch) über ONNX Runtime auf der CPU; austauschbar (`OcrEngine`) |
| OCR-Ablauf | einmal den ganzen Screenshot erkennen, danach markiert man Text direkt im Screenshot (Wortauswahl) |
| Kopierter Text | Die Zeilen eines Absatzes werden zu einer Zeile verbunden, am Zeilenende getrennte Wörter wieder zusammengesetzt („Zei-“ + „len“, aber „E-“ + „Mail“ bleibt). Eine neue Zeile beginnt bei mehr Abstand als zwischen den übrigen Zeilen, bei Einzug, Aufzählungszeichen, Code, einem Link allein in seiner Zeile oder wenn eine Zeile vor dem rechten Rand endet; Menüs, Listen, Tabellen und Code behalten ihre Zeilen. Im Zweifel bleibt der Umbruch. Schiefer Text (etwa ein schräg gescanntes Blatt) wird entlang seiner Zeilen markiert und in der richtigen Reihenfolge gelesen; die Lage jeder Zeile kommt aus der Texterkennung (`apps/emberwick/src/circle/text.rs`). Ohne Bildschirm prüfen: `--snapshot` schreibt `text.txt` mit dem Text von Strg+A, Strg+C |
| Handschrift | nicht lokal; Aktion „Mit KI lesen“ schickt den Ausschnitt an ein Bildmodell (DeepSeek V4.1 Flash, vom Nutzer getestet: stark) |
| Spracherkennung | lokal; Silero VAD (erkennt, *wann* gesprochen wird) + Erkenner (macht daraus Text); austauschbar (`SpeechEngine`). Empfehlung nach Benchmark: Parakeet TDT 0.6B v3 als Standard, Whisper small-q8_0 als sparsame Alternative (Entscheidung des Nutzers offen). Rückfallidee: Push-to-Talk |
| Markdown in der Client-App | Slint-Elemente bzw. `StyledText`; gemeinsamer Parser mit der Pille |
| LLM | Liste von Anbietern (`assistant.providers`), zwischen denen man im Tab „Assistent“ wechselt; der ausgewählte (`assistant.active`) antwortet. Arten: OpenRouter (Standard, hauptsächlich DeepSeek), jeder OpenAI-kompatible Dienst mit eigener Adresse (OpenAI, Mistral, Groq, Gemini, lokal Foundry Local, LM Studio oder Ollama, dort ohne Schlüssel) und Anthropic direkt; Vorlagen füllen Adresse und Modell für Foundry Local, LM Studio und Ollama. Je Anbieter eigener Schlüssel im Anmeldeinformationsspeicher (die ersten Einträge je Art unter den alten Namen) und eigenes Modell. Ein OpenAI-kompatibler Eintrag kann einen „lokalen Server“ haben (`local_server`: `none` oder `foundry`, erweiterbar): Bei einer lokalen Adresse lässt der Assistent dann die Laufzeit Foundry starten und das Modell laden (Modul `llm`, `llm.endpoint`); ein frei eintragbarer Befehl ist bewusst nicht vorgesehen. Bildschirm wird als Text (lokale OCR) oder als Bild (nur Bildmodelle) gesendet, jedes Mal bestätigt. Unter jeder Antwort Modell und Kosten (OpenRouter: echte Kosten; andere Dienste nur mit eigenen Preisangaben, als „≈“ markiert), auf Wunsch „Erweiterte Metadaten“: Anbieter, Tarif, alle Token-Zahlen |
| Websuche | Schalter „Im Web recherchieren“ (`assistant.web`, aus): Das Modell bekommt die Werkzeuge `web_search` und `fetch_page` (Tool Calling; wo der Dienst oder das Modell keine Werkzeuge kann, ein Textprotokoll `[[search: …]]`). Suchmaschinen: Wikipedia (ohne Schlüssel, Rückfall bei jedem Fehler), eigene SearXNG-Instanz (JSON, optional Basic-Anmeldung oder Header), Brave Search und Tavily (Schlüssel); DuckDuckGo bewusst nicht (keine offizielle Schnittstelle). Ergebnisse gelten nur als Daten (`<web_data>`), Seiten nur über http/https an öffentliche Adressen, Adressen außerhalb von Suchergebnissen, Frage und Bildschirmtext nur nach Rückfrage; Quellen unter der Antwort |
| Google Lens | lokale HTML-Seite sendet das Bild aus dem eigenen Browser in einem neuen Tab (`lens.google.com/v3/upload`, Feld `encoded_image`) |
| Speicher | Einstellungen als TOML, Verlauf in SQLite (`%LOCALAPPDATA%\Emberwick\history`), API-Key im Windows-Anmeldeinformationsspeicher |
| Dateizugriff | nur über `emberwick_core::files` (fsguard, verweigert alles nicht Erlaubte): Wurzeln je Rolle mit den kleinsten nötigen Rechten, Markierung für jeden eigenen Ordner, rekursives Löschen nur markierter Ordner ohne Links; Durchsetzung über Clippy und Bypass-Scan in der CI. Rollen in `docs/files.md` |
| Laufzeit für Modelle | ONNX Runtime 1.32 (win-arm64), unter `third_party/` (nicht im Repo) |

## Architektur

```
emberwick.exe            läuft dauerhaft (< 5 MB): Hook, Tray, startet die anderen
emberwick.exe --circle   Bildschirmsuche: Overlay, PaddleOCR, Lens    → beendet sich danach
emberwick.exe --assist   Pille: Spracherkennung, KI-Dienst, Markdown  → beendet sich danach
emberwick-app.exe        Client-App (Slint): Verlauf (fortsetzbar) und je Funktion eine Seite mit Schalter, Kürzeln, Einstellungen
emberwick-runtime.exe    Emberwick Runtime: lokale KI-Laufzeit für andere Programme (auch `emberwick.exe --runtime`)
                          → startet bei Bedarf, beendet sich ohne Clients und geladene Modelle

Austauschbar:  OcrEngine (Paddle | Windows)   SpeechEngine (Whisper | Parakeet)   LLM-Anbieter (OpenRouter | OpenAI-kompatibel | Anthropic)
               Websuche (Wikipedia | SearXNG | Brave | Tavily)
```

Pille und Client-App teilen sich das Backend des Assistenten (`crates/assist`, `emberwick-assist`): Anbieterwahl (ohne
Internet auf Wunsch der lokale Anbieter, `assistant.offline_provider`), Websuche, Anfrage, Kosten, Quellen und Verlauf.

Der Arbeitsprozess beendet sich nach jeder Nutzung. So gibt Windows garantiert allen Speicher zurück
(Grafik, Screenshot-Puffer, Modelle).

## Phasen

| Phase | Inhalt | Status |
|---|---|---|
| 0 – Prototypen | siehe unten | ✅ Copilot-Taste: unsigniertes Paket ist in den Einstellungen nicht auswählbar → signiertes Paket (`packaging/register-signed.ps1`) |
| 1 – Fundament | Workspace, Einstellungen, Secret-Speicher, SQLite-Verlauf, Hintergrundprozess, IPC; Engines als Crates (`emberwick-ocr`, `emberwick-net`, `emberwick-speech`, gemeinsame ONNX-Runtime-Umgebung in `emberwick-ort`) | ✅ Hintergrundprozess 2,1 MB privat im Ruhezustand (2,8 MB, seit `emberwick.exe` auch Overlay und Pille enthält); Tray-Menü und Explorer-Neustart noch nicht von Hand geprüft |
| 2 – UI-Baukasten | Animationen, Hell/Dunkel/Akzent, Textfeld, Scrollen, Markdown-Darstellung | ✅ Pille 17–20 MB privat, erstes Bild nach 61 ms, 60 fps ohne Aussetzer, Markdown-Neulayout ~0,04 ms pro Token. Tastatur/IME noch nicht live getestet |
| 3 – Bildschirmsuche | Aufnahme, Glow-Overlay, Einkreisen, OCR mit Wortauswahl, Aktionsleiste, Lens | ✅ mit Testbild durchgespielt: erstes Bild nach 55–70 ms an DWM übergeben, Textstellen nach ~0,6 s, eingekreister Bereich ~0,27 s nach Anfrage lesbar, alles nach ~2,1 s; Spitze ~230 MB privat. Ohne Bildschirm: 3,6–3,8 ms pro Frame bei laufender OCR. Mit eingeschaltetem Bildschirm, Stift/Touch, mehreren Monitoren und echter Aufnahme noch von Hand prüfen |
| 4 – Pille | Live-Transkript, Bildschirm-Bestätigung (Text/Bild), Streaming, Rückfragen, Verlauf | ✅ mit Testaudio, Testbild und Test-Server durchgespielt: erstes Bild nach 56–88 ms, Pille 17,5–21 MB privat, Diktat bis ~775 MB, danach 33 MB (ONNX Runtime bleibt bis Prozessende), OCR bis 183 MB; Sprechende → Anfrage ~1,0–1,25 s, Halten loslassen → Anfrage 0,23 s. Schließt beim Klick daneben; eine laufende Antwort holt der Prozess ohne Fenster zu Ende und speichert sie im Verlauf. Eigene Stimme, echter Schlüssel und Fokus nach der Copilot-Taste noch von Hand prüfen |
| 5 – Client-App | Verlauf, Einstellungen, Modell-Downloads | ✅ Slint mit Software-Renderer: Fenster nach ~30 ms, 14 MB privat. Verlauf mit Suche und Export, alle Einstellungen aus dem Schema erzeugt, API-Key nur im Anmeldeinformationsspeicher, Modell-Downloads mit SHA-256 (nur Silero real getestet). Echter Key, Downloads großer Modelle und Tastenkürzel-Aufnahme noch von Hand prüfen |
| 6 – Feinschliff | RAM-Ziele messen, mehrere Monitore/DPI, Admin-Fenster; Installer `emberwick-setup.exe` für arm64 und x64 (`packaging/build-setup.ps1`, siehe `packaging/README.md`): installiert pro Nutzer ohne Adminrechte, Autostart, Startmenü, Deinstallation, Modelle zum Auswählen; fragt nach der Copilot-Taste und erkennt sie, indem man sie einmal drückt (Windows bietet keine Abfrage). Nur dann Zertifikat nach UAC-Abfrage in `TrustedPeople` und Paket registrieren, sonst ein freies Tastenkürzel; Halten beim zusätzlichen Tastenkürzel erkennen, damit Push-to-Talk auch ohne Copilot-Taste geht; DLLs der Worker verzögert laden (Hintergrundprozess wieder ~2 MB); `speech.language` und `ocr.engine = windows` sind noch ohne Wirkung | Installer gebaut und im Probelauf (`--dry-run --target`) mit allen Seiten geprüft, Modell-Download und Reparatur echt getestet; die echte Installation macht der Nutzer. Tastenkürzel unterscheidet Tippen und Halten (300 ms; Ablauf per Unit-Test geprüft, an der Tastatur noch von Hand prüfen). Rest offen |
| 7 – Lokale KI-Laufzeit | siehe „Phase 7: eigene lokale KI-Laufzeit“ | Schritt 1 ✅ (Branch `feat/runtime-core`): Laufzeit-Kern mit Modulen `ocr` und `stt`, Start bei Bedarf, Rust-Client, `--rpc`, API-Doku `docs/runtime-api.md`. Im Leerlauf 0 MB (kein Prozess), gestartet ohne Modelle 1,8 MB privat; Messwerte unten. Schritt 2 ✅ (Spike). Schritt 3 ✅ (Branch `feat/semantic-search`): Module `embed` und `index`, Freigaben je Programm mit Zustimmung über die Laufzeit-Verwaltung, Abgleich über die Aufgabenplanung; 2.000 Notizen: Suche warm 25–30 ms (Gemma) bzw. ~11 ms (e5), Abgleich ohne Änderung 0,33 s; Messwerte unter „Semantische Suche“. Verwaltung ✅ (Branch `feat/runtime-manager`): eigene App „Emberwick Runtime“ mit Zustimmungsdialog, Modulen, Modellen, Freigaben und Index; Dialog erstes Bild nach 41–63 ms, 6,2 MB privat; Hauptfenster nach 23–32 ms, 12 MB privat; Messwerte unter „Verwaltung“. Fotosuche ✅ (Branch `feat/photos`): Modul `photos` (SigLIP 2), Fotoordner mit eigener Zustimmung, Abschnitt „Fotos“ im Launcher; 0,43 CPU-s je Foto, Anfrage warm 66–69 ms, kalt 1,5 s; Messwerte unter „Fotosuche und Schlagwörter“. Schritte 4–5 offen |
| 8 – Launcher | Suchfenster auf Alt+Leertaste (`emberwick.exe --launcher`, kurzlebig wie die Pille): Apps, Dateien aus der Windows-Suche, Notizen über die Laufzeit, „Assistent fragen“, Websuche; Seite „Suche“ in der Client-App | ✅ (Branch `feat/launcher`): an DWM übergeben nach 46–51 ms, 21–23 MB privat, Apps sofort (Cache), Dateien nach ~25 ms, Notizen nach Bedeutung warm ~0,2 s, kalt ~1 s; Hintergrundprozess 2,9 MB. Messwerte unter „Launcher“. Tastatur, Fokus nach Alt+Leertaste und Obsidian-Öffnen noch von Hand prüfen |
| später | NPU-Experimente, Windows-OCR als zweite Engine | offen |

### Phase 7: eigene lokale KI-Laufzeit

Ein schlanker Gegenentwurf zum KI-Stack von Windows: lokale KI-Dienste hinter einer Schnittstelle, die jedes
Programm des Nutzers verwenden kann (eigene Apps, Skripte, später ein Obsidian-Plugin), statt sie neu zu bauen.

- **Eigenes Produkt (Emberwick Runtime):** Die Laufzeit braucht weder die Bildschirmsuche noch den Assistenten noch deren
  Hintergrundprozess. Crates `emberwick-runtime` (Bibliothek und `emberwick-runtime.exe`) und `emberwick-runtime-client`; `emberwick.exe
  --runtime` startet dieselbe Laufzeit, solange der Installer `emberwick-runtime.exe` noch nicht mitliefert. Die Laufzeit
  zieht keinen UI-, Overlay- oder Pillen-Code mit. Alle Namen (Pipe, Mutex, Registry, Programm) kommen aus
  Konstanten in `emberwick-core`.
- **Lebenszyklus:**
  - Die Laufzeit besitzt die Pipe, solange sie läuft. Clients starten sie bei Bedarf: Fehlt die Pipe, startet der
    Client das Programm aus `HKCU\Software\Emberwick\Runtime` (`Path`, schreibt der Installer) und verbindet
    sich, sobald die Pipe da ist.
  - Ohne Clients und geladene Modelle beendet sie sich nach 10 s. Eine Installation ohne Nutzung kostet also 0 MB.
  - Eine Instanz pro Sitzung über einen Mutex. Beim Beenden nimmt sie zuerst keine Verbindungen mehr an, dann gibt
    sie den Mutex frei; ein Client, der genau dazwischen kommt, startet die nächste Instanz, die auf den Mutex wartet.
    Vor dem Schließen belegt sie ihre wartenden Instanzen selbst, denn ein abgebrochenes `ConnectNamedPipe` lässt eine
    Instanz weiter warten: Ein Client, der in diesem Moment kam, bekam sonst eine Verbindung, die gleich wieder zuging
    (selten in der CI). Jetzt bekommt er `ERROR_PIPE_BUSY` und wartet, bis die Pipe verschwunden ist.
    Getestet mit 8 gleichzeitig startenden Clients und 30 Verbindungen rund um das Beenden; dazu ein Stresstest
    (`--ignored`) mit 6 Laufzeiten und je 100 Verbindungen genau im Moment des Beendens: vorher gingen in 16 von 20
    Läufen Verbindungen verloren, jetzt in keinem von 20 (zusammen 12 000 Verbindungen, 6 685 Laufzeit-Starts).
- **Module:** Jeder Dienst ist ein Modul mit Manifest in `emberwick-models` (`crates/models/src/modules.rs`): `id`, Name
  und Beschreibung (de/en), Methoden, die eigenen Modellpakete und Datenordner, Standard-Leerlaufzeit. Zustände: nicht
  installiert → installiert und eingeschaltet → installiert und abgeschaltet (`[runtime.<id>] enabled`, Modelle
  bleiben). Sauberes Deinstallieren löscht Pakete und Datenordner des Moduls (Daten liegen im Manifest, eine
  Oberfläche fehlt noch). `runtime.modules` liefert die Manifeste, damit Apps ihre Pflicht- und optionalen Module
  prüfen können. Dazu `embed` und `index` (semantische Suche), `tts` (Sprachausgabe) und `wakeword` (Weckwort).
- **Schnittstelle:**
  - JSON-RPC 2.0 als zeilenweises UTF-8-JSON über die Named Pipe `\\.\pipe\Emberwick.Runtime.<h>`, `<h>` = die
    ersten 16 Hex-Zeichen von SHA-256 über `<Domäne>\<Benutzer>` (A–Z klein). Pipe-Namen sind rechnerweit, so hat
    jeder angemeldete Benutzer seine eigene Laufzeit. Laufzeit und Rust-Client nehmen das Konto aus dem Token
    (`LookupAccountSidW`), andere Clients aus `USERDOMAIN` und `USERNAME`; Windows setzt beides aus demselben Konto.
    Vorher stand die SID im Namen; die herauszufinden braucht in Node `whoami.exe` oder die Registry, und Obsidians
    Prüfung bemängelt Plugins, die Programme starten. Der Installer trägt den vollständigen Namen zusätzlich unter
    `HKCU\Software\Emberwick\Runtime` (`Pipe`) ein. Einzelheiten und Testvektoren in `docs/runtime-api.md`
    („Pipe-Name“).
  - Zugriff nur für den eigenen Benutzer (ACL, der Benutzer ist auch Besitzer), keine Verbindungen übers Netz
    (`PIPE_REJECT_REMOTE_CLIENTS`), erste Instanz exklusiv (`FILE_FLAG_FIRST_PIPE_INSTANCE`); der Rust-Client
    verbindet sich mit `SECURITY_IDENTIFICATION` und nur, wenn die Pipe dem Benutzer gehört. Der Name selbst schützt
    nichts, er macht die Laufzeit nur pro Benutzer eindeutig.
  - Start ohne eigenes Programm: Clients, die nichts starten dürfen (Obsidian-Plugin), öffnen den Link
    `emberwick-runtime:`. Der Installer registriert ihn pro Benutzer unter `HKCU\Software\Classes` mit festem Befehl
    `"<emberwick.exe>" --runtime`, ohne `%1`: Der Link erreicht das Programm nie, und ein Start schadet nicht (läuft
    schon eine Laufzeit, endet die neue; sonst endet sie nach 10 s ohne Clients).
  - Fortschritt und Live-Ergebnisse kommen als Notifications. Bilder und Audio gehen als Dateipfad oder Base64.
  - Node/Electron (Obsidian) erreicht Named Pipes direkt über `net.connect`; eine HTTP-Brücke ist deshalb nicht
    nötig und bleibt höchstens eine spätere Option.
- **Methoden v1:** `runtime.hello`, `runtime.status` (Module, Modellpakete, Speicher), `runtime.modules`,
  `ocr.recognize`, `stt.transcribe` (mit `stt.segment`-Notifications). Seit Schritt 3 `embed.texts`, `index.*`
  (mit `index.progress`) und für die Verwaltung `runtime.consent.*` und `runtime.approvals.*`.
- **Messwerte Schritt 1** (Release, Rechner unter Last durch parallele Builds, CPU 85–98 %; Zeiten deshalb eher zu
  hoch):

  | | privat | Working Set |
  |---|---|---|
  | nicht gestartet | 0 MB | 0 MB |
  | gestartet, keine Modelle | 1,8 MB | 10,7 MB |
  | OCR geladen | 164 MB | 185 MB |
  | OCR und Spracherkennung geladen | 1016 MB | 1036 MB |
  | nach dem Entladen (ONNX Runtime bleibt bis Prozessende) | 16,3 MB | 38 MB |
  | Hintergrundprozess der Apps | unverändert | |

  Start bis zur ersten Antwort ~30 ms. OCR 900×300: kalt 0,9 s (davon Laden 0,2 s), warm 0,6 s; Bildschirm 150 %
  (134 Zeilen) 3,6 s. Spracherkennung 5 s Audio: kalt 1,6 s (Laden 1,3 s), warm 0,19 s für 2,9 s Audio.
- **Verwaltung:** Die Laufzeit selbst bleibt ohne Oberfläche, damit andere Programme sie ohne UI-Code nutzen.
  Dazu kommt ein eigenes kleines Programm „Emberwick Runtime“ mit Startmenü-Eintrag (Slint, startet nur bei Bedarf,
  spricht dasselbe JSON-RPC): Module mit Größe, Zustand und den Apps, die sie nutzen; installieren, abschalten,
  sauber deinstallieren; Modellwahl (Gemma oder e5); freigegebene Ordner je App mit Widerruf; Indexstand; Weckwort.
  Die Freigabe-Abfrage für Ordner kommt ebenfalls von diesem Programm.
  - **Stand** (Branch `feat/runtime-manager`): `apps/emberwick-runtime-manager` (`emberwick-runtime-manager.exe`,
    Slint mit Software-Renderer, Fluent-Bausteine aus dem neuen Crate `emberwick-fluent`, den auch die Client-App
    nutzt). Seiten Module (Zustand, Größe, nutzende Apps; installieren, ein/aus, deinstallieren mit Rückfrage),
    Modelle (Gemma oder e5 nach `[runtime.embed] model`, Downloads mit SHA-256 und Gemma-Hinweis), Freigaben (je
    Programm mit Widerruf) und Index (Zustand, Notizen, letzter Abgleich, Größe, „Jetzt abgleichen“ über
    `index.sync` mit `any_app`). `--consent <id>` ist der Zustimmungsdialog: immer oben, blinkt in der Taskleiste,
    „Ablehnen“ im Fokus, „Erlauben“ erst nach 1 s, Restzeit, mehrere Anfragen nacheinander in einem Fenster;
    Schließen und Esc lehnen ab. Das Setup liefert die Verwaltung für arm64 und x64 mit, legt „Emberwick Runtime“
    im Startmenü an und trägt `Manager` ein. Eigene fsguard-Rollen `Manager` und `ManagerConsent`
    (`docs/files.md`). Die installierte Laufzeit und Verwaltung ignorieren alle `EMBERWICK_*`-Variablen; jede andere
    Kopie nimmt die Zustimmungs-Variablen nur mit eigenem Datenordner an (`docs/runtime-api.md`).
  - **Messwerte** (Profil `ci`, Software-Renderer, Fenster außerhalb des Bildschirms; erstes Bild ab Prozessstart):
    | | erstes Bild | privat | Working Set |
    |---|---|---|---|
    | Zustimmungsdialog mit echter Laufzeit | 41 / 63 / 47 ms (Anfrage geladen nach 13–32 ms) | 6,2 MB | 26,6 MB |
    | Zustimmungsdialog (`--demo`) | kalt 169 ms, warm 22 ms | 6,2 MB | 26,6 MB |
    | Hauptfenster mit echter Laufzeit | 23–32 ms (zwei Ausreißer unter Last: 157 und 359 ms) | 11,8–12,3 MB | 32 MB |

    Die Verwaltung läuft nur, solange sie offen ist; der Hintergrundprozess linkt sie nicht und ist unverändert
    (nicht neu gemessen: ein zweiter Hintergrundprozess aus dem Worktree hätte Autostart und Tray des Nutzers
    berührt). Die Pipe-Anfragen laufen auf einem eigenen Thread, das erste Bild wartet nie auf die Laufzeit.
  - **Abweichungen:** „Jetzt abgleichen“ braucht `any_app: true` und die Verwaltung, weil sonst jeder Test-Client als
    Verwaltung gälte. Fehlt `config.toml`, legt die Verwaltung sie nicht an (ihre Rolle darf nur ändern; das Setup
    legt sie an). Der Zustimmungsdialog hat keine Skriptschritte (`--do`), getestet ist er über `ConsentQueue`
    gegen eine Attrappe und gegen die echte Laufzeit.
- **Offen:** ~~Installer liefert noch kein eigenes `emberwick-runtime.exe` und trägt `emberwick.exe` ein~~ (erledigt 27.12.:
  `emberwick-runtime.exe` als Anwendung `App` des Pakets wie zuvor, `emberwick.exe --runtime` reicht weiter); Updates warten, solange
  eine Laufzeit läuft (der Installer wartet 5 s auf Prozesse im Installationsordner); ~~bei mehreren angemeldeten
  Benutzern gehört die Pipe dem ersten~~ (erledigt: Pipe je Benutzer); Whisper ist in `emberwick` nicht einkompiliert (Laufzeit
  nimmt dann Parakeet); Bilddekodierung (WIC) doppelt sich mit der App; ~~Oberfläche zum Deinstallieren von
  Modulen~~ (erledigt: Verwaltung).
- **Reihenfolge:**
  1. Laufzeit-Kern mit OCR und Spracherkennung (Datei), Rust-Client, Befehlszeile zum Testen, API-Doku.
  2. Spike Einbettungsmodelle (Deutsch, Größe, RAM, Tempo, Tokenizer in Rust) und Index (SQLite) – ✅
     `spikes/embed-bench`, Ergebnis unter „Semantische Suche“.
  3. Semantische Suche als Dienst.
  4. Kleines JS-SDK und Obsidian-Plugin.
  5. Circle und Pille auf die Laufzeit umstellen, wenn es sich lohnt (warmer Dienst gegen einen Prozesswechsel).
- **Semantische Suche** (Ergebnis von `spikes/embed-bench`):
  - Modell: embeddinggemma-300m als 4-Bit-ONNX (`onnx-community/embeddinggemma-300m-ONNX`, `model_q4`, 207 MB,
    Gemma Terms of Use). Kleine Alternative: multilingual-e5-small (`model_quantized`, MIT, 129 MB, 5–7× weniger
    CPU, etwas schwächer, sprachübergreifend deutlich schwächer). Beide liegen unter `models\embed\`.
  - Tokenizer: `tokenizers` 1.0 mit Feature `regex` (reines Rust).
  - Vektoren int8 je Vektor in SQLite, Chunks ~256 Tokens mit Überschriftenpfad, Suche per Brute Force im RAM.
    Eine Datenbank je Ordner unter `%LOCALAPPDATA%\Emberwick\index\`, FTS5 für den Stichwortmodus.
  - Methoden: `embed.texts`, `index.add_folder`, `index.sync`, `index.search` (`semantic` | `hybrid` |
    `keyword`), `index.status`/`list`/`remove`, Notification `index.progress`; Präfixe setzt die Laufzeit.
  - Abgleich ohne dauerhaften Dateiwächter und nie vor einer Suche (bei vielen Notizen würde jede Suche warten):
    Solange ein Ordner angemeldet ist, startet eine Aufgabe der Windows-Aufgabenplanung die Laufzeit alle 15 min
    kurz. Sie liest nur die Verzeichniseinträge der angemeldeten Ordner (Änderungszeit und Größe, ~0,1 s für
    10.000 Dateien) und merkt sich Änderungen. Gelöschte und umbenannte Dateien verschwinden sofort aus dem Index;
    Neues und Geändertes wird gebündelt eingebettet, nur am Netzteil (Bedingung der Aufgabe und Prüfung in der
    Laufzeit), EcoQoS, 2 Threads, fortsetzbar. Zwischen den Läufen kostet das 0 MB, und Änderungen bei
    ausgeschaltetem Rechner fallen beim nächsten Lauf auf. Apps brauchen keinen eigenen Wächter; `index.sync` stößt
    einen Lauf sofort an. Die Suche nimmt den aktuellen Index und nennt dessen Stand. Erstaufbau: 2.000 Notizen
    ≈ 25–35 min mit Gemma, ≈ 5 min mit e5.
  - **Stand Schritt 3** (Branch `feat/semantic-search`, API in `docs/runtime-api.md`):
    - Umgesetzt wie oben: `embed.texts` (Präfixe von der Laufzeit, int8 oder f32, Matryoshka bei Gemma), `index.*`
      mit `semantic`/`hybrid`/`keyword`, Filter `folder` (auch Unterordner eines freigegebenen Ordners),
      `path_prefix` und `kind` (`note`). Jedes Ergebnis nennt Pfad, Überschriftenpfad, Zeile, Ausschnitt, Score und
      `synced_at`. Modellwahl `[runtime.embed] model = "gemma" | "e5"`; ein Wechsel bettet beim nächsten Abgleich
      alles neu ein, ohne die Notizen neu zu lesen.
    - Freigaben je Programm (Programmdatei aus der Pipe plus Name aus `runtime.hello`) in `index\folders.json`.
      Neue Ordner nur mit Zustimmung: Die Laufzeit startet die Verwaltung mit `--consent <id>`, nur sie darf
      antworten (`HKCU\Software\Emberwick\Runtime\Manager`, schreibt künftig der Installer), Frist 2 min. Bis die
      Verwaltung da ist, gibt `EMBERWICK_DEV_AUTO_APPROVE=1` (nur Entwicklung, nirgends gesetzt) ohne Rückfrage frei.
    - Aufgabe `\Emberwick\Index Sync <SID>` über die COM-Schnittstelle der Aufgabenplanung: alle 15 min, nur am
      Netzteil, beim Wechsel auf Akku gestoppt, verpasste Läufe nachgeholt, ohne Adminrechte. Kommt mit dem ersten
      Ordner, geht mit dem letzten und beim Deinstallieren. Sie startet `--index-sync`, das der Laufzeit den Abgleich
      übergibt und sofort endet; die Laufzeit gibt danach das Modell frei und beendet sich.
    - Messwerte (Release, Snapdragon X Elite, am Netzteil, 2.000 synthetische Notizen mit 3.903 Chunks, Datenbank
      6,3 MB; Abgleich mit 2 Threads in EcoQoS):

      | | Gemma (q4) | e5-small |
      |---|---|---|
      | Erstindex 3.903 Chunks | 912 s (4,3 Chunks/s) | 64 s (61 Chunks/s, Neu-Einbetten ohne Lesen) |
      | Spitze beim Indexieren (Working Set) | 281 MB | 508 MB (davon ~275 MB Tokenizer) |
      | Suche, erste Anfrage (lädt das Modell) | 1,23 s | 0,58 s |
      | Suche warm: Anfrage einbetten + suchen | 17–21 ms + 8 ms | 2–3 ms + 8 ms |
      | `hybrid` / `keyword` warm | 17 + 16 ms / 9 ms | 2 + 9 ms / 9 ms |
      | Modell und Vektoren geladen (privat / WS) | 118 / 141 MB | 376 / 385 MB |
      | nach dem Entladen (ONNX Runtime bleibt bis Prozessende) | 16,8 / 25,6 MB | 18,6 / 28,4 MB |

      Abgleich ohne Änderung bei 2.000 Dateien 0,33–0,42 s (in der Laufzeit). Frisch gestartete Laufzeit 1,9 MB
      privat; ohne Clients beendet sie sich wie bisher, zwischen den Läufen also 0 MB. Hintergrundprozess
      `emberwick.exe` im Leerlauf weiter 2,9 MB privat. Der Erstindex mit Gemma ist mit 15 min schneller als die
      Schätzung aus dem Spike (25–35 min), weil die synthetischen Notizen kurz sind.
    - Abweichungen: Im Akkubetrieb (und ohne Modell) werden neue und geänderte Notizen gar nicht gelesen, nicht nur
      nicht eingebettet; auch die Stichwortsuche findet sie erst nach dem nächsten Lauf am Netzteil. Umbenannte
      Notizen behalten ihre Vektoren (der alte Titel steckt noch im eingebetteten Text, bis sie sich ändern).
      Versteckt heißt: Name beginnt mit einem Punkt (das Windows-Attribut „versteckt“ wird nicht geprüft). Ordner,
      die die Daten der Laufzeit enthalten (etwa das ganze Benutzerprofil), und ganze Laufwerke lehnt die Laufzeit ab.
    - Erledigt: Fotos (`kind`, siehe „Fotosuche und Schlagwörter“), Explorer-Kontextmenü (unten); Verwaltung:
      Zustimmungsdialog, Widerruf und Indexstand als eigene App, der Installer trägt `Manager` ein, und die installierte
      Laufzeit ignoriert alle `EMBERWICK_*`-Überschreibungen, sodass kein Client über seine Umgebung die Zustimmung umgeht.
  - **Einlesen „Schnell“** (`[runtime.index] speed = "fast"`, Stand 24.12.): „Sparsam“ bleibt wie oben (EcoQoS,
    2 Threads). „Schnell“ war nur 1,4-mal so schnell; zwei Gründe:
    - Windows hält die fensterlose Laufzeit als Hintergrundarbeit auf den vier Kernen, die es als Effizienzkerne
      führt (Cluster 0 des X Elite; die anderen acht sind Klasse 1). 10 rechnende Threads bekamen 3,9 Kerne, mit
      ausdrücklicher hoher QoS (`SetProcessInformation`, `EXECUTION_SPEED` in der Maske, Zustand 0) 9,7. Der alte
      Test sah das nicht, weil er erst „Sparsam“ maß und das Ende von EcoQoS die hohe QoS hinterließ; eine frisch
      gestartete Laufzeit bekam sie nie. Jetzt: hohe QoS, solange „Schnell“ einliest oder eine Suche läuft,
      sonst wieder „Windows entscheidet“ statt hoher QoS für immer.
    - Ein einzelner Abschnitt skaliert in ONNX Runtime kaum (Gemma: 1 Thread 27,7 s, 7 Threads 17,4 s, 10
      Threads mit Spinning 19,5 s bei 9,9 belegten Kernen). Stapel helfen nicht (8 Abschnitte, 10 Threads:
      16,5 s) und ändern die Vektoren (Kosinus 0,9976 zum Einzellauf). Getrennte Sitzungen mit je 1 Thread, eine
      je Kern, skalieren fast linear: 10 Sitzungen 3,6 s (9,1 Kerne). `Session::run` braucht in `ort` `&mut`
      (gleichzeitige Läufe auf einer Sitzung gelten dort als unsicher), also ein Satz Sitzungen; je Sitzung 77 MB
      (Gemma) bzw. 125 MB (e5) privat. Geteilte vorgepackte Gewichte (`PrepackedWeights`) sparen nichts, ohne
      Vorpacken nur 10 MB je Sitzung, aber 2,2-mal langsamer; Gewichte aus dem Speicher statt der Datei kosten mehr.
    - Umsetzung: Notizen bettet „Schnell“ mit so vielen Sitzungen wie Kerne bis auf zwei ein (`Workers`), nur
      wenn mindestens vier Abschnitte auf jede kommen, höchstens 1 GB zusammen und ein Viertel des freien
      Speichers; geladen (parallel, ~0,5 s) für einen Abgleich und danach wieder freigegeben. Stapel von vier
      Abschnitten je Sitzung, der längste zuerst; was in einem Stapel gelang, bleibt gespeichert, auch wenn ein
      anderer Abschnitt scheiterte. Den Tokenizer hält dabei nur kurz die Sperre des Dienstes, eine Suche wartet
      nicht auf den ganzen Stapel. Fotos skalieren mit Threads (10 Threads 1,47 s für 24 Fotos, 10 Sitzungen
      1,60 s bei +890 MB), also keine Sitzungen, aber Kerne bis auf zwei als Threads und bis zu vier Fotos
      gleichzeitig dekodiert (24 Fotos mit 12 MP: 1,7 s statt 2,6–3,0 s, +3 MB).
    - Messwerte (Profil `ci`, Snapdragon X Elite, am Netzteil, `power::tests::index_speed`: 60 synthetische
      Notizen mit 120 Abschnitten, 24 Fotos 800 × 600; vor jeder Messung 5 s Pause, weil der Rechner unter Last auf
      allen Kernen nach Sekunden heruntertaktet; Spitze privat, vor dem Laden 19–37 MB):

      | | Notizen | Abschnitte/s | Kerne | Spitze | Fotos | Fotos/s | Kerne | Spitze |
      |---|---|---|---|---|---|---|---|---|
      | Sparsam | 23,1 s | 5,2 | 1,3 | 129 MB | 5,1–5,7 s | 4,2–4,7 | 1,8 | 120 MB |
      | Schnell bisher, frische Laufzeit | 18,6–18,8 s | 6,5 | 1,7 | 130 MB | 3,7 s | 6,5 | 3,3 | 124 MB |
      | Schnell bisher, wie der alte Test maß | 17,1 s | 7,0 | 2,0–2,3 | 131 MB | 1,9 s | 12,5 | 5,5 | 124 MB |
      | Schnell neu (10 Sitzungen bzw. 10 Threads) | 5,1–5,3 s | 22,6–23,8 | 9,3 | 953 MB | 1,5 s | 15,6–16,5 | 8,0 | 141 MB |

      Schnell ist damit bei Notizen 4,4-mal, bei Fotos 3,6-mal so schnell wie Sparsam; die Notizen brauchen dafür
      rund 820 MB mehr, solange sie eingelesen werden. Lesen und Schneiden der 60 Notizen kostet 0,1 s.
  - Explorer: Ins Suchfeld des Explorers kann sich kein Programm einklinken (keine offizielle Schnittstelle).
    Stattdessen ein Kontextmenü-Eintrag an Ordnern („Mit Emberwick durchsuchen“, `IExplorerCommand` über das
    vorhandene Paket), der den Launcher auf diesen Ordner eingegrenzt öffnet.
    - Stand: gebaut (`apps/emberwick-shell`, `emberwick_shell.dll`). Erster Versuch im echten Explorer (24.12.):
      Explorer hing kurz, Hintergrundprozess und Laufzeit verschwanden mit dem Container des Handlers; Analyse und
      Gegenmaßnahmen in `packaging/README.md` („Explorer-Kontextmenü“, „Vorfall 24.12.“). Build 26300 lädt die DLL
      nicht in Explorer, sondern in ein eigenes `dllhost.exe`; `explorer.exe` ist dort reines ARM64 (kein
      ARM64X/EC), eine normale `aarch64`-DLL genügt. Laden 3–10 ms einmal je Prozess, Titel und Zustand < 1 ms
      (Test `tests/dll.rs`). Eigenes Profil `shell` mit `panic = "unwind"`, jede COM-Methode fängt Panics.
    - Das Windows-11-Menü braucht das Paket, das Paket ein vertrautes Zertifikat (einmal UAC). Das Setup fragt
      dafür weiter nur mit der Copilot-Taste; ist das Zertifikat schon vertraut, registriert es das Paket auch ohne.
      Sonst ein statischer Eintrag unter `HKCU\Software\Classes\Directory\shell` (nur „Weitere Optionen
      anzeigen“), nie beides. Details in `packaging/README.md` („Explorer-Kontextmenü“).
    - Der Launcher zeigt den Ordner als Chip im Suchfeld. Liegt er außerhalb der freigegebenen Ordner (oder enthält
      er nur welche), bietet er „Ordner für die Suche hinzufügen“ an und bleibt offen, während die
      Laufzeit-Verwaltung fragt. `index.search` mit `folder` durchsucht alle freigegebenen Ordner, die ihn enthalten
      oder in ihm liegen (auch einen Fotoordner in einem Notizordner); auch die Fotoleiste bleibt im Ordner.
- **Fotosuche und Schlagwörter** (Ergebnis von `spikes/photo-search`, Prototyp 8): eigenes Modul in der Laufzeit.
  - Modell: SigLIP 2 B/16 (224 px, Apache-2.0), beide Türme 4 Bit (MatMulNBits), die 256k-Tokentabelle des
    Textturms als int8 (selbst erzeugt, ~350 MB Download). Nie die dynamischen int8-Exporte (R@1 fällt von 0,69
    auf 0,30). Text kleinschreiben, auf 64 Tokens auffüllen. Alternative für schwache Geräte: OpenCLIP XLM-R
    B/32 (MIT, 3× billiger, auf Deutsch etwas schwächer).
  - Bilder über WIC: TwoStage-Skalierung (Fant bis zur doppelten Größe, dann HighQualityCubic), EXIF-Drehung
    selbst anwenden; HEIC braucht die HEVC-Erweiterung, sonst überspringen und im Status melden.
  - Indexieren wie bei den Notizen (Aufgabenplanung alle 15 min, nur am Netzteil, EcoQoS, 2 Threads, neueste
    Fotos zuerst): ~0,45 CPU-s je Foto, 10.000 Handyfotos ≈ 40 min, ~120 MiB RAM; nur der Bildturm geladen.
  - Je Foto ~1 KB: int8-Vektor (772 B), Schlagwörter über eine feste Kosinus-Schwelle aus einem von Hand
    übersetzten Vokabular (zero-shot aus demselben Vektor), Metadaten. Nichts wird in die Fotos geschrieben.
  - Fotos (SigLIP) und Notizen (Gemma) teilen Datenbank, Abgleich und `index.search` mit Filter `kind`
    (`note`, `photo`, `photo_text` für OCR), aber nicht den Vektorraum: Die Anfrage wird je Art mit dem passenden
    Textmodell eingebettet (35–70 ms). Bildbeschreibungen (Florence-2) als gemeinsamer Raum sind deutlich
    schlechter und 15–18× teurer. Dazu `photos.similar` und `photos.tags`.
  - Fotoordner sind für die Laufzeit read-only-Wurzeln in fsguard.
  - **Stand (Branch `feat/photos`):** Modul `photos` in der Laufzeit, Paket `photos` (Modellseite der App, Setup
    `--models fotos`), Fotoordner auf der Seite „Suche“ der App, Abschnitt „Fotos“ im Launcher, Fotos auf den Seiten
    „Module“, „Freigaben“ und „Index“ der Verwaltung. API in `docs/runtime-api.md` (`index.add_folder` mit
    `kind: "photos"`, `index.search` mit `kind: "photo"`, `photos.similar`, `photos.tags`).
    - Modelldateien: Bildturm (`vision_model_q4.onnx`) und Tokenizer von onnx-community bei Hugging Face, auf den
      Commit `dedd1e35` festgelegt; der selbst erzeugte Textturm (`text_model_q4g8.onnx`, int8-Tokentabelle, 253 MB,
      SHA-256 `add9fdb8…79aa`) ist ein Asset des Releases `models-siglip2-b16-224-v1` dieses Repos, nie im Git.
    - Fotos liegen in derselben Datenbank je Ordner wie die Notizen, aber in eigenen Tabellen (`photos`,
      `photos_fts`, Schema 2; Schema 1 wird ohne Neuaufbau erweitert). Jede Art braucht ihre eigene Zustimmung: Eine
      Freigabe für Notizen erlaubt keine Fotos und umgekehrt; der Dialog sagt, was gelesen wird.
    - Abgleich wie bei den Notizen, mit den Phasen `photos` (nur der Bildturm geladen) und danach `tags`: Der Bildturm
      wird entladen, der Textturm rechnet einmal die Tabelle der Schlagwörter (242 Begriffe, Deutsch und Englisch, je
      zwei Vorlagen; danach im Cache `modules\photos\tags-<hash>.bin`), dann bekommen alle Fotos ihre Schlagwörter.
      Gespeichert ab Kosinus 0,08 (höchstens 10), gezeigt und per Stichwort auffindbar ab 0,09. Umbenannte Fotos
      (gleiche Größe und Änderungszeit) behalten ihren Vektor. HEIC ohne HEVC-Erweiterung zählt als `heic_codec`; die
      App nennt dann die „HEVC-Videoerweiterungen“ aus dem Microsoft Store.
    - `index.search` rankt jede Art für sich (getrennte Vektorräume), Notizen zuerst; `min_score` schneidet schwache
      Treffer ab. Der Launcher fragt ab drei Zeichen nach höchstens sechs Fotos mit `min_score` 0,095: Auf 400 Fotos
      aus XM3600 erreichen passende Anfragen 0,10–0,12, fremde Wörter wie „pdf“, „chrome“ oder „editor“ 0,07–0,09.
      Die Fotos stehen als Leiste mit Vorschaubildern der Shell (`IShellItemImageFactory`, im Hintergrund geladen);
      ←/→ wählt, Enter öffnet, Strg+Enter zeigt das Foto im Explorer.
    - Schreibende SQLite-Transaktionen nehmen die Schreibsperre sofort (`BEGIN IMMEDIATE`): Eine aufgeschobene
      Transaktion, die erst liest, scheiterte sofort mit „database is locked“, wenn eine Statusabfrage die frische
      Datenbank gleichzeitig anlegte (im Fototest aufgefallen, betraf auch die Notizen).
    - **Messwerte** (Profil `ci` = Release ohne LTO, Snapdragon X Elite, am Netzteil, Bildschirm aus; 300 Fotos aus
      `spikes/photo-search/testdata`, eigene Laufzeit mit eigenem Datenordner):

      | | |
      |---|---|
      | Einlesen (2 Threads, nur Bildturm) | 300 Fotos in 68 s, 129 CPU-s: 0,43 CPU-s je Foto mit Laden des Modells; 10.000 Fotos ≈ 38 min |
      | Arbeitsspeicher beim Einlesen (privat / Working Set) | 118 / 125 MB |
      | Tabelle der Schlagwörter (einmalig, Textturm) | 34 s, 66 CPU-s, Spitze 383 MB privat |
      | Laufzeit nach dem Abgleich (Modelle entladen) | 23 MB privat |
      | Anfrage kalt (Laufzeit nicht gestartet, Textturm 1,37 s) | 1,50 s |
      | Anfrage warm: Text einbetten + suchen | 66–69 ms + 4–5 ms; Laufzeit mit Textturm 299 MB privat |
      | Launcher: an DWM übergeben, mit Abschnitt „Fotos“ | 44–53 ms (wie ohne Fotos) |
      | Launcher: erste Fotos nach dem Start, Laufzeit warm / kalt | 337–348 ms (150 ms Entprellung, Suche 73 ms) / 1,65 s |
      | Launcher: erstes Vorschaubild nach den Treffern | 30 ms (Shell kalt 151 ms) |
      | Launcher privat beim ersten Bild / Spitze mit Vorschaubildern | 21,7–23,2 / 24–26 MB |

      Qualität im Integrationstest (15 Fotos aus fünf Kategorien): „Katze“, „eine Katze“, „Pizza“, „pizza on a plate“,
      „Hund“ und „a dog“ finden alle drei Fotos ihrer Kategorie zuerst, „Fahrrad“ und „Berge“ die ersten zwei;
      Schlagwörter einer Katze: Katze 0,110, Orange 0,100, Haustier 0,091. Der Hintergrundprozess bleibt unverändert
      (er lädt weder Fotos noch Vorschaubilder) und wurde nicht neu gemessen, weil ein echter Hintergrundprozess den
      Autostart-Wert schreibt. Mit ausgeschaltetem Bildschirm hält DWM Bilder zurück (ein Bildwechsel in 5 s); die
      Zeit bis zum Anzeigen der Treffer schwankt deshalb, die Zeiten oben sind die der Ereignisse im Protokoll.
    - Offen: echte Fotobibliothek (HEIC vom Handy, RAW mit der „Raw Image Extension“) testet der Nutzer; Text in Fotos
      (`photo_text` über OCR); x64 nicht gemessen. Auf der Seite „Suche“ der App reicht der Scrollbereich nicht ganz
      bis zum Ende (schon auf `main`: Slint zählt die Höhe der Karten zu knapp); kleine Mausrad-Schritte erreichen die
      Schalter des Launchers, ein großer Sprung nicht.
- **Weckwort („Hey …“):** Die Sprachaktivierung von Windows (`ConversationalAgent`) ist ein „Limited Access
  Feature“. Sie braucht einen Freischalt-Token und ein Schlüsselwortmodell von Microsoft, ist für uns also nicht
  nutzbar. Stattdessen ein eigenes, optionales Modul (Spike `spikes/wakeword`, Prototyp 6):
  - Wort frei wählbar, ohne Training. Ein Detektor in Rust mit `ort`, Silero-Gate davor, in der Laufzeit, die dann
    dauerhaft läuft, solange eine App ein Weckwort angemeldet hat; der Hintergrundprozess bleibt unter 5 MB. Alles
    lokal; Windows zeigt dabei dauerhaft das Mikrofon-Symbol. Zwei Wege:
    - **Aufnahmen (Standard in der App):** Phrase eintippen und 3× sprechen; Vergleich der openWakeWord-Merkmale
      (Googles `speech_embedding`) per DTW mit diesen Vorlagen. Im Spike 96–98 % für die eigene Stimme bei ≤ 0,2
      Fehlauslösungen/h, Auslösung am Wortende, Kosten wie openWakeWord (~27 MB, 2–5 % eines Kerns). Weitere Personen
      sprechen selbst ein. Im Spike nur mit synthetischen Stimmen geprüft; der Nutzer testet es im Alltag. Dafür
      protokolliert das Modul jede Auslösung mit Sicherheit und Zeit (ohne Audio); schließt der Nutzer die Pille
      danach ohne Eingabe, zählt das als vermutliche Fehlauslösung.
    - **Nur Text** (API-Apps, oder ohne Aufnahme): Lautmodell ZIPA-CR small (71 MB, CC BY 4.0) + Keyword-Spotting
      über eine regelbasierte Aussprache (de/en), Schwelle beim Anmelden gegen mitgelieferte Posteriors kalibriert
      (~7 s). 69–91 % sprecherunabhängig, ~140 MB, ~5 % (Ruhe) bzw. ~18 % (Sprache) eines Kerns, ~0,4 s nach dem
      Wort; lädt nur, solange es eine solche Anmeldung gibt.
    - Beide kombiniert als „streng“ (0 Fehlauslösungen in 5 h). Warnung bei kurzen Phrasen (< ~8 Laute).
  - Hört nur in der entsperrten Sitzung bei eingeschaltetem Bildschirm, pausiert bei Anrufen/fremder Aufnahme und
    während der eigenen Pille, optional nur am Netzteil. Bei Auslösung bekommt die anmeldende App nur eine
    Notification (Wort, Zeit, Sicherheit); das Mikrofon öffnet sie danach selbst. Weil der Befehl oft ohne Pause
    folgt, kann sie die Zeit ab ~1 s vor dem Wortende einmalig abholen (`wakeword.take_audio`, nur kurz nach der
    Auslösung, danach verworfen); die Pille nutzt das, damit der Satzanfang nicht fehlt. API-Vorschlag
    (`wakeword.check/subscribe/add_samples/unsubscribe/pause/take_audio`) in `spikes/wakeword/RESULTS.md`.
  - Kein Produktwort trainieren: vortrainierte openWakeWord-Wörter sind CC BY-NC-SA, frei lizenzierte fertige Wörter
    gibt es praktisch nicht, und ein eigenes Training lohnt erst, wenn ein festes Wort ohne Aufnahme gewünscht ist
    (dann mit sauber lizenzierten Negativdaten).
  - Kette: Sprache erkannt (Silero) → Weckwort → optional „Nur meine Stimme“ → Pille. Die Sprecherprüfung steht
    bewusst hinter dem Weckwort: Sie ist teurer, braucht 1–3 s Sprache und liefe vorn auf jeder Stimme aus Fernseher
    und Gesprächen; dahinter prüft sie nur die seltenen Treffer, und zwar genau das Weckwort, auf das sie angelernt
    ist. CAM++-Embedding (Komfortfilter, keine Sicherheit), Anmeldung mit den Weckwort-Aufnahmen + ~4 s Satz.
  - Deaktivieren: Prozess aus, Modelle, Vorlagen und Stimmprofil bleiben. Deinstallieren: Merkmal-Teil, Lautmodell
    mit Kalibrierdaten, Vorlagen, Sprechermodell und Stimmprofil löschen (~3 MB, mit Text-Weg ~80 MB, mit
    Sprecherprüfung +30 MB).
  - **Stand v1** (Branch `feat/wakeword`, Weg „Aufnahmen“):
    - Paket `wakeword` (openWakeWord 0.5.1, `melspectrogram.onnx` + `embedding_model.onnx`, 2,4 MB, Apache-2.0,
      SHA-256 im Katalog) von den GitHub-Releases des Projekts, angeheftet über das Release-Tag `v0.5.1`: Eine
      Kopie mit Commit-Hash (Hugging Face) gibt es für diese beiden Dateien nicht. Lizenz: Code und diese Modelle
      Apache-2.0; das Embedding-Modell ist eine Umwandlung von Googles `speech_embedding` (TF-Hub, Apache-2.0).
      Die vortrainierten Wörter (CC BY-NC-SA) nutzen wir nicht. Silero VAD kommt aus dem Paket `vad` der
      Spracherkennung (Manifest-Feld `uses`; Deinstallieren lässt es liegen).
    - Laufzeit-Modul `wakeword` mit `check`, `add_samples` (Pfad oder Base64, `dry_run`), `enrollments`
      (seit v2 `phrases`), `delete`,
      `subscribe` (Empfindlichkeit 0,45/0,5/0,55, `only_on_ac`, Testmodus mit `wakeword.score`), `unsubscribe`,
      `pause`/`resume`, `take_audio`, `feedback`, `stats`; Notifications `detected`, `score`, `state`. Mikrofon nur
      mit Abo, nur entsperrt und mit Bildschirm an, Pause bei fremder Mikrofon-Nutzung (Datenschutz-Registry),
      optional nur am Netzteil. Vorlagen als Merkmale je Programm (Name und Ordner), Auslöseprotokoll ohne Audio
      (`docs/runtime-api.md`).
    - Mittelwert der Merkmale (Zentrieren vor dem Vergleich) neu berechnet auf 600 MLS-Dateien (117 155 Vektoren);
      die Hälfte, die die Fehlauslösungen misst, ist davon getrennt.
    - Hintergrundprozess abonniert über einen Thread mit einer Pipe-Verbindung; `wakeword.detected` öffnet die
      Pille (`Via::Wake`). Die Pille holt den Vorlauf, sobald ihr Mikrofon läuft (Überlappung über Zeitstempel
      verworfen), streicht die Phrase aus dem Text, pausiert das Weckwort, solange sie offen ist, schließt bei
      „nichts gehört“ von selbst und meldet ein Schließen ohne Eingabe als vermutliche Fehlauslösung.
    - Client-App: Seite „Weckwort“ (ein/aus, Phrase mit Längenwarnung, 3 Aufnahmen mit Pegel, Prüfung und
      Anhören, Empfindlichkeit, nur am Netzteil, Test mit Live-Ähnlichkeit, Statistik je Tag, Aufnahmen löschen).
      Laufzeit-Verwaltung zeigt das Modul mit Schalter, Nutzer (Assistent), Zustand „hört zu“ und Deinstallieren.
      Offscreen geprüft (de/en); der Test der Seite lief gegen eine Laufzeit mit einer WAV-Datei als Quelle und
      zeigte die Erkennungen. Aufnehmen, Anhören und der Weg Hintergrundprozess → Pille sind ohne echtes Mikrofon
      nicht durchgespielt (Regel: kein Mikrofon, kein Ton in Tests).
    - Längenwarnung: unter 8 Lauten „eher kurz“, unter 6 „sehr kurz“. „Hey Pille“ zählt 6 und bekommt die milde
      Warnung, nicht die harte: Im Spike erreichte „Hey Pilo“ (6) 96 % bei 0,23 Fehlauslösungen/h.
    - **Messwerte** (Release ohne LTO, Profil `ci`, Rechner nebenbei mit Builds belastet; Detektor der Laufzeit auf
      den synthetischen Strömen des Spikes, je Stimme 3 saubere Aufnahmen über `add_samples`-Logik, 9 de/en-Stimmen,
      Echtzeit-Strom 80 bzw. 58 min):

      | Phrase | Schwelle | eigene Stimme | andere de/en-Stimmen | Fehlauslösungen/h deutsche Sprache (2,5 h MLS) | Rauschen (0,7 h) | Auslösung rel. Clipende p50/p90 |
      |---|---|---|---|---|---|---|
      | „Hey Jarvis“ | 0,45 | 99,5 % | 89,5 % | 1,04 | 0,67 | −226/−60 ms |
      | | **0,5** | **97,6 %** | 81,1 % | **0,05** | 0 | −174/−22 ms |
      | | 0,55 | 96,3 % | 68,3 % | 0 | 0 | −118/+24 ms |
      | „Hey Pilo“ | 0,45 | 98,1 % | 44,9 % | 2,26 | 0 | −176/−38 ms |
      | | **0,5** | **96,8 %** | 35,3 % | **0,23** | 0 | −130/−12 ms |
      | | 0,55 | 93,9 % | 27,9 % | 0 | 0 | −90/+34 ms |

      Die TTS-Clips enden mit Stille, „vor dem Clipende“ heißt also etwa am Wortende; vom erkannten Wortende bis
      zur Notification vergehen 4–5 ms (`latency_ms`). Die Integrationstests (Datei statt Mikrofon, Echtzeit):
      Laufzeit beim Zuhören privat 25,8 MB (Working Set 46,5 MB), CPU 1,4 % eines Kerns ohne Sprache und 4,0 %
      während eines Stroms mit Sprache; Prüfen und Speichern von 3 Aufnahmen 0,26–0,74 s. Hintergrundprozess mit
      aktivem Abo **2,99 MB privat** (Working Set 16,4 MB), ohne Weckwort 2,88 MB: das Abo kostet ~0,1 MB.
    - Offen: der Weg „Nur Text“ und damit „streng“ (die Einstellung „Streng“ ist vorerst nur die höhere Schwelle
      0,55), die Sprecherprüfung, eine Messung mit echten Stimmen am echten Mikrofon (Nutzer). Wird die Pille vom
      Weckwort geöffnet, darf Windows ihr den Vordergrund verweigern; Diktat und Antwort laufen trotzdem, nur das
      Tippen braucht dann einen Klick.
  - **Stand v2: Weckwörter gehören dem Nutzer** (Entscheidung des Nutzers):
    - Der Nutzer nimmt ein Weckwort einmal auf (3×), in der App (Seite „Weckwort“) oder in jedem anderen Programm;
      es bekommt eine Kennung und gehört ihm, nicht dem Programm. Mehrere sind möglich, jedes mit eigenen Aufnahmen,
      eigener Empfindlichkeit (statt einer Einstellung des Assistenten) und eigener Statistik. Ändern, neu aufnehmen,
      testen und löschen darf nur das Programm, mit dem es aufgenommen wurde, und die Laufzeit-Verwaltung; andere
      Programme sehen nur Kennung und Namen (`wakeword.phrases`).
    - Programme abonnieren ein Weckwort und brauchen dafür **zwei Zustimmungen** je Programm (Name plus
      Programmordner): `wakeword.notify` (erfahren, wann es gesagt wird) und `wakeword.audio` (den Ton danach über
      `take_audio`). Beide über den normalen Zustimmungsdialog der Verwaltung, nacheinander und jede mit eigenem
      Text; der zweite sagt klar, dass das Programm bekommt, was der Nutzer als Nächstes sagt. Die Verwaltung hat eine
      Seite „Weckwort“: je Weckwort Aufnahme-Programm, Auslösungen der letzten 7 Tage, Empfindlichkeit, Löschen und
      die Programme mit ihren Zustimmungen („hört gerade zu“), jede einzeln widerrufbar.
    - **Der Assistent macht es genauso**, ohne Abkürzung: „Weckwort verwenden“ auf der Seite „Assistent“ mit Auswahl
      des Weckworts fragt per `wakeword.request {id, audio: true}` nach beiden Zustimmungen für das Programm
      `Emberwick` (App und Hintergrundprozess, ein Ordner, wie bei den Ordnerfreigaben); erst mit der ersten wird es
      eingeschaltet (`wakeword.enabled`, `wakeword.phrase_id`). Der Hintergrundprozess abonniert mit `ask: false`
      und gibt ohne Zustimmung auf, bis sich die Einstellungen ändern: kein Dialog beim Anmelden, den niemand
      ausgelöst hat. Ohne die Ton-Zustimmung öffnet sich die Pille trotzdem, hört aber erst mit ihrem eigenen
      Mikrofon zu. „Einstellungen öffnen“ in der Pille öffnet die App auf der Seite „Assistent“ (`--page`).
    - Je Weckwort und Testlauf ein Detektor, gleich wie viele Programme es abonnieren; die Erkennung geht an alle
      (ein Token, eine Protokollzeile). Versehentliche Auslösungen addieren sich damit ungefähr je Weckwort, nicht
      je Programm; App und Verwaltung sagen das. Ähnlichkeit zweier Weckwörter: mittlere beste Übereinstimmung, mit
      der der Detektor des einen die Aufnahmen des anderen fände (beide Richtungen, das Maximum). Gemessen
      (`similarity_between_phrases`, 6 Stimmen): „Hey Jarvis“ ↔ „Hey Pilo“ 0,34–0,44; Paare mit einem anderen Laut
      („Hey Travis“, „Hey Kilo“, „Pillow“, „Jarvis“ allein) 0,5–0,83. Ab 0,45 (Schwelle „empfindlich“) warnt die
      Aufnahme, gespeichert wird trotzdem.
    - **Fehler „Weckwort in der Frage“:** Der Ton, den `take_audio` übergab, begann bis zu 1 s vor dem erkannten
      Wortende, und das Wortende selbst lag im Mittel 0,16–0,2 s zu früh: Das Ende der Phrase landete im Diktat.
      Jetzt kennt die Vorlage ihr Phrasenende (erste Merkmalszeile nach dem Ende der Sprache), der DTW-Pfad trägt
      mit, welche Stelle des Mikrofons ihm entspricht, und der Detektor verfolgt eine Erkennung noch 400 ms und
      nimmt die Stelle mit der höchsten Übereinstimmung (−40 ms Ausgleich). `take_audio` wartet darauf höchstens
      0,8 s und gibt den Ton erst ab dem Phrasenende (kein `pre_ms` mehr). Gemessen
      (`phrase_end_on_synthetic_streams`, Befehl 150 ms nach dem Weckwort): Abweichung vom wahren Ende vorher
      p50 −198 ms („Hey Jarvis“) / −160 ms („Hey Pilo“), jetzt +22 ms (p10–p90 −30…+90) / +32 ms (−48…+92), keine
      über 150 ms. Im Integrationstest beginnt der Ton 38 ms nach dem Ende der Phrase und 262 ms vor der Frage.
      Als Netz schneidet die Pille die Phrase weiter vom Anfang des Transkripts ab (`strip_phrase`), jetzt auch über
      Satzzeichen hinweg, ohne Rücksicht auf Groß- und Kleinschreibung und bei kleinen Verschreibern.
    - Umstellung: `enrollments.json` Version 1 (je Programm) wird beim ersten Laden Version 2; jede Phrase wird ein
      Weckwort des Nutzers (bei mehreren Programmen die jüngsten Aufnahmen), aufgenommen vom Programm von damals,
      Empfindlichkeit `normal`, **ohne Zustimmungen**. Das bisherige „Hey Jarvis“ bleibt also erhalten; der Assistent
      findet es über den Text in den alten Einstellungen, zeigt „nicht freigegeben“ und fragt beim Einschalten.
    - Messwerte (Integrationstests, Profil `ci`, Datei statt Mikrofon, Rechner nebenbei mit Builds belastet):
      Zuhören mit Sprache privat 27,8–27,9 MB (Working Set 50,3 MB), 2,3–2,9 % eines Kerns; ohne Sprache 26,0 MB,
      1,2–1,7 %; Prüfen und Speichern von 3 Aufnahmen 0,43 s; Erkennung 46 ms nach dem Wortende. Ähnlichkeit
      „Pillow“ ↔ „Hey Pilo“ im Test 0,77 (Warnung).
- **Sprachausgabe** (Ergebnis von `spikes/tts-bench`, Prototyp 9): Modul `tts`, liest Antworten der Pille und
  anderer Apps vor. ✅ Branch `feat/tts`: Crate `emberwick-tts`, Pille, Einstellungen der App und Laufzeit-Modul.
  - Standard ohne Download: Windows-Stimmen (OneCore) über `Windows.Media.SpeechSynthesis`, je Sprache die
    Systemstimme, sonst Katja, Hedda, Stefan bzw. Zira, Aria, Jenny, David, Mark. ~20 MB, 10–20 ms je Satz, am
    verständlichsten, klingt aber synthetisch. Die natürlichen Narrator-Stimmen sind für fremde Programme gesperrt.
  - Optionales Paket „Natürliche Stimmen“: Kitten TTS 2 nano (Apache-2.0), eigene Rust-Ausführung mit `ort`.
    17 MB je Sprache + Stimmen, RTF ~0,09, erster Ton ~0,3–0,5 s nach dem ersten fertigen Satz, ~55–70 MB
    geladen, Spitze ~170 MB. Deutsch Mia/Anna, Englisch Eleanor. Lautschrift ohne espeak-ng (GPL): Deutsch über
    ein Aussprachelexikon (Wiktionary, CC BY-SA, als getrennte Datei; muss noch ergänzt und kompakt gespeichert
    werden), Englisch über Kittens Lexikon und BART-G2P (Apache-2.0).
  - Nicht nehmen: Piper (Deutsch schwächer, espeak-ng), Supertonic 3 (400 MB, ~1,5 s, OpenRAIL-M), Kokoro
    (5× langsamer), Chatterbox (RTF 4–5 auf der CPU, 1,5 GB, halluziniert).
  - Ablauf (`crates/tts`): Markdown → Sätze im Token-Strom (Abkürzungen, Ordinalzahlen, Listen, Tabellen
    zeilenweise und ab sechs Zeilen gekürzt, Code nur angesagt) → Normalisierung de/en (Zahlen, Daten, Einheiten,
    URLs, Emoji) → Synthese bis zwei Sätze voraus → WASAPI (`AudioCategory_Speech`, 15 ms Ausblenden beim Stopp).
    Engine und Ausgabe hinter Traits (`Engine`, `Sink`); Tests nutzen eine Ausgabe ins Leere und spielen nie hörbar.
    Die Sprache wird je Vorlesen beim ersten Satz erkannt (Stoppwörter), sonst die der Frage bzw. der Oberfläche.
  - Pille: Lautsprecher-Knopf im Kopf („Vorlesen“/„Vorlesen beenden“), Strg+Umschalt+U. Einstellung
    `assistant.read_aloud = "off" | "voice" | "always"`, Standard `"voice"` (vorlesen, wenn die Frage diktiert
    war). Das Vorlesen beginnt mit dem ersten fertigen Satz; die Stimmen lädt die Pille schon beim Absenden.
    Es endet mit Esc, Tippen, neuer Frage, Diktat und beim Schließen der Pille. `--read-aloud <modus>` und
    `--tts-silent` (Ausgabe ins Leere) für Messungen.
  - Einstellungen: Abschnitt `[tts]` mit `voice_de`, `voice_en` (Auswahl aus den installierten Stimmen, leer =
    Standard), `rate` (50–200 %); in der App mit „Probe hören“. Laufzeit: `[runtime.tts]` (`enabled`, `idle_s`
    30 s nach dem Vorlesen), Methoden `tts.voices`, `tts.speak` (Wiedergabe oder WAV-Datei), `tts.append`,
    `tts.stop`, `tts.pause`/`resume`, Notifications `tts.segment`, `tts.done`; siehe `docs/runtime-api.md`.
  - Messwerte (Profil `ci`, Test-Server, Ausgabe ins Leere, also nichts hörbar):

    | | privat | Working Set |
    |---|---|---|
    | Pille, Antwort ohne Vorlesen (Spitze) | 19,8 MB | 42,8 MB |
    | Pille, Antwort mit Vorlesen (Spitze) | 26,4–26,7 MB | 69 MB |
    | Hintergrundprozess | unverändert | |

    Stimmen laden 270 ms beim ersten Lauf (kalt), danach ~40 ms, parallel zum Warten auf das erste Token. Erster fertiger Satz → erster Puffer an der Ausgabe: 7–8 ms (Synthese 7 ms für 18 Zeichen); ohne
    Vorladen waren es 281 ms. Der Hintergrundprozess lädt nichts davon: kein Aufruf auf seinem Weg, keine neue
    DLL in `emberwick.exe` (`dumpbin /imports`: `avrt` und WinRT kamen schon mit Diktat und Oberfläche). Gestartet
    wurde er dafür nicht, weil ein Entwicklungs-Hintergrundprozess den Autostart-Eintrag umschreibt.
    Beobachtung: Die Pille holt den Antwortstrom pro Bild ab. In den nächtlichen Läufen (`--no-activate`)
    zeichnete sie auch ohne Vorlesen nur alle 0,26–0,76 s, dann beginnt das Vorlesen entsprechend später; bei
    eingeschaltetem Bildschirm noch prüfen.
  - Offen: Unterbrechen durch Sprechen nur mit Echounterdrückung (bis dahin beendet erst das Diktat das
    Vorlesen); kein Mitmarkieren des gelesenen Satzes; kein SSML und kein Audio-Streaming über die Laufzeit;
    `tts.pause` gilt für alles, was die Laufzeit gerade vorliest; echte Wiedergabe über Lautsprecher nur im
    `#[ignore]`-Test (`wasapi_plays_a_tone`), von Hand prüfen.
  - Nächste Schritte Kitten TTS 2 nano: Ausführung aus `spikes/tts-bench/src/kitten.rs` als zweite `Engine`
    (`kitten:<sprache>:<stimme>`) nach `crates/tts` holen; deutsches Aussprachelexikon ohne espeak-ng aus
    Wiktionary (CC BY-SA, als eigene Datei mit Lizenzhinweis), ß und Flexionsformen ergänzen und kompakt
    speichern (FST, Ziel 10–20 MB); G2P für unbekannte Wörter (Regeln oder kleines Modell); Englisch über
    Kittens/misaki-Lexikon und BART-G2P als ONNX; int4-Variante auf Klang und Tempo prüfen; Modellpaket im
    Manifest des Moduls `tts` (dann greift auch die ONNX-Runtime-Prüfung) und im Setup; Einstellung für die
    Engine und gemeinsame Stimmenliste in `tts.voices` und der App.

### Launcher

Ein Suchfenster wie Spotlight: Alt+Leertaste öffnet es, ein zweiter Druck, Esc oder ein Klick daneben schließt es.

- **Prozess:** Der Hintergrundprozess registriert nur die Tastenkürzel (`launcher.shortcuts`, Standard Alt+Leertaste,
  aufgenommen wie die der anderen Apps) und startet `emberwick.exe --launcher` als Worker wie die Pille; danach
  beendet sich das Fenster. Ist eine Kombination belegt (etwa von PowerToys Run), steht das im Protokoll und am Feld
  des Kürzels (der Hintergrundprozess beantwortet `QueryShortcuts` je App). `--launcher --folder <Pfad>` sucht nur in einem
  Ordner (Explorer-Kontextmenü, siehe Phase 7).
- **Quellen**, in Abschnitten nach ihrem besten Treffer geordnet, Aktionen immer zuletzt:
  - Apps aus `FOLDERID_AppsFolder` (Startmenü inklusive Store-Apps), unscharfe Suche mit Präfix, Wortanfängen,
    Initialen und Umlauten in jeder Schreibweise (ü/u/ue, ß/ss). Das Startmenü aufzuzählen dauert ~0,35 s; die
    Liste liegt deshalb im eigenen Cache (`cache\launcher\apps.json`) und wird nach jedem Öffnen im Hintergrund
    erneuert.
  - Dateien aus dem Windows-Suchindex (OLE DB, `CONTAINS` auf den Dateinamen mit Präfix je Wort, neueste zuerst).
    Läuft der Dienst nicht, fehlt der Abschnitt und die Statuszeile sagt es.
  - Notizen über `index.search` der Laufzeit: erst Stichworttreffer, dann die semantischen (150 ms Entprellung,
    das Modell wird beim Öffnen vorgewärmt). Titel, Überschriftenpfad, Ausschnitt und Indexstand; Notizen in einem
    Obsidian-Tresor (Ordner mit `.obsidian`) bieten „In Obsidian öffnen“ (`obsidian://open?path=…`, Umschalt+Enter).
  - „Assistent fragen: …“ öffnet die Pille mit der Frage (ohne Diktat), „Im Web suchen: …“ den Browser.
- **Bedienung:** ↑/↓, Enter öffnet, Strg+Enter zeigt die Datei im Explorer. Enter, bevor Apps oder Dateien
  geantwortet haben, wartet bis zu 0,8 s auf sie, damit nicht das Falsche aufgeht. Dateien und Notizen ab zwei
  Zeichen. Jede geöffnete Datei bekommt vorher eine eigene fsguard-Freigabe; die Rolle `launcher` darf sonst nur
  Protokolle, Einstellungen und ihren Cache.
- **Eine App für die Laufzeit:** Die Laufzeit erkennt ein Programm an seinem Namen aus `runtime.hello` und dem
  Ordner seiner Programmdatei. Client-App und Launcher melden sich beide als „Emberwick“ und teilen sich so die
  Freigaben; was die App auf der Seite „Suche“ hinzufügt, durchsucht auch der Launcher.
- **Messwerte** (Profil `ci` = Release ohne LTO, Snapdragon X Elite, am Netzteil, Bildschirm aus; 300 synthetische
  Notizen mit 473 Chunks, e5-small):

  | | |
  |---|---|
  | Erstes Bild an DWM übergeben (wiederholter Start) | 46–51 ms (erster Start nach dem Bauen ~0,5 s: Virenscanner) |
  | Launcher privat beim ersten Bild / Spitze / Ende | 21,4–22,7 / 23,6 / 19–20 MB |
  | Apps im Fenster (Cache) / Startmenü neu gelesen | ~40 ms / 333–360 ms für 322 Programme |
  | Windows-Suche: verbinden / Abfrage (24 Treffer) | 3 ms / 7–43 ms |
  | Notizen nach Wörtern | 4 ms |
  | Notizen nach Bedeutung, Laufzeit läuft mit geladenem Modell | ~0,2 s nach Start (Entprellung 150 ms, Suche 9–11 ms) |
  | Notizen nach Bedeutung, Laufzeit nicht gestartet (kalt) | ~1,0 s nach Start (Verbindung 45 ms, Modell 0,77 s) |
  | Hintergrundprozess im Leerlauf mit registriertem Launcher | 2,86 MB privat |

  Weil der Bildschirm in der Nacht aus war (ein Bildwechsel in 4 s), wartete DWM 0,6–0,8 s mit dem Anzeigen; die
  Zeit bis zum Übergeben ist die aussagekräftige Zahl, mit Bildschirm kommt etwa ein Bildwechsel dazu. Gemma
  nicht eigens gemessen: kalt lädt es ~1,2 s statt 0,6 s (Tabelle oben), warm 17–21 ms statt 2–3 ms je Anfrage.
  `ORDER BY System.Search.Rank` in der Windows-Suche kostet bei kurzen Anfragen bis 195 ms, deshalb nach Datum.
- **Offen:** Tastatur und Fokus nach Alt+Leertaste von Hand prüfen (Alt loslassen darf kein Menü öffnen; die Fenster
  schlucken `SC_KEYMENU`), Obsidian-Öffnen mit echtem Tresor, Explorer-Kontextmenü im echten Explorer, Symbole der Apps
  (bisher ein gemeinsames Glyph), Verlauf und häufig gewählte Treffer höher ranken.

## Phase 0: Prototypen (`spikes/`)

Jeder Prototyp ist ein eigenes Cargo-Paket mit eigenem `target/`, damit sie parallel bauen können.
Code, der sich bewährt, wandert in Phase 1 in die echten Crates.

| # | Prototyp | Frage | Ergebnis |
|---|---|---|---|
| 1a | `copilot-key` | Kommt die Copilot-Taste per Hook an? Lässt sich Tippen von Halten unterscheiden? | gebaut; Test an der echten Taste offen |
| 1b | `copilot-provider` | Offizieller Weg: Sparse-Paket als Copilot-Tasten-Anbieter, Tippen/Halten als Fenstermeldung | Paket-Identität ✅, im Anbieter-Katalog ✅; unsigniert in den Einstellungen nicht auswählbar. Selbstsigniertes Paket ist installiert (Zertifikat einmalig pro Rechner in `LocalMachine\TrustedPeople`); ob es auswählbar ist, prüft der Nutzer |
| 2 | `ocr-paddle` | PP-OCRv5 + Latin-Modell in Rust: Bildschirmtext, Scans, Umlaute, Wortboxen, Tempo, RAM | ✅ Zeichenfehler 0,06–0,56 %, Umlaute 99,5 %, Wortboxen gut; Spitze ~260 MB. Ruhiger Rechner: Ausschnitt 0,4 s, Bildschirm bei 150 % 2,7 s, dichter Bildschirm 5,7 s. Mit „Auswahl zuerst“: Textstellen nach ~0,9 s, Auswahl lesbar nach 1,1–1,7 s. CPU-Weg ist durch Speicherbandbreite begrenzt; mehr Tempo nur über NPU oder int8 |
| 3 | `stt-bench` | Whisper (mehrere Größen) vs. Parakeet v3, jeweils mit Silero VAD: Wortfehlerrate Deutsch, Tempo, RAM | ✅ Parakeet: 5,1 % WER, fertiger Text ~0,2 s nach Sprechende, ~0,8 GB RAM beim Diktat. Whisper small-q8_0: 10,3 % WER, ~1,2 s, ~0,45 GB. Turbo/medium zu langsam (5–9 s pro Satz). whisper.cpp braucht Clang auf ARM64 |
| 4 | `openrouter-lens` | DeepSeek-Streaming, Modellfähigkeiten aus `/api/v1/models`, Bildanfrage; Lens-HTML im Standardbrowser | ✅ Client 805 KB / ~4 MB RAM (SChannel). V4.1 Flash nimmt Bilder, V4 Pro nur Text; Denkmodus standardmäßig „hoch“ → für die Pille niedrig. Lens akzeptiert `file://`-Seiten (Origin `null`). Echter Chat braucht noch den API-Key des Nutzers |
| 5 | `overlay-ui` | Transparentes Overlay mit Glow-Animation + Einkreisen, Acryl-Pille; flüssig? RAM? | ✅ Overlay 110–183 ms bis zum ersten Bild, 60 fps; ~56 MB, nach dem ersten Zeichnen einmalig +64 MB vom Adreno-Treiber. Pille 63–70 ms, ~20 MB. Offizielles Acryl nur mit Fokus → undokumentierte Accent-API |
| 6 | `wakeword` | Lokales Weckwort: openWakeWord vs. KWS mit offenem Vokabular (sherpa-onnx), eigenes Wort, „nur meine Stimme“; CPU, RAM, Fehlauslösungen | ✅ openWakeWord „Hey Jarvis“: 97 % bei deutschen/englischen Stimmen (englisch ausgesprochen; deutsch gelesen 11–29 %), 0,2 Fehlauslösungen/h auf 5 h deutscher Sprache, 0 auf Geräusch, Auslösung ~60 ms nach dem Wort; mit Silero-Gate 2–5 % eines Kerns, ~27 MB. KWS ohne Deutsch und zu taub (35–46 %). Eigenes Wort im Mini-Training (50 min CPU): 16 Fehlauslösungen/h → volle Pipeline auf GPU nötig. Sprecherprüfung (CAM++): EER 5 % bei 1 s, 2 % bei 3 s – Komfort, keine Sicherheit. **Frei wählbares Wort ohne Training:** 3× einsprechen (openWakeWord-Merkmale + DTW) 96–98 % für die eigene Stimme bei ≤ 0,2/h, ~27 MB; nur Text (Lautmodell ZIPA + Spotting, Schwelle je Phrase kalibriert) 69–91 %, 0–0,4/h, ~140 MB, ~0,4 s Latenz; Parakeet-Textabgleich schlechter (57–76 %, 2,7 s) |
| 7 | `embed-bench` | Einbettungsmodell und Index für die semantische Notizsuche: Deutsch/Englisch, RAM, Tempo, Tokenizer in Rust, SQLite | ✅ embeddinggemma-300m 4 Bit: beste Qualität (GermanQuAD MRR@10 0,84, englische Fragen über deutsche Texte 0,92; besser als bge-m3), 120–230 MB RAM, ~0,4 CPU-s je Chunk, Anfrage 20–35 ms. multilingual-e5-small: MRR 0,79 / 0,82, 5–7× weniger CPU, ~400 MB RAM (davon 275 MB Tokenizer). `tokenizers` 1.0 ohne Clang, IDs identisch zur Referenz. int8-Vektoren verlustfrei; 2.000 Notizen → ~7.000 Chunks, 17 MB Datenbank, Brute Force < 1 ms (100.000 Chunks: 2,6 ms) |
| 8 | `photo-search` | Semantische Fotosuche und Schlagwörter auf Deutsch/Englisch: Dual-Encoder (SigLIP 2, OpenCLIP XLM-R) gegen Beschreibung (Florence-2) + EmbeddingGemma; WIC, HEIC, Kosten | ✅ SigLIP 2 B/16 4 Bit: XM3600 (3.600 Fotos) deutsch R@1 0,69 / R@10 0,93, englisch 0,58 / 0,88 (deckt sich mit Immich), Schlagwörter zero-shot mAP 0,85; 0,45 CPU-s je Foto, 10.000 Fotos ≈ 40 min mit 2 Threads, Anfrage 35–70 ms, ~1 KB je Foto. Dynamische int8-Exporte unbrauchbar (R@1 0,30), Kleinschreibung Pflicht. XLM-R B/32: 3× billiger, deutsch R@1 0,61–0,63. So400m +4,6 Punkte nur deutsch für 6–7× Kosten; Florence-2 + Gemma R@1 0,51 statt 0,82 (1.000 Fotos), 15–18× teurer. WIC: HEIC/RAW/JPEG XL vorhanden, Drehung nicht automatisch. Windows-APIs kein Ersatz |
| 9 | `tts-bench` | Sprachausgabe für die Antworten: Windows-Stimmen, Piper, Kitten TTS 2, Kokoro, Supertonic 3, Chatterbox; Deutsch/Englisch, Tempo, RAM, Verständlichkeit (Parakeet), Natürlichkeit (UTMOS), Lizenzen | ✅ Windows OneCore: 0 MB, ~20 MB RAM, 10–20 ms je Satz, WER de 1,0–1,7 % / en 0–1,2 %, aber synthetisch (UTMOS de 2,9–3,1). Kitten TTS 2 nano (Apache-2.0): 17 MB je Sprache, RTF ~0,09, erster Satz ~0,45 s, UTMOS de 4,0–4,2 / en 4,4, WER de 2,1 % (espeak-ng) bzw. 2,4–3,5 % mit eigenem Lexikon statt GPL-espeak, en 0 %. Piper RTF 0,05, deutsch WER 5,2 % (verschluckt r). Supertonic 3 WER 1,0 %, aber 400 MB, RTF 0,26–0,29. Kokoro en UTMOS 4,5, RTF 0,48. Chatterbox auf der CPU RTF 4–5, 1,7–2,8 GB, halluziniert. Natürliche Windows-Stimmen ohne API; espeak-ng GPL |

### Erkenntnisse für die nächsten Phasen

- **Quantisierte ONNX-Modelle auf der CPU:** Exporte mit DequantizeLinear faltet ONNX Runtime beim Laden zu fp32 (embeddinggemma-300m: 1,2 GB statt ~200 MB) oder entpackt bei jedem Lauf (langsam); 4-Bit-Exporte mit MatMulNBits sind kleiner und schneller. Bei int8 von Xenova `model_quantized` (je Kanal) statt `model_int8` (je Tensor) nehmen. Eigene int8-Schleifen in Rust nur mit vorab geschnittenen Blöcken schreiben und mit `dotprod` übersetzen (11× schneller als mit Indexzugriffen).
- **OCR-Ablauf:** Overlay sofort zeigen, Textstellen nach ~0,8 s, eingekreisten Bereich zuerst erkennen, Rest im Hintergrund.
- **Spracherkennung:** Mikrofon sofort beim Tastendruck starten, Modell währenddessen laden (1–1,3 s). Stille zweistufig: Segment nach 600 ms schließen, erst nach ~1,2 s Stille an die KI senden. Assistent während des Diktats mit erhöhter Priorität.
- **Bildschirmaufnahme:** erstes Bild kann schwarz sein (wiederholen); auf Sperrbildschirm/UAC schlägt sie mit `E_ACCESSDENIED` fehl.
- **Abbrechen eines Streams:** Der Worker-Thread wacht erst beim nächsten Byte auf. Die UI wartet nie auf ihn; Schließen der Pille beendet den Prozess.
- **Adreno-Treiber:** Swap-Chain-Größen auf 16 px runden (sonst einmalig +64 MB und 300–400 ms Hänger beim ersten Text). Linien/Pfade kosten auf Flächen ab ~1 MP trotzdem +66 MB → das Lasso im Overlay in eine kleine Ebene (≤ 0,5 MP, z. B. die Glow-Ebene in Viertelauflösung) zeichnen.
- **Diktat im echten Crate:** Parakeet fertiger Satz ~0,8 s nach Sprechende (inkl. 600 ms Stille), Whisper small ~1,5 s; nach dem Diktat bleiben ~16 MB privat. Was in den ersten 100–180 ms vor dem Mikrofonstart gesagt wird, fehlt → Aufnahme schon beim Tastendruck öffnen.
- **Copilot-Taste in der Praxis:** Tastenumbelegungen (PowerToys-Tastaturmanager, AutoHotkey) können F23 abfangen; dann kommt bei Windows nichts an (auch „Suche“ geht nicht). Die Shell meldet auf diesem Gerät „Halten endet“ schon ~70 ms nach „Halten beginnt“, obwohl die Taste noch gedrückt ist; der Hintergrundprozess fragt deshalb während des Haltens den Zustand von Win, Umschalt und F23 ab und beendet das Halten erst beim Loslassen. Kurz gehalten ohne zu sprechen → die Pille hört freihändig weiter zu.
- **Gesten im Overlay:** Bei einem Zug, der auf Text beginnt, entscheidet die erste Bewegung (10 DIPs): seitwärts = Text markieren, hoch/runter = einkreisen. Seitwärts begonnene Züge können nur in den ersten 0,4 s noch zum Einkreisen werden; danach bleiben sie Textauswahl. Die Linie wird gleichmäßig abgetastet und gemittelt; die 48 Punkte (Adreno-Budget) werden nach Krümmung verteilt, sonst entstehen in engen Kurven sichtbare Knicke.
- **KI-Dienste und Kosten:** `emberwick-net` bleibt beim blockierenden `ureq` mit SChannel und eigenem SSE-Decoder und spricht drei Formate: OpenRouter, OpenAI-kompatibel (`/chat/completions`; Token-Zahlen über `stream_options.include_usage`, Server, die das mit 400/422 ablehnen, bekommen die Anfrage noch einmal ohne) und Anthropic (`/messages`, `anthropic-version: 2026-10-21`, Denken als `thinking`-Blöcke mit `display: summarized`; `temperature` lehnt diese Version ab und wird nie geschickt). Das offizielle Anthropic-SDK wäre asynchron (tokio) und brächte eine eigene TLS-Schicht mit, daher rohes HTTP. Echte Kosten meldet nur OpenRouter (`usage.cost`, bei eigenem Anbieter-Schlüssel plus `upstream_inference_cost`), den Tarif liefert die zwischengespeicherte Modellliste. Für die anderen Dienste gibt es keine verlässliche Preisquelle über die API; statt einer eingebauten Preistabelle, die still veraltet, trägt der Nutzer Preise selbst ein, die Kosten erscheinen dann als Schätzung. Der Verlauf (Schema 3) speichert je Antwort Dienst, Anbieter, Tarif, Cache-Tokens und Kostenquelle; ältere Programmversionen öffnen eine Datenbank mit Schema 3 nicht mehr. Gegen die echten Dienste nicht live getestet, nur mit Parser-Tests und dem Mock-Server der Pille (`--mock-llm` spricht das Format des eingestellten Dienstes).
- **Anbieterliste (Einstellungen Schema 2):** Aus den alten Einzelfeldern (`service`, `model`, `vision_model`,
  `[assistant.openai]`, `[assistant.anthropic]`) wird beim Laden einmal die Liste: OpenRouter immer, OpenAI-kompatibel
  und Anthropic nur, wenn sie gewählt oder eingerichtet waren; der früher gewählte Dienst bleibt aktiv. Die Schlüssel
  bleiben unter ihren alten Namen (`openrouter-api-key`, `openai-compatible-api-key`, `anthropic-api-key`), weitere
  Einträge bekommen `provider-<id>-api-key`. Wer einen Anbieter entfernt und speichert, löscht auch dessen Schlüssel;
  die Deinstallation löscht alle Schlüssel der App. In der Client-App ist die Liste eine Karte (Auswahl = antwortet,
  Stift = bearbeiten, Hinzufügen mit Vorlagen); darunter stehen nur die Felder des bearbeiteten Eintrags, passend zu
  seiner Art (Pfad `assistant.providers.<n>.<feld>`, im Schema `#`).
- **Websuche, Sicherheit:** Prompt-Injection lässt sich nicht verhindern, nur eingrenzen: Ergebnisse und Seiten stehen
  in `<web_data>`-Blöcken (Tag im Inhalt entschärft), die Regeln sagen ausdrücklich, dass darin nichts eine Anweisung
  ist; die Werkzeuge lesen nur. Gegen Datenabfluss öffnet `fetch_page` nur Adressen aus den Suchergebnissen, der
  Frage und dem Bildschirmtext (normalisiert verglichen); jede andere zeigt die Pille mit „Öffnen“/„Nicht öffnen“ an,
  ohne Antwort nach 2 Minuten gilt Nein. SSRF: nur http/https, Ports 80/443/8080/8443, keine Anmeldedaten in der
  Adresse; jeder Name wird aufgelöst und abgelehnt, sobald eine Adresse nicht öffentlich ist (Loopback, privat,
  Link-Local mit 169.254.169.254, CGNAT, ULA, Dokumentation, IPv4 in IPv6, NAT64, 6to4, Teredo), bei jeder Umleitung
  (höchstens 5) neu; kein Proxy. Seiten höchstens 2 MiB und 15 s, als Text auf 8.000 Zeichen (lokale Modelle: 3
  Treffer, 3.000 Zeichen) gekürzt. Je Frage höchstens 3 Suchen, 4 Seiten und 4 Runden; die gleiche Suche läuft nur
  einmal. Wikipedia über die Action-API mit eigenem User-Agent, in der Sprache der Frage (ohne Treffer auf Englisch),
  ganze Artikel als Klartext über die API statt HTML. Tests nur gegen lokale Mock-Server.
- **Sprache der Antwort:** Ein JSON-Format mit Sprachfeld wurde verworfen (bricht Streaming und Markdown, die
  Sprachausgabe erkennt die Sprache ohnehin je Satz). Stattdessen erkennt die Pille die Sprache der Frage
  (`emberwick_tts::lang::detect`) und hängt für diese Anfrage einen Satz an die Systemanweisung; kleine Modelle
  rutschen sonst in die Sprache der Anweisung.
- **Foundry Local (0.14, Phi-4-mini GPU-Variante `Phi-4-mini-instruct-generic-gpu:5`, WebGPU, 3,8 GB):** Dienst
  starten 1,8 s bis die CLI zurückkehrt (bereit nach ~0,55 s laut Protokoll), ohne Modell 30 MB privat. Eine Anfrage
  lädt das Modell nicht selbst (400 „Model not loaded“; der Alias geht in der API gar nicht, nur die volle Kennung),
  daher `foundry model load` vorab: 6,1 s, warm nach `unload` 6,2 s (Initialisierung, nicht die Platte; echt kalt von
  der Platte nicht gemessen). Geladen 3,6 GB privat. `model unload` gibt den Speicher nicht zurück, erneutes Laden
  legt noch einmal 3,6 GB dazu; frei wird er nur, wenn der Dienst endet. Deshalb startet die App ihn mit
  `--idle-timeout 10` und lädt nie ein zweites Modell. Erstes Token bei kurzer Frage 0,55–0,77 s; Prefill auf WebGPU
  nur ~80–100 Token/s: mit Werkzeugbeschreibungen (566 Token) 4,6–7,1 s bis zum ersten Token, eine Webfrage mit
  zwei Runden ~32 s. Für lokale Modelle daher höchstens 2 Runden und kurze Ergebnisse. Phi-4-mini schreibt
  Werkzeugaufrufe oft als Text (JSON, Codeblock, `<|tool_call|>`); `textcall::Detector` fängt sie im Stream ab, bevor
  sie angezeigt werden. CLI-Aufrufe bei laufendem Dienst: `server status` 43 ms, `model list --loaded` 108 ms, `model
  load` eines geladenen Modells 153 ms. CPU-Variante nicht gemessen.
- **Foundry Local einrichten:** Knopf in der Anbieter-Bearbeitung (Eintrag mit lokalem Server Foundry). Ein Dialog
  nennt vorher alles: Foundry Local von Microsoft über winget (proprietäre Lizenz, Link auf die Bedingungen),
  Phi-4-mini (MIT, ~3,8 GB, geladen ~4 GB Arbeitsspeicher), freien Speicher, festen Port 5273 und 10 Minuten
  Leerlauf. Danach führt die Client-App die Schritte selbst aus, ohne Skript und ohne Shell, mit festen Argumenten:
  `winget install --id Microsoft.FoundryLocal --exact --source winget … --silent --disable-interactivity` (winget
  prüft Signatur und Hash), `foundry config set port|idle-timeout-minutes … --force`, `foundry model download`;
  Erledigtes wird übersprungen (`foundry --version`, `config show`, `cache list`), Fortschritt je Schritt,
  Abbrechen beendet den laufenden Befehl. Ohne winget verweist die Meldung auf den App-Installer im Store. `foundry
  cache list` startet den Dienst (~3 s); lief er vorher nicht, beendet ihn die Einrichtung wieder. Zum Schluss wird
  der Eintrag ausgefüllt und ausgewählt (gespeichert erst mit „Speichern“). Ein Skript zum Herunterladen und
  Ausführen gibt es bewusst nicht.
- **Sprachmodell als Laufzeit-Modul (`llm`, 27.12.):** Foundry Local startet nicht mehr jeder Client selbst, sondern
  die Laufzeit (`llm.endpoint`, Fortschritt als `llm.progress`); das Programm schickt seine Fragen danach direkt an
  Foundry (`http://127.0.0.1:5273/v1`). Der Assistent nutzt denselben Weg, der Modulschalter `[runtime.llm] enabled`
  gilt also auch für ihn (Hinweis mit „Öffnen“ wie bei der Texterkennung). Zugriff offen, ohne Zustimmung: Foundry
  bedient jedes lokale Programm ohnehin, eine Freigabe in der Laufzeit schützte nichts. Die Laufzeit lädt nie etwas
  herunter und hält kein Modell; Foundry beendet sich nach `idle_s` (ganze Minuten) selbst, die Laufzeit muss dafür
  nicht wach bleiben. Ein Mutex verhindert, dass zwei Programme Foundry gleichzeitig starten.
- **Hintergrund-Threads wecken die UI** über `Host::waker()` (eine zusammengefasste Fenstermeldung), statt dass die UI pollt.
- **Messungen nur mit eingeschaltetem Bildschirm:** Bei gesperrter Sitzung oder aus geschaltetem Display drosselt DWM auf ~1 Bild pro Sekunde; der Overlay-Bericht warnt dann (`display_refreshes`).
- **Werkzeuge und Modelle:** Modelle liegen nicht mehr im Repo, sondern in `%LOCALAPPDATA%\Emberwick\models` (dort sucht sie die App, und dort legt sie später der Installer bzw. der Modell-Download ab). Gelöscht, um Platz zu schaffen: das LLVM für whisper.cpp (5,8 GB), die Whisper-ggml-Modelle (2,2 GB) und die nicht genutzten OCR-Server-, fp16- und int8-Modelle. Whisper lässt sich nur nach erneutem Laden von LLVM und Modell wieder bauen.
- **Installer:** Assistent aus `TaskDialogIndirect`-Seiten (systemeigen, ohne UI-Bibliothek; bleibt allerdings auch im
  dunklen Modus hell). Die Nutzlast hängt als Overlay hinter der exe (je Datei Brotli in reinem Rust, SHA-256); dieselbe
  exe ohne Nutzlast wird zu `uninstall.exe`. arm64: 12,8 MB (Stub 1,3 MB, entpackt 36 MB, Packen ~36 s mit Qualität 11).
  Windows startet Programme ohne Manifest, deren Name „setup“ enthält, mit Adminrechten (Installer-Erkennung) – auch die
  Test-exe `emberwick_setup-<hash>.exe` („erfordert erhöhte Rechte“, os error 740); das `asInvoker`-Manifest geht deshalb an alle
  gelinkten Ziele.
- **Copilot-Taste und Einstellungen:** Die Wahl des Nutzers steht in `HKCU\Software\Microsoft\Windows\Shell\BrandedKey`
  (`BrandedKeyChoiceType` = `App`, `AppAumid` = `<Paketfamilie>!App`, die Familie leitet Windows aus Name und Herausgeber
  ab, `appx::family_name`). Microsoft dokumentiert die Werte
  nur zum Lesen und verlangt, die Wahl zu respektieren; Administratoren setzen sie per Richtlinie
  (`WindowsAI/SetCopilotHardwareKey`). Der Installer liest sie deshalb nur und öffnet bei Bedarf die Einstellungsseite.
  Damit die Wahl erhalten bleibt, wird das Paket immer an Ort und Stelle mit höherer Version aktualisiert (Version aus
  Build-Datum und -Minute). Offen: Das Paket bringt einen eigenen Startmenü-Eintrag mit (neben der Verknüpfung auf die
  Client-App); `AppListEntry="none"` ist ungetestet.
- **x64:** baut als Cross-Build auf dem ARM64-Rechner ohne weitere VS-Komponenten (Rust-Ziel `x86_64-pc-windows-msvc`;
  MSVC 14.44 bringt `lib\x64` und `bin\Hostarm64\x64` mit). Die Manifeste nennen dann `amd64`, das Paket
  `ProcessorArchitecture="x64"`. ONNX Runtime 1.32.0 für x64 stammt aus dem offiziellen Release (von Microsoft
  signiert) und liegt ohne PDBs unter `third_party\onnxruntime-win-x64-1.32.0\`. `emberwick-setup-x64.exe` 14,1 MB. Unter
  Emulation geprüft: Programme starten, Setup-Probelauf und Deinstallation laufen durch. OCR, Spracherkennung und
  Overlay auf echter x64-Hardware noch offen.
- **Client-App (Slint 1.19.1, Adreno, 175 %):** Software-Renderer: Fenster sichtbar ~30 ms nach Start von `main`, 14 MB privat / 36 MB Working Set, Scrollen einer Unterhaltung mit Code, Tabelle und Listen 1,2 ms pro Bild (Spitze 4 ms), exe 14,8 MB. FemtoVG (OpenGL): 0,3–0,8 s bis zum ersten Bild, 143–165 MB privat, beim ersten Scrollen Hänger bis 0,44 s, exe 14,6 MB. FemtoVG-wgpu nicht verlässlich gemessen (GPU-Weg wie FemtoVG, daher nicht weiter verfolgt); Skia lässt sich mit MSVC 14.44 nicht linken. Messung: `emberwick-app --bench <datei> --select <id>` (5 Läufe je Renderer, Fenster außerhalb des Bildschirms).
