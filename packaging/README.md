# Paket für die Copilot-Taste

Windows reicht die Copilot-Taste nur an Apps mit **Paket-Identität** weiter („Copilot hardware key
provider“). `emberwick.exe` bekommt diese Identität über ein **Sparse-Paket** („packaged with external
location“): Das Paket enthält nur Manifest, Logos und den Ordner `Public`; die Programmdatei bleibt
in ihrem Ordner (`-ExternalLocation`). Das `<msix>`-Element im eingebetteten Manifest von `emberwick.exe`
(`apps/emberwick/app.manifest`) verbindet beides. Dasselbe Paket bringt den Eintrag „Mit Emberwick durchsuchen“ ins
Kontextmenü des Explorers von Windows 11 (siehe „Explorer-Kontextmenü“).

| Datei | Zweck |
|---|---|
| `AppxManifest.xml` | Paket `Emberwick.App`, Herausgeber `CN=Emberwick`; Anwendung `App` (`emberwick.exe`) mit Protokoll `emberwick-copilotkey` und Erweiterung `com.microsoft.windows.copilotkeyprovider`, Anwendung `ContextMenu` mit dem Explorer-Kontextmenü (`windows.fileExplorerContextMenus` mit der COM-Klasse aus `emberwick_shell.dll`) |
| `check-explorer-command.ps1` | Prüfung in der CI: Ein Rechtsklick im Explorer lässt den Hintergrundprozess leben (siehe „Vorfall 24.12.“); nur auf GitHub-Runnern |
| `Assets/` | Paket-Logos, kopiert aus `icon/out/` (siehe `icon/README.md`, ebenso `apps/emberwick/res/emberwick.ico`) |
| `Public/` | Pflichtordner der Erweiterung (`PublicFolder`) |
| `register-dev.ps1` / `unregister-dev.ps1` | Registrierung im Entwicklermodus, ohne Signatur (entfernt auch die signierte Variante) |
| `register-signed.ps1` | Signiertes Paket, nötig für die Auswahl in den Einstellungen |
| `build-setup.ps1` | Baut `emberwick-setup.exe`, den Installer für Nutzer (siehe unten) |

## Ablauf der Copilot-Taste

1. Nutzer wählt „Emberwick“ unter *Einstellungen › Bluetooth und Geräte › Tastatur ›
   Copilot-Taste auf der Tastatur anpassen* (früher *Personalisierung › Texteingabe*).
2. Läuft `emberwick.exe` bereits, schickt Windows die Taste als Fenstermeldung `WM_APP + 1` an dessen
   verstecktes Fenster („Fast Path“): `wParam` 0 = Tippen, 1 = Halten beginnt, 2 = Halten endet.
3. Läuft nichts, startet Windows `emberwick.exe emberwick-copilotkey://?state=Tap|Down|Up`. Das neue
   `emberwick.exe` wird dann selbst zum Hintergrundprozess, oder reicht den Befehl per IPC weiter,
   falls doch schon einer läuft.

## Explorer-Kontextmenü

Rechtsklick auf einen Ordner oder in einen offenen Ordner zeigt „Mit Emberwick durchsuchen“ („Search with
Emberwick“, Sprache nach `general.language`). Der Eintrag startet `emberwick.exe --launcher --via explorer --folder
<Ordner>`: Der Launcher sucht dann nur dort (Dateien über die Windows-Suche, Notizen über die semantische Suche der
Laufzeit), zeigt den Ordner als Chip im Suchfeld und bietet „Ordner für die Suche hinzufügen“ an, solange der Ordner
nicht (oder nur mit Unterordnern) für die Notizsuche freigegeben ist. Die Rückfrage stellt die Laufzeit-Verwaltung;
der Launcher bleibt so lange offen.

**Mechanismus.** Das neue Menü von Windows 11 zeigt nur Einträge von Apps mit Paket-Identität:
`desktop4:FileExplorerContextMenus` im Manifest nennt für `Directory` und `Directory\Background` eine COM-Klasse
(`{621C4D24-7FB9-4FA9-BB47-0C3F56E3BA13}`, `app::EXPLORER_COMMAND_CLSID`), `com:SurrogateServer` deren DLL
`emberwick_shell.dll` im Programmordner (Crate `apps/emberwick-shell`). Explorer fragt `IExplorerCommand` nach Titel,
Symbol (das von `emberwick.exe`) und Zustand; versteckt wird der Eintrag bei mehreren markierten Einträgen, Dateien,
ZIP-Ordnern und markierten Orten, die kein Ordner auf der Festplatte sind (Dieser PC, Bibliotheken). Ein solcher
Eintrag steht auch im klassischen Menü („Weitere Optionen anzeigen“).

- **Wo die DLL läuft:** Auf Build 26300 lädt Explorer **jeden** Menü-Handler aus einem Paket nicht in seinen Prozess,
  sondern in einen COM-Surrogat-Prozess je Klasse (`dllhost.exe /Processid:{CLSID}`, in Explorer steckt dafür
  `OOPContextMenuExt.dll`). Windows legt dafür einen „Desktop-AppX-Container“ des Pakets an (Ereignisanzeige
  *Microsoft-Windows-AppModel-Runtime/Admin*, Ereignisse 210/211/217); die Surrogate von PowerToys, Notepad, VS Code
  usw. laufen auf diesem Rechner genauso. Ältere Builds laden die DLL in `explorer.exe`. Der Surrogat läuft als die
  Anwendung, unter der das Manifest die Klasse nennt; das ist deshalb eine eigene, `ContextMenu` (`AppListEntry="none"`),
  nie `App`, als die `emberwick.exe` läuft (siehe „Vorfall 24.12.“). Die DLL lädt in 3–10 ms
  (Release-DLL 2,6 ms, Test `apps/emberwick-shell/tests/dll.rs` mit kaltem Dateicache 10 ms); Titel und Zustand
  kosten danach unter 1 ms (erster Titel mit Lesen der Einstellungen gut 1 ms), den Titel liest sie einmal pro Menü
  aus den Einstellungen. Sie startet keinen Thread und schreibt kein Protokoll.
- **Nie zurück in den Explorer, solange das Menü entsteht:** Explorer wartet auf Titel, Symbol und Zustand, womöglich
  auf dem UI-Thread, dem die Ansicht gehört. `GetState` entscheidet deshalb nur aus der Auswahl; den Hintergrund
  eines offenen Ordners zeigt es immer an, ohne die Ansicht (`IObjectWithSite`, `IFolderView`) zu fragen. Erst
  `Invoke` fragt sie nach dem Ordner; zeigt sie keinen Ordner auf der Festplatte (Dieser PC, Bibliotheken), öffnet
  der Klick den Launcher ohne Ordner. Die Klasse ist nicht agil (`Agile = false`, wie die Befehle der Shell): COM
  ruft sie nur in ihrem Apartment auf. Der Test `the_menu_never_waits_for_explorers_blocked_ui_thread` spielt das
  nach (Ansicht in einem blockierten STA, Handler in einem anderen); mit dem alten `GetState` lief er in die
  Zeitgrenze.
- **Architektur:** `explorer.exe` ist auf ARM64-Windows (Build 26300) ein reines ARM64-Programm, kein ARM64X/ARM64EC,
  und lädt reine ARM64-Erweiterungen (OneDrive, Google Drive, PowerToys). Deshalb reicht eine normale
  `aarch64-pc-windows-msvc`-DLL, kein `arm64ec`-Ziel; das x64-Setup bringt eine x64-DLL für x64-Windows. Ein
  x64-Setup auf einem ARM64-PC kann Explorer nicht bedienen (die x64-DLL lädt nicht in den ARM64-Explorer); das Setup
  schreibt dann den klassischen Eintrag.
- **Panics:** Das Release-Profil bricht bei einem Panic ab, was Explorer beenden würde. Die DLL wird deshalb mit dem
  Profil `shell` gebaut (`panic = "unwind"`), und jede COM-Methode fängt Panics ab und meldet `E_UNEXPECTED`.
- **Entladen:** `DllCanUnloadNow` meldet `S_OK`, sobald kein Objekt mehr lebt, damit Explorer die DLL freigibt und ein
  Update oder die Deinstallation sie bald löschen kann. Hält Explorer sie noch, legt ein Update sie als
  `emberwick_shell.dll.old` (dann `.1.old`, `.2.old` …) beiseite; die Deinstallation löscht sie beim nächsten
  Anmelden (HKCU `RunOnce`, Wert `EmberwickCleanup`; ein neues Setup davor nimmt ihn zurück).

**Vorfall 24.12. (installierter Stand 0dbcfce, wieder um 14:15 und am 25.12. um 00:37 mit 0.1.1).** Beim
Rechtsklick auf einen Ordner hing Explorer kurz; zur selben Zeit verschwanden Hintergrundprozess und Laufzeit ohne
Protokollzeile, ohne Absturzbericht (keine Ereignisse 1000/1001/1002, kein WER-Bericht) und ohne Panic. Die App
blieb (sie hat keine Paket-Identität) und startete die Laufzeit eine Sekunde später neu. *AppModel-Runtime/Admin*
zeigte jedes Mal dasselbe: Container für `Emberwick.App` angelegt (210), der Surrogat hinzugefügt (211), 1,1 s
später Container zerstört (217); am 24.12. um 14:15:15,951 zerstört, Hintergrundprozess um 14:15:15,956 mit Exit-Code
1 beendet. Die Surrogate anderer Pakete laufen tagelang, unserer endete nach 1,1 s.

*Ursache*, auf GitHub-Runnern nachgestellt (25.12., `windows-11-arm` mit Windows 11 Enterprise 25H2, Build
26200.10251, und `windows-latest` mit Windows Server 2025, Build 26100.34034; Paket mit Wegwerf-Zertifikat für die
Programme von 0.1.1, Klasse mit `CoCreateInstance(CLSCTX_LOCAL_SERVER)` erzeugt wie von Explorer): Windows startet den
Surrogat als die *Anwendung*, unter der das Manifest die COM-Klasse nennt. Das war `App`, also dieselbe Anwendung,
als die `emberwick.exe` über ihr `<msix>`-Element läuft (Hintergrundprozess, Laufzeit, Launcher). Läuft davon
einer, scheitert die Aktivierung nach gut 1 s mit `E_ACCESSDENIED` (0x80070005), Windows baut den Container ab und
beendet dabei jeden Prozess der Anwendung `App`, von außen und mit Exit-Code 1. Der Eintrag fehlt dann auch im Menü
(auf dem x64-Runner fehlten im Ordner-Menü mit ihm alle Einträge aus Paketen, auch „Open in Terminal“). Läuft
nichts von Emberwick, gelingt die Aktivierung, und der Container endet 5 s nach dem Freigeben folgenlos. Ein Beispiel
vom ARM64-Runner (Kommando unter `App`, Hintergrundprozess läuft):

```
16:36:24.647 210 Created Desktop AppX container {7F435970-…} for package Emberwick.App_1.0.1.0_arm64__ka8g0gt6d0c2y.
16:36:24.647 211 Added process 1544 to Desktop AppX container 7f435970-… for package Emberwick.App_…
16:36:25.774      Hintergrundprozess beendet, Exit-Code 1 (CoCreateInstance: 0x80070005 nach 1242 ms)
16:36:25.799 217 Destroyed Desktop AppX container {7F435970-…} for package Emberwick.App_…
```

| Manifest | Aktivierung (Hintergrundprozess läuft) | Hintergrundprozess | Launcher nach `Invoke` |
|---|---|---|---|
| 0.1.1: Kommando unter `App`, `packagedClassicApp` | `E_ACCESSDENIED` nach 1,2 s | beendet, Exit-Code 1 | – |
| A: dazu ohne `uap10:RuntimeBehavior` an `com:Extension` | `E_ACCESSDENIED` nach 1,2 s | beendet, Exit-Code 1 | – |
| B: eigene Anwendung `ContextMenu` im selben Paket | gelingt in 0,1–0,2 s | läuft | läuft |
| C: eigenes Paket `Emberwick.ContextMenu` (mit und ohne `packagedClassicApp`) | gelingt | läuft | läuft |

Beide Runner, jeweils auch mit beendetem Surrogat, während er ein Objekt hält (wie ein Absturz): unter B und C läuft
der Hintergrundprozess weiter. Den Container legt Windows in jedem Fall an, auch ohne `packagedClassicApp` (wie für
VS Code, dessen Manifest es nicht setzt); das Attribut ist also nicht die Ursache. Der Launcher, den `Invoke` aus dem
Surrogat startet, läuft als `App` (sein eigenes `<msix>`-Element) und überlebt das Ende des Containers; einen
`CREATE_BREAKAWAY_FROM_JOB` braucht er nicht.

*Lösung:* B, die kleinste Änderung, die die Runner belegen: Das Kommando gehört der Anwendung `ContextMenu`
(`AppListEntry="none"`, `Executable` wie `App` `emberwick.exe`, das aber weiter als `App` läuft). Paketname,
Registrierung, Setup, Deinstallation, Entwickler-Skripte und das Aktualisieren einer bestehenden Installation bleiben,
wie sie sind: Ein neues Setup aktualisiert `Emberwick.App` an Ort und Stelle, und der Klassenindex zeigt danach auf
die neue Version. Der Test `the_explorer_command_runs_apart_from_emberwick_exe` (`apps/emberwick-setup/src/appx.rs`)
hält die Trennung im Manifest fest; `check-explorer-command.ps1` prüft sie im Job `setup` der CI auf beiden Runnern mit
den gerade gebauten Programmen (siehe „CI“). Die Gegenmaßnahmen von damals bleiben: Das Menü fragt den Explorer nicht
zurück (s. o.); die App startet einen fehlenden Hintergrundprozess und protokolliert, wann und mit welchem Exit-Code
er endet; Clients protokollieren, wenn sie die Laufzeit neu starten. Nicht auf einem Runner prüfbar: Explorer selbst
auf Build 26300 (sein Menü kommt aus `OOPContextMenuExt.dll`); siehe „Prüfen im Explorer“.

**Wann welches Menü.** Das Paket setzt voraus, dass der Rechner dem Zertifikat vertraut, und das braucht einmal
Administratorrechte. Das Setup fragt dafür weiterhin nur, wenn die Copilot-Taste gewählt wird („ohne
Administratorrechte“ bleibt sonst wahr):

| Fall | Explorer-Eintrag |
|---|---|
| Copilot-Taste gewählt und Zertifikat vertraut (UAC beim ersten Mal) | Windows-11-Menü über das Paket |
| keine Copilot-Taste, Zertifikat schon vertraut (frühere Installation) | Paket wird trotzdem registriert, ohne Rückfrage: Windows-11-Menü |
| keine Copilot-Taste, kein Vertrauen, UAC abgelehnt, unsigniertes Setup | statischer Eintrag unter `HKCU\Software\Classes\Directory\shell\Emberwick` und `…\Directory\Background\shell\Emberwick` (nur „Weitere Optionen anzeigen“) |

Nie beide: Bedient ein registriertes Paket die Klasse (`HKCR\PackagedCom\ClassIndex\{621C4D24-…}` hat einen
Unterschlüssel `Emberwick.App_…`), entfernt das Setup den statischen Eintrag. Der statische Eintrag ruft
`"<Programmordner>\emberwick.exe" --launcher --via explorer --folder "%V"` auf; `%V` steht am Ende, weil Explorer ein
Laufwerk als `"C:\"` übergibt, was die C-Laufzeit als `C:"` liest (der Launcher macht daraus wieder `C:\`).

**Prüfen ohne Explorer:** `cargo test -p emberwick-shell` erzeugt die Klasse über ihre Klassenfabrik, spielt Explorer
mit Attrappen (Auswahl, Hintergrund eines Ordners) und prüft die Kommandozeile, ohne etwas zu starten;
`tests/dll.rs` lädt die gebaute DLL wie Explorer und misst. Die Registrierung zeigt `--dry-run` im Protokoll.

**Prüfen mit Windows, ohne diesen Rechner:** `check-explorer-command.ps1` registriert das Paket auf einem GitHub-Runner
mit einem Wegwerf-Zertifikat, startet den Hintergrundprozess aus dem Programmordner (mit Paket-Identität) und erzeugt
die Klasse wie Explorer außerhalb des eigenen Prozesses: Titel und Zustand abfragen und freigeben (`menu`), dazu
`Invoke` (`invoke`, der Launcher muss überleben), den Surrogat beenden, während er ein Objekt hält (`crash`), und das
Ordner-Menü von Windows über `Shell.Application` (`shell`; nur der x64-Runner listet darin Befehle aus Paketen, die CI
verlangt den Eintrag dort mit `-RequireShellMenu`). Nach jedem Szenario muss der Hintergrundprozess laufen; die
Ereignisse 210/211/217 stehen in der Zusammenfassung des Laufs. Mit `-UpdateFrom <älteres Manifest>` registriert es
erst jenes und aktualisiert dann an Ort und Stelle, wie ein neues Setup über einer bestehenden Installation (so
geprüft am 25.12. von 0.1.1 auf die eigene Anwendung). Zum Schluss aktualisiert und entfernt es das Paket mit dem
Code des Setups (`emberwick-pack package-update`/`package-remove`, dieselben Funktionen wie Setup und
Deinstallation), während der Surrogat ein Objekt hält; beides muss in 30 s gelingen, ohne Umweg über Entfernen, und
den Surrogat selbst beenden (siehe „Was das Setup ändert“, Schritt 4). Außerhalb von GitHub Actions bricht das
Skript ab.

**Prüfen im Explorer** (nach einer Installation mit Paket, bei laufendem Hintergrundprozess): Rechtsklick auf einen
Ordner → „Mit Emberwick durchsuchen“ direkt im Menü; dasselbe auf freier Fläche in einem offenen Ordner; „Weitere
Optionen anzeigen“ zeigt den Eintrag genau einmal; mehrere markierte Ordner, eine Datei, eine ZIP-Datei und „Dieser
PC“ zeigen ihn nicht. Danach läuft `emberwick.exe` noch (Task-Manager), und *AppModel-Runtime/Admin* zeigt für den
Container von `Emberwick.App` 210, 211 und etwa 5 s nach dem Menü 217, ohne dass `daemon.log` ein Ende meldet.

## Link für die Laufzeit (`emberwick-runtime:`)

Clients, die keine Programme starten dürfen (das Obsidian-Plugin „Emberwick Search“ kommt ohne `child_process` aus),
starten die KI-Laufzeit, indem sie den Link `emberwick-runtime:` öffnen; den Pipe-Namen rechnen sie aus `USERDOMAIN`
und `USERNAME` aus (`docs/runtime-api.md`, „Pipe-Name“ und „Start über den Link“). Das Setup registriert den Link
pro Benutzer unter `HKCU\Software\Classes\emberwick-runtime`: (Standard) „URL:Emberwick Runtime (lokale
KI-Laufzeit starten)“ bzw. „… (start the local AI runtime)“, `URL Protocol` leer, `shell\open\command` =
`"<Programmordner>\emberwick-runtime.exe" --runtime` (bis 0.1.3 `emberwick.exe`, das seitdem an
`emberwick-runtime.exe` weiterreicht). Einen älteren Eintrag löscht es vorher samt Unterschlüsseln, damit
nichts anderes (ein `DelegateExecute`, ein weiteres Verb) bestimmt, was der Link tut. `uninstall.exe` entfernt den
Schlüssel, wenn sein Befehl in den Programmordner zeigt; `--dry-run` protokolliert beides nur.

- **Kein `%1`:** Der Link erreicht das Programm nie, also kann eine Website keine Argumente einschleusen. Ein Start
  ist harmlos: Läuft schon eine Laufzeit, endet die neue über die Sperre; sonst wartet sie ohne Fenster und Arbeit
  auf Clients und endet nach etwa 10 s. Ihren Arbeitsordner setzt sie auf den Programmordner, damit sie nicht den
  Ordner des Programms belegt, das den Link geöffnet hat.
- **Warum nicht im Paket:** Ein zweites `windows.protocol` neben `emberwick-copilotkey` gäbe es nur mit registriertem
  Paket, also nur mit vertrautem Zertifikat, und Windows reicht bei Paket-Protokollen den Link als Argument an das
  Programm (so kommt `emberwick-copilotkey://?state=Tap` an). Der klassische Eintrag gilt immer, mit festem Befehl.
- **Paket-Identität:** Sie hängt an der Programmdatei, nicht am Startweg. `emberwick-runtime.exe` trägt das
  `<msix>`-Element mit derselben Anwendung `App` wie `emberwick.exe` (`crates/runtime/res/emberwick-runtime.manifest`):
  Eine eigene Anwendung müsste jedes registrierte Paket kennen, sonst startet Windows die exe gar nicht („Datei nicht
  gefunden“, auch außerhalb des Programmordners; geprüft am 27.12. mit installierter 0.1.3). Ist das Paket registriert,
  bekommt jeder Start die Identität `Emberwick.App`, ob ein Client die Laufzeit per `CreateProcess` startet, die
  geplante Aufgabe über `--index-sync` oder Windows über den Link (`ShellExecute`), und zwar auch eine exe außerhalb
  des Programmordners (ein Entwicklerstand in `target\debug` meldete `…!App`). Ohne Paket hat keiner sie. Dasselbe Paket heißt: Für Assistent und Weckwort gilt in
  Windows derselbe Mikrofon-Schalter. Die CI prüft die Identität mit `runtime.status` (`identity`) in
  `check-explorer-command.ps1`. Der Pipe-Name hängt nicht davon ab: Das Paket läuft mit `mediumIL`
  und `runFullTrust`, nicht in einem AppContainer, also liegen Pipe und Sperre (`Local\…`) im normalen Namensraum
  der Sitzung; `unvirtualizedResources` leitet weder Registry noch Dateien um; und den Namen nimmt die Laufzeit aus
  ihrem Token, nicht aus der geerbten Umgebung.
- **Container:** Der „Vorfall 24.12.“ oben traf eine über den Link gestartete Laufzeit genauso, denn auch sie lief
  als Anwendung `App`. Seit das Explorer-Kommando eine eigene Anwendung hat, berührt das Ende seines Containers sie
  nicht mehr. Ein Client, der keine Pipe findet, öffnet den Link trotzdem erneut.
- **Entwicklerstand:** `register-dev.ps1` und `register-signed.ps1` biegen nur das Paket um; der Link zeigt weiter
  auf den Programmordner des Setups und fehlt ohne Setup. Geprüft wird er ohne Registrierung:
  `cargo test -p emberwick-setup protocol` (Schlüssel, Befehl ohne Platzhalter, Probelauf ändert nichts).

## Entwickler-Registrierung (ohne Signatur)

Voraussetzung: Entwicklermodus (*Einstellungen › System › Für Entwickler*). Keine Adminrechte nötig.

```powershell
powershell -ExecutionPolicy Bypass -File packaging\register-dev.ps1     # baut und registriert
powershell -ExecutionPolicy Bypass -File packaging\unregister-dev.ps1   # entfernt
```

- `register-dev.ps1` baut `emberwick.exe` (Release), kopiert Manifest, Logos und `Public` nach
  `target\package-dev\` und registriert diese Kopie mit `-ExternalLocation target\release`.
  Andere Ordner: `-ExternalLocation <Ordner mit emberwick.exe>`, ohne Bauen: `-NoBuild`.
- Ein laufender Hintergrundprozess wird vorher beendet, denn er behält die Identität, mit der er
  gestartet wurde.
- Das Testpaket aus `spikes/copilot-provider` (`Emberwick.Dev`) meldet dasselbe Protokoll an.
  Vorher mit `spikes\copilot-provider\unregister.ps1` entfernen; das Skript warnt, falls es noch da ist.
- Nach `cargo clean` fehlen Paketkopie und Programmdatei: erneut registrieren.
- Prüfen: Das Protokoll unter `%LOCALAPPDATA%\Emberwick\logs\daemon.log` nennt beim Start
  den Paketnamen statt „keine Paket-Identität“.

## Signierte Variante

**Nötig:** Laut Microsoft müssen Anbieter signiert sein („Provider apps must be signed in order to be
enabled as a target of the Microsoft Copilot hardware key“). Die unsignierte Entwickler-Registrierung
erscheint zwar im Anbieter-Katalog, ist in den Einstellungen aber nicht auswählbar (geprüft).

```powershell
powershell -ExecutionPolicy Bypass -File packaging\register-signed.ps1
```

Das Skript erzeugt beim ersten Mal ein selbstsigniertes Zertifikat im Benutzerspeicher (privater
Schlüssel nicht exportierbar, keine PFX-Datei) und legt den öffentlichen Teil unter
`%LOCALAPPDATA%\Emberwick\signing\Emberwick.cer` ab. Vertraut der Rechner ihm noch nicht,
nennt es den einen Befehl, der als Administrator nötig ist, und bricht ab. Beim zweiten Lauf baut,
packt, signiert und installiert es das Paket ohne Adminrechte.

Die Einzelschritte von Hand, falls nötig. Zertifikat und PFX-Datei gehören **nie** ins Repo
(`*.pfx`, `*.cer` stehen in `.gitignore`).

1. **Zertifikat erzeugen** (einmalig). Der Betreff muss exakt dem `Publisher` im Manifest entsprechen:

   ```powershell
   $cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=Emberwick' `
       -KeyUsage DigitalSignature -FriendlyName 'Emberwick (Dev)' `
       -CertStoreLocation 'Cert:\CurrentUser\My' `
       -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
   $pw = Read-Host -AsSecureString 'Passwort für die PFX-Datei'
   Export-PfxCertificate -Cert $cert -FilePath "$env:USERPROFILE\Emberwick.pfx" -Password $pw
   Export-Certificate -Cert $cert -FilePath "$env:USERPROFILE\Emberwick.cer"
   ```

2. **Zertifikat vertrauen** (PowerShell als Administrator):

   ```powershell
   Import-Certificate -FilePath "$env:USERPROFILE\Emberwick.cer" `
       -CertStoreLocation 'Cert:\LocalMachine\TrustedPeople'
   ```

3. **Paket packen.** Inhalt wie bei der Entwickler-Registrierung (`target\package-dev\`, entsteht
   durch `register-dev.ps1`, oder Manifest + `Assets` + `Public` von Hand kopieren). `/nv`
   überspringt die semantische Prüfung, die bei Sparse-Paketen fehlschlägt, weil `emberwick.exe` nicht im
   Paket liegt:

   ```powershell
   $sdk = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\arm64'
   & "$sdk\makeappx.exe" pack /d target\package-dev /p target\Emberwick.msix /nv /o
   ```

4. **Signieren:**

   ```powershell
   & "$sdk\signtool.exe" sign /fd SHA256 /f "$env:USERPROFILE\Emberwick.pfx" /p '<Passwort>' `
       target\Emberwick.msix
   ```

   Optional `emberwick.exe` mit demselben Befehl signieren (für das Paket nicht erforderlich).

5. **Installieren** (vorher die Entwickler-Registrierung entfernen):

   ```powershell
   powershell -ExecutionPolicy Bypass -File packaging\unregister-dev.ps1
   Add-AppxPackage -Path target\Emberwick.msix -ExternalLocation (Resolve-Path target\release)
   ```

   Entfernen wie gehabt mit `unregister-dev.ps1` (bzw. `Get-AppxPackage Emberwick.App | Remove-AppxPackage`).

Hinweis: `makeappx pack /nv` mit diesem Manifest ist geprüft (Schema gültig); Installation und
Auswahl in den Einstellungen sind es noch nicht.

## Installer (`emberwick-setup.exe`)

```powershell
powershell -ExecutionPolicy Bypass -File packaging\build-setup.ps1            # → out\setup\emberwick-setup.exe (arm64)
powershell -ExecutionPolicy Bypass -File packaging\build-setup.ps1 -Arch x64  # → out\setup\emberwick-setup-x64.exe
```

In einem Worktree zusätzlich `-OnnxRuntime <Pfad zur onnxruntime.dll im Haupt-Checkout>` angeben.
Das Skript baut `emberwick.exe`, `emberwick-runtime.exe`, `emberwick-app.exe`, `emberwick-runtime-manager.exe` und
`emberwick-setup.exe` (Release) sowie `emberwick_shell.dll` (Profil `shell`), stempelt das Manifest mit
Architektur und Version (`0.1.<Tage seit 2025-01-01>.<Minute des Tages, UTC>`, damit jedes neue Setup
das installierte Paket an Ort und Stelle aktualisieren kann), packt und signiert das Paket mit dem
Zertifikat aus dem Benutzerspeicher (wie `register-signed.ps1`) und hängt Programme, ONNX Runtime,
Paket und den öffentlichen Teil des Zertifikats an `emberwick-setup.exe` an (`emberwick-pack setup`, Brotli,
SHA-256 je Datei). Zwischenstände liegen in `target\setup\`, Ergebnisse in `out\setup\` (ignoriert).
`emberwick-pack list out\setup\emberwick-setup.exe` zeigt den Inhalt.

Für die CI (siehe unten) gibt es zwei weitere Arten:

- `-Unsigned`: ohne Paket und Zertifikat, Ergebnis `emberwick-setup[-x64]-unsigned.exe`. Das Setup fragt
  dann nicht nach der Copilot-Taste, sondern richtet ein Tastenkürzel ein. Ein Paket, das eine
  frühere signierte Installation für denselben Programmordner registriert hat, bleibt und gilt weiter
  (die Identität in `emberwick.exe` nennt Paketname und Herausgeber, keine Version).
- `-Pfx <Datei>`: signiert mit dem Zertifikat aus der PFX-Datei, Passwort in der Umgebungsvariable
  `EMBERWICK_SIGNING_PFX_PASSWORD`. Das Zertifikat liegt nur während des Signierens im Benutzerspeicher;
  passt es nicht (Betreff ≠ `Publisher`, keine Codesignatur, abgelaufen), bricht das Skript ab, statt
  ein neues zu erzeugen.

### Was das Setup ändert

Alles für den angemeldeten Nutzer und ohne Adminrechte, außer dem Zertifikat (Schritt 4):

1. beendet einen laufenden Hintergrundprozess (`Command::Quit` wie `emberwick.exe --quit`) und wartet darauf;
   ist die Client-App oder die Laufzeit-Verwaltung offen, bittet es, sie zu schließen (und macht von selbst weiter),
2. entpackt `emberwick.exe`, `emberwick-runtime.exe`, `emberwick-app.exe`, `emberwick-runtime-manager.exe`, `emberwick_shell.dll`,
   `onnxruntime.dll` und `Public\` nach `%LOCALAPPDATA%\Programs\Emberwick\` und legt sich selbst ohne Nutzlast als
   `uninstall.exe` dazu (eine laufende oder von Explorer geladene Datei weicht als `.old`, `.1.old` … aus),
3. legt im Startmenü „Emberwick.lnk“ für die Client-App und „Emberwick Runtime.lnk“ für die Laufzeit-Verwaltung an,
4. nur mit Copilot-Taste: vertraut der Rechner dem Zertifikat noch nicht, startet es sich selbst mit
   `--trust-certificate` per UAC und trägt das Zertifikat aus der eigenen Nutzlast in
   `LocalMachine\TrustedPeople` ein (kein Pfad als Argument). Dann registriert es das Paket mit
   `ExternalLocation` = Programmordner, als Aktualisierung an Ort und Stelle, falls es schon da ist. Vorher beendet
   es jeden Prozess mit der Identität des Pakets (`emberwick_setup::package`), vor allem den COM-Surrogat des
   Explorer-Menüs (`dllhost.exe`, Anwendung `ContextMenu`), der nach jedem Rechtsklick eine Weile läuft: Windows
   wartete sonst rund 90 s auf ihn und lehnte das Aktualisieren dann ab (0x80073D02, so bei 0.1.5 auf diesem
   Rechner: „Copilot-Taste wird eingerichtet“ dauerte 97 s); wer danach noch startet, beendet Windows
   (`ForceTargetAppShutdown`). Das Entfernen beim Deinstallieren macht es genauso. Ohne
   Copilot-Taste registriert es das Paket nur, wenn das Zertifikat schon vertraut ist (ohne Rückfrage, für das
   Explorer-Kontextmenü), sonst entfernt es ein eigenes; danach richtet es den Explorer-Eintrag ein (Paket oder
   statischer Eintrag, siehe „Explorer-Kontextmenü“),
5. schreibt `general.autostart` und die Tastenkürzel von Assistent und Bildschirmsuche in
   `%APPDATA%\Emberwick\config.toml`: mit Copilot-Taste diese (halten für den Assistenten, kurz für die
   Bildschirmsuche), ohne sie ein freies Kürzel (`Strg+Alt+Leertaste`, sonst die nächste Alternative aus
   `DEFAULT_EXTRA_HOTKEYS`) für beide; vorhandene Kürzel bleiben,
6. setzt den Autostart `HKCU\…\Run\Emberwick` (derselbe Wert, den `emberwick.exe` selbst schreibt), trägt die
   KI-Laufzeit unter `HKCU\Software\Emberwick\Runtime` ein (`Path` = `emberwick-runtime.exe`, `Pipe`, `Manager` =
   `emberwick-runtime-manager.exe`, die einzige Verwaltung, die Freigaben erteilen darf), registriert den Link
   `emberwick-runtime:` (siehe „Link für die Laufzeit“) und schreibt den Deinstallationseintrag
   `HKCU\…\Uninstall\Emberwick`,
7. startet den Hintergrundprozess und lädt, nur wenn `--models` welche nennt, diese Modelle nach
   `%LOCALAPPDATA%\Emberwick\models\` (vorhandene werden per SHA-256 geprüft, nicht neu geladen).
   Der Dialog fragt nicht nach Modellen: Er installiert Programm und KI-Laufzeit, die Modelle lädt
   der Nutzer danach in der App, bei der Funktion, die sie braucht (oder alle auf der Seite „Modelle“).

Ein erneuter Start aktualisiert an Ort und Stelle und fragt nicht noch einmal nach der Copilot-Taste
(die Wahl steht im Deinstallationseintrag). `uninstall.exe` entfernt Programmordner, beide Verknüpfungen,
den statischen Explorer-Eintrag, Autostart, den Eintrag der Laufzeit, den Link `emberwick-runtime:`, Deinstallationseintrag, die geplante Aufgabe für den Suchindex (`\Emberwick\Index Sync <SID>`, legt
die Laufzeit mit dem ersten freigegebenen Ordner an) und das Paket (nur, wenn es auf den Programmordner zeigt) und fragt,
ob Verlauf, Einstellungen, Modelle und API-Schlüssel auch weg sollen. Das Zertifikat bleibt
vertrauenswürdig (Entfernen bräuchte wieder Adminrechte).

| Aufruf | Wirkung |
|---|---|
| `emberwick-setup.exe` | Installieren oder Aktualisieren mit Dialog, ohne Modelle (`--models` gilt auch hier) |
| `emberwick-setup.exe --silent [--copilot-key yes\|no] [--models keine\|ocr\|assistent\|suche\|fotos] [--autostart\|--no-autostart]` | ohne Dialog; Exit-Code 0 = gut, 1 = Fehler, 3 = Client-App offen. Ohne `--models` lädt es `ocr` (Texterkennung); `assistent` (früher `alle`, das alte Wort geht weiter) lädt dazu Spracherkennung (Silero VAD, Parakeet), die Merkmalmodelle des Weckworts (2,4 MB) und die lokalen Stimmen (Pocket TTS von Kyutai, Deutsch und Englisch, CC BY 4.0, rund 270 MB: Assets der Releases `models-pocket-tts-{mimi,de,en}-v1` dieses Repos); `suche` lädt zusätzlich EmbeddingGemma für die semantische Suche; wer es wählt, stimmt den Gemma Terms of Use zu (https://ai.google.dev/gemma/terms). `fotos` lädt dazu noch das Fotomodell (SigLIP 2 B/16, Apache 2.0, rund 350 MB: Bildturm und Tokenizer von Hugging Face, der selbst quantisierte Textturm als Asset des Releases `models-siglip2-b16-224-v1` dieses Repos) |
| `emberwick-setup.exe --dry-run --target <Ordner> [--models-dir <Ordner>] …` | Probelauf (auch mit Dialog): entpackt nur nach `<Ordner>` und protokolliert jede Änderung am System in `<Ordner>\setup.log`, statt sie auszuführen. Modelle werden ohne `--models-dir` nur geprüft |
| `uninstall.exe [--uninstall] [--silent] [--delete-data]` | Entfernen |

Protokoll: `%LOCALAPPDATA%\Emberwick\logs\setup.log`.

### Copilot-Taste: Erkennen und Auswahl in den Einstellungen

Windows bietet keine Abfrage, ob eine Tastatur die Copilot-Taste hat. Das Setup bittet deshalb, sie
einmal zu drücken: Ein Low-Level-Tastatur-Hook (nur solange die Frage offen ist) sieht F23 aus
LWin+LShift+F23, schluckt es und schickt eine unbelegte Taste (vkE8) hinterher, damit das Loslassen
von Win nicht das Startmenü öffnet.

Welche App die Taste öffnet, wählt der Nutzer unter *Einstellungen › Bluetooth und Geräte › Tastatur ›
Copilot-Taste auf der Tastatur anpassen* (früher *Personalisierung › Texteingabe*). Gespeichert wird das unter
`HKCU\Software\Microsoft\Windows\Shell\BrandedKey` (`BrandedKeyChoiceType` = `App`,
`AppAumid` = `<Paketfamilie>!App`). Die Paketfamilie (`Emberwick.App_<Herausgeber-ID>`) leitet Windows
aus Paketname und Herausgeber ab; das Setup liest sie aus der Registrierung bzw. berechnet sie
(`appx::family_name`), statt sie festzuschreiben. Microsoft beschreibt diese Werte nur zum
**Lesen** („Check if your app is the user's target … by querying“) und verlangt, die Wahl des Nutzers
zu respektieren; Administratoren steuern sie über die Richtlinie `WindowsAI/SetCopilotHardwareKey`.
Das Setup schreibt dort deshalb nichts: Es liest den Wert und zeigt, falls die Taste noch nicht zur App
führt, einen Knopf, der die Einstellung öffnet (`ms-settings:personalization-textinput-copilot-hardwarekey`).
Das ist ein Link auf die Einstellung selbst, nicht auf eine Seite: Windows hat sie von *Personalisierung ›
Texteingabe* (`ms-settings:personalization-textinput`) nach *Bluetooth und Geräte › Tastatur*
(`ms-settings:devices-keyboard`) verschoben, und `SystemSettings.dll` löst den Link dorthin auf, wo sie
gerade steht (Tabelle der Links in `SystemSettings.dll`, Seite der Einstellung
`SystemSettings_Personalize_TextInput_CopilotHardwareKeyboardChoice` in
`C:\Windows\ImmersiveControlPanel\Settings\AllSystemSettings_*.xml`, Build 26300).

Offen: Das Paket bringt einen eigenen Startmenü-Eintrag „Emberwick“ mit (startet `emberwick.exe`),
neben der Verknüpfung auf die Client-App. Ihn auszublenden (`AppListEntry="none"`) ist ungetestet,
weil es die Auswahl in den Einstellungen beeinflussen könnte.

## CI (GitHub Actions)

`.github/workflows/build.yml` läuft bei jedem Push auf `main`, auf Knopfdruck und bei Pull Requests von
Renovate (Branches `renovate/…` in diesem Repo, siehe unten „Updates von fsguard“); andere Pull Requests
starten ihn nicht, auch keine aus Forks mit einem Branch `renovate/…` (das Repo ist öffentlich):

```powershell
gh workflow run build.yml --ref main   # starten
gh run watch                           # verfolgen
gh run download <Lauf-ID>              # Setups holen (Artefakte emberwick-setup-x64, emberwick-setup-arm64)
```

Vier Jobs, alle nativ, gleichzeitig und unabhängig voneinander (ein Fehler bricht die anderen nicht ab):
je Architektur `tests` und `setup`.

| Architektur | Runner | Ziel |
|---|---|---|
| `x64` | `windows-latest` | `x86_64-pc-windows-msvc` |
| `arm64` | `windows-11-arm` | `aarch64-pc-windows-msvc` |

- `tests`: Rust 1.100.0 über rustup, Clippy (`--workspace --all-targets`, `-D warnings`, dazu
  `-D clippy::disallowed_methods -D clippy::disallowed_types` für die Regeln aus `clippy.toml`: kein direkter
  Dateizugriff, siehe `docs/files.md`), auf x64 fsguards Bypass-Scan (`tools/bypass_scan.py` am Commit aus
  `FSGUARD_REF`), Tests
  (`cargo test --workspace --profile ci -- --test-threads=1`). Das Profil `ci` optimiert wie
  `release`, aber ohne `lto = "fat"`, das nur die ausgelieferten Programme kleiner macht und beim
  Linken jedes einzelnen Test-Binarys den Großteil der Zeit kostete. Die Zusammenfassung eines Laufs
  listet Zahl der Tests, fehlgeschlagene, mit `#[ignore]` ausgelassene und mangels Dateien
  übersprungene Tests.
- `setup`: `build-setup.ps1` (Release-Profil wie lokal), `emberwick-setup*.exe` als Artefakt (7 Tage), danach
  `check-explorer-command.ps1` mit den gerade gebauten `emberwick.exe` und `emberwick_shell.dll` (siehe
  „Explorer-Kontextmenü“, „Prüfen mit Windows“; etwa eine Minute). Das
  Setup entsteht also auch, wenn Tests fehlschlagen; der Lauf ist dann rot.

Jeder Job hat seinen eigenen Cache. Ein neuer Lauf auf demselben Branch bricht den laufenden ab.

Dauer (gemessen 2026-12-23): ohne Cache ein Lauf 18 Minuten (vorher nacheinander 36–45), davon
`tests` 12 (ARM64) und 18 Minuten (x64), `setup` 15 und 14 Minuten; mit Cache 9 Minuten (vorher 14–16),
davon `tests` 4–5 und `setup` 8–9 Minuten. Das Setup bestimmt die Dauer: `lto = "fat"` beim Linken der
ausgelieferten Programme ist gewollt (Größe, RAM). Bei einem privaten Repo zählen diese Minuten gegen das
Freikontingent des Kontos (Windows-Runner nach GitHubs Preisliste mit Faktor), bei einem öffentlichen
nicht.

**Updates von fsguard:** fsguard ist als Commit festgelegt, der Tag steht als Kommentar dahinter
(`rev = "<commit>" } # v1.0.0` in `crates/core/Cargo.toml`, `FSGUARD_REF: <commit> # v1.0.0` in beiden
Workflows): Ein Tag lässt sich verschieben, ein Commit nicht. Renovate (`renovate.json`, aus fsguards Vorlage
von v1.0.0) beobachtet nur fsguard und öffnet für jede neue Version einen Pull Request auf `renovate/fsguard`,
frühestens zwei Tage nachdem GitHub das Release veröffentlicht hat. Er schreibt Commit und Tag-Kommentar in
`Cargo.toml` und die Workflows, aber nicht `Cargo.lock`; weil `build.yml` mit `--locked` baut, ist der Lauf
rot, bis jemand auf dem Branch nachzieht:

```powershell
git switch renovate/fsguard
cargo update -p fsguard
git commit -am "build(deps): update Cargo.lock for fsguard"
git push
```

Der PR startet `build.yml`; Patch-Versionen führt Renovate danach zusammen, sobald der Lauf grün ist,
Minor- und Major-Versionen warten auf eine Prüfung von Hand. Ändert ein PR nur den Commit einer
unveränderten Version, wurde ihr Tag verschoben: nicht zusammenführen, sondern melden (Renovate schreibt das
in den PR). Renovate braucht dafür entweder die Mend-Renovate-App am Repo oder einen
selbst betriebenen Lauf mit einem eigenen Token (PRs mit dem `GITHUB_TOKEN` starten keine Workflows).
GitHubs eigenes Auto-Merge (`platformAutomerge`) setzt „Allow auto-merge“ und eine Branch-Regel mit
`build.yml` als Pflichtprüfung voraus; ohne sie führt Renovate den PR bei seinem nächsten Lauf selbst
zusammen. Unabhängig davon prüft `fsguard-update.yml` jeden Montag und auf Knopfdruck
(`gh workflow run fsguard-update.yml --ref main`), ob es eine neuere Version gibt, und schlägt fehl,
wenn eine davon eine Sicherheitskorrektur ist oder die Releases nicht abrufbar sind.

**Was der Runner lädt:**

- ONNX Runtime 1.32.0 aus dem offiziellen Release `microsoft/onnxruntime` (SHA-256 im Workflow
  festgeschrieben, dazu Prüfung der Microsoft-Signatur der DLL). Nur DLL und Lizenzen landen in
  `third_party\onnxruntime-win-<Arch>-1.32.0\` wie lokal; `EMBERWICK_ORT_DLL` zeigt darauf.
- Testmodelle: OCR und Silero VAD (zusammen ~15 MB) über den Katalog in `crates/models`
  (`cargo run --release -p emberwick-models --example fetch -- models ocr vad`, Adressen und SHA-256 also nur
  an einer Stelle) nach `models\`; `EMBERWICK_MODELS_DIR` zeigt darauf.
- **Parakeet (630 MB) nicht:** Jeder Test mit Parakeet braucht auch die Hedda-Aufnahmen aus
  `spikes/stt-bench/testdata`. Die dürfen nicht ins Repo, und auf dem Runner lassen sie sich nicht
  erzeugen (dort fehlt die deutsche Stimme). Ein Cache für Parakeet kostete also 630 MB je Architektur
  vom Cache-Kontingent, ohne dass ein Test mehr liefe.

**Caches:** `Swatinem/rust-cache` hält Registry und die gebauten Abhängigkeiten in `target\`
(eigene Crates baut jeder Lauf neu), ORT und Modelle liegen in je einem eigenen Eintrag. GitHub hält
höchstens 10 GB je Repo und räumt Einträge weg, die eine Woche ungenutzt sind. Caches von `main`
können alle Branches lesen, die eines Branches nur er selbst.

**Übersprungene Tests:** Tests, die ORT, Modelle oder Testaudio brauchen, bestehen lokal mit einem
Hinweis, wenn etwas fehlt (`emberwick_core::test_assets`). In der CI listet `EMBERWICK_TEST_REQUIRE=ort,ocr,vad`
die Gruppen, die da sein müssen: Fehlt davon etwas, schlägt der Test fehl, statt still zu bestehen.
Übersprungen werden dort also nur die Tests mit Parakeet oder Testaudio; sie stehen mit dem fehlenden
Pfad in der Zusammenfassung (`EMBERWICK_TEST_SKIP_LOG`).

**Signieren:** Das lokale Zertifikat ist nicht exportierbar und verlässt den Rechner nicht.

- Ohne Geheimnisse, und für jeden Lauf außerhalb von `main`, baut der Workflow mit `-Unsigned`
  (Copilot-Taste nicht einrichtbar, siehe oben).
- Mit den Repository-Geheimnissen `SIGNING_PFX_BASE64` (PFX-Datei als Base64) und
  `SIGNING_PFX_PASSWORD` signiert er Läufe von `main` mit `-Pfx`. Die PFX-Datei liegt nur für diesen
  Schritt auf dem Runner. Pull Requests bauen immer unsigniert (`SIGNING` verlangt ein Ereignis außer
  `pull_request` und `refs/heads/main`); andere als die von Renovate, auch aus Forks, starten den Workflow
  gar nicht.

Ein eigenes Zertifikat für die CI anlegen (einmalig, auf einem eigenen Rechner). Der Betreff muss
exakt dem `Publisher` im Manifest entsprechen; dann bleibt die Paketfamilie gleich, und ein Setup aus
der CI aktualisiert ein lokal signiertes Paket an Ort und Stelle (das Setup fragt dafür einmal per UAC,
ob der Rechner dem neuen Zertifikat vertrauen soll):

```powershell
$cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=Emberwick' `
    -KeyUsage DigitalSignature -KeyExportPolicy Exportable -FriendlyName 'Emberwick (CI)' `
    -NotAfter (Get-Date).AddYears(3) -CertStoreLocation 'Cert:\CurrentUser\My' `
    -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
$pfx = "$env:TEMP\EmberwickCI.pfx"
Export-PfxCertificate -Cert $cert -FilePath $pfx -Password (Read-Host -AsSecureString 'PFX-Passwort')
[Convert]::ToBase64String([IO.File]::ReadAllBytes($pfx)) | gh secret set SIGNING_PFX_BASE64
gh secret set SIGNING_PFX_PASSWORD                  # fragt nach demselben Passwort
Remove-Item $pfx; Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey
```

Strenger wäre eine Umgebung (*Settings › Environments*) `signing`, die nur `main` darf, mit den
Geheimnissen dort und `environment: signing` am Job.

## Namen ändern

Paketname und Herausgeber stehen an drei Stellen, die übereinstimmen müssen:
`AppxManifest.xml` (`Identity`), `apps/emberwick/app.manifest` (`<msix>`) und `crates/core/src/app.rs`
(`PACKAGE_NAME`, `PACKAGE_PUBLISHER`). Das Protokoll `emberwick-copilotkey` steht im Manifest und in
`app.rs` (`COPILOT_PROTOCOL`); der Link `emberwick-runtime:` nur in `app.rs` (`RUNTIME_PROTOCOL`), andere Programme
(das Obsidian-Plugin) öffnen ihn aber unter diesem Namen. Ein neuer Herausgeber (Betreff des Zertifikats) ergibt eine neue
Paketfamilie: Nutzer müssen die App dann in den Einstellungen erneut für die Copilot-Taste auswählen.
