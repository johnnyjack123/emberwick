# Plan: Assistent + Circle to Search für Windows on Snapdragon

Ziel: Gemini-Assistent und Circle to Search wie auf Android, aber als winzige native Windows-App.
Click to Do soll damit ersetzt werden; dessen Stack belegt auf dem Zielgerät ~480 MB privaten RAM.

**Wichtigste Anforderung:** minimaler RAM im Ruhezustand (< 5 MB). Während der Nutzung darf es mehr sein,
danach muss alles wieder freigegeben werden.

Zielgerät: Snapdragon X Elite (X1E80100), 16 GB RAM, Windows 11 ARM64.

## Entscheidungen

| Thema | Entscheidung |
|---|---|
| Sprache | Rust (`windows-rs`), Ziel `aarch64-pc-windows-msvc` |
| Overlay + Pille | eigenes UI mit Direct2D / DirectWrite / DirectComposition, kein UI-Framework |
| Markdown | Parser `pulldown-cmark`, eigenes Layout (DirectWrite) für die Pille |
| Client-App | Slint (Fluent-Stil); Markdown dort über Slint-Elemente bzw. `StyledText` |
| Auslöser | Copilot-Taste (LWin+LShift+F23) per Low-Level-Hook: Tippen = Assistent, Halten = Circle to Search |
| OCR | PaddleOCR PP-OCRv5 (Erkennung + Latin-Modell für Deutsch) über ONNX Runtime auf der CPU; austauschbar (`OcrEngine`) |
| OCR-Ablauf | einmal den ganzen Screenshot erkennen, danach markiert man Text direkt im Screenshot (Wortauswahl) |
| Handschrift | nicht lokal; Aktion „Mit KI lesen“ schickt den Ausschnitt an ein Bildmodell (DeepSeek V4.1 Flash, vom Nutzer getestet: stark) |
| Spracherkennung | lokal; Silero VAD (erkennt, *wann* gesprochen wird) + Whisper (macht daraus Text) als Start, Parakeet als möglicher Nachfolger; austauschbar (`SpeechEngine`), Vergleich in `spikes/stt-bench` |
| Markdown in der Client-App | Slint-Elemente bzw. `StyledText`; gemeinsamer Parser mit der Pille |
| LLM | OpenRouter, hauptsächlich DeepSeek. Bildschirm wird als Text (lokale OCR) oder als Bild (nur Bildmodelle) gesendet, jedes Mal bestätigt |
| Google Lens | lokale HTML-Seite sendet das Bild aus dem eigenen Browser in einem neuen Tab (`lens.google.com/v3/upload`, Feld `encoded_image`) |
| Speicher | Einstellungen als TOML, Verlauf in SQLite (`%LOCALAPPDATA%`), API-Key im Windows-Anmeldeinformationsspeicher |
| Laufzeit für Modelle | ONNX Runtime 1.32 (win-arm64), unter `third_party/` (nicht im Repo) |

## Architektur

```
lens.exe            läuft dauerhaft (< 5 MB): Hook, Tray, startet die anderen
lens.exe --circle   Circle to Search: Overlay, PaddleOCR, Lens   → beendet sich danach
lens.exe --assist   Pille: Spracherkennung, OpenRouter, Markdown → beendet sich danach
lens-app.exe        Client-App (Slint): Verlauf, Einstellungen, Modell-Downloads

Austauschbar:  OcrEngine (Paddle | Windows)   SpeechEngine (Whisper | Parakeet)   LlmProvider (OpenRouter)
```

Der Arbeitsprozess beendet sich nach jeder Nutzung. So gibt Windows garantiert allen Speicher zurück
(Grafik, Screenshot-Puffer, Modelle).

## Phasen

| Phase | Inhalt | Status |
|---|---|---|
| 0 – Prototypen | siehe unten | läuft |
| 1 – Fundament | Workspace, Einstellungen, Secret-Speicher, SQLite-Verlauf, Hintergrundprozess, IPC | offen |
| 2 – UI-Baukasten | Animationen, Hell/Dunkel/Akzent, Textfeld, Scrollen, Markdown-Darstellung | offen |
| 3 – Circle to Search | Aufnahme, Glow-Overlay, Einkreisen, OCR mit Wortauswahl, Aktionsleiste, Lens | offen |
| 4 – Pille | Live-Transkript, Bildschirm-Bestätigung (Text/Bild), Streaming, Rückfragen, Verlauf | offen |
| 5 – Client-App | Verlauf, Einstellungen, Modell-Downloads | offen |
| 6 – Feinschliff | RAM-Ziele messen, mehrere Monitore/DPI, Admin-Fenster, Installer | offen |
| später | NPU-Experimente, Windows-OCR als zweite Engine | offen |

## Phase 0: Prototypen (`spikes/`)

Jeder Prototyp ist ein eigenes Cargo-Paket mit eigenem `target/`, damit sie parallel bauen können.
Code, der sich bewährt, wandert in Phase 1 in die echten Crates.

| # | Prototyp | Frage | Ergebnis |
|---|---|---|---|
| 1 | `copilot-key` | Kommt die Copilot-Taste per Hook an? Lässt sich Tippen von Halten unterscheiden? | offen (braucht einen Test an der echten Taste) |
| 2 | `ocr-paddle` | PP-OCRv5 + Latin-Modell in Rust: Bildschirmtext, Scans, Umlaute, Wortboxen, Tempo, RAM | offen |
| 3 | `stt-bench` | Whisper (mehrere Größen) vs. Parakeet v3, jeweils mit Silero VAD: Wortfehlerrate Deutsch, Tempo, RAM | offen |
| 4 | `openrouter-lens` | DeepSeek-Streaming, Modellfähigkeiten aus `/api/v1/models`, Bildanfrage; Lens-HTML im Standardbrowser | offen |
| 5 | `overlay-ui` | Transparentes Overlay mit Glow-Animation + Einkreisen, Acryl-Pille; flüssig? RAM? | offen |
