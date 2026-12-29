# CLAUDE.md

Emberwick: native Windows-App (Rust) für Windows on Snapdragon mit KI-Assistent („Pille“) und Bildschirmsuche,
dazu die lokale KI-Laufzeit Emberwick Runtime als eigenes Produkt (das Setup der App bringt sie mit).
Plan, Entscheidungen und Messergebnisse stehen in `PLAN.md`; die Prototypen und ihre `RESULTS.md` in `spikes/`.

## Prioritäten

1. **RAM im Ruhezustand < 5 MB.** Nur der Hintergrundprozess läuft dauerhaft. Overlay, Pille, OCR,
   Spracherkennung und Netzwerk laufen in kurzlebigen Prozessen, die sich nach der Nutzung beenden.
2. Schnell und flüssig: Overlay < 200 ms bis zum ersten Bild, Animationen ohne Ruckler.
3. Modernes Windows-11-Aussehen (Fluent), Hell und Dunkel.

## Aufbau

- `crates/*`: Bibliotheken (`emberwick-core`, `emberwick-store`, `emberwick-ui`, `emberwick-markdown`, `emberwick-ocr`, `emberwick-net`, `emberwick-speech`, `emberwick-tts`,
  `emberwick-models` für Modellkatalog, Downloads und Modul-Manifeste, `emberwick-assist` für das Backend des
  Assistenten, das Pille und App teilen: Anbieter, Websuche, Verlauf, Diktat, Vorlesen). Jede App hat einen Schalter und eine Liste von Tastenkürzeln
  (`{assistant,circle,launcher}.enabled`/`.shortcuts`, Schema 4); welche App eine Taste bekommt, sagt
  `emberwick_core::shortcut`.
- `crates/runtime` (`emberwick-runtime`, Bibliothek und `emberwick-runtime.exe`) und `crates/runtime-client`
  (`emberwick-runtime-client`): lokale KI-Laufzeit für andere Programme, ein eigenes Produkt ohne UI-Code. Clients starten
  sie bei Bedarf; Protokoll in `docs/runtime-api.md`.
- `apps/emberwick`: ein Programm für Hintergrundprozess, `--circle`, `--assist` und `--launcher` (Suchfenster auf
  Alt+Leertaste); `--runtime` startet `emberwick-runtime.exe` daneben (nur ohne sie die Laufzeit im eigenen Prozess),
  `--rpc` und `--index-sync` sind Clients aus `emberwick-runtime`. Die Laufzeit läuft wie `emberwick.exe` als Anwendung
  `App` des Pakets (`crates/runtime/res/emberwick-runtime.manifest`; eine Anwendung, die das registrierte Paket nicht
  kennt, lässt Windows gar nicht starten).
- `apps/emberwick-app`: Client-App (Slint).
- `apps/emberwick-runtime-manager`: Laufzeit-Verwaltung „Emberwick Runtime“ (Slint): Übersicht, eine Seite je Modul,
  Sprachmodell (Modul `llm`, Foundry Local: Schalter, Zustand, Entladen, Leerlaufzeit), Modelle (der einzige Ort für Downloads, auch Foundry
  Local), Programme, Info; mit `--consent <id>` der
  Zustimmungsdialog, den die Laufzeit startet. Die App verlinkt mit `--page <modul|seite>`, `--install <modul>` und
  `--record` (Weckwort aufnehmen); ein zweiter Start reicht sie an das offene Fenster weiter. Ohne Laufzeit ansehen:
  `--demo` (dazu `--demo-llm <zustand>`, `--demo-mic allowed|ask|blocked`).
- `crates/fluent` (`emberwick-fluent`): was beide Slint-Apps teilen: `ui/theme.slint` und `ui/widgets.slint` (Import
  als `@fluent/…`), Fensterhelfer, Einzelinstanz, Schnappschüsse, Messung des ersten Bildes, Übersetzungstest,
  Listenmodelle an Ort und Stelle aktualisieren (`rows::update`; `set_vec` auf einem Timer lässt lange Seiten nicht
  bis zum Ende scrollen).
- `apps/emberwick-shell`: Explorer-Kontextmenü „Mit Emberwick durchsuchen“ (`emberwick_shell.dll`, `IExplorerCommand`,
  läuft auf Build 26300 in einem eigenen `dllhost.exe` im Container des Pakets, sonst in explorer.exe; Titel, Symbol
  und Zustand fragen nie den Explorer zurück). Eigenes Profil `shell` mit `panic = "unwind"`, jede COM-Methode fängt
  Panics ab; registriert über das Sparse-Paket, sonst klassischer Eintrag (`packaging/README.md`). Nie auf diesem
  Rechner registrieren, um es zu testen: Tests rufen die Klasse direkt auf.
- `apps/emberwick-setup`: Installer für Nutzer (`emberwick-setup.exe`) und sein Packwerkzeug `emberwick-pack`; gebaut mit
  `packaging\build-setup.ps1`, beschrieben in `packaging/README.md`.
- `.github/workflows/build.yml`: CI, nativ auf x64 (`windows-latest`) und ARM64 (`windows-11-arm`): Clippy (mit den
  fsguard-Regeln), Bypass-Scan und Tests (Profil `ci`, Release ohne LTO) parallel zum Setup-Bau, Setups als Artefakte.
  Läuft nur bei Pushes auf `main`, von Hand (`gh workflow run build.yml --ref main`, dann `gh run watch`) und bei
  Pull Requests von Renovate (`renovate/…`, unsigniert): fsguard-Patches führt Renovate nach grünem Lauf selbst
  zusammen, Minor/Major warten auf Prüfung. `fsguard-update.yml` prüft wöchentlich auf neue fsguard-Versionen.
  Details in `packaging/README.md` („CI“).
- `spikes/*`: Prototypen aus Phase 0, jeweils eigener Cargo-Workspace. Nur als Referenz; neue Arbeit gehört in `crates/` und `apps/`.
- Der Produktname steht nur in den Konstanten von `crates/core/src/app.rs`, in Crate- und Programmnamen, Manifesten,
  `.rc`-Dateien, Packaging-Skripten, CI und Doku. Code nimmt ihn aus den Konstanten; ein Umbenennen ist Suchen und
  Ersetzen von `Emberwick`, `emberwick` und `EMBERWICK`. Fremde Produkt- und Markennamen nie als eigene Namen
  verwenden; die Funktionen heißen Bildschirmsuche und Assistent (`app::SCREEN_SEARCH`, `app::ASSISTANT`).

## Lokale Abhängigkeiten (nicht im Repo)

- `third_party\onnxruntime-win-arm64-1.32.0\` im Haupt-Checkout (dem Ordner, der `.claude\worktrees\` enthält) –
  ONNX Runtime (DLL, wird mit `ort` und `load-dynamic` geladen). In einem Git-Worktree fehlt der Ordner:
  dort `EMBERWICK_ORT_DLL` auf `lib\onnxruntime.dll` im Haupt-Checkout setzen. Daneben
  `onnxruntime-win-x64-1.32.0\` (offizielles Release ohne PDBs) für das x64-Setup.
- Modelle liegen außerhalb des Repos in `%LOCALAPPDATA%\Emberwick\models\`, dort sucht sie auch die App
  (`emberwick_core::paths::models_dir()`, Tests und Beispiele ebenso):
  `ocr\` (PP-OCRv5 mobile det + latin mobile rec) und `stt\` (Parakeet TDT 0.6B v3 int8, Silero VAD).
  Whisper-ggml-Modelle und das LLVM für whisper.cpp sind gelöscht (Platz); bei Bedarf neu laden.
- Der Rechner hat wenig freien Speicher: keine Modelle, Builds oder Worktrees liegen lassen, die keiner mehr braucht.

## Konventionen

- Code-Kommentare auf Englisch und nur zum *Warum*. Dokumente (`PLAN.md`, `RESULTS.md`) auf Deutsch.
- Alles, was der Nutzer sieht, gibt es auf Deutsch und Englisch (Einstellung `general.language`: `auto`, `de`,
  `en`). Rust: `emberwick_core::tr!("Deutsch", "English")` bzw. `emberwick_core::i18n::Text`; Slint: `@tr("Deutsch")` mit der
  Übersetzung in `apps/emberwick-app/translations/en/LC_MESSAGES/emberwick-app.po`; Einstellungen: Doc-Kommentar mit
  `en:`-Zeile in `config.rs`. Tests prüfen, dass keine Sprache fehlt. Logs bleiben deutsch. Den App-Namen nie
  ausschreiben, sondern `emberwick_core::app::DISPLAY_NAME` einsetzen; die Funktionen heißen `app::SCREEN_SEARCH` und
  `app::ASSISTANT`. Offscreen-Snapshots mit `--lang de|en` prüfen.
- Git: Conventional Commits auf Englisch nach dem Skill `git-flow`, Hygiene-Check vor jedem Commit.
  Nie Modelle, `third_party/`, Testdaten, `out/` oder Signier-Material committen.
- Ziel: `aarch64-pc-windows-msvc`, Rust 1.100, `windows`-Crate 0.101. Clang ist nicht global installiert;
  Crates, die Clang/bindgen brauchen (z. B. `ring`, `aws-lc-rs`), meiden. TLS über SChannel (`native-tls`).
- RAM messen mit `GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX`, private bytes und Working Set).
- Jeder Dateizugriff geht durch `emberwick_core::files` (fsguard): Jedes Programm meldet seine Rolle an und darf nur
  deren Ordner; Dateien des Nutzers bekommen einzelne Freigaben, Bibliotheken, die selbst öffnen (ONNX Runtime,
  SQLite, WIC, `ShellExecute`), vorher `files::check`. Direktes `std::fs`/`File`/`Path::exists` ist verboten und
  wird von Clippy (`clippy.toml`) und fsguards Bypass-Scan geprüft; Tests nutzen `files::TestDir`. Rollen und
  Ausnahmen in `docs/files.md`.

## Stolperfallen auf diesem Rechner

- Windows PowerShell 5.1 auf Deutsch: Leistungsindikatoren heißen anders, `Get-Counter '\Processor…'` schlägt fehl.
  CPU-Last über `Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'"`.
- Unter `$ErrorActionPreference = 'Stop'` wird cargos stderr-Ausgabe zum Fehler; cargo über `cmd /c "… 2>&1"` aufrufen.
- Adreno-Treiber: Das erste Antialiasing auf großen Flächen kostet einmalig ~64 MB (siehe `spikes/overlay-ui/RESULTS.md`).
- Laufende Programme mit sichtbaren Fenstern nur kurz und mit automatischem Beenden starten; der Nutzer arbeitet am Rechner.
- Installiert (`emberwick-setup.exe`) und Entwicklerstand (`target\release`, `register-signed.ps1`) teilen sich Paket,
  Einstellungen und den Autostart-Wert; es läuft immer nur ein Hintergrundprozess (Mutex). `register-signed.ps1`
  biegt das Paket auf `target\release` um, ein erneutes `emberwick-setup.exe` wieder auf den Programmordner.
  Setup ohne Systemänderungen testen: `emberwick-setup.exe --dry-run --target <Ordner>` (Protokoll in `<Ordner>\setup.log`).
- Neue Version auf diesem Rechner installieren: `packaging\build-setup.ps1`, dann
  `out\setup\emberwick-setup.exe --silent --copilot-key yes --models ocr` (Parakeet liegt schon unter
  `%LOCALAPPDATA%\Emberwick\models\stt\`, sonst `--models assistent`).
- Programme ohne Manifest, deren Name „setup“ enthält, startet Windows mit Adminrechten (Installer-Erkennung);
  deshalb bekommen alle gelinkten Ziele von `emberwick-setup` das `asInvoker`-Manifest, auch die Test-Programme.
