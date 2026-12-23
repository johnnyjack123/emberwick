# Removes the sparse package registered by register.ps1.
Get-AppxPackage -Name 'Pilotlight.Dev' | Remove-AppxPackage
Write-Host 'Pilotlight.Dev entfernt.'
