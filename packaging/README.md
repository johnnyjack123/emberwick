# Paket für die Copilot-Taste

Windows reicht die Copilot-Taste nur an Apps mit **Paket-Identität** weiter („Copilot hardware key
provider“). `cts.exe` bekommt diese Identität über ein **Sparse-Paket** („packaged with external
location“): Das Paket enthält nur Manifest, Logos und den Ordner `Public`; die Programmdatei bleibt
in ihrem Ordner (`-ExternalLocation`). Das `<msix>`-Element im eingebetteten Manifest von `cts.exe`
(`apps/cts/app.manifest`) verbindet beides.

| Datei | Zweck |
|---|---|
| `AppxManifest.xml` | Paket `CircleToSearch.App`, Herausgeber `CN=CircleToSearchDev`, Protokoll `cts-copilotkey`, Erweiterung `com.microsoft.windows.copilotkeyprovider` |
| `Assets/` | Logos, erzeugt von `tools/make-icons.ps1` (zusammen mit `apps/cts/res/cts.ico`) |
| `Public/` | Pflichtordner der Erweiterung (`PublicFolder`) |
| `register-dev.ps1` / `unregister-dev.ps1` | Registrierung im Entwicklermodus, ohne Signatur (entfernt auch die signierte Variante) |
| `register-signed.ps1` | Signiertes Paket, nötig für die Auswahl in den Einstellungen |
| `build-setup.ps1` | Baut `cts-setup.exe`, den Installer für Nutzer (siehe unten) |

## Ablauf der Copilot-Taste

1. Nutzer wählt „Circle to Search“ unter *Einstellungen › Personalisierung › Texteingabe ›
   Copilot-Taste auf der Tastatur anpassen*.
2. Läuft `cts.exe` bereits, schickt Windows die Taste als Fenstermeldung `WM_APP + 1` an dessen
   verstecktes Fenster („Fast Path“): `wParam` 0 = Tippen, 1 = Halten beginnt, 2 = Halten endet.
3. Läuft nichts, startet Windows `cts.exe cts-copilotkey://?state=Tap|Down|Up`. Das neue
   `cts.exe` wird dann selbst zum Hintergrundprozess, oder reicht den Befehl per IPC weiter,
   falls doch schon einer läuft.

## Entwickler-Registrierung (ohne Signatur)

Voraussetzung: Entwicklermodus (*Einstellungen › System › Für Entwickler*). Keine Adminrechte nötig.

```powershell
powershell -ExecutionPolicy Bypass -File packaging\register-dev.ps1     # baut und registriert
powershell -ExecutionPolicy Bypass -File packaging\unregister-dev.ps1   # entfernt
```

- `register-dev.ps1` baut `cts.exe` (Release), kopiert Manifest, Logos und `Public` nach
  `target\package-dev\` und registriert diese Kopie mit `-ExternalLocation target\release`.
  Andere Ordner: `-ExternalLocation <Ordner mit cts.exe>`, ohne Bauen: `-NoBuild`.
- Ein laufender Hintergrundprozess wird vorher beendet, denn er behält die Identität, mit der er
  gestartet wurde.
- Das Testpaket aus `spikes/copilot-provider` (`CircleToSearch.Dev`) meldet dasselbe Protokoll an.
  Vorher mit `spikes\copilot-provider\unregister.ps1` entfernen; das Skript warnt, falls es noch da ist.
- Nach `cargo clean` fehlen Paketkopie und Programmdatei: erneut registrieren.
- Prüfen: Das Protokoll unter `%LOCALAPPDATA%\CircleToSearch\logs\daemon.log` nennt beim Start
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
`%LOCALAPPDATA%\CircleToSearch\signing\CircleToSearchDev.cer` ab. Vertraut der Rechner ihm noch nicht,
nennt es den einen Befehl, der als Administrator nötig ist, und bricht ab. Beim zweiten Lauf baut,
packt, signiert und installiert es das Paket ohne Adminrechte.

Die Einzelschritte von Hand, falls nötig. Zertifikat und PFX-Datei gehören **nie** ins Repo
(`*.pfx`, `*.cer` stehen in `.gitignore`).

1. **Zertifikat erzeugen** (einmalig). Der Betreff muss exakt dem `Publisher` im Manifest entsprechen:

   ```powershell
   $cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=CircleToSearchDev' `
       -KeyUsage DigitalSignature -FriendlyName 'Circle to Search (Dev)' `
       -CertStoreLocation 'Cert:\CurrentUser\My' `
       -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
   $pw = Read-Host -AsSecureString 'Passwort für die PFX-Datei'
   Export-PfxCertificate -Cert $cert -FilePath "$env:USERPROFILE\CircleToSearchDev.pfx" -Password $pw
   Export-Certificate -Cert $cert -FilePath "$env:USERPROFILE\CircleToSearchDev.cer"
   ```

2. **Zertifikat vertrauen** (PowerShell als Administrator):

   ```powershell
   Import-Certificate -FilePath "$env:USERPROFILE\CircleToSearchDev.cer" `
       -CertStoreLocation 'Cert:\LocalMachine\TrustedPeople'
   ```

3. **Paket packen.** Inhalt wie bei der Entwickler-Registrierung (`target\package-dev\`, entsteht
   durch `register-dev.ps1`, oder Manifest + `Assets` + `Public` von Hand kopieren). `/nv`
   überspringt die semantische Prüfung, die bei Sparse-Paketen fehlschlägt, weil `cts.exe` nicht im
   Paket liegt:

   ```powershell
   $sdk = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\arm64'
   & "$sdk\makeappx.exe" pack /d target\package-dev /p target\CircleToSearch.msix /nv /o
   ```

4. **Signieren:**

   ```powershell
   & "$sdk\signtool.exe" sign /fd SHA256 /f "$env:USERPROFILE\CircleToSearchDev.pfx" /p '<Passwort>' `
       target\CircleToSearch.msix
   ```

   Optional `cts.exe` mit demselben Befehl signieren (für das Paket nicht erforderlich).

5. **Installieren** (vorher die Entwickler-Registrierung entfernen):

   ```powershell
   powershell -ExecutionPolicy Bypass -File packaging\unregister-dev.ps1
   Add-AppxPackage -Path target\CircleToSearch.msix -ExternalLocation (Resolve-Path target\release)
   ```

   Entfernen wie gehabt mit `unregister-dev.ps1` (bzw. `Get-AppxPackage CircleToSearch.App | Remove-AppxPackage`).

Hinweis: `makeappx pack /nv` mit diesem Manifest ist geprüft (Schema gültig); Installation und
Auswahl in den Einstellungen sind es noch nicht.

## Installer (`cts-setup.exe`)

```powershell
powershell -ExecutionPolicy Bypass -File packaging\build-setup.ps1            # → out\setup\cts-setup.exe (arm64)
powershell -ExecutionPolicy Bypass -File packaging\build-setup.ps1 -Arch x64  # → out\setup\cts-setup-x64.exe
```

In einem Worktree zusätzlich `-OnnxRuntime <Pfad zur onnxruntime.dll im Haupt-Checkout>` angeben.
Das Skript baut `cts.exe`, `cts-app.exe` und `cts-setup.exe` (Release), stempelt das Manifest mit
Architektur und Version (`0.1.<Tage seit 2025-01-01>.<Minute des Tages, UTC>`, damit jedes neue Setup
das installierte Paket an Ort und Stelle aktualisieren kann), packt und signiert das Paket mit dem
Zertifikat aus dem Benutzerspeicher (wie `register-signed.ps1`) und hängt Programme, ONNX Runtime,
Paket und den öffentlichen Teil des Zertifikats an `cts-setup.exe` an (`cts-pack setup`, Brotli,
SHA-256 je Datei). Zwischenstände liegen in `target\setup\`, Ergebnisse in `out\setup\` (ignoriert).
`cts-pack list out\setup\cts-setup.exe` zeigt den Inhalt.

### Was das Setup ändert

Alles für den angemeldeten Nutzer und ohne Adminrechte, außer dem Zertifikat (Schritt 4):

1. beendet einen laufenden Hintergrundprozess (`Command::Quit` wie `cts.exe --quit`) und wartet darauf;
   ist die Client-App offen, bittet es, sie zu schließen (und macht von selbst weiter),
2. entpackt `cts.exe`, `cts-app.exe`, `onnxruntime.dll` und `Public\` nach
   `%LOCALAPPDATA%\Programs\CircleToSearch\` und legt sich selbst ohne Nutzlast als `uninstall.exe` dazu,
3. legt im Startmenü „Circle to Search.lnk“ für die Client-App an,
4. nur mit Copilot-Taste: vertraut der Rechner dem Zertifikat noch nicht, startet es sich selbst mit
   `--trust-certificate` per UAC und trägt das Zertifikat aus der eigenen Nutzlast in
   `LocalMachine\TrustedPeople` ein (kein Pfad als Argument). Dann registriert es das Paket mit
   `ExternalLocation` = Programmordner, als Aktualisierung an Ort und Stelle, falls es schon da ist,
5. schreibt `general.autostart`, `hotkeys.copilot_key` und, ohne Copilot-Taste, ein freies
   Tastenkürzel (`Strg+Alt+Leertaste`, sonst die nächste Alternative aus `DEFAULT_EXTRA_HOTKEYS`;
   ein vorhandenes bleibt) in `%APPDATA%\CircleToSearch\config.toml`,
6. setzt den Autostart `HKCU\…\Run\CircleToSearch` (derselbe Wert, den `cts.exe` selbst schreibt) und
   den Deinstallationseintrag `HKCU\…\Uninstall\CircleToSearch`,
7. startet den Hintergrundprozess und lädt die gewählten Modelle nach
   `%LOCALAPPDATA%\CircleToSearch\models\` (vorhandene werden per SHA-256 geprüft, nicht neu geladen).

Ein erneuter Start aktualisiert an Ort und Stelle und fragt nicht noch einmal nach der Copilot-Taste
(die Wahl steht im Deinstallationseintrag). `uninstall.exe` entfernt Programmordner, Verknüpfung,
Autostart, Deinstallationseintrag und das Paket (nur, wenn es auf den Programmordner zeigt) und fragt,
ob Verlauf, Einstellungen, Modelle und API-Schlüssel auch weg sollen. Das Zertifikat bleibt
vertrauenswürdig (Entfernen bräuchte wieder Adminrechte).

| Aufruf | Wirkung |
|---|---|
| `cts-setup.exe` | Installieren oder Aktualisieren mit Dialog |
| `cts-setup.exe --silent [--copilot-key yes\|no] [--models keine\|ocr\|alle] [--autostart\|--no-autostart]` | ohne Dialog; Exit-Code 0 = gut, 1 = Fehler, 3 = Client-App offen |
| `cts-setup.exe --dry-run --target <Ordner> [--models-dir <Ordner>] …` | Probelauf (auch mit Dialog): entpackt nur nach `<Ordner>` und protokolliert jede Änderung am System in `<Ordner>\setup.log`, statt sie auszuführen. Modelle werden ohne `--models-dir` nur geprüft |
| `uninstall.exe [--uninstall] [--silent] [--delete-data]` | Entfernen |

Protokoll: `%LOCALAPPDATA%\CircleToSearch\logs\setup.log`.

### Copilot-Taste: Erkennen und Auswahl in den Einstellungen

Windows bietet keine Abfrage, ob eine Tastatur die Copilot-Taste hat. Das Setup bittet deshalb, sie
einmal zu drücken: Ein Low-Level-Tastatur-Hook (nur solange die Frage offen ist) sieht F23 aus
LWin+LShift+F23, schluckt es und schickt eine unbelegte Taste (vkE8) hinterher, damit das Loslassen
von Win nicht das Startmenü öffnet.

Welche App die Taste öffnet, wählt der Nutzer unter *Einstellungen › Personalisierung › Texteingabe ›
Copilot-Taste auf der Tastatur anpassen*. Gespeichert wird das unter
`HKCU\Software\Microsoft\Windows\Shell\BrandedKey` (`BrandedKeyChoiceType` = `App`,
`AppAumid` = `CircleToSearch.App_k7v6dsx1w8ga2!App`). Microsoft beschreibt diese Werte nur zum
**Lesen** („Check if your app is the user's target … by querying“) und verlangt, die Wahl des Nutzers
zu respektieren; Administratoren steuern sie über die Richtlinie `WindowsAI/SetCopilotHardwareKey`.
Das Setup schreibt dort deshalb nichts: Es liest den Wert und zeigt, falls die Taste noch nicht zur App
führt, einen Knopf, der die Einstellungsseite öffnet (`ms-settings:personalization-textinput`).

Offen: Das Paket bringt einen eigenen Startmenü-Eintrag „Circle to Search“ mit (startet `cts.exe`),
neben der Verknüpfung auf die Client-App. Ihn auszublenden (`AppListEntry="none"`) ist ungetestet,
weil es die Auswahl in den Einstellungen beeinflussen könnte.

## Namen ändern

„cts“ ist ein Arbeitsname. Paketname und Herausgeber stehen an drei Stellen, die übereinstimmen müssen:
`AppxManifest.xml` (`Identity`), `apps/cts/app.manifest` (`<msix>`) und `crates/core/src/app.rs`
(`PACKAGE_NAME`, `PACKAGE_PUBLISHER`). Das Protokoll `cts-copilotkey` steht im Manifest und in
`app.rs` (`COPILOT_PROTOCOL`).
