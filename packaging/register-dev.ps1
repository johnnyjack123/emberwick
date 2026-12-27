<#
.SYNOPSIS
Registriert emberwick.exe als Sparse-Paket "Emberwick.App" für den aktuellen Benutzer.

.DESCRIPTION
Lose Registrierung im Entwicklermodus: keine Signatur, keine Adminrechte. Das Paket enthält
nur Manifest, Logos und den Ordner Public; emberwick.exe bleibt im Build-Ordner (-ExternalLocation).
Danach in den Einstellungen die App als Anbieter der Copilot-Taste auswählen.

Rückgängig: unregister-dev.ps1. Nach "cargo clean" erneut ausführen.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File packaging\register-dev.ps1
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
[xml]$manifest = Get-Content -Raw -Encoding UTF8 (Join-Path $PSScriptRoot 'AppxManifest.xml')
$packageName = $manifest.Package.Identity.Name

$devMode = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock' -ErrorAction SilentlyContinue).AllowDevelopmentWithoutDevLicense
if ($devMode -ne 1) {
    throw 'Der Entwicklermodus ist aus (Einstellungen > System > Für Entwickler). Ohne ihn geht nur die signierte Variante, siehe packaging\README.md.'
}

if (-not $NoBuild) {
    # cargo reports progress on stderr, which Windows PowerShell 5.1 turns into a
    # terminating error under 'Stop'; let cmd merge the streams instead.
    # emberwick-runtime.exe too: clients start it, with the package's identity like emberwick.exe.
    cmd /c "cargo build --release -p emberwick -p emberwick-runtime --manifest-path `"$(Join-Path $repo 'Cargo.toml')`" 2>&1"
    if ($LASTEXITCODE -ne 0) { throw 'cargo build fehlgeschlagen' }
}
$exe = Join-Path $ExternalLocation 'emberwick.exe'
if (-not (Test-Path $exe)) { throw "emberwick.exe nicht gefunden: $exe" }
$ExternalLocation = (Resolve-Path $ExternalLocation).Path

# Both packages declare the emberwick-copilotkey protocol and the provider extension.
if (Get-AppxPackage -Name 'Emberwick.Dev') {
    Write-Warning ('Das Testpaket Emberwick.Dev (spikes\copilot-provider) ist noch registriert. ' +
        'Beide melden das Protokoll emberwick-copilotkey an; vorher spikes\copilot-provider\unregister.ps1 ausführen.')
}

# The provider extension's PublicFolder must also exist next to the exe.
New-Item -ItemType Directory -Force (Join-Path $ExternalLocation 'Public') | Out-Null

# Register a staged copy rather than the source folder, so edits under packaging\
# do not silently change the installed package.
$stage = Join-Path $repo 'target\package-dev'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item (Join-Path $PSScriptRoot 'AppxManifest.xml') $stage
Copy-Item -Recurse (Join-Path $PSScriptRoot 'Assets') $stage
Copy-Item -Recurse (Join-Path $PSScriptRoot 'Public') $stage

# A running daemon keeps the identity it started with.
Start-Process -FilePath $exe -ArgumentList '--quit' -Wait

Get-AppxPackage -Name $packageName | Remove-AppxPackage
Add-AppxPackage -Register (Join-Path $stage 'AppxManifest.xml') -ExternalLocation $ExternalLocation

Get-AppxPackage -Name $packageName |
    Select-Object Name, PackageFullName, SignatureKind, IsDevelopmentMode, InstallLocation |
    Format-List
Write-Host 'Registriert. Nächste Schritte:'
Write-Host '  1. Einstellungen > Personalisierung > Texteingabe > Copilot-Taste auf der Tastatur anpassen:'
Write-Host '     "Emberwick" auswählen.'
Write-Host "  2. Hintergrundprozess starten: $exe"
