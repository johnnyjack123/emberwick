# Registers the spike as a sparse package for the current user (needs Developer Mode,
# no admin, no signing). Undo with unregister.ps1.
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot

# cargo reports progress on stderr, which Windows PowerShell 5.1 turns into a
# terminating error under 'Stop'; let cmd merge the streams instead.
cmd /c "cargo build --release --manifest-path `"$(Join-Path $root 'Cargo.toml')`" 2>&1"
if ($LASTEXITCODE -ne 0) { throw 'cargo build fehlgeschlagen' }

# The external location is the folder with the exe; the app extension's
# PublicFolder must exist there too.
$external = Join-Path $root 'target\release'
New-Item -ItemType Directory -Force (Join-Path $external 'Public') | Out-Null

Get-AppxPackage -Name 'CircleToSearch.Dev' | Remove-AppxPackage
Add-AppxPackage -Register (Join-Path $root 'package\AppxManifest.xml') -ExternalLocation $external

Get-AppxPackage -Name 'CircleToSearch.Dev' |
    Select-Object Name, PackageFullName, SignatureKind, IsDevelopmentMode, InstallLocation |
    Format-List
