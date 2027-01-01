<#
.SYNOPSIS
Prüft auf einem CI-Runner, dass das Explorer-Kommando die Prozesse von Emberwick am Leben lässt.

.DESCRIPTION
Stellt den „Vorfall 24.12.“ nach (packaging\README.md): Ein Rechtsklick im Explorer startet
emberwick_shell.dll in einem COM-Surrogat, den Windows als Anwendung des Pakets in einem
Desktop-AppX-Container laufen lässt. Gehörte das Kommando zur Anwendung von emberwick.exe, schlug
die Aktivierung fehl, und mit dem Container endeten Hintergrundprozess und Laufzeit.

Das Skript registriert das Sparse-Paket aus -Manifest mit einem Wegwerf-Zertifikat für einen
Programmordner mit -Exe und -Dll, startet von dort den Hintergrundprozess (mit Paket-Identität)
und spielt Explorer nach:

  menu    Klasse außerhalb des eigenen Prozesses erzeugen (CLSCTX_LOCAL_SERVER, also im Surrogat),
          Titel und Zustand abfragen, freigeben; der Surrogat endet dann von selbst.
  invoke  dazu Invoke: startet den Launcher; er muss das Ende des Surrogats überleben.
  crash   den Surrogat beenden, während er ein Objekt hält.
  shell   das Ordner-Kontextmenü von Windows (Shell.Application) muss den Eintrag zeigen
          (siehe -RequireShellMenu).

Nach jedem Szenario muss der Hintergrundprozess noch laufen. Davor prüft es, dass emberwick-runtime.exe
(-RuntimeExe) als Anwendung „App“ des Pakets läuft (`runtime.status`, Feld `identity`).

Zum Schluss aktualisiert und entfernt es das Paket mit dem Code des Setups (emberwick-pack package-update und
package-remove, -Pack), während der Surrogat ein Objekt hält: Windows wartete sonst ~90 s auf ihn und lehnte
das Aktualisieren dann ab (0x80073D02). Beides muss in 30 s ohne Umweg über Entfernen gelingen.
Exit-Code 1, wenn etwas fehlschlägt.

Ändert das System (Zertifikat in LocalMachine\TrustedPeople, Paket Emberwick.App) und läuft deshalb
nur unter GitHub Actions; am Ende räumt es beides wieder ab.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File packaging\check-explorer-command.ps1 -Arch arm64
#>
param(
    [ValidateSet('arm64', 'x64')]
    [string]$Arch = $(if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }),
    # emberwick.exe, emberwick-runtime.exe und emberwick_shell.dll. Standard: Release-Build dieses Checkouts für den Runner.
    [string]$Exe,
    [string]$RuntimeExe,
    [string]$Dll,
    # emberwick-pack.exe für die Schritte des Setups. Standard: Release-Build dieses Checkouts.
    [string]$Pack,
    # Paketmanifest. Standard: packaging\AppxManifest.xml.
    [string]$Manifest,
    [string[]]$Scenarios = @('menu', 'invoke', 'crash', 'shell'),
    # Das Ordner-Menü muss den Eintrag zeigen. Ohne den Schalter darf er fehlen, wenn Windows dafür
    # gar keinen Surrogat startet: Der ARM64-Runner (Build 26200) listet über Shell.Application
    # keine Befehle aus Paketen, der x64-Runner (Server 2025, Build 26100) schon.
    [switch]$RequireShellMenu,
    # Erst dieses ältere Manifest registrieren und dann an Ort und Stelle auf -Manifest aktualisieren,
    # wie ein neues Setup über einer bestehenden Installation.
    [string]$UpdateFrom
)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') {
    throw 'Nur für GitHub Actions: Das Skript vertraut einem Zertifikat und registriert das Paket Emberwick.App.'
}
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not $Exe) { $Exe = Join-Path $repo 'target\release\emberwick.exe' }
if (-not $RuntimeExe) { $RuntimeExe = Join-Path $repo 'target\release\emberwick-runtime.exe' }
if (-not $Dll) { $Dll = Join-Path $repo 'target\shell\emberwick_shell.dll' }
if (-not $Pack) { $Pack = Join-Path $repo 'target\release\emberwick-pack.exe' }
if (-not $Manifest) { $Manifest = Join-Path $PSScriptRoot 'AppxManifest.xml' }
foreach ($f in @($Exe, $RuntimeExe, $Dll, $Pack, $Manifest) + @($UpdateFrom | Where-Object { $_ })) { if (-not (Test-Path $f)) { throw "nicht gefunden: $f" } }
$hostArch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
$sdk = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\10.*\$hostArch\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1
if (-not $sdk) { throw 'makeappx.exe nicht gefunden (Windows SDK)' }
$sdk = $sdk.DirectoryName
$clsid = '621C4D24-7FB9-4FA9-BB47-0C3F56E3BA13'
[xml]$m = Get-Content -Raw -Encoding UTF8 $Manifest
$packageName = $m.Package.Identity.Name
$publisher = $m.Package.Identity.Publisher
if (Get-AppxPackage -Name $packageName) { throw "$packageName ist schon registriert" }

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

// What Explorer does with a packaged menu handler, from outside its process.
public static class ExplorerCommandProbe
{
    [DllImport("ole32.dll")]
    static extern int CoCreateInstance(ref Guid clsid, IntPtr outer, uint ctx, ref Guid iid, out IntPtr ppv);
    [DllImport("ole32.dll")]
    static extern void CoTaskMemFree(IntPtr p);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    static extern int GetPackageFullName(IntPtr process, ref int length, StringBuilder name);

    [ComImport, Guid("a08ce4d0-fa25-44ab-b57c-c7b1c323e0b9"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IExplorerCommand
    {
        [PreserveSig] int GetTitle(IntPtr items, out IntPtr name);
        [PreserveSig] int GetIcon(IntPtr items, out IntPtr icon);
        [PreserveSig] int GetToolTip(IntPtr items, out IntPtr tip);
        [PreserveSig] int GetCanonicalName(out Guid name);
        [PreserveSig] int GetState(IntPtr items, int okToBeSlow, out uint state);
        [PreserveSig] int Invoke(IntPtr items, IntPtr bind);
        [PreserveSig] int GetFlags(out uint flags);
        [PreserveSig] int EnumSubCommands(out IntPtr commands);
    }

    static object held;

    /// The package full name of a process, "" without identity.
    public static string PackageOf(int pid)
    {
        IntPtr h = OpenProcess(0x1000 /* PROCESS_QUERY_LIMITED_INFORMATION */, false, pid);
        if (h == IntPtr.Zero) return "";
        try
        {
            int len = 0;
            if (GetPackageFullName(h, ref len, null) != 122 /* ERROR_INSUFFICIENT_BUFFER */) return "";
            var name = new StringBuilder(len);
            return GetPackageFullName(h, ref len, name) == 0 ? name.ToString() : "";
        }
        finally { CloseHandle(h); }
    }

    static object Create(string clsid, out string error)
    {
        Guid c = new Guid(clsid);
        Guid unknown = new Guid("00000000-0000-0000-C000-000000000046");
        IntPtr p;
        int hr = CoCreateInstance(ref c, IntPtr.Zero, 0x4 /* CLSCTX_LOCAL_SERVER */, ref unknown, out p);
        error = hr == 0 ? null : "CoCreateInstance 0x" + hr.ToString("X8");
        if (hr != 0) return null;
        object o = Marshal.GetObjectForIUnknown(p);
        Marshal.Release(p);
        return o;
    }

    static string Title(object o)
    {
        IntPtr s;
        int hr = ((IExplorerCommand)o).GetTitle(IntPtr.Zero, out s);
        if (hr != 0) throw new COMException("GetTitle", hr);
        string title = Marshal.PtrToStringUni(s);
        CoTaskMemFree(s);
        return title;
    }

    /// Title, state and, with invoke, the click; then the release. Throws on failure.
    public static string Run(string clsid, bool invoke)
    {
        string error;
        object o = Create(clsid, out error);
        if (o == null) throw new COMException(error);
        try
        {
            string title = Title(o);
            uint state;
            int hr = ((IExplorerCommand)o).GetState(IntPtr.Zero, 0, out state);
            if (hr != 0) throw new COMException("GetState", hr);
            if (invoke)
            {
                hr = ((IExplorerCommand)o).Invoke(IntPtr.Zero, IntPtr.Zero);
                if (hr != 0) throw new COMException("Invoke", hr);
            }
            return title;
        }
        finally
        {
            Marshal.FinalReleaseComObject(o);
            GC.Collect();
            GC.WaitForPendingFinalizers();
        }
    }

    /// Creates the class and keeps it, so its surrogate lives until it is ended.
    public static string Hold(string clsid)
    {
        string error;
        held = Create(clsid, out error);
        if (held == null) throw new COMException(error);
        return Title(held);
    }

    public static void ReleaseHeld()
    {
        if (held == null) return;
        try { Marshal.FinalReleaseComObject(held); } catch (Exception) { }
        held = null;
    }
}
'@

$work = Join-Path $env:RUNNER_TEMP 'explorer-command'
if (Test-Path $work) { Remove-Item -Recurse -Force $work }
$app = Join-Path $work 'app'
$stage = Join-Path $work 'package'
New-Item -ItemType Directory -Force $app, $stage | Out-Null
Copy-Item $Exe (Join-Path $app 'emberwick.exe')
Copy-Item $RuntimeExe (Join-Path $app 'emberwick-runtime.exe')
Copy-Item $Dll (Join-Path $app 'emberwick_shell.dll')
Copy-Item -Recurse (Join-Path $PSScriptRoot 'Public') $app
$exePath = Join-Path $app 'emberwick.exe'

$t0 = Get-Date
$results = [System.Collections.Generic.List[object]]::new()
$cert = $null
$daemon = $null

function Get-ContainerEvents([datetime]$since) {
    @(Get-WinEvent -FilterHashtable @{ LogName = 'Microsoft-Windows-AppModel-Runtime/Admin'; StartTime = $since } -ErrorAction SilentlyContinue |
        Where-Object { $_.Id -in 210, 211, 217 -and $_.Message -match [regex]::Escape($packageName) } | Sort-Object TimeCreated)
}

function Get-Surrogates { @(Get-CimInstance Win32_Process -Filter "Name='dllhost.exe'" | Where-Object { $_.CommandLine -match $clsid }) }
function Get-Launchers { @(Get-CimInstance Win32_Process -Filter "Name='emberwick.exe'" | Where-Object { $_.CommandLine -match '--launcher' }) }

function Start-Daemon {
    $p = Start-Process -FilePath $exePath -ArgumentList '--for', '600' -PassThru
    $null = $p.Handle
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline -and -not $p.HasExited -and -not [ExplorerCommandProbe]::PackageOf($p.Id)) { Start-Sleep -Milliseconds 200 }
    $pkg = [ExplorerCommandProbe]::PackageOf($p.Id)
    if ($p.HasExited -or -not $pkg.StartsWith("${packageName}_")) {
        throw "Hintergrundprozess ohne Paket-Identität (läuft: $(-not $p.HasExited), Paket: '$pkg')"
    }
    # The identity comes with the process; window and hotkeys follow a moment later.
    Start-Sleep -Seconds 1
    $p
}

function Stop-Daemon($p) {
    if ($p -and -not $p.HasExited) {
        Start-Process -FilePath $exePath -ArgumentList '--quit' -Wait
        if (-not $p.WaitForExit(5000)) { $p.Kill() }
    }
}

# Released, the surrogate ends about 5 s later. Should something still hold it, it is
# ended here: what counts is what its end does to the other processes.
function Wait-SurrogateEnd {
    $deadline = (Get-Date).AddSeconds(20)
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Surrogates)) { return $true }
        Start-Sleep -Milliseconds 200
    }
    Get-Surrogates | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    $false
}

function Test-Scenario([string]$kind) {
    $row = [ordered]@{ Scenario = $kind; Result = ''; Daemon = ''; Launcher = ''; Ok = $true }
    $fail = { param($why) $row.Ok = $false; $row.Result = ($row.Result + " $why").Trim() }
    $script:daemon = Start-Daemon
    $started = Get-Date
    $launchers = @()
    try {
        switch ($kind) {
            'menu' { $row.Result = "title '$([ExplorerCommandProbe]::Run($clsid, $false))'" }
            'invoke' {
                $row.Result = "title '$([ExplorerCommandProbe]::Run($clsid, $true))', invoked"
                $deadline = (Get-Date).AddSeconds(10)
                while ((Get-Date) -lt $deadline -and -not $launchers) { Start-Sleep -Milliseconds 200; $launchers = @(Get-Launchers) }
                $launchers = @($launchers | ForEach-Object { $p = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue; if ($p) { $null = $p.Handle; $p } })
                if (-not $launchers) { & $fail 'no launcher started' }
            }
            'crash' {
                $row.Result = "title '$([ExplorerCommandProbe]::Hold($clsid))'"
                $s = Get-Surrogates
                if (-not $s) { & $fail 'no surrogate' }
                foreach ($x in $s) { Stop-Process -Id $x.ProcessId -Force }
                $row.Result += ", surrogate $(($s | ForEach-Object ProcessId) -join ',') killed"
            }
            'shell' {
                $dir = Join-Path $work 'Ordner mit Leerzeichen'
                New-Item -ItemType Directory -Force $dir | Out-Null
                $sh = New-Object -ComObject Shell.Application
                $item = $sh.Namespace($work).ParseName((Split-Path -Leaf $dir))
                $list = $item.Verbs()
                $all = @($list | ForEach-Object { $_ })
                $verbs = @($all | ForEach-Object { $_.Name -replace '&', '' } | Where-Object { $_ })
                # Released here: the finalizer cannot release them while this STA thread sleeps.
                $com = [System.Collections.Generic.List[object]]::new()
                $com.AddRange([object[]]$all)
                $com.Add($list); $com.Add($item); $com.Add($sh)
                foreach ($o in $com) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($o) }
                $com = $null
                $all = $null; $list = $null; $item = $null; $sh = $null
                [GC]::Collect(); [GC]::WaitForPendingFinalizers()
                $ours = @($verbs | Where-Object { $_ -match $packageName.Split('.')[0] })
                $asked = @(Get-ContainerEvents $started | Where-Object Id -eq 210).Count -gt 0
                if ($ours.Count -eq 1) {
                    $row.Result = "folder menu shows '$($ours[0])'"
                } elseif ($asked -or $RequireShellMenu) {
                    # Windows started the surrogate and still left the entry out: the
                    # activation failed, as in the incident.
                    & $fail "folder menu without the entry (surrogate started: $asked): $($verbs -join ' / ')"
                } else {
                    $row.Result = 'this build lists no packaged commands in the folder menu of Shell.Application'
                }
            }
        }
    } catch {
        & $fail $_.Exception.Message
    }
    if (-not (Wait-SurrogateEnd)) { $row.Result += ', surrogate still up after 20 s and ended by the check' }
    [ExplorerCommandProbe]::ReleaseHeld()
    # Windows ended the processes within milliseconds of the container; give it time.
    Start-Sleep -Seconds 3
    $script:daemon.Refresh()
    if ($script:daemon.HasExited) {
        $row.Daemon = "ended, exit code $($script:daemon.ExitCode)"
        & $fail 'daemon ended'
    } else {
        $row.Daemon = 'running'
    }
    foreach ($l in $launchers) {
        $l.Refresh()
        if ($l.HasExited) { $row.Launcher += "ended, exit code $($l.ExitCode) "; & $fail 'launcher ended' } else { $row.Launcher += 'running ' }
        if (-not $l.HasExited) { $l.Kill() }
    }
    Stop-Daemon $script:daemon
    $script:daemon = $null
    [pscustomobject]$row
}

# A step of the setup through emberwick-pack while the surrogate holds an object, as after a
# right-click shortly before an update. The step must end the surrogate itself.
function Test-SetupStep([string]$kind, [string[]]$arguments, [scriptblock]$verify) {
    $row = [ordered]@{ Scenario = $kind; Result = ''; Daemon = ''; Launcher = ''; Ok = $true }
    $fail = { param($why) $row.Ok = $false; $row.Result = ($row.Result + " $why").Trim() }
    # emberwick-pack reports errors on stderr; under 'Stop' the first line would throw.
    $ErrorActionPreference = 'Continue'
    try {
        $null = [ExplorerCommandProbe]::Hold($clsid)
        $held = @(Get-Surrogates | ForEach-Object ProcessId)
        if (-not $held) { & $fail 'no surrogate' }
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $out = @(& $Pack @arguments 2>&1 | ForEach-Object { "$_" })
        $code = $LASTEXITCODE
        $watch.Stop()
        $seconds = [math]::Round($watch.Elapsed.TotalSeconds, 1)
        $row.Result = "$seconds s: $(($out | Where-Object { $_ -notmatch '^\d+\.\d s$' }) -join ' / ')"
        if ($code -ne 0) { & $fail "exit code $code" }
        if ($seconds -gt 30) { & $fail 'took longer than 30 s' }
        if ($out -match 'Aktualisieren abgelehnt') { & $fail 'update refused, fell back to remove and register' }
        if ($held -and -not ($out -match 'dllhost')) { & $fail 'surrogate not ended by the setup' }
        if (Get-Surrogates | Where-Object { $_.ProcessId -in $held }) { & $fail 'surrogate still running' }
        $why = & $verify
        if ($why) { & $fail $why }
    } catch {
        & $fail $_.Exception.Message
    } finally {
        [ExplorerCommandProbe]::ReleaseHeld()
    }
    [pscustomobject]$row
}

# Packs and signs a manifest, stamped for this runner, as <name>.msix.
function New-Msix([xml]$xml, [string]$version, [string]$name) {
    $dir = Join-Path $stage $name
    New-Item -ItemType Directory -Force $dir | Out-Null
    $xml.Package.Identity.SetAttribute('ProcessorArchitecture', $Arch)
    $xml.Package.Identity.SetAttribute('Version', $version)
    $xml.Save((Join-Path $dir 'AppxManifest.xml'))
    Copy-Item -Recurse (Join-Path $PSScriptRoot 'Assets') $dir
    Copy-Item -Recurse (Join-Path $PSScriptRoot 'Public') $dir
    $msix = Join-Path $work "$name.msix"
    & (Join-Path $sdk 'makeappx.exe') pack /d $dir /p $msix /nv /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'makeappx fehlgeschlagen' }
    & (Join-Path $sdk 'signtool.exe') sign /fd SHA256 /sha1 $cert.Thumbprint /s My $msix | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'signtool fehlgeschlagen' }
    $msix
}

try {
    # 1. Package, signed with a throwaway certificate.
    $cert = New-SelfSignedCertificate -Type Custom -Subject $publisher -KeyUsage DigitalSignature `
        -FriendlyName 'Emberwick (Explorer check)' -CertStoreLocation 'Cert:\CurrentUser\My' `
        -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
    $cer = Join-Path $work 'check.cer'
    Export-Certificate -Cert $cert -FilePath $cer | Out-Null
    Import-Certificate -FilePath $cer -CertStoreLocation 'Cert:\LocalMachine\TrustedPeople' | Out-Null
    if ($UpdateFrom) {
        [xml]$old = Get-Content -Raw -Encoding UTF8 $UpdateFrom
        Add-AppxPackage -Path (New-Msix $old '0.0.0.1' 'old') -ExternalLocation $app
        Write-Host "Vorher: $((Get-AppxPackage -Name $packageName).PackageFullName)"
    }
    Add-AppxPackage -Path (New-Msix $m '0.0.1.0' 'check') -ExternalLocation $app
    $installed = Get-AppxPackage -Name $packageName
    if (@($installed).Count -ne 1 -or $installed.Version -ne '0.0.1.0') { throw "Paket nicht aktualisiert: $($installed.PackageFullName -join ', ')" }
    Write-Host "Paket: $($installed.PackageFullName)"
    $index = @(Get-ChildItem "Registry::HKEY_CLASSES_ROOT\PackagedCom\ClassIndex\{$clsid}" -ErrorAction SilentlyContinue | ForEach-Object PSChildName)
    if ($index -notcontains $installed.PackageFullName) { throw "Klasse {$clsid} nicht über das Paket registriert: $($index -join ', ')" }

    # 2. The runtime runs as the package's application "App", like emberwick.exe: the
    # microphone switch is the package's, and the Explorer command's container
    # (application ContextMenu) never concerns it. --rpc starts it from the same folder,
    # as clients do.
    $runtimeExe = Join-Path $app 'emberwick-runtime.exe'
    $expected = "$($installed.PackageFamilyName)!App"
    try {
        $status = (& $runtimeExe --rpc runtime.status | Out-String)
        $identity = ($status | ConvertFrom-Json).identity
        $row = [pscustomobject]@{ Scenario = 'runtime'; Ok = ($identity -eq $expected); Result = "identity '$identity' (expected '$expected')"; Daemon = ''; Launcher = '' }
    } catch {
        $row = [pscustomobject]@{ Scenario = 'runtime'; Ok = $false; Result = "runtime.status failed (exit code $LASTEXITCODE): $($_.Exception.Message)"; Daemon = ''; Launcher = '' }
    }
    $results.Add($row)
    Write-Host "runtime: $($row.Result)"
    Get-CimInstance Win32_Process -Filter "Name='emberwick-runtime.exe'" | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }

    # 3. The scenarios.
    foreach ($k in $Scenarios) {
        $r = Test-Scenario $k
        $results.Add($r)
        Write-Host ("{0,-7} {1}: {2}; daemon {3}{4}" -f $r.Scenario, $(if ($r.Ok) { 'ok' } else { 'FAILED' }), $r.Result, $r.Daemon, $(if ($r.Launcher) { "; launcher $($r.Launcher.Trim())" } else { '' }))
    }

    # 4. Update and removal by the setup's own code, the surrogate running.
    $next = New-Msix $m '0.0.2.0' 'update'
    $steps = @(
        @{ Kind = 'update'; Arguments = @('package-update', '--msix', $next, '--dir', $app, '--version', '0.0.2.0')
           Verify = { $p = Get-AppxPackage -Name $packageName; if (@($p).Count -ne 1 -or $p.Version -ne '0.0.2.0') { "package is '$($p.PackageFullName -join ', ')'" } } },
        @{ Kind = 'remove'; Arguments = @('package-remove')
           Verify = { if (Get-AppxPackage -Name $packageName) { 'package still registered' } } }
    )
    foreach ($step in $steps) {
        $r = Test-SetupStep $step.Kind $step.Arguments $step.Verify
        $results.Add($r)
        Write-Host ("{0,-7} {1}: {2}" -f $r.Scenario, $(if ($r.Ok) { 'ok' } else { 'FAILED' }), $r.Result)
    }
} finally {
    [ExplorerCommandProbe]::ReleaseHeld()
    Stop-Daemon $daemon
    Get-Launchers | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Get-Surrogates | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Get-CimInstance Win32_Process -Filter "Name='emberwick-runtime.exe'" | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
    Get-AppxPackage -Name $packageName | Remove-AppxPackage
    if ($cert) {
        Get-ChildItem Cert:\LocalMachine\TrustedPeople | Where-Object Thumbprint -eq $cert.Thumbprint | Remove-Item
        Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey
    }
}

$events = @(Get-ContainerEvents $t0 | ForEach-Object { '{0:HH:mm:ss.fff} {1} {2}' -f $_.TimeCreated, $_.Id, ($_.Message -replace '\s+', ' ') })
$cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$md = [System.Collections.Generic.List[string]]::new()
$md.Add("## Explorer command $Arch")
$md.Add("Build $($cv.CurrentBuild).$($cv.UBR). The background process must outlive the COM surrogate and its Desktop AppX container; the setup must update and remove the package within 30 s while the surrogate runs.")
$md.Add('')
$md.Add('| Scenario | Result | Daemon | Launcher | |')
$md.Add('|---|---|---|---|---|')
foreach ($r in $results) { $md.Add("| $($r.Scenario) | $($r.Result) | $($r.Daemon) | $($r.Launcher.Trim()) | $(if ($r.Ok) { 'ok' } else { '**failed**' }) |") }
$md.Add('')
$md.Add('AppModel-Runtime events (210 container created, 211 process added, 217 container destroyed):')
$md.Add('```')
$events | ForEach-Object { $md.Add($_) }
$md.Add('```')
if ($env:GITHUB_STEP_SUMMARY) { $md -join "`n" | Out-File -Append -Encoding utf8 $env:GITHUB_STEP_SUMMARY }
$md -join "`n"
$failed = @($results | Where-Object { -not $_.Ok })
# The runtime check, the scenarios and the two setup steps.
$expected = $Scenarios.Count + 3
if ($failed -or $results.Count -ne $expected) {
    Write-Host "::error::Explorer-Kommando: $($failed.Count) von $expected Prüfungen fehlgeschlagen, $($results.Count) gelaufen"
    exit 1
}
