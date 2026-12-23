# Removes the sparse package registered by register.ps1.
Get-AppxPackage -Name 'Emberwick.Dev' | Remove-AppxPackage
Write-Host 'Emberwick.Dev entfernt.'
