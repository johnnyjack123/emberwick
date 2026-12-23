# Erzeugt das App-Symbol (apps/pilotlight/res/pilotlight.ico) und die Paket-Logos (packaging/Assets/*.png)
# aus einer Vorlage: ein Ring mit Farbverlauf (Blau -> Violett -> Rosa) und ein Funkeln in der Mitte.
# Die Ergebnisse liegen im Repo; das Skript ist nur nötig, wenn sich das Motiv ändert.
#
# Aufruf: powershell -ExecutionPolicy Bypass -File packaging\tools\make-icons.ps1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$repo = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$icoPath = Join-Path $repo 'apps\pilotlight\res\pilotlight.ico'
$assets = Join-Path $repo 'packaging\Assets'
New-Item -ItemType Directory -Force (Split-Path $icoPath) | Out-Null
New-Item -ItemType Directory -Force $assets | Out-Null

function New-Glyph([int]$size, [double]$scale) {
    $bmp = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    # The glyph occupies `scale` of the canvas, centred (logos need padding, icons do not).
    $box = $size * $scale
    $off = ($size - $box) / 2.0
    # Thicker strokes at small sizes keep the ring legible in the tray.
    $strokeRatio = if ($size -le 24) { 0.16 } elseif ($size -le 48) { 0.13 } else { 0.11 }
    $stroke = [Math]::Max(1.6, $box * $strokeRatio)
    $margin = $box * 0.06 + $stroke / 2.0

    $rect = New-Object System.Drawing.RectangleF(($off + $margin), ($off + $margin), ($box - 2 * $margin), ($box - 2 * $margin))
    $gradRect = New-Object System.Drawing.RectangleF($off, $off, $box, $box)
    $brush = New-Object System.Drawing.Drawing2D.LinearGradientBrush($gradRect, [System.Drawing.Color]::Black, [System.Drawing.Color]::Black, 45.0)
    $blend = New-Object System.Drawing.Drawing2D.ColorBlend(3)
    $blend.Colors = @(
        [System.Drawing.Color]::FromArgb(255, 66, 133, 244),   # blue
        [System.Drawing.Color]::FromArgb(255, 155, 114, 203),  # violet
        [System.Drawing.Color]::FromArgb(255, 217, 101, 112)   # rose
    )
    $blend.Positions = @(0.0, 0.5, 1.0)
    $brush.InterpolationColors = $blend

    $pen = New-Object System.Drawing.Pen($brush, [single]$stroke)
    $g.DrawEllipse($pen, $rect)

    # Four-pointed sparkle with concave sides, centred in the ring.
    $cx = $size / 2.0
    $cy = $size / 2.0
    $r = $box * $(if ($size -le 24) { 0.24 } else { 0.21 })
    $k = $r * 0.12
    $top = New-Object System.Drawing.PointF($cx, ($cy - $r))
    $right = New-Object System.Drawing.PointF(($cx + $r), $cy)
    $bottom = New-Object System.Drawing.PointF($cx, ($cy + $r))
    $left = New-Object System.Drawing.PointF(($cx - $r), $cy)
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $path.AddBezier($top, (New-Object System.Drawing.PointF(($cx + $k), ($cy - $k))), (New-Object System.Drawing.PointF(($cx + $k), ($cy - $k))), $right)
    $path.AddBezier($right, (New-Object System.Drawing.PointF(($cx + $k), ($cy + $k))), (New-Object System.Drawing.PointF(($cx + $k), ($cy + $k))), $bottom)
    $path.AddBezier($bottom, (New-Object System.Drawing.PointF(($cx - $k), ($cy + $k))), (New-Object System.Drawing.PointF(($cx - $k), ($cy + $k))), $left)
    $path.AddBezier($left, (New-Object System.Drawing.PointF(($cx - $k), ($cy - $k))), (New-Object System.Drawing.PointF(($cx - $k), ($cy - $k))), $top)
    $path.CloseFigure()
    $g.FillPath($brush, $path)

    $path.Dispose(); $pen.Dispose(); $brush.Dispose(); $g.Dispose()
    return $bmp
}

function Get-PngBytes($bmp) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bytes = $ms.ToArray()
    $ms.Dispose()
    return ,$bytes
}

# 32-bit DIB frame as stored in .ico files: BITMAPINFOHEADER with doubled height,
# bottom-up BGRA rows, then an all-zero AND mask (transparency comes from alpha).
function Get-DibBytes($bmp) {
    $s = $bmp.Width
    $rect = New-Object System.Drawing.Rectangle(0, 0, $s, $s)
    $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $pixels = New-Object byte[] ($data.Stride * $s)
    [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $pixels, 0, $pixels.Length)
    $bmp.UnlockBits($data)
    $maskStride = [int]([Math]::Ceiling($s / 32.0) * 4)
    $ms = New-Object System.IO.MemoryStream
    $w = New-Object System.IO.BinaryWriter($ms)
    $w.Write([UInt32]40); $w.Write([Int32]$s); $w.Write([Int32]($s * 2))
    $w.Write([UInt16]1); $w.Write([UInt16]32); $w.Write([UInt32]0)
    $w.Write([UInt32]($s * $s * 4 + $maskStride * $s))
    $w.Write([Int32]0); $w.Write([Int32]0); $w.Write([UInt32]0); $w.Write([UInt32]0)
    for ($y = $s - 1; $y -ge 0; $y--) { $w.Write($pixels, $y * $data.Stride, $s * 4) }
    $w.Write((New-Object byte[] ($maskStride * $s)))
    $w.Flush()
    $bytes = $ms.ToArray()
    $w.Dispose()
    return ,$bytes
}

# --- .ico: DIB frames for the small sizes (readable by every API), PNG for 256 px ---
$sizes = @(16, 20, 24, 32, 40, 48, 64, 256)
$frames = @()
foreach ($s in $sizes) {
    $bmp = New-Glyph $s 1.0
    if ($s -ge 256) { $frames += ,(Get-PngBytes $bmp) } else { $frames += ,(Get-DibBytes $bmp) }
    $bmp.Dispose()
}
$out = New-Object System.IO.MemoryStream
$w = New-Object System.IO.BinaryWriter($out)
$w.Write([UInt16]0); $w.Write([UInt16]1); $w.Write([UInt16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $s = $sizes[$i]
    $dim = if ($s -ge 256) { 0 } else { $s }
    $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([UInt16]1); $w.Write([UInt16]32)
    $w.Write([UInt32]$frames[$i].Length); $w.Write([UInt32]$offset)
    $offset += $frames[$i].Length
}
foreach ($f in $frames) { $w.Write($f) }
$w.Flush()
[System.IO.File]::WriteAllBytes($icoPath, $out.ToArray())
$w.Dispose()
Write-Host "Symbol: $icoPath"

# --- package logos (the shell adds its own plate, so leave some padding) ---
$logos = @{ 'Square44x44Logo.png' = @(44, 0.9); 'Square150x150Logo.png' = @(150, 0.62); 'StoreLogo.png' = @(50, 0.9) }
foreach ($name in $logos.Keys) {
    $bmp = New-Glyph $logos[$name][0] $logos[$name][1]
    $bmp.Save((Join-Path $assets $name), [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    Write-Host "Logo: $name"
}
