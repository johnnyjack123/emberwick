<#
.SYNOPSIS
Installiert emberwick.exe als signiertes Sparse-Paket "Emberwick.App" (für die Copilot-Taste).

.DESCRIPTION
Windows bietet nur signierte Pakete als Ziel der Copilot-Taste an. Das Skript
  1. erzeugt einmalig ein selbstsigniertes Zertifikat im Benutzerspeicher (privater Schlüssel
     nicht exportierbar) und legt den öffentlichen Teil als .cer-Datei ab,
  2. prüft, ob der Rechner diesem Zertifikat vertraut; falls nicht, nennt es den einen Befehl,
     der als Administrator nötig ist, und bricht ab,
  3. beendet den laufenden Hintergrundprozess, baut emberwick.exe, emberwick-runtime.exe, emberwick-app.exe und
     emberwick_shell.dll (Explorer-Kontextmenü; landet neben emberwick.exe), packt Manifest,
     Logos und Public als MSIX, signiert es und installiert es mit -ExternalLocation (ohne
     Adminrechte). Ist das Paket schon installiert, wird es mit höherer Versionsnummer an Ort und
     Stelle aktualisiert, damit die Auswahl in den Windows-Einstellungen erhalten bleibt,
  4. startet den Hintergrundprozess wieder, falls er vorher lief.

Rückgängig: unregister-dev.ps1 entfernt das Paket. Das Vertrauen entfernt (als Administrator):
  Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object Subject -eq 'CN=Emberwick' | Remove-Item

.EXAMPLE
powershell -ExecutionPolicy Bypass -File packaging\register-signed.ps1
#>
param(
    # Ordner mit emberwick.exe. Standard: target\release dieses Checkouts.
    [string]$ExternalLocation,
    # Nicht vorher bauen.
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $ExternalLocation) { $ExternalLocation = Join-Path $repo 'target\release' }
$sdk = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\arm64'
foreach ($tool in 'makeappx.exe', 'signtool.exe') {
    if (-not (Test-Path (Join-Path $sdk $tool))) { throw "$tool nicht gefunden in $sdk (Windows SDK 10.0.26100)" }
}

# The certificate subject must match the manifest's Publisher exactly.
[xml]$manifest = Get-Content -Raw -Encoding UTF8 (Join-Path $PSScriptRoot 'AppxManifest.xml')
$publisher = $manifest.Package.Identity.Publisher
$packageName = $manifest.Package.Identity.Name

# 1. Certificate. Non-exportable: signtool signs straight from the store, so no PFX file
#    (and no password) ever exists on disk.
$codeSigning = '1.3.6.1.5.5.7.3.3'
$cert = Get-ChildItem Cert:\CurrentUser\My |
    Where-Object { $_.Subject -eq $publisher -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date).AddDays(7) -and
        ($_.EnhancedKeyUsageList | Where-Object ObjectId -eq $codeSigning) } |
    Sort-Object NotAfter -Descending | Select-Object -First 1
if (-not $cert) {
    $cert = New-SelfSignedCertificate -Type Custom -Subject $publisher `
        -KeyUsage DigitalSignature -KeyExportPolicy NonExportable `
        -FriendlyName 'Emberwick (Dev)' -NotAfter (Get-Date).AddYears(3) `
        -CertStoreLocation 'Cert:\CurrentUser\My' `
        -TextExtension @("2.5.29.37={text}$codeSigning", '2.5.29.19={text}')
    Write-Host "Zertifikat erzeugt: $($cert.Thumbprint)"
}
$signingDir = Join-Path $env:LOCALAPPDATA 'Emberwick\signing'
New-Item -ItemType Directory -Force $signingDir | Out-Null
$cer = Join-Path $signingDir 'Emberwick.cer'
Export-Certificate -Cert $cert -FilePath $cer | Out-Null

# 2. Trust. Package deployment only accepts publishers trusted machine-wide.
$trusted = Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object Thumbprint -eq $cert.Thumbprint
if (-not $trusted) {
    Write-Host ''
    Write-Host 'Der Rechner vertraut dem Zertifikat noch nicht. Einmalig in einer PowerShell als Administrator ausführen:' -ForegroundColor Yellow
    Write-Host ''
    Write-Host "  Import-Certificate -FilePath '$cer' -CertStoreLocation Cert:\LocalMachine\TrustedPeople"
    Write-Host ''
    Write-Host 'Danach dieses Skript erneut starten.'
    exit 2
}

# 3. Stop, build, pack, sign, install.
$exe = Join-Path $ExternalLocation 'emberwick.exe'
$clientExe = Join-Path $ExternalLocation 'emberwick-app.exe'
function Get-RunningFrom([string]$path) {
    Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path -ieq $path }
}
if (Get-RunningFrom $clientExe) {
    # Closing it for the user could drop unsaved settings.
    throw 'Die App Emberwick ist geöffnet. Bitte schließen und das Skript erneut starten.'
}
# The running exe cannot be overwritten by the build, and a running daemon keeps the
# package identity it started with.
$wasRunning = [bool](Get-RunningFrom $exe)
if ($wasRunning) {
    Start-Process -FilePath $exe -ArgumentList '--quit' -Wait
    $deadline = (Get-Date).AddSeconds(10)
    while ((Get-RunningFrom $exe) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    if (Get-RunningFrom $exe) { throw 'emberwick.exe läuft noch (Overlay oder Pille offen?). Bitte schließen und erneut starten.' }
}

if (-not $NoBuild) {
    # cargo reports progress on stderr, which Windows PowerShell 5.1 turns into a
    # terminating error under 'Stop'; let cmd merge the streams instead.
    cmd /c "cargo build --release -p emberwick -p emberwick-runtime -p emberwick-app --manifest-path `"$(Join-Path $repo 'Cargo.toml')`" 2>&1"
    if ($LASTEXITCODE -ne 0) { throw 'cargo build fehlgeschlagen' }
    cmd /c "cargo build --profile shell -p emberwick-shell --lib --manifest-path `"$(Join-Path $repo 'Cargo.toml')`" 2>&1"
    if ($LASTEXITCODE -ne 0) { throw 'cargo build fehlgeschlagen (emberwick-shell)' }
}
if (-not (Test-Path $exe)) { throw "emberwick.exe nicht gefunden: $exe" }
$ExternalLocation = (Resolve-Path $ExternalLocation).Path
New-Item -ItemType Directory -Force (Join-Path $ExternalLocation 'Public') | Out-Null
# The manifest's COM class for the Explorer menu is loaded from next to emberwick.exe.
$shellDll = Join-Path $repo 'target\shell\emberwick_shell.dll'
if (Test-Path $shellDll) {
    try { Copy-Item -Force $shellDll (Join-Path $ExternalLocation 'emberwick_shell.dll') }
    catch { Write-Warning "emberwick_shell.dll nicht ersetzt (Explorer hat sie noch geladen?): $_" }
}

$stage = Join-Path $repo 'target\package-signed'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
# Re-adding the same version is refused, and removing the package first may reset the
# Copilot key choice in Settings; so an update gets the next revision number.
$version = [version]$manifest.Package.Identity.Version
$installed = Get-AppxPackage -Name $packageName
if ($installed) {
    $current = [version]$installed.Version
    if ($current -ge $version) {
        $version = [version]::new($current.Major, $current.Minor, $current.Build, $current.Revision + 1)
    }
}
$manifest.Package.Identity.Version = $version.ToString()
$manifest.Save((Join-Path $stage 'AppxManifest.xml'))
Copy-Item -Recurse (Join-Path $PSScriptRoot 'Assets') $stage
Copy-Item -Recurse (Join-Path $PSScriptRoot 'Public') $stage

$msix = Join-Path $repo 'target\Emberwick.msix'
# /nv: the semantic check fails for sparse packages because emberwick.exe is not inside.
& (Join-Path $sdk 'makeappx.exe') pack /d $stage /p $msix /nv /o | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'makeappx fehlgeschlagen' }
& (Join-Path $sdk 'signtool.exe') sign /fd SHA256 /sha1 $cert.Thumbprint /s My $msix | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'signtool fehlgeschlagen' }

try {
    Add-AppxPackage -Path $msix -ExternalLocation $ExternalLocation
} catch {
    if (-not $installed) { throw }
    Write-Host "Aktualisieren fehlgeschlagen ($($_.Exception.Message.Trim())), installiere neu." -ForegroundColor Yellow
    Get-AppxPackage -Name $packageName | Remove-AppxPackage
    Add-AppxPackage -Path $msix -ExternalLocation $ExternalLocation
    $installed = $null
}

Get-AppxPackage -Name $packageName |
    Select-Object Name, PackageFullName, SignatureKind, IsDevelopmentMode |
    Format-List
if ($wasRunning) {
    Start-Process -FilePath $exe
    Write-Host 'Hintergrundprozess neu gestartet.'
}
if ($installed) {
    Write-Host "Aktualisiert auf $version."
} else {
    Write-Host 'Installiert. Jetzt in den Einstellungen unter Personalisierung > Texteingabe >'
    Write-Host '"Copilot-Taste auf der Tastatur anpassen" die App "Emberwick" auswählen.'
}
