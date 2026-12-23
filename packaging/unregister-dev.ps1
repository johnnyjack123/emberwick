<#
.SYNOPSIS
Entfernt das mit register-dev.ps1 registrierte Paket "CircleToSearch.App".
#>
param(
    # Ordner mit pilotlight.exe, um einen laufenden Hintergrundprozess vorher zu beenden.
    [string]$ExternalLocation
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $ExternalLocation) { $ExternalLocation = Join-Path $repo 'target\release' }

$exe = Join-Path $ExternalLocation 'pilotlight.exe'
if (Test-Path $exe) { Start-Process -FilePath $exe -ArgumentList '--quit' -Wait }

Get-AppxPackage -Name 'CircleToSearch.App' | Remove-AppxPackage
Write-Host 'CircleToSearch.App entfernt.'
