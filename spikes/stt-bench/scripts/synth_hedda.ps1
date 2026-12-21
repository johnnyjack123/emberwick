# Synthesises a small, "easy" German test set with the built-in Hedda voice.
# TTS audio is clean and evenly paced, so it only shows the best case; the
# FLEURS set is the realistic one. Sentences mimic what a user would actually
# say to the assistant pill.
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts\synth_hedda.ps1 [-Out testdata]
param([string]$Out = "testdata")

Add-Type -AssemblyName System.Speech
$dir = Join-Path $Out "hedda"
New-Item -ItemType Directory -Force $dir | Out-Null

$sentences = @(
    "Wie wird das Wetter morgen in München?",
    "Fasse mir bitte den Text auf meinem Bildschirm in drei Sätzen zusammen.",
    "Was ist der Unterschied zwischen einer Grafikkarte und einem Prozessor?",
    "Schreib eine kurze E-Mail an Herrn Müller und sag ihm, dass ich mich um zehn Minuten verspäte.",
    "Übersetze den markierten Absatz ins Englische und erkläre schwierige Wörter.",
    "Wie viele Einwohner hat Hamburg, und wann wurde die Elbphilharmonie eröffnet?",
    "Erkläre mir die Fehlermeldung in diesem Fenster und schlage eine Lösung vor.",
    "Erinnere mich übermorgen um halb acht an den Zahnarzttermin."
)

$synth = New-Object System.Speech.Synthesis.SpeechSynthesizer
$synth.SelectVoice("Microsoft Hedda Desktop")
# Same format the app will capture: 16 kHz, 16 bit, mono.
$fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(16000,
    [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen,
    [System.Speech.AudioFormat.AudioChannel]::Mono)

$manifest = New-Object System.Collections.Generic.List[string]
for ($i = 0; $i -lt $sentences.Count; $i++) {
    $name = "hedda_{0:D2}.wav" -f ($i + 1)
    $path = Join-Path (Resolve-Path $dir) $name
    $synth.SetOutputToWaveFile($path, $fmt)
    $synth.Speak($sentences[$i])
    $synth.SetOutputToNull()
    $obj = [ordered]@{ audio = $name; text = $sentences[$i] }
    $manifest.Add(($obj | ConvertTo-Json -Compress))
}
$synth.Dispose()

# BOM-less UTF-8, one JSON object per line (same layout as the FLEURS manifest).
$utf8 = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllLines((Join-Path (Resolve-Path $dir) "manifest.jsonl"), $manifest, $utf8)
Write-Host "wrote $($sentences.Count) clips to $dir"
