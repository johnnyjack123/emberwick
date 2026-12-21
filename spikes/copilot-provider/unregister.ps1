# Removes the sparse package registered by register.ps1.
Get-AppxPackage -Name 'CircleToSearch.Dev' | Remove-AppxPackage
Write-Host 'CircleToSearch.Dev entfernt.'
