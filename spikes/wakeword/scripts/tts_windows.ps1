# Synthesises test phrases with the local Windows OneCore voices (WinRT
# SpeechSynthesizer, no network). Input: a JSON file with an array of jobs
# {"voice": "Katja", "text": "Hey Jarvis", "rate": 1.0, "pitch": "+0%", "out": "<path>.wav"}.
# Output WAVs are in the voice's native format; prepare_data.py resamples.
#
# Usage: powershell -NoProfile -File scripts/tts_windows.ps1 -Jobs jobs.json
param([Parameter(Mandatory = $true)][string]$Jobs)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$null = [Windows.Media.SpeechSynthesis.SpeechSynthesizer, Windows.Media.SpeechSynthesis, ContentType = WindowsRuntime]
$null = [Windows.Storage.Streams.DataReader, Windows.Storage.Streams, ContentType = WindowsRuntime]

$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
        $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and
        $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' })[0]

function Wait-WinRt($op, [Type]$resultType) {
    $task = $asTaskGeneric.MakeGenericMethod($resultType).Invoke($null, @($op))
    $task.Wait(-1) | Out-Null
    $task.Result
}

$synth = New-Object Windows.Media.SpeechSynthesis.SpeechSynthesizer
$voices = [Windows.Media.SpeechSynthesis.SpeechSynthesizer]::AllVoices
$list = Get-Content -Raw -Encoding UTF8 $Jobs | ConvertFrom-Json
$n = 0
foreach ($job in $list) {
    if (Test-Path $job.out) { continue }
    $voice = $voices | Where-Object { $_.DisplayName -like "*$($job.voice)*" } | Select-Object -First 1
    if ($null -eq $voice) { Write-Warning "voice $($job.voice) not installed"; continue }
    $synth.Voice = $voice
    $text = [System.Security.SecurityElement]::Escape($job.text)
    $ssml = "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='$($voice.Language)'>" +
            "<prosody rate='$($job.rate)' pitch='$($job.pitch)'>$text</prosody></speak>"
    $stream = Wait-WinRt ($synth.SynthesizeSsmlToStreamAsync($ssml)) ([Windows.Media.SpeechSynthesis.SpeechSynthesisStream])
    $size = [uint32]$stream.Size
    $reader = New-Object Windows.Storage.Streams.DataReader($stream.GetInputStreamAt(0))
    $null = Wait-WinRt ($reader.LoadAsync($size)) ([uint32])
    $bytes = New-Object byte[] $size
    $reader.ReadBytes($bytes)
    [System.IO.File]::WriteAllBytes($job.out, $bytes)
    $reader.Dispose(); $stream.Dispose()
    $n++
}
Write-Output "synthesised $n files"
