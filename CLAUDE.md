# CLAUDE.md

Native Windows-App (Rust) für Windows on Snapdragon: KI-Assistent („Pille“) und Circle to Search.
Plan, Entscheidungen und Messergebnisse stehen in `PLAN.md`; die Prototypen und ihre `RESULTS.md` in `spikes/`.

## Prioritäten

1. **RAM im Ruhezustand < 5 MB.** Nur der Hintergrundprozess läuft dauerhaft. Overlay, Pille, OCR,
   Spracherkennung und Netzwerk laufen in kurzlebigen Prozessen, die sich nach der Nutzung beenden.
2. Schnell und flüssig: Overlay < 200 ms bis zum ersten Bild, Animationen ohne Ruckler.
3. Modernes Windows-11-Aussehen (Fluent), Hell und Dunkel.

## Aufbau

- `crates/*`: Bibliotheken (`cts-core`, `cts-store`, `cts-ui`, `cts-markdown`, `cts-ocr`, `cts-net`, `cts-speech`).
- `apps/cts`: ein Programm für Hintergrundprozess, `--circle` und `--assist`.
- `apps/cts-app`: Client-App (Slint).
- `spikes/*`: Prototypen aus Phase 0, jeweils eigener Cargo-Workspace. Nur als Referenz; neue Arbeit gehört in `crates/` und `apps/`.
- „cts“ ist ein Arbeitsname. App-Name und Pfade kommen aus Konstanten in `cts-core`, damit ein Umbenennen trivial bleibt.

## Lokale Abhängigkeiten (nicht im Repo)

Relativ zum Haupt-Checkout `C:\Users\jonat\Documents\Programmieren\circle_to_search\`.
In einem Git-Worktree fehlen diese Ordner: dort die absoluten Pfade des Haupt-Checkouts verwenden.

- `third_party\onnxruntime-win-arm64-1.32.0\` – ONNX Runtime (DLL, wird mit `ort` und `load-dynamic` geladen).
- `models\ocr\` – PP-OCRv5 mobile det + latin mobile rec (ONNX).
- `models\stt\` – Parakeet TDT 0.6B v3 int8, Silero VAD, Whisper-ggml-Modelle.
- `spikes\stt-bench\.toolchain\` – portables LLVM/Clang, nur für whisper.cpp nötig.

## Konventionen

- Code-Kommentare auf Englisch und nur zum *Warum*. Alles, was der Nutzer sieht, auf Deutsch. Dokumente (`PLAN.md`, `RESULTS.md`) auf Deutsch.
- Git: Conventional Commits auf Englisch nach dem Skill `git-flow`, Hygiene-Check vor jedem Commit.
  Nie Modelle, `third_party/`, Testdaten, `out/` oder Signier-Material committen.
- Ziel: `aarch64-pc-windows-msvc`, Rust 1.100, `windows`-Crate 0.101. Clang ist nicht global installiert;
  Crates, die Clang/bindgen brauchen (z. B. `ring`, `aws-lc-rs`), meiden. TLS über SChannel (`native-tls`).
- RAM messen mit `GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX`, private bytes und Working Set).

## Stolperfallen auf diesem Rechner

- Windows PowerShell 5.1 auf Deutsch: Leistungsindikatoren heißen anders, `Get-Counter '\Processor…'` schlägt fehl.
  CPU-Last über `Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'"`.
- Unter `$ErrorActionPreference = 'Stop'` wird cargos stderr-Ausgabe zum Fehler; cargo über `cmd /c "… 2>&1"` aufrufen.
- Adreno-Treiber: Das erste Antialiasing auf großen Flächen kostet einmalig ~64 MB (siehe `spikes/overlay-ui/RESULTS.md`).
- Laufende Programme mit sichtbaren Fenstern nur kurz und mit automatischem Beenden starten; der Nutzer arbeitet am Rechner.
