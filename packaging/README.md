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

## Namen ändern

„cts“ ist ein Arbeitsname. Paketname und Herausgeber stehen an drei Stellen, die übereinstimmen müssen:
`AppxManifest.xml` (`Identity`), `apps/cts/app.manifest` (`<msix>`) und `crates/core/src/app.rs`
(`PACKAGE_NAME`, `PACKAGE_PUBLISHER`). Das Protokoll `cts-copilotkey` steht im Manifest und in
`app.rs` (`COPILOT_PROTOCOL`).
