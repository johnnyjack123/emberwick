# Rebuilds the three Pocket TTS packages from Kyutai's ungated repository.
# Everything large (downloads, exports, packages) goes into -Work, outside the repository.
# Needs Python 3.13 with: pocket-tts 4.0.1, torch 2.16 (CPU), onnx 1.24, onnxruntime 1.32,
# numpy, safetensors; and the Hugging Face CLI (`hf`).
param([Parameter(Mandatory)][string]$Work, [string]$Python = 'python')
$ErrorActionPreference = 'Stop'
$Work = (New-Item -ItemType Directory -Force $Work).FullName
$here = $PSScriptRoot
$repo = 'kyutai/pocket-tts-without-voice-cloning'
$voices = 'george,vera,caro_davy,bill_boerst'
$jobs = @(
  @('german', 'de', '1e08e6a23401048648a9fdcfde2f89348215c2a7'),
  @('english', 'en', 'a7056f505a4a8ca72d8b5fb1440071d6f1a35739')
)
New-Item -ItemType Directory -Force "$Work\dl\cc", "$Work\configs" | Out-Null
Invoke-WebRequest 'https://creativecommons.org/licenses/by/4.0/legalcode.txt' -OutFile "$Work\dl\cc\legalcode.txt"
foreach ($j in $jobs) {
  $v, $l, $rev = $j
  hf download $repo --revision $rev --include "languages/$v/*" --local-dir "$Work\dl\rev-$l"
  # The configs name the downloaded weights by absolute path.
  (Get-Content "$here\configs\free_$v.yaml" -Raw -Encoding utf8).Replace('{work}', $Work.Replace('\', '/')) |
    Set-Content "$Work\configs\free_$v.yaml" -Encoding utf8
  $src = "$repo, languages/$v, revision $rev (CC BY 4.0)"
  & $Python -I "$here\scripts\export_onnx.py" --variant $v --config "$Work\configs\free_$v.yaml" `
    --emb-dir "$Work\dl\rev-$l\languages\$v\embeddings" --out "$Work\onnx\free_$l" --voices $voices `
    --voice-f16 --lang $l --source $src --voice-meta "$here\configs\voices.json"
  & $Python -I "$here\scripts\quantize.py" int8 "$Work\onnx\free_$l\flow_lm.onnx" "$Work\onnx\free_$l\flow_lm_int8.onnx"
}
& $Python -I "$here\scripts\make_packages.py" $Work
