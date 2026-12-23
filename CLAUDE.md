# CLAUDE.md

Pilotlight: native Windows-App (Rust) für Windows on Snapdragon mit KI-Assistent („Pille“) und Bildschirmsuche,
dazu die lokale KI-Laufzeit Pilotlight Runtime als eigenes Produkt (das Setup der App bringt sie mit).
Plan, Entscheidungen und Messergebnisse stehen in `PLAN.md`; die Prototypen und ihre `RESULTS.md` in `spikes/`.

## Prioritäten

1. **RAM im Ruhezustand < 5 MB.** Nur der Hintergrundprozess läuft dauerhaft. Overlay, Pille, OCR,
   Spracherkennung und Netzwerk laufen in kurzlebigen Prozessen, die sich nach der Nutzung beenden.
2. Schnell und flüssig: Overlay < 200 ms bis zum ersten Bild, Animationen ohne Ruckler.
3. Modernes Windows-11-Aussehen (Fluent), Hell und Dunkel.

## Aufbau

- `crates/*`: Bibliotheken (`pilotlight-core`, `pilotlight-store`, `pilotlight-ui`, `pilotlight-markdown`, `pilotlight-ocr`, `pilotlight-net`, `pilotlight-speech`,
  `pilotlight-models` für Modellkatalog, Downloads und Modul-Manifeste).
- `crates/runtime` (`pilotlight-runtime`, Bibliothek und `pilotlight-runtime.exe`) und `crates/runtime-client`
  (`pilotlight-runtime-client`): lokale KI-Laufzeit für andere Programme, ein eigenes Produkt ohne UI-Code. Clients starten
  sie bei Bedarf; Protokoll in `docs/runtime-api.md`.
- `apps/pilotlight`: ein Programm für Hintergrundprozess, `--circle` und `--assist`; `--runtime` und `--rpc` reichen an
  `pilotlight-runtime` weiter.
- `apps/pilotlight-app`: Client-App (Slint).
- `apps/pilotlight-setup`: Installer für Nutzer (`pilotlight-setup.exe`) und sein Packwerkzeug `pilotlight-pack`; gebaut mit
  `packaging\build-setup.ps1`, beschrieben in `packaging/README.md`.
- `.github/workflows/build.yml`: CI, nativ auf x64 (`windows-latest`) und ARM64 (`windows-11-arm`): Clippy und
  Tests (Profil `ci`, Release ohne LTO) parallel zum Setup-Bau, Setups als Artefakte. Läuft nur bei Pushes auf `main` und von Hand
  (`gh workflow run build.yml --ref main`, dann `gh run watch`); Details in `packaging/README.md` („CI“).
- `spikes/*`: Prototypen aus Phase 0, jeweils eigener Cargo-Workspace. Nur als Referenz; neue Arbeit gehört in `crates/` und `apps/`.
- Der Produktname steht nur in den Konstanten von `crates/core/src/app.rs`, in Crate- und Programmnamen, Manifesten,
  `.rc`-Dateien, Packaging-Skripten, CI und Doku. Code nimmt ihn aus den Konstanten; ein Umbenennen ist Suchen und
  Ersetzen von `Pilotlight`, `pilotlight` und `PILOTLIGHT`. Fremde Produkt- und Markennamen nie als eigene Namen
  verwenden; die Funktionen heißen Bildschirmsuche und Assistent (`app::SCREEN_SEARCH`, `app::ASSISTANT`).

## Lokale Abhängigkeiten (nicht im Repo)

- `third_party\onnxruntime-win-arm64-1.32.0\` im Haupt-Checkout (dem Ordner, der `.claude\worktrees\` enthält) –
  ONNX Runtime (DLL, wird mit `ort` und `load-dynamic` geladen). In einem Git-Worktree fehlt der Ordner:
  dort `PILOTLIGHT_ORT_DLL` auf `lib\onnxruntime.dll` im Haupt-Checkout setzen. Daneben
  `onnxruntime-win-x64-1.32.0\` (offizielles Release ohne PDBs) für das x64-Setup.
- Modelle liegen außerhalb des Repos in `%LOCALAPPDATA%\Pilotlight\models\`, dort sucht sie auch die App
  (`pilotlight_core::paths::models_dir()`, Tests und Beispiele ebenso):
  `ocr\` (PP-OCRv5 mobile det + latin mobile rec) und `stt\` (Parakeet TDT 0.6B v3 int8, Silero VAD).
  Whisper-ggml-Modelle und das LLVM für whisper.cpp sind gelöscht (Platz); bei Bedarf neu laden.
- Der Rechner hat wenig freien Speicher: keine Modelle, Builds oder Worktrees liegen lassen, die keiner mehr braucht.

## Konventionen

- Code-Kommentare auf Englisch und nur zum *Warum*. Dokumente (`PLAN.md`, `RESULTS.md`) auf Deutsch.
- Alles, was der Nutzer sieht, gibt es auf Deutsch und Englisch (Einstellung `general.language`: `auto`, `de`,
  `en`). Rust: `pilotlight_core::tr!("Deutsch", "English")` bzw. `pilotlight_core::i18n::Text`; Slint: `@tr("Deutsch")` mit der
  Übersetzung in `apps/pilotlight-app/translations/en/LC_MESSAGES/pilotlight-app.po`; Einstellungen: Doc-Kommentar mit
  `en:`-Zeile in `config.rs`. Tests prüfen, dass keine Sprache fehlt. Logs bleiben deutsch. Den App-Namen nie
  ausschreiben, sondern `pilotlight_core::app::DISPLAY_NAME` einsetzen; die Funktionen heißen `app::SCREEN_SEARCH` und
  `app::ASSISTANT`. Offscreen-Snapshots mit `--lang de|en` prüfen.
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
- Installiert (`pilotlight-setup.exe`) und Entwicklerstand (`target\release`, `register-signed.ps1`) teilen sich Paket,
  Einstellungen und den Autostart-Wert; es läuft immer nur ein Hintergrundprozess (Mutex). `register-signed.ps1`
  biegt das Paket auf `target\release` um, ein erneutes `pilotlight-setup.exe` wieder auf den Programmordner.
  Setup ohne Systemänderungen testen: `pilotlight-setup.exe --dry-run --target <Ordner>` (Protokoll in `<Ordner>\setup.log`).
- Neue Version auf diesem Rechner installieren: `packaging\build-setup.ps1`, dann
  `out\setup\pilotlight-setup.exe --silent --copilot-key yes --models ocr` (Parakeet liegt schon unter
  `%LOCALAPPDATA%\Pilotlight\models\stt\`, sonst `--models alle`).
- Programme ohne Manifest, deren Name „setup“ enthält, startet Windows mit Adminrechten (Installer-Erkennung);
  deshalb bekommen alle gelinkten Ziele von `pilotlight-setup` das `asInvoker`-Manifest, auch die Test-Programme.
