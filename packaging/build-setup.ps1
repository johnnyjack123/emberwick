<#
.SYNOPSIS
Baut emberwick-setup.exe: Programme, ONNX Runtime, signiertes Sparse-Paket und Zertifikat in einer Datei.

.DESCRIPTION
  1. baut emberwick.exe, emberwick-runtime.exe, emberwick-app.exe, emberwick-runtime-manager.exe und
     emberwick-setup.exe (Release) und
     emberwick_shell.dll (Explorer-Kontextmenü, Profil shell) für die gewählte Architektur und emberwick-pack.exe
     für diesen Rechner,
  2. stempelt das Paketmanifest mit Architektur und Build-Version (Datum und Uhrzeit, damit jedes
     Setup das installierte Paket an Ort und Stelle aktualisieren kann),
  3. packt Manifest, Logos und Public mit makeappx und signiert mit dem Zertifikat aus dem
     Benutzerspeicher (wie register-signed.ps1; der private Schlüssel verlässt den Speicher nicht),
  4. exportiert den öffentlichen Teil nach out\setup\Emberwick.cer,
  5. hängt alles komprimiert an emberwick-setup.exe an.

Für die CI: -Pfx signiert mit dem Zertifikat aus einer PFX-Datei (Passwort in der Umgebungsvariable
EMBERWICK_SIGNING_PFX_PASSWORD), das dafür nur während des Signierens im Benutzerspeicher liegt.
-Unsigned lässt die Schritte 2 bis 4 weg: Das Setup enthält dann weder Paket noch Zertifikat und
richtet statt der Copilot-Taste ein Tastenkürzel ein.

Ergebnis: out\setup\emberwick-setup.exe (arm64) bzw. out\setup\emberwick-setup-x64.exe, unsigniert mit der Endung
-unsigned. Zwischenstände liegen unter target\setup\<Architektur>\. Am System ändert das Skript nichts
außer, beim allerersten Lauf ohne -Pfx und -Unsigned, dem Zertifikat im Benutzerspeicher.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File packaging\build-setup.ps1
powershell -ExecutionPolicy Bypass -File packaging\build-setup.ps1 -Arch x64
powershell -ExecutionPolicy Bypass -File packaging\build-setup.ps1 -Unsigned
#>
param(
    [ValidateSet('arm64', 'x64')]
    [string]$Arch = 'arm64',
    # onnxruntime.dll für die Architektur. Standard: third_party\onnxruntime-win-<Arch>-1.32.0\lib.
    [string]$OnnxRuntime,
    # Brotli-Qualität 0 bis 11: 11 ist am kleinsten, braucht aber etwa eine Minute.
    [ValidateRange(0, 11)]
    [int]$Quality = 11,
    # Nicht bauen, vorhandene Programme verwenden.
    [switch]$NoBuild,
    # Ohne Paket und Zertifikat: nichts signieren, keine Copilot-Taste.
    [switch]$Unsigned,
    # Mit dem Zertifikat aus dieser PFX-Datei signieren, Passwort in EMBERWICK_SIGNING_PFX_PASSWORD.
    [string]$Pfx
)
$ErrorActionPreference = 'Stop'
if ($Unsigned -and $Pfx) { throw '-Unsigned und -Pfx schließen sich aus' }
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$triple = @{ arm64 = 'aarch64-pc-windows-msvc'; x64 = 'x86_64-pc-windows-msvc' }[$Arch]
$hostArch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
$sdk = "C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\$hostArch"
if (-not $Unsigned) {
    foreach ($tool in 'makeappx.exe', 'signtool.exe') {
        if (-not (Test-Path (Join-Path $sdk $tool))) { throw "$tool nicht gefunden in $sdk (Windows SDK 10.0.26100)" }
    }
}
if ($Pfx -and -not (Test-Path $Pfx)) { throw "PFX-Datei nicht gefunden: $Pfx" }
if ($Pfx -and -not $env:EMBERWICK_SIGNING_PFX_PASSWORD) { throw 'EMBERWICK_SIGNING_PFX_PASSWORD ist nicht gesetzt' }
if (-not $OnnxRuntime) {
    $OnnxRuntime = Join-Path $repo "third_party\onnxruntime-win-$Arch-1.32.0\lib\onnxruntime.dll"
}
if (-not (Test-Path $OnnxRuntime)) {
    throw "onnxruntime.dll nicht gefunden: $OnnxRuntime (in einem Worktree -OnnxRuntime mit dem Pfad im Haupt-Checkout angeben)"
}

# 1. Build. cargo reports progress on stderr, which Windows PowerShell 5.1 turns into a
#    terminating error under 'Stop'; cmd merges the streams instead.
function Invoke-Cargo([string]$arguments) {
    cmd /c "cargo $arguments --manifest-path `"$(Join-Path $repo 'Cargo.toml')`" 2>&1"
    if ($LASTEXITCODE -ne 0) { throw "cargo $arguments fehlgeschlagen" }
}
$hostRelease = Join-Path $repo 'target\release'
# Building for the host goes to target\release, like the other scripts expect.
$release = if ($Arch -eq $hostArch) { $hostRelease } else { Join-Path $repo "target\$triple\release" }
# The Explorer DLL runs inside explorer.exe: its profile unwinds panics instead of aborting.
$shell = if ($Arch -eq $hostArch) { Join-Path $repo 'target\shell' } else { Join-Path $repo "target\$triple\shell" }
if (-not $NoBuild) {
    $targetArg = if ($Arch -eq $hostArch) { '' } else { "--target $triple" }
    Invoke-Cargo "build --release -p emberwick -p emberwick-runtime -p emberwick-app -p emberwick-runtime-manager -p emberwick-setup --bin emberwick --bin emberwick-runtime --bin emberwick-app --bin emberwick-runtime-manager --bin emberwick-setup $targetArg"
    Invoke-Cargo "build --profile shell -p emberwick-shell --lib $targetArg"
    Invoke-Cargo 'build --release -p emberwick-setup --bin emberwick-pack'
}
$pack = Join-Path $hostRelease 'emberwick-pack.exe'
foreach ($exe in (Join-Path $release 'emberwick.exe'), (Join-Path $release 'emberwick-runtime.exe'), (Join-Path $release 'emberwick-app.exe'), (Join-Path $release 'emberwick-runtime-manager.exe'), (Join-Path $release 'emberwick-setup.exe'), (Join-Path $shell 'emberwick_shell.dll'), $pack) {
    if (-not (Test-Path $exe)) { throw "nicht gefunden: $exe" }
}

$out = Join-Path $repo 'out\setup'
New-Item -ItemType Directory -Force $out | Out-Null
$name = if ($Arch -eq 'arm64') { 'emberwick-setup' } else { "emberwick-setup-$Arch" }
# The Public folder must also exist next to emberwick.exe.
$payload = @(
    "app/emberwick.exe=$(Join-Path $release 'emberwick.exe')",
    # The runtime as clients start it: the package gives it an application of its own.
    "app/emberwick-runtime.exe=$(Join-Path $release 'emberwick-runtime.exe')",
    "app/emberwick-app.exe=$(Join-Path $release 'emberwick-app.exe')",
    "app/emberwick-runtime-manager.exe=$(Join-Path $release 'emberwick-runtime-manager.exe')",
    # Also in an unsigned setup: a package an earlier signed setup registered may name it.
    "app/emberwick_shell.dll=$(Join-Path $shell 'emberwick_shell.dll')",
    "app/onnxruntime.dll=$OnnxRuntime",
    "app/Public/README.txt=$(Join-Path $PSScriptRoot 'Public\README.txt')"
)
$packageArgs = @()
$version = 'keine (unsigniert)'

if ($Unsigned) {
    $name = "$name-unsigned"
} else {
    # 2. Certificate, as in register-signed.ps1. The subject must match the manifest's Publisher.
    [xml]$manifest = Get-Content -Raw -Encoding UTF8 (Join-Path $PSScriptRoot 'AppxManifest.xml')
    $publisher = $manifest.Package.Identity.Publisher
    $codeSigning = '1.3.6.1.5.5.7.3.3'
    $imported = @()
    if ($Pfx) {
        $password = ConvertTo-SecureString $env:EMBERWICK_SIGNING_PFX_PASSWORD -AsPlainText -Force
        $imported = @(Import-PfxCertificate -FilePath $Pfx -CertStoreLocation 'Cert:\CurrentUser\My' -Password $password)
        $cert = $imported | Where-Object { $_.HasPrivateKey } | Select-Object -First 1
        $usable = $cert -and $cert.Subject -eq $publisher -and $cert.NotAfter -gt (Get-Date) -and
            ($cert.EnhancedKeyUsageList | Where-Object ObjectId -eq $codeSigning)
        if (-not $usable) {
            $imported | ForEach-Object { Remove-Item "Cert:\CurrentUser\My\$($_.Thumbprint)" -DeleteKey }
            throw "Das Zertifikat in $Pfx passt nicht: nötig sind Betreff $publisher, privater Schlüssel, Codesignatur und Gültigkeit"
        }
    } else {
        $cert = Get-ChildItem Cert:\CurrentUser\My |
            Where-Object { $_.Subject -eq $publisher -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date).AddDays(7) -and
                ($_.EnhancedKeyUsageList | Where-Object ObjectId -eq $codeSigning) } |
            Sort-Object NotAfter -Descending | Select-Object -First 1
        if (-not $cert) {
            # Non-exportable: signtool signs straight from the store, so no PFX file exists.
            $cert = New-SelfSignedCertificate -Type Custom -Subject $publisher `
                -KeyUsage DigitalSignature -KeyExportPolicy NonExportable `
                -FriendlyName 'Emberwick (Dev)' -NotAfter (Get-Date).AddYears(3) `
                -CertStoreLocation 'Cert:\CurrentUser\My' `
                -TextExtension @("2.5.29.37={text}$codeSigning", '2.5.29.19={text}')
            Write-Host "Zertifikat erzeugt: $($cert.Thumbprint)"
        }
    }

    try {
        # 3. Package: stamped manifest, logos, Public; packed and signed.
        $work = Join-Path $repo "target\setup\$Arch"
        $stage = Join-Path $work 'package'
        if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
        New-Item -ItemType Directory -Force $stage | Out-Null
        $version = & $pack manifest --arch $Arch --in (Join-Path $PSScriptRoot 'AppxManifest.xml') --out (Join-Path $stage 'AppxManifest.xml')
        if ($LASTEXITCODE -ne 0) { throw 'Manifest nicht gestempelt' }
        Copy-Item -Recurse (Join-Path $PSScriptRoot 'Assets') $stage
        Copy-Item -Recurse (Join-Path $PSScriptRoot 'Public') $stage
        $msix = Join-Path $work 'Emberwick.msix'
        # /nv: the semantic check fails for sparse packages because emberwick.exe is not inside.
        & (Join-Path $sdk 'makeappx.exe') pack /d $stage /p $msix /nv /o | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'makeappx fehlgeschlagen' }
        & (Join-Path $sdk 'signtool.exe') sign /fd SHA256 /sha1 $cert.Thumbprint /s My $msix | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'signtool fehlgeschlagen' }

        # 4. Public certificate for the setup (and for anyone who wants to check the package).
        $cer = Join-Path $out 'Emberwick.cer'
        Export-Certificate -Cert $cert -FilePath $cer | Out-Null
    } finally {
        # A certificate from -Pfx only stays in the store for signing.
        $imported | ForEach-Object { Remove-Item "Cert:\CurrentUser\My\$($_.Thumbprint)" -DeleteKey }
    }
    $payload += "setup/Emberwick.msix=$msix", "setup/Emberwick.cer=$cer"
    $packageArgs = '--package-version', $version
}

# 5. Setup: stub plus payload.
$setup = Join-Path $out "$name.exe"
& $pack setup --stub (Join-Path $release 'emberwick-setup.exe') --out $setup --arch $Arch `
    --quality $Quality @packageArgs @payload
if ($LASTEXITCODE -ne 0) { throw 'emberwick-pack setup fehlgeschlagen' }
Write-Host "Paketversion $version, $([math]::Round((Get-Item $setup).Length / 1MB, 1)) MB: $setup"
