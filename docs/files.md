# Dateizugriff

Jeder Dateizugriff jedes Emberwick-Programms geht durch `emberwick_core::files`, eine dünne Schicht über
[fsguard](https://github.com/johnnyjack123/fsguard) (Version 1.0.0, in `crates/core/Cargo.toml` als Commit festgelegt,
der Tag steht als Kommentar dahinter). fsguard verweigert
alles, was nicht ausdrücklich erlaubt ist: Jedes Programm meldet beim Start seine Rolle an
(`files::init(Role::…)`) und bekommt nur die Ordner („Wurzeln“) und Rechte dieser Rolle. Auch ein Fehler im eigenen
Code (falscher Pfad beim rekursiven Löschen, `..` aus einem Dateinamen, eine Junction) kann so nichts außerhalb
anfassen.

Direktes `std::fs`, `File::open`, `Path::exists` usw. ist verboten. Das prüfen Clippy (`clippy.toml` aus fsguards
`enforce/rust/clippy.toml`, in der CI mit `-D clippy::disallowed_methods -D clippy::disallowed_types`) und fsguards
`bypass_scan.py` am selben Commit (Ausnahmen: `spikes/` über `.fsguard-scan-ignore`, einzelne Zeilen mit
`fsguard: allow(<Grund>)`, siehe „Ausnahmen“).

## Rollen

Rechte: L = lesen, A = anlegen, Ä = ändern, U = umbenennen, X = löschen. „Protokolle“ heißt anlegen und anhängen,
umbenennen und löschen nur zum Rotieren (`*.log` → `*.old.log`).

| Rolle | Wurzeln |
|---|---|
| Hintergrundprozess (`emberwick.exe`) | Protokolle; Einstellungen L |
| Bildschirmsuche (`--circle`) | Protokolle; Einstellungen L; Modelle L; `onnxruntime.dll` L; Übergabe an den Assistenten `handoff\` A Ä X; Lens-Seiten `%TEMP%\Emberwick\lens` L A X. Kein Verlauf |
| Assistent (`--assist`) | Protokolle; Einstellungen L; Modelle L; `onnxruntime.dll` L; Verlauf `history\` L A Ä X; Übergabe L X; Cache `cache\` L A Ä |
| Launcher (`--launcher`) | Protokolle; Einstellungen L; eigener Cache `cache\launcher\` L A Ä (nur die Liste der Programme im Startmenü, damit sie sofort da ist; das Startmenü aufzuzählen dauert ~0,35 s). Sonst kein Datenordner: Ein Ergebnis, das der Nutzer öffnet (Datei, Ordner, Notiz, Foto), bekommt vor dem Öffnen eine eigene Freigabe nur für sich (`files::grant_read`); ebenso ein Foto, dessen Vorschaubild die Shell liefert (`IShellItemImageFactory`, vorher `files::check`); ob über einer Notiz ein Obsidian-Tresor liegt, prüft `files::probe` (nur Metadaten) |
| Client-App (`emberwick-app.exe`) | Datenordner L (Seite „Allgemein“); Protokolle (auch L); Einstellungen L A Ä; Verlauf L A Ä X; Modelle L A Ä U X; Cache L A Ä; `onnxruntime.dll` L (Diktat im Verlauf) |
| Runtime (`emberwick-runtime.exe`, `--runtime`) | Protokolle; Einstellungen L; Modelle L; `onnxruntime.dll` L; `index\` L A Ä X (je Ordner `<index>.db` mit SQLite-Nebendateien, Freigaben in `folders.json`); `modules\` L A Ä X (Weckwort: `modules\wakeword\` mit den Merkmalen der Aufnahmen, den Zustimmungen der Programme und dem Auslöseprotokoll, kein Audio; Fotosuche: `modules\photos\tags-<hash>.bin`, die Vektoren der Schlagwörter); freigegebene Notiz- und Fotoordner nur L, solange ein Abgleich oder eine Suche läuft |
| Laufzeit-Verwaltung (`emberwick-runtime-manager.exe`) | Protokolle; Einstellungen L Ä (Schalter der Module und Einbettungsmodell; die Datei legt das Setup an, die Verwaltung legt nichts daneben an); Modelle L A Ä U X (Downloads wie in der App, Deinstallieren eines Moduls löscht seine Modelldateien); `index\` und `modules\` nur X (Deinstallieren löscht die Datenordner eines Moduls, nachdem die Runtime die Freigaben widerrufen hat; gelesen oder geschrieben wird darin nichts) |
| Zustimmungsdialog (`--consent <id>`) | Protokolle; Einstellungen L (Sprache, Farbschema); die Antwort geht über die Pipe |
| `--rpc`, `--index-sync` | Einstellungen L |
| Explorer-Kontextmenü (`emberwick_shell.dll` in `explorer.exe` oder, auf neuen Builds, in `dllhost.exe`) | Einstellungen L (nur die Sprache des Titels), ohne Ordner anzulegen und ohne Protokoll. Den Ordner, auf den der Nutzer klickt, liest die DLL nicht: Explorer reicht ihn als Shell-Objekt, die DLL gibt nur den Pfad an `emberwick.exe --launcher --folder` weiter |
| Setup und Deinstallation | Protokoll; beim Installieren werden fehlende Ordner angelegt, beim Deinstallieren keine; Programmordner L A Ä U X; Einstellungen L A Ä; das eigene Programm L; Arbeitsordner `%TEMP%\Emberwick\setup-<pid>` L A Ä U X (nur fürs Registrieren des Pakets angelegt); die beiden Startmenü-Verknüpfungen („Emberwick“, „Emberwick Runtime“) als einzelne Dateien L Ä X; Modelle L A Ä U X (im Probelauf ohne `--models-dir` nur L); eine Einstellungsquelle außerhalb L |
| Zertifikatshelfer (Setup mit Adminrechten) | Protokoll; das eigene Programm L |
| Werkzeuge (`emberwick-pack`, Beispiele) | keine; jede Datei von der Kommandozeile einzeln freigegeben |

Ordner: Einstellungen `%APPDATA%\Emberwick`, Daten `%LOCALAPPDATA%\Emberwick` mit `history\` (`history.db`,
`attachments\`), `handoff\`, `cache\`, `logs\`, `index\`, `modules\`, `models\`. Wo welche Rolle löschen oder
umbenennen darf, begründet ein Kommentar in `files::policy`.

Für alle Wurzeln gelten die Sperrmuster `.git`, `.env`, `.env.*`, `*.key`, `*.pem`, `*.pfx`, `*.p12`.

## Dateien des Nutzers

Was der Nutzer angibt (`--image`, `--wav`, `--screen-image`, `@datei` bei `--rpc`, Bild- und Tonpfade an die
Runtime, WAV-Dateien von `tts.speak`, Exporte, Snapshots, Kommandozeile der Werkzeuge), bekommt eine Freigabe nur für diese eine Datei
(`files::grant_read`, `write_user_file`, `grant_output_dir`), die nach der Nutzung wieder verfällt. Liegt sie direkt
auf einem Laufwerk (`D:\bericht.txt`), wird das Laufwerk Wurzel nur dieses einen Aufrufs; ebenso prüft `files::probe`
ein Laufwerk, das Explorer dem Launcher als Ordner gibt (fsguard verlangt dafür seit 1.0 ausdrücklich
`allow_filesystem_root`).

Ordner für die semantische Suche und die Fotosuche bekommt die Runtime mit `files::grant_index_folder` (nur lesen),
und nur, solange ein Abgleich oder eine Suche läuft; welche Ordner das sind und ob für Notizen, Fotos oder beides,
hat der Nutzer je Programm freigegeben (`docs/runtime-api.md`, „Freigaben und Zustimmung“). Fotos öffnet WIC zum
Dekodieren nur lesend (`GENERIC_READ`, vorher `files::check`); in ein Foto wird nie geschrieben. Die Sperrmuster gelten darin wie überall: `.env`, Schlüssel und
`.git` werden nicht einmal aufgelistet. Versteckte Einträge (Name mit Punkt am Anfang) überspringt der Abgleich
selbst, Verknüpfungen und Junctions folgt er nicht. Ein Ordner, der die Daten der Runtime enthält oder in ihnen
liegt, und ein ganzes Laufwerk werden abgelehnt.

## Indirekte Zugriffe

Was eine Bibliothek oder Windows selbst öffnet, prüft vorher `files::check` (bzw. `check_sqlite`, `check_new_file`):
ONNX Runtime (DLL und Modelle), SQLite (Datenbank mit `-wal`, `-shm`, `-journal`), WIC (Bilder dekodieren, auch die
Fotos der Fotosuche; PNGs werden im Speicher kodiert und über `files::write` geschrieben), die Shell (Vorschaubilder
der Fotos im Launcher), der Standardbrowser (Lens-Seite), die Standard-App für Anhänge und Ergebnisse des Launchers
(`ShellExecute`), der Modellordner im Explorer (Verwaltung) und die Startmenü-Verknüpfungen (`IPersistFile::Save`).
Die Explorer-DLL startet `emberwick.exe` aus ihrem eigenen Ordner (`CreateProcessW`); das ist ein Programmstart wie
die anderen Starts von `emberwick.exe`, kein Dateizugriff.

## Sicherheitsnetze

- Schreiben ist atomar (temporäre Datei, dann umbenennen).
- Jeder Ordner, den Emberwick anlegt, bekommt die Markierung `.fsguard-owned` mit dem Inhalt
  `fsguard-owned:Emberwick` (Kennung `files::MARKER_ID`: die Markierung eines anderen Programms mit fsguard zählt
  nicht, und umgekehrt); rekursives Löschen verlangt sie (`set_require_marker(true)`) und verweigert Links.
  fsguard reserviert den Namen, kein Aufruf liest, schreibt oder prüft die Datei selbst; ob ein Ordner eine
  gültige Markierung trägt, sagt `files::check_owned_dir` (die Prüfungen von `remove_owned_dir`, ohne zu
  löschen). Die Deinstallation löscht Programm-, Daten- und
  Einstellungsordner nur über `files::remove_owned_dir` (läuft `uninstall.exe` aus dem Programmordner, mit
  denselben Prüfungen und dem Rest nach dem Beenden, siehe Ausnahmen); fehlt die Markierung (Installation von vor fsguard) oder
  ist der Ordner eine Junction, bleibt alles stehen und das Protokoll nennt den Grund.
- Die Datenordner der Module (`modules\<id>`, Inhalt von `index\`) legt die Runtime ohne Markierung an; die
  Verwaltung löscht sie beim Deinstallieren eines Moduls ausdrücklich ohne Markierungspflicht. Ihre Rolle darf in
  diesen Wurzeln nur löschen, und nur die Ordner aus dem Manifest des Moduls werden angefasst.
- Rekursives Löschen bricht bei fsguards Standardgrenzen ab; nur der Datenordner bei der Deinstallation hat
  wegen der Modelle höhere Grenzen (200 000 Dateien, 64 GiB).
- Namen von außen (Anhänge, Modellkatalog, Einträge im Setup-Paket) werden mit `files::safe_join` angehängt.

## Markierungen von fsguard 0.1.0

fsguard 0.1.0 schrieb als Markierung eine leere Datei, fsguard 1.0 nimmt nur `fsguard-owned:<Kennung>` mit
Zeilenumbruch an. Ein Ordner mit alter Markierung ließe sich gar nicht mehr löschen: `delete_tree` meldet
`marker-missing` (alte Markierung im Ordner selbst) oder `denied-by-pattern` (in einem Unterordner), `delete_dir`
findet ihn nicht leer. Deinstallieren, ein Modellpaket oder die Daten eines Moduls löschen schlüge also auf jedem
Rechner fehl, auf dem ein Emberwick mit 0.1.0 Ordner angelegt hat. `files::markers` erneuert solche Markierungen:

- **Wo:** nur in Emberwicks eigenen Ordnern und darunter: Daten-, Einstellungs- und Temp-Ordner
  (`%LOCALAPPDATA%\Emberwick` mit `models\`, `%APPDATA%\Emberwick`, `%TEMP%\Emberwick`), im Setup Programm-,
  Einstellungs- und Datenordner (im Probelauf die im Zielordner; ein Modellordner außerhalb, auch der echte im
  Probelauf, nie). Explorer-DLL, Zertifikatshelfer und Werkzeuge erneuern nichts.
- **Wann:** Das Setup erneuert bei jedem Lauf (Installation wie Deinstallation) alle, bevor es etwas löscht;
  danach findet es keine mehr. Die anderen Programme erneuern nur, wenn `files::delete_dir`, `delete_tree` oder
  `remove_owned_dir` in diesen Ordnern an einem der drei Fehler scheitert, nur unter dem Ordner, der gelöscht
  werden sollte, und versuchen das Löschen dann genau einmal noch (etwa die Verwaltung ein Modellpaket, der
  Verlauf die Anhänge einer Unterhaltung). Kein Programmstart kostet dafür Zeit.
- **Was:** nur genau das, was 0.1.0 schrieb: eine leere, gewöhnliche Datei mit einem einzigen Link, gespeichert
  genau als `.fsguard-owned`, direkt in einem echten Ordner (kein Link). Sie bekommt den Inhalt
  `fsguard-owned:Emberwick` und einen Zeilenumbruch. Links, Junctions, Ordner, eine zweite Schreibweise
  (`.FSGUARD-OWNED`) und Dateien mit Inhalt (auch Markierungen anderer Programme) bleiben unverändert. Die
  Ordner findet fsguards Auflistung, die keinem Link folgt; höchstens 20 000 Ordner und 16 Ebenen. Eine
  erneuerte Markierung ist gültig und wird nie wieder angefasst.
- **Wie:** fsguard hat dafür keinen Aufruf (`create_dir` mit Markierung schreibt nur in einen neuen Ordner, alle
  anderen Aufrufe verweigern den Namen), deshalb öffnet `files::markers` die Datei selbst (siehe „Ausnahmen“).
  Ordner und Datei sind dabei ohne Löschfreigabe geöffnet, so dass niemand sie zwischen Prüfen und Schreiben
  austauscht; ob die Datei genau so heißt und in diesem Ordner liegt, sagen die normalisierten Pfade beider
  Handles. Was nicht klappt, steht im Protokoll; der Ordner bleibt dann wie vorher.

## Ausnahmen

- Die Named Pipe der Runtime (`runtime-client`, Test der Runtime; Hintergrundprozess, Assistent und Client-App für
  das Weckwort): keine Datei.
- Weckwort und Diktat: Mikrofon (WASAPI, in der Runtime, beim Aufnehmen eines Weckworts in der Laufzeit-Verwaltung,
  in der Pille und beim Diktat im Verlauf der Client-App) und die Registry-Einträge der Datenschutzeinstellungen
  (`CapabilityAccessManager\ConsentStore\microphone`, nur lesen, um zu sehen, ob ein anderes Programm das Mikrofon
  nutzt) sind keine Dateien. Aufnahmen bleiben im Arbeitsspeicher; die eines neuen Weckworts gehen als PCM über die
  Pipe.
- Test der semantischen Suche (`index::sync`): legt `.env`, `*.key`, `*.pem` und eine Junction im Testordner mit
  `std::fs` an und räumt sie so wieder ab, weil fsguard genau das verweigert, was der Test prüft.
- Foundry Local: Der Assistent startet `foundry` aus dem `PATH` (`server start`, `model list`, `model load`), die
  Einrichtung (`emberwick_models::foundry::setup`) `winget install` und `foundry` (`config`, `cache list`,
  `model download`); das sind Programmstarts, kein Dateizugriff. Seine Modelle schreibt und liest Foundry selbst in
  seinem eigenen Cache.
- Websuche (`emberwick_net::web`): nur Netzwerk, keine Dateien; Seiten und Ergebnisse bleiben im Arbeitsspeicher.
- Die geplante Aufgabe für den Indexabgleich (Aufgabenplanung über COM, `emberwick_core::sched`) ist keine Datei.
- Build-Skripte (`build.rs`) und das Icon-Werkzeug `packaging/icon/render`: laufen nur beim Bauen.
- `paths::temp_dir()` liest `std::env::temp_dir()`, nur um den Pfad zu bilden.
- Markierungen von fsguard 0.1.0 (`files::markers`): öffnet `.fsguard-owned` direkt, weil fsguard den Namen in
  jedem Aufruf verweigert; siehe „Markierungen von fsguard 0.1.0“. Die Tests dazu legen alte Markierungen, Links
  und Dateien mit diesem Namen mit `std::fs` an und räumen sie so wieder ab.
- `files::junction_for_tests` legt für Tests eine Junction mit `mklink /J` an; fsguard legt keine Links an.
- Die Runtime setzt beim Start ihren Arbeitsordner auf ihren Programmordner (`set_current_dir`), damit sie keinen
  fremden Ordner belegt; ihre Wurzeln sind dann schon mit absoluten Pfaden angemeldet.
- Ohne eigene Konsole öffnet die Runtime `CONOUT$`, die Konsole des aufrufenden Programms: keine Datei.
- `system::delete_after_exit`: Nach dem Beenden löscht `cmd` das Deinstallationsprogramm und die Markierung und
  entfernt den dann leeren Programmordner mit `rd` ohne `/s`.
- Aufräumen nach der Deinstallation (`uninstall::cleanup_line`, HKCU `RunOnce`, Wert `EmberwickCleanup`): Hat
  Explorer `emberwick_shell.dll` noch geladen, lässt sie sich umbenennen, aber nicht löschen. Dann löscht `cmd` beim
  nächsten Anmelden im Programmordner `emberwick_shell.dll*` und die Markierung und entfernt den dann leeren Ordner
  mit `rd` ohne `/s`; fehlt der Ordner, läuft nichts. Ein neues Setup davor nimmt den Eintrag zurück.

## Aktualisierungen

Renovate (`renovate.json`) schlägt jedes neue fsguard-Release als PR vor, den `build.yml` prüft: Commit und
Tag-Kommentar in `crates/core/Cargo.toml` und in `FSGUARD_REF` der Workflows, `Cargo.lock` zieht man auf dem
Branch mit `cargo update -p fsguard` nach. Patch-Versionen werden nach grünem Lauf automatisch
zusammengeführt, Minor- und Major-Versionen warten auf Prüfung; vor einer Major-Version die „Breaking changes“
in fsguards `CHANGELOG.md` mit diesem Dokument abgleichen. `fsguard-update.yml` prüft wöchentlich und von Hand
(`gh workflow run fsguard-update.yml --ref main`), ob eine neuere Version eine Sicherheitskorrektur ist. Details
in `packaging/README.md` („CI“).
