<#
.SYNOPSIS
  Renders synthetic OCR test images (UI panels, full-screen mocks, clean scan pages)
  with exact line- and word-level ground truth.

.DESCRIPTION
  Every word is drawn individually with StringFormat.GenericTypographic, so its box is
  known exactly instead of being estimated after the fact. Output per image:
    testdata/<set>/<name>.png   24 bpp, opaque
    testdata/<set>/<name>.json  {"image","width","height","lines":[{"text","quad","words":[{"text","quad"}]}]}
  Quads are clockwise tl,tr,br,bl in image pixels. Horizontal extent = advance width
  (MeasureString, GenericTypographic) widened to the rendered ink where hinting draws past
  it; vertical extent = y_draw .. y_draw + Font.GetHeight (line spacing), likewise widened
  when a descender is hinted below it. Words share the vertical extent of their line.

  Rendering is deterministic (fixed-seed System.Random) so ground truth stays stable
  between runs. This file is ASCII only on purpose: Windows PowerShell 5.1 reads scripts
  without BOM as ANSI, so all German text lives in corpus_de.txt (UTF-8).

.EXAMPLE
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\gen-testdata.ps1
#>
param(
    [string]$OutDir = (Join-Path $PSScriptRoot '..\testdata'),
    [string]$Corpus = (Join-Path $PSScriptRoot 'corpus_de.txt')
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$Inv = [System.Globalization.CultureInfo]::InvariantCulture
$HintClear = [System.Drawing.Text.TextRenderingHint]::ClearTypeGridFit
$HintAA = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
# Unhinted grayscale with fractional advances, close to browser (DirectWrite) and print text.
# AntiAliasGridFit rounds every glyph advance up, which at 11-13 px spreads letters so far
# apart that word gaps look like letter gaps; it is only used for Segoe UI here.
$HintSmooth = [System.Drawing.Text.TextRenderingHint]::AntiAlias

# GenericTypographic has no GDI+ padding, so measured widths match the drawn glyph advances.
$FmtWord = [System.Drawing.StringFormat]::GenericTypographic.Clone()
$FmtSpace = [System.Drawing.StringFormat]::GenericTypographic.Clone()
$FmtSpace.FormatFlags = $FmtSpace.FormatFlags -bor [System.Drawing.StringFormatFlags]::MeasureTrailingSpaces

$script:FontCache = @{}
$script:Substitutions = New-Object System.Collections.ArrayList
$script:BrushCache = @{}

# ---------------------------------------------------------------- corpus

function Read-Corpus([string]$path) {
    $sections = @{}
    $current = $null
    foreach ($raw in [System.IO.File]::ReadAllLines($path, [System.Text.Encoding]::UTF8)) {
        if ($raw -match '^@@\s+(\w+)\s*$') {
            $current = $Matches[1]
            $sections[$current] = New-Object System.Collections.ArrayList
            continue
        }
        if ($null -eq $current -or $raw.Trim().Length -eq 0) { continue }
        # Keep leading spaces: code lines use them for indentation.
        [void]$sections[$current].Add($raw.TrimEnd())
    }
    return $sections
}

$script:Corp = Read-Corpus $Corpus
$script:Cursor = @{}

# Content is picked by per-section cursors that are reset per layout, so the 100 % and
# 150 % variant of a panel show identical text.
function Reset-Picker([int]$offset) {
    $script:Cursor = @{}
    foreach ($k in $script:Corp.Keys) { $script:Cursor[$k] = $offset }
}

function Get-Next([string]$section) {
    $list = $script:Corp[$section]
    $i = $script:Cursor[$section]
    $script:Cursor[$section] = $i + 1
    return [string]$list[$i % $list.Count]
}

function Get-All([string]$section) { return ,([string[]]$script:Corp[$section]) }

function Get-Prose([int]$sentences) {
    $parts = for ($i = 0; $i -lt $sentences; $i++) { Get-Next 'prose' }
    return ($parts -join ' ')
}

# ---------------------------------------------------------------- drawing primitives

function Get-Color([string]$hex) { return [System.Drawing.ColorTranslator]::FromHtml($hex) }

function Get-Brush([string]$hex) {
    if (-not $script:BrushCache.ContainsKey($hex)) {
        $script:BrushCache[$hex] = New-Object System.Drawing.SolidBrush (Get-Color $hex)
    }
    return $script:BrushCache[$hex]
}

function Get-Font([string]$family, [double]$px, [string]$style = 'Regular') {
    $key = "$family|$px|$style"
    if (-not $script:FontCache.ContainsKey($key)) {
        $st = [System.Drawing.FontStyle]$style
        $f = New-Object System.Drawing.Font($family, [single]$px, $st, [System.Drawing.GraphicsUnit]::Pixel)
        # GDI+ silently falls back to Microsoft Sans Serif for missing families.
        if ($f.Name -ne $family) { [void]$script:Substitutions.Add("$family -> $($f.Name)") }
        $script:FontCache[$key] = $f
    }
    return $script:FontCache[$key]
}

function New-Doc([string]$name, [int]$w, [int]$h, [string]$bg) {
    $bmp = New-Object System.Drawing.Bitmap($w, $h, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.PageUnit = [System.Drawing.GraphicsUnit]::Pixel
    $g.Clear((Get-Color $bg))
    return [pscustomobject]@{
        Name = $name; W = $w; H = $h; Bmp = $bmp; G = $g
        Lines = (New-Object System.Collections.ArrayList)
        Hint = $HintClear
    }
}

function Add-Rect($doc, [double]$x, [double]$y, [double]$w, [double]$h, [string]$color) {
    $doc.G.FillRectangle((Get-Brush $color), [single]$x, [single]$y, [single]$w, [single]$h)
}

# With GridFit hinting GDI+ draws small text wider than MeasureString reports (the last
# glyph runs into the following space), and hinted descenders can end 1-2 px below
# Font.GetHeight. A purely typographic box would cut off ink and the next word would
# visually touch it. We therefore render each word once into a scratch bitmap and take the
# union of the typographic box and the actual ink extent.
Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

public static class InkMeasure {
    // Returns {left, rightExclusive, top, bottomExclusive} of the pixels darker than the
    // threshold on a white scratch bitmap, or all -1 when nothing was drawn.
    public static int[] Extent(Bitmap bmp, int threshold) {
        var rect = new Rectangle(0, 0, bmp.Width, bmp.Height);
        var data = bmp.LockBits(rect, ImageLockMode.ReadOnly, PixelFormat.Format24bppRgb);
        try {
            int stride = data.Stride;
            var buf = new byte[stride * bmp.Height];
            Marshal.Copy(data.Scan0, buf, 0, buf.Length);
            int left = int.MaxValue, right = -1, top = int.MaxValue, bottom = -1;
            for (int y = 0; y < bmp.Height; y++) {
                int row = y * stride;
                for (int x = 0; x < bmp.Width; x++) {
                    int i = row + x * 3;
                    if (buf[i] < threshold || buf[i + 1] < threshold || buf[i + 2] < threshold) {
                        if (x < left) left = x;
                        if (x > right) right = x;
                        if (y < top) top = y;
                        if (y > bottom) bottom = y;
                    }
                }
            }
            return right < 0 ? new int[] { -1, -1, -1, -1 } : new int[] { left, right + 1, top, bottom + 1 };
        } finally {
            bmp.UnlockBits(data);
        }
    }
}
'@

# Ordinal keys: PowerShell hashtables ignore case, which would hand "der" metrics to "Der".
$script:MetricCache = New-Object 'System.Collections.Generic.Dictionary[string,object]' ([System.StringComparer]::Ordinal)

# Returns @(advance, left, top, bottom) of the word box relative to the draw origin:
# advance >= typographic width, left <= 0 (glyph overhang), top <= 0, bottom >= GetHeight.
function Get-WordMetrics($doc, $font, [string]$s) {
    $key = "$($font.Name)|$($font.Size)|$($font.Style)|$($doc.Hint)|$s"
    if ($script:MetricCache.ContainsKey($key)) { return $script:MetricCache[$key] }
    $typo = [double]$doc.G.MeasureString($s, $font, (New-Object System.Drawing.PointF(0, 0)), $FmtWord).Width
    $pad = [int][Math]::Ceiling($font.Size) + 4
    $bw = [int][Math]::Ceiling($typo) + 3 * $pad
    $bh = [int][Math]::Ceiling($font.GetHeight($doc.G)) + 2 * $pad
    $bmp = New-Object System.Drawing.Bitmap($bw, $bh, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.PageUnit = [System.Drawing.GraphicsUnit]::Pixel
    $g.TextRenderingHint = $doc.Hint
    $g.Clear([System.Drawing.Color]::White)
    $g.DrawString($s, $font, [System.Drawing.Brushes]::Black, [single]$pad, [single]$pad, $FmtWord)
    $ext = [InkMeasure]::Extent($bmp, 240)
    $g.Dispose()
    $bmp.Dispose()
    $adv = $typo
    $left = 0.0
    $top = 0.0
    $bottom = [double]$font.GetHeight($doc.G)
    if ($ext[1] -ge 0) {
        $adv = [Math]::Max($typo, [double]($ext[1] - $pad))
        $left = [Math]::Min(0.0, [double]($ext[0] - $pad))
        $top = [Math]::Min(0.0, [double]($ext[2] - $pad))
        $bottom = [Math]::Max($bottom, [double]($ext[3] - $pad))
    }
    $m = @($adv, $left, $top, $bottom)
    $script:MetricCache[$key] = $m
    return $m
}

function Measure-Word($doc, $font, [string]$s) {
    return (Get-WordMetrics $doc $font $s)[0]
}

function Measure-Space($doc, $font) {
    return [double]$doc.G.MeasureString(' ', $font, (New-Object System.Drawing.PointF(0, 0)), $FmtSpace).Width
}

function Get-LineHeight($doc, $font) { return [double]$font.GetHeight($doc.G) }

# Width of a single-spaced line as Add-TextLine would draw it.
function Measure-Line($doc, $font, [string]$text) {
    $doc.G.TextRenderingHint = $doc.Hint
    $words = @($text.Trim() -split '\s+' | Where-Object { $_ -ne '' })
    if ($words.Count -eq 0) { return 0.0 }
    $sum = 0.0
    foreach ($w in $words) { $sum += Measure-Word $doc $font $w }
    return $sum + (Measure-Space $doc $font) * ($words.Count - 1)
}

# Drops trailing words until the text fits; UI elements truncate rather than wrap.
function Get-FittingText($doc, $font, [string]$text, [double]$maxW) {
    $words = @($text.Trim() -split '\s+' | Where-Object { $_ -ne '' })
    for ($n = $words.Count; $n -ge 1; $n--) {
        $t = ($words[0..($n - 1)] -join ' ')
        if ((Measure-Line $doc $font $t) -le $maxW) { return $t }
    }
    return ''
}

function Test-Overlap($doc, [double]$x0, [double]$y0, [double]$x1, [double]$y1) {
    foreach ($l in $doc.Lines) {
        if ($x0 -lt $l.X1 -and $l.X0 -lt $x1 -and $y0 -lt $l.Y1 -and $l.Y0 -lt $y1) { return $l.Text }
    }
    return $null
}

# Draws one GT line word by word. Returns the right edge, or $null if it would leave the
# image (callers treat that as "does not fit" and skip the element).
# -Justify stretches inter-word gaps to the given width (print-like pages).
# -KeepIndent turns leading spaces into an x offset (code), they are not part of the GT text.
function Add-TextLine($doc, $font, [string]$color, [double]$x, [double]$y, [string]$text,
                      [double]$Justify = 0, [switch]$KeepIndent, [switch]$AlignRight) {
    $g = $doc.G
    $g.TextRenderingHint = $doc.Hint
    $words = @($text.Trim() -split '\s+' | Where-Object { $_ -ne '' })
    if ($words.Count -eq 0) { return $null }
    $sp = Measure-Space $doc $font
    if ($KeepIndent) { $x += ($text.Length - $text.TrimStart().Length) * $sp }
    $metrics = @(foreach ($w in $words) { , (Get-WordMetrics $doc $font $w) })
    $sum = 0.0
    foreach ($m in $metrics) { $sum += $m[0] }
    $gap = $sp
    if ($Justify -gt 0 -and $words.Count -gt 1) { $gap = ($Justify - $sum) / ($words.Count - 1) }
    $total = $sum + $gap * ($words.Count - 1)
    if ($AlignRight) { $x -= $total }
    # Whole-pixel origins: GridFit output depends on the sub-pixel phase, and the scratch
    # measurement in Get-WordMetrics was taken at an integer origin.
    $origins = New-Object 'double[]' $words.Count
    $cx = $x
    for ($i = 0; $i -lt $words.Count; $i++) {
        $origins[$i] = [Math]::Round($cx)
        $cx += $metrics[$i][0] + $gap
    }
    $x0 = $origins[0] + $metrics[0][1]
    $x1 = $origins[$words.Count - 1] + $metrics[$words.Count - 1][0]
    $y = [Math]::Round($y)
    $top = 0.0
    $bottom = Get-LineHeight $doc $font
    foreach ($m in $metrics) {
        $top = [Math]::Min($top, $m[2])
        $bottom = [Math]::Max($bottom, $m[3])
    }
    $y0 = $y + $top
    $y1 = $y + $bottom
    if ($x0 -lt 0 -or $y0 -lt 0 -or $x1 -gt $doc.W -or $y1 -gt $doc.H) {
        Write-Warning "$($doc.Name): skipped (outside image) '$text'"
        return $null
    }
    $hit = Test-Overlap $doc $x0 $y0 $x1 $y1
    if ($null -ne $hit) { throw "$($doc.Name): GT line '$text' overlaps '$hit'" }

    $brush = Get-Brush $color
    $wordObjs = New-Object System.Collections.ArrayList
    for ($i = 0; $i -lt $words.Count; $i++) {
        $ox = $origins[$i]
        $g.DrawString($words[$i], $font, $brush, [single]$ox, [single]$y, $FmtWord)
        [void]$wordObjs.Add([pscustomobject]@{ Text = $words[$i]; X0 = $ox + $metrics[$i][1]; X1 = $ox + $metrics[$i][0] })
    }
    [void]$doc.Lines.Add([pscustomobject]@{
        Text = ($words -join ' '); X0 = $x0; Y0 = $y0; X1 = $x1; Y1 = $y1; Words = $wordObjs
    })
    return $x1
}

# Greedy word wrap. Returns the y below the last drawn row; stops before $yMax.
function Add-Paragraph($doc, $font, [string]$color, [double]$x, [double]$y, [double]$maxW,
                       [string]$text, [double]$advance, [double]$yMax, [switch]$Justify) {
    $doc.G.TextRenderingHint = $doc.Hint
    $sp = Measure-Space $doc $font
    $h = Get-LineHeight $doc $font
    $rows = New-Object System.Collections.ArrayList
    $cur = New-Object System.Collections.ArrayList
    $curW = 0.0
    foreach ($w in @($text -split '\s+' | Where-Object { $_ -ne '' })) {
        $ww = Measure-Word $doc $font $w
        if ($cur.Count -gt 0 -and ($curW + $sp + $ww) -gt $maxW) {
            [void]$rows.Add(($cur -join ' '))
            $cur = New-Object System.Collections.ArrayList
            $curW = 0.0
        }
        if ($cur.Count -gt 0) { $curW += $sp }
        $curW += $ww
        [void]$cur.Add($w)
    }
    if ($cur.Count -gt 0) { [void]$rows.Add(($cur -join ' ')) }
    for ($i = 0; $i -lt $rows.Count; $i++) {
        if ($y + $h -gt $yMax) { break }
        $jw = 0
        if ($Justify -and $i -lt $rows.Count - 1) { $jw = $maxW }
        [void](Add-TextLine $doc $font $color $x $y $rows[$i] -Justify $jw)
        $y += $advance
    }
    return $y
}

# ---------------------------------------------------------------- output

function Format-Num([double]$v) { return [Math]::Round($v, 2).ToString('0.##', $Inv) }

function ConvertTo-JsonText([string]$s) {
    $e = $s.Replace('\', '\\').Replace('"', '\"').Replace("`t", '\t').Replace("`r", '\r').Replace("`n", '\n')
    return '"' + $e + '"'
}

function Format-Quad([double]$x0, [double]$y0, [double]$x1, [double]$y1) {
    $a = Format-Num $x0; $b = Format-Num $y0; $c = Format-Num $x1; $d = Format-Num $y1
    return "[[$a,$b],[$c,$b],[$c,$d],[$a,$d]]"
}

function Save-Doc($doc, [string]$dir) {
    if (-not (Test-Path $dir)) { [void](New-Item -ItemType Directory -Force $dir) }
    $png = Join-Path $dir "$($doc.Name).png"
    $doc.Bmp.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)

    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append('{"image":' + (ConvertTo-JsonText "$($doc.Name).png"))
    [void]$sb.Append(',"width":' + $doc.W + ',"height":' + $doc.H + ',"lines":[')
    $first = $true
    $wordCount = 0
    foreach ($l in $doc.Lines) {
        if (-not $first) { [void]$sb.Append(',') }
        $first = $false
        [void]$sb.Append("`n" + '{"text":' + (ConvertTo-JsonText $l.Text))
        [void]$sb.Append(',"quad":' + (Format-Quad $l.X0 $l.Y0 $l.X1 $l.Y1) + ',"words":[')
        $wf = $true
        foreach ($w in $l.Words) {
            if (-not $wf) { [void]$sb.Append(',') }
            $wf = $false
            [void]$sb.Append('{"text":' + (ConvertTo-JsonText $w.Text) + ',"quad":' + (Format-Quad $w.X0 $l.Y0 $w.X1 $l.Y1) + '}')
            $wordCount++
        }
        [void]$sb.Append(']}')
    }
    [void]$sb.Append("`n]}`n")
    $json = Join-Path $dir "$($doc.Name).json"
    [System.IO.File]::WriteAllText($json, $sb.ToString(), (New-Object System.Text.UTF8Encoding $false))
    $doc.G.Dispose()
    $doc.Bmp.Dispose()
    Write-Host ("{0,-28} {1,5}x{2,-5} lines={3,4} words={4,5}" -f "$($doc.Name)", $doc.W, $doc.H, $doc.Lines.Count, $wordCount)
}

# ---------------------------------------------------------------- UI panels (ui100 / ui150)

$Light = @{ Bg = '#F3F3F3'; Card = '#FFFFFF'; Side = '#EBEBEB'; Sel = '#E0E0E0'; Text = '#1B1B1B'
            Sub = '#5D5D5D'; Accent = '#005FB8'; OnAccent = '#FFFFFF'; Link = '#005FB8'; Line = '#D6D6D6' }
$Dark = @{ Bg = '#202020'; Card = '#2B2B2B'; Side = '#1C1C1C'; Sel = '#3A3A3A'; Text = '#F0F0F0'
           Sub = '#BDBDBD'; Accent = '#4CC2FF'; OnAccent = '#000000'; Link = '#60CDFF'; Line = '#3D3D3D' }

# Windows 11 settings page look: sidebar navigation, cards with label/value rows, buttons.
function Build-Settings($doc, [double]$s, $t, [string]$fam) {
    $fTitle = Get-Font $fam (12 * $s)
    $fNav = Get-Font $fam (14 * $s)
    $fHead = Get-Font "$fam Semibold" (20 * $s)
    $fSub = Get-Font "$fam Semibold" (16 * $s)
    $fLabel = Get-Font $fam (14 * $s)
    $fHint = Get-Font $fam (11 * $s)
    $fVal = Get-Font $fam (12 * $s)
    $fBtn = Get-Font $fam (13 * $s)

    [void](Add-TextLine $doc $fTitle $t.Text (16 * $s) (10 * $s) 'Einstellungen')
    Add-Rect $doc 0 (40 * $s) (290 * $s) ($doc.H - 40 * $s) $t.Side
    $y = 60 * $s
    for ($i = 0; $i -lt 12; $i++) {
        if ($i -eq 1) {
            Add-Rect $doc (8 * $s) ($y - 6 * $s) (270 * $s) (32 * $s) $t.Sel
            Add-Rect $doc (8 * $s) ($y + 2 * $s) (3 * $s) (16 * $s) $t.Accent
        }
        [void](Add-TextLine $doc $fNav $t.Text (24 * $s) $y (Get-Next 'nav'))
        $y += 40 * $s
    }

    $x = 320 * $s
    $cardW = $doc.W - $x - 30 * $s
    [void](Add-TextLine $doc $fHead $t.Text $x (56 * $s) (Get-Next 'heading'))
    $y = 104 * $s
    for ($r = 0; $r -lt 5; $r++) {
        Add-Rect $doc $x $y $cardW (66 * $s) $t.Card
        $label = Get-Next 'label'
        [void](Add-TextLine $doc $fLabel $t.Text ($x + 18 * $s) ($y + 12 * $s) $label)
        $hint = Get-FittingText $doc $fHint (Get-Next 'hint') ($cardW * 0.62)
        [void](Add-TextLine $doc $fHint $t.Sub ($x + 18 * $s) ($y + 36 * $s) $hint)
        [void](Add-TextLine $doc $fVal $t.Text ($x + $cardW - 20 * $s) ($y + 24 * $s) (Get-Next 'value') -AlignRight)
        $y += 72 * $s
    }
    $y += 14 * $s
    [void](Add-TextLine $doc $fSub $t.Text $x $y (Get-Next 'heading'))
    $y += 34 * $s
    $y = Add-Paragraph $doc $fVal $t.Text $x $y ($cardW - 40 * $s) (Get-Prose 3) (20 * $s) ($doc.H - 100 * $s)
    [void](Add-TextLine $doc $fVal $t.Link $x ($y + 4 * $s) (Get-Next 'link'))

    $by = $doc.H - 64 * $s
    $b1 = Get-Next 'button'
    $b2 = Get-Next 'button'
    $w1 = (Measure-Line $doc $fBtn $b1) + 48 * $s
    $w2 = (Measure-Line $doc $fBtn $b2) + 48 * $s
    $bx2 = $doc.W - 30 * $s - $w2
    $bx1 = $bx2 - 12 * $s - $w1
    Add-Rect $doc $bx1 $by $w1 (34 * $s) $t.Accent
    [void](Add-TextLine $doc $fBtn $t.OnAccent ($bx1 + 24 * $s) ($by + 8 * $s) $b1)
    Add-Rect $doc $bx2 $by $w2 (34 * $s) $t.Line
    Add-Rect $doc ($bx2 + 1 * $s) ($by + 1 * $s) ($w2 - 2 * $s) (32 * $s) $t.Card
    [void](Add-TextLine $doc $fBtn $t.Text ($bx2 + 24 * $s) ($by + 8 * $s) $b2)
}

# Mail client: menu bar, folder list, message list with right-aligned dates, reading pane.
function Build-Mail($doc, [double]$s, $t, [string]$fam) {
    $fMenu = Get-Font $fam (12 * $s)
    $fFolder = Get-Font $fam (13 * $s)
    $fFrom = Get-Font "$fam Semibold" (14 * $s)
    $fSubj = Get-Font $fam (12 * $s)
    $fTime = Get-Font $fam (11 * $s)
    $fHead = Get-Font "$fam Semibold" (16 * $s)
    $fBody = Get-Font $fam (13 * $s)

    $x = 12 * $s
    foreach ($m in @('Datei', 'Bearbeiten', 'Ansicht', 'Extras', 'Hilfe')) {
        $x = (Add-TextLine $doc $fMenu $t.Text $x (8 * $s) $m) + 22 * $s
    }
    Add-Rect $doc 0 (32 * $s) $doc.W (1 * $s) $t.Line
    Add-Rect $doc 0 (33 * $s) (200 * $s) ($doc.H - 33 * $s) $t.Side
    $y = 50 * $s
    foreach ($f in (Get-All 'folders')) {
        [void](Add-TextLine $doc $fFolder $t.Text (18 * $s) $y $f)
        $y += 34 * $s
    }

    $lx = 214 * $s
    $lw = 400 * $s
    $y = 46 * $s
    for ($i = 0; $i -lt 10; $i++) {
        if ($y + 70 * $s -gt $doc.H) { break }
        $parts = (Get-Next 'mail') -split '\s*\|\s*'
        if ($i -eq 0) { Add-Rect $doc ($lx - 6 * $s) ($y - 6 * $s) ($lw + 12 * $s) (66 * $s) $t.Sel }
        $timeX = $lx + $lw
        $tw = Measure-Line $doc $fTime $parts[2]
        $from = Get-FittingText $doc $fFrom $parts[0] ($lw - $tw - 20 * $s)
        [void](Add-TextLine $doc $fFrom $t.Text $lx $y $from)
        [void](Add-TextLine $doc $fTime $t.Sub $timeX ($y + 2 * $s) $parts[2] -AlignRight)
        $subj = Get-FittingText $doc $fSubj $parts[1] $lw
        [void](Add-TextLine $doc $fSubj $t.Sub $lx ($y + 26 * $s) $subj)
        $y += 72 * $s
    }

    $px = 640 * $s
    $pw = $doc.W - $px - 30 * $s
    $y = 52 * $s
    $y = Add-Paragraph $doc $fHead $t.Text $px $y $pw (Get-Next 'heading') (26 * $s) $doc.H
    $y += 6 * $s
    for ($p = 0; $p -lt 4; $p++) {
        $y = Add-Paragraph $doc $fBody $t.Text $px $y $pw (Get-Prose 3) (21 * $s) ($doc.H - 60 * $s)
        $y += 12 * $s
    }
    if ($y + 30 * $s -lt $doc.H) { [void](Add-TextLine $doc $fBody $t.Link $px $y (Get-Next 'link')) }
}

# Web shop with a product grid, red prices and green buttons; Arial, grayscale AA.
function Build-Shop($doc, [double]$s, $t, [string]$fam) {
    $fNav = Get-Font $fam (13 * $s)
    $fHead = Get-Font $fam (16 * $s) 'Bold'
    $fName = Get-Font $fam (14 * $s)
    $fPrice = Get-Font $fam (16 * $s) 'Bold'
    $fBtn = Get-Font $fam (13 * $s)
    $fFoot = Get-Font $fam (11 * $s)

    Add-Rect $doc 0 0 $doc.W (44 * $s) '#F5F5F5'
    $x = 20 * $s
    foreach ($n in (Get-All 'shopnav')) {
        $x = (Add-TextLine $doc $fNav '#1A1A1A' $x (13 * $s) $n) + 28 * $s
    }
    [void](Add-TextLine $doc $fHead '#1A1A1A' (20 * $s) (64 * $s) (Get-Next 'heading'))

    $colW = 560 * $s
    for ($i = 0; $i -lt 8; $i++) {
        $col = $i % 2
        $row = [Math]::Floor($i / 2)
        $cx = 20 * $s + $col * ($colW + 40 * $s)
        $cy = 104 * $s + $row * (150 * $s)
        if ($cy + 140 * $s -gt $doc.H - 40 * $s) { break }
        Add-Rect $doc $cx $cy (100 * $s) (100 * $s) '#E8EEF4'
        $parts = (Get-Next 'shop') -split '\s*\|\s*'
        $name = Get-FittingText $doc $fName $parts[0] ($colW - 130 * $s)
        [void](Add-TextLine $doc $fName '#1A1A1A' ($cx + 116 * $s) ($cy + 4 * $s) $name)
        [void](Add-TextLine $doc $fPrice '#B12704' ($cx + 116 * $s) ($cy + 32 * $s) $parts[1])
        $b = Get-Next 'button'
        $bw = (Measure-Line $doc $fBtn $b) + 32 * $s
        Add-Rect $doc ($cx + 116 * $s) ($cy + 66 * $s) $bw (30 * $s) '#1E7B34'
        [void](Add-TextLine $doc $fBtn '#FFFFFF' ($cx + 132 * $s) ($cy + 73 * $s) $b)
    }
    $x = 20 * $s
    foreach ($n in (Get-All 'footer')) {
        $x = (Add-TextLine $doc $fFoot '#0B57D0' $x ($doc.H - 26 * $s) $n) + 26 * $s
    }
}

# Code editor: tab strip, gutter with line numbers, syntax colors, terminal, status bar.
function Build-Code($doc, [double]$s, $t, [string]$fam) {
    $fTab = Get-Font 'Segoe UI' (12 * $s)
    $fCode = Get-Font $fam (13 * $s)
    $fTerm = Get-Font $fam (12 * $s)
    $fStat = Get-Font 'Segoe UI' (11 * $s)

    Add-Rect $doc 0 0 $doc.W (34 * $s) '#181818'
    $x = 0
    for ($i = 0; $i -lt 4; $i++) {
        $name = Get-Next 'tabs'
        $w = (Measure-Line $doc $fTab $name) + 40 * $s
        if ($i -eq 0) { Add-Rect $doc $x 0 $w (34 * $s) '#1E1E1E' }
        [void](Add-TextLine $doc $fTab '#CCCCCC' ($x + 20 * $s) (9 * $s) $name)
        $x += $w + 1 * $s
    }

    $y = 46 * $s
    $lh = 20 * $s
    for ($n = 1; $n -le 17; $n++) {
        $line = Get-Next 'code'
        [void](Add-TextLine $doc $fCode '#858585' (44 * $s) $y "$n" -AlignRight)
        $color = '#D4D4D4'
        if ($line.TrimStart().StartsWith('//')) { $color = '#6A9955' }
        elseif ($line.TrimStart().StartsWith('fn ') -or $line.TrimStart().StartsWith('def ') -or $line.TrimStart().StartsWith('use ')) { $color = '#569CD6' }
        [void](Add-TextLine $doc $fCode $color (64 * $s) $y $line -KeepIndent)
        $y += $lh
    }

    $ty = $y + 20 * $s
    Add-Rect $doc 0 ($ty - 8 * $s) $doc.W (1 * $s) '#3C3C3C'
    $y = $ty
    while ($y + 22 * $s -lt $doc.H - 34 * $s) {
        $line = Get-Next 'terminal'
        [void](Add-TextLine $doc $fTerm '#CCCCCC' (16 * $s) $y $line -KeepIndent)
        $y += 18 * $s
    }

    Add-Rect $doc 0 ($doc.H - 24 * $s) $doc.W (24 * $s) '#007ACC'
    $x = 12 * $s
    for ($i = 0; $i -lt 6; $i++) {
        $x = (Add-TextLine $doc $fStat '#FFFFFF' $x ($doc.H - 20 * $s) (Get-Next 'status')) + 24 * $s
    }
}

# Dense file list (Explorer details view) at the smallest UI size.
function Build-Files($doc, [double]$s, $t, [string]$fam) {
    $f = Get-Font $fam (11 * $s)
    $fHead = Get-Font $fam (12 * $s)
    $cols = @(16, 380, 560, 790)
    $heads = Get-All 'filehead'
    for ($i = 0; $i -lt 4; $i++) {
        [void](Add-TextLine $doc $fHead $t.Sub ($cols[$i] * $s) (12 * $s) $heads[$i])
    }
    Add-Rect $doc 0 (36 * $s) $doc.W (1 * $s) $t.Line
    $y = 46 * $s
    for ($r = 0; $r -lt 40; $r++) {
        if ($y + 20 * $s -gt $doc.H - 10 * $s) { break }
        if ($r -eq 3) { Add-Rect $doc 0 ($y - 3 * $s) $doc.W (22 * $s) '#CCE8FF' }
        $cells = (Get-Next 'files') -split '\s*\|\s*'
        for ($i = 0; $i -lt $cells.Count; $i++) {
            if ($cells[$i] -eq '') { continue }
            $maxW = 340 * $s
            if ($i -lt 3) { $maxW = ($cols[$i + 1] - $cols[$i] - 16) * $s }
            $txt = Get-FittingText $doc $f $cells[$i] $maxW
            $color = $t.Text
            if ($i -gt 0) { $color = $t.Sub }
            [void](Add-TextLine $doc $f $color ($cols[$i] * $s) $y $txt)
        }
        $y += 22 * $s
    }
}

# News article page: heading, byline, body paragraphs, link box at the side.
function Build-News($doc, [double]$s, $t, [string]$fam) {
    $fHead = Get-Font $fam (16 * $s) 'Bold'
    $fBy = Get-Font $fam (11 * $s)
    $fBody = Get-Font $fam (14 * $s)
    $fSmall = Get-Font $fam (13 * $s)
    $fLink = Get-Font $fam (12 * $s)

    $x = 40 * $s
    $w = 720 * $s
    $y = 30 * $s
    $y = Add-Paragraph $doc $fHead $t.Text $x $y $w (Get-Next 'title') (24 * $s) $doc.H
    [void](Add-TextLine $doc $fBy $t.Sub $x ($y + 2 * $s) (Get-Next 'byline'))
    $y += 32 * $s
    for ($p = 0; $p -lt 20; $p++) {
        $font = $fBody
        $adv = 22 * $s
        if ($p % 2 -eq 1) { $font = $fSmall; $adv = 20 * $s }
        $y = Add-Paragraph $doc $font $t.Text $x $y $w (Get-Prose 3) $adv ($doc.H - 30 * $s)
        $y += 14 * $s
        if ($y -gt $doc.H - 60 * $s) { break }
    }

    $bx = 800 * $s
    $bw = $doc.W - $bx - 30 * $s
    Add-Rect $doc $bx (30 * $s) $bw (300 * $s) $t.Card
    [void](Add-TextLine $doc $fHead $t.Text ($bx + 16 * $s) (44 * $s) (Get-Next 'faq'))
    $y = 80 * $s
    for ($i = 0; $i -lt 8; $i++) {
        $txt = Get-FittingText $doc $fLink (Get-Next 'heading') ($bw - 32 * $s)
        [void](Add-TextLine $doc $fLink $t.Link ($bx + 16 * $s) $y $txt)
        $y += 28 * $s
    }
}

$Panels = @(
    @{ Name = 'settings_light_segoe'; Build = 'Build-Settings'; Theme = $Light; Font = 'Segoe UI'; Hint = $HintClear; Bg = '#F3F3F3' },
    @{ Name = 'mail_dark_segoe'; Build = 'Build-Mail'; Theme = $Dark; Font = 'Segoe UI'; Hint = $HintAA; Bg = '#202020' },
    @{ Name = 'shop_light_arial'; Build = 'Build-Shop'; Theme = $Light; Font = 'Arial'; Hint = $HintSmooth; Bg = '#FFFFFF' },
    @{ Name = 'code_dark_consolas'; Build = 'Build-Code'; Theme = $Dark; Font = 'Consolas'; Hint = $HintClear; Bg = '#1E1E1E' },
    @{ Name = 'files_light_segoe11'; Build = 'Build-Files'; Theme = $Light; Font = 'Segoe UI'; Hint = $HintClear; Bg = '#FFFFFF' },
    @{ Name = 'news_dark_arial'; Build = 'Build-News'; Theme = $Dark; Font = 'Arial'; Hint = $HintSmooth; Bg = '#202020' }
)

function Build-UiSet([double]$s, [string]$set) {
    $idx = 0
    foreach ($p in $Panels) {
        Reset-Picker ($idx * 7)
        $doc = New-Doc $p.Name ([int](1200 * $s)) ([int](800 * $s)) $p.Bg
        $doc.Hint = $p.Hint
        & $p.Build $doc $s $p.Theme $p.Font
        Save-Doc $doc (Join-Path $OutDir $set)
        $idx++
    }
}

# ---------------------------------------------------------------- full screen mocks

# A browser window filling a 2560x1600 desktop. At 150 % the same layout is scaled, so
# less content fits, like on a real high-DPI laptop.
function Build-Screen([string]$name, [double]$s, $t, $hint) {
    Reset-Picker 3
    $doc = New-Doc $name 2560 1600 $t.Bg
    $doc.Hint = $hint
    $W = $doc.W
    $H = $doc.H
    $fUi = Get-Font 'Segoe UI' (12 * $s)
    $fUrl = Get-Font 'Segoe UI' (14 * $s)
    $fNav = Get-Font 'Segoe UI' (13 * $s)
    $fHead = Get-Font 'Segoe UI Semibold' (16 * $s)
    $fBody = Get-Font 'Segoe UI' (13 * $s)
    $fBody2 = Get-Font 'Segoe UI' (14 * $s)
    $fSmall = Get-Font 'Segoe UI' (11 * $s)
    $fCode = Get-Font 'Consolas' (12 * $s)
    $fTable = Get-Font 'Arial' (12 * $s)

    # Title bar and tabs.
    Add-Rect $doc 0 0 $W (36 * $s) $t.Side
    [void](Add-TextLine $doc $fUi $t.Text (14 * $s) (10 * $s) (Get-FittingText $doc $fUi (Get-Next 'title') (600 * $s)))
    $x = 680 * $s
    for ($i = 0; $i -lt 5; $i++) {
        $tabW = 250 * $s
        if ($x + $tabW -gt $W - 160 * $s) { break }
        if ($i -eq 0) { Add-Rect $doc $x (4 * $s) $tabW (32 * $s) $t.Bg }
        $title = Get-FittingText $doc $fUi (Get-Next 'title') ($tabW - 24 * $s)
        if ($title -ne '') { [void](Add-TextLine $doc $fUi $t.Text ($x + 12 * $s) (12 * $s) $title) }
        $x += $tabW + 2 * $s
    }
    # Address bar and bookmarks.
    Add-Rect $doc (120 * $s) (42 * $s) ($W - 240 * $s) (30 * $s) $t.Card
    [void](Add-TextLine $doc $fUrl $t.Text (136 * $s) (47 * $s) (Get-Next 'url'))
    $x = 16 * $s
    foreach ($b in (Get-All 'bookmarks')) {
        $x = (Add-TextLine $doc $fSmall $t.Sub $x (82 * $s) $b) + 26 * $s
    }
    Add-Rect $doc 0 (104 * $s) $W (1 * $s) $t.Line

    $top = 120 * $s
    $taskH = 48 * $s
    $bottom = $H - $taskH - 8 * $s

    # Sidebar navigation.
    Add-Rect $doc 0 (105 * $s) (260 * $s) ($bottom - 105 * $s) $t.Side
    $y = $top + 4 * $s
    while ($y + 30 * $s -lt $bottom) {
        [void](Add-TextLine $doc $fNav $t.Text (24 * $s) $y (Get-Next 'nav'))
        $y += 29 * $s
    }

    # Article columns.
    $gap = 36 * $s
    $left = 300 * $s
    $avail = $W - $left - 30 * $s
    $nCols = [Math]::Max(1, [Math]::Floor(($avail + $gap) / (640 * $s + $gap)))
    $colW = ($avail - $gap * ($nCols - 1)) / $nCols
    for ($ci = 0; $ci -lt $nCols; $ci++) {
        $cx = $left + $ci * ($colW + $gap)
        $y = $top + 6 * $s
        $y = Add-Paragraph $doc $fHead $t.Text $cx $y $colW (Get-Next 'heading') (24 * $s) $bottom
        [void](Add-TextLine $doc $fSmall $t.Sub $cx ($y + 1 * $s) 'Aktualisiert am 21.12.2026 um 20:52 Uhr')
        $y += 26 * $s
        $block = 0
        while ($y + 40 * $s -lt $bottom) {
            if ($ci -eq 1 -and $block -eq 1) {
                # Code block in the second column.
                $codeLines = 10
                $bh = $codeLines * 17 * $s + 20 * $s
                if ($y + $bh -ge $bottom) { break }
                Add-Rect $doc $cx $y $colW $bh $t.Card
                $yy = $y + 10 * $s
                for ($k = 0; $k -lt $codeLines; $k++) {
                    $line = Get-Next 'code'
                    $line = (' ' * ($line.Length - $line.TrimStart().Length)) + (Get-FittingText $doc $fCode $line ($colW - 120 * $s))
                    if ($line.Trim() -ne '') { [void](Add-TextLine $doc $fCode $t.Text ($cx + 12 * $s) $yy $line -KeepIndent) }
                    $yy += 17 * $s
                }
                $y += $bh + 16 * $s
            }
            elseif (($ci -eq 2 -or ($nCols -lt 3 -and $ci -eq 0)) -and $block -eq 2) {
                # Small table with one GT line per cell.
                $rows = $script:Corp['table'].Count
                $rh = 24 * $s
                if ($y + $rows * $rh + 10 * $s -ge $bottom) { break }
                $cellX = @(0, ($colW * 0.55), ($colW * 0.76))
                for ($r = 0; $r -lt $rows; $r++) {
                    if ($r -eq 0) { Add-Rect $doc $cx $y $colW $rh $t.Sel }
                    $cells = ($script:Corp['table'][$r]) -split '\s*\|\s*'
                    for ($k = 0; $k -lt 3; $k++) {
                        $maxW = $colW * 0.2
                        if ($k -eq 0) { $maxW = $colW * 0.52 }
                        $txt = Get-FittingText $doc $fTable $cells[$k] $maxW
                        [void](Add-TextLine $doc $fTable $t.Text ($cx + $cellX[$k] + 6 * $s) ($y + 4 * $s) $txt)
                    }
                    Add-Rect $doc $cx ($y + $rh - 1 * $s) $colW (1 * $s) $t.Line
                    $y += $rh
                }
                $y += 16 * $s
            }
            else {
                $font = $fBody
                $adv = 19 * $s
                if (($block + $ci) % 3 -eq 0) { $font = $fBody2; $adv = 20 * $s }
                if ($block % 4 -eq 3) {
                    $y = Add-Paragraph $doc $fHead $t.Text $cx $y $colW (Get-Next 'heading') (24 * $s) $bottom
                    $y += 4 * $s
                }
                $y = Add-Paragraph $doc $font $t.Text $cx $y $colW (Get-Prose 4) $adv $bottom
                if ($block % 3 -eq 1 -and $y + 22 * $s -lt $bottom) {
                    [void](Add-TextLine $doc $fBody $t.Link $cx $y (Get-Next 'link'))
                    $y += $adv
                }
                $y += 12 * $s
            }
            $block++
        }
    }

    # Taskbar with search box and the clock in the corner.
    Add-Rect $doc 0 ($H - $taskH) $W $taskH $t.Side
    Add-Rect $doc (980 * $s) ($H - $taskH + 8 * $s) (300 * $s) (32 * $s) $t.Card
    [void](Add-TextLine $doc $fUi $t.Sub (1020 * $s) ($H - $taskH + 15 * $s) 'Suche')
    [void](Add-TextLine $doc $fUi $t.Text ($W - 16 * $s) ($H - $taskH + 6 * $s) '20:52' -AlignRight)
    [void](Add-TextLine $doc $fUi $t.Text ($W - 16 * $s) ($H - $taskH + 25 * $s) '21.12.2026' -AlignRight)
    Save-Doc $doc (Join-Path $OutDir 'screen')
}

# ---------------------------------------------------------------- scan pages

# Clean printed A4 pages; degradations (rotation, noise, blur, JPEG) are applied later in Rust.
function Build-Page([string]$name, [int]$dpi, [string]$bodyFam, [double]$bodyPt, [string]$headFam,
                    [double]$headPt, [double]$marginCm, [switch]$Justify, [int]$offset) {
    Reset-Picker $offset
    $w = [int][Math]::Round(8.2677 * $dpi)
    $h = [int][Math]::Round(11.6929 * $dpi)
    $doc = New-Doc $name $w $h '#FFFFFF'
    $doc.Bmp.SetResolution($dpi, $dpi)
    $doc.Hint = $HintSmooth
    $px = $dpi / 72.0
    $m = $marginCm / 2.54 * $dpi
    $fBody = Get-Font $bodyFam ($bodyPt * $px)
    $fHead = Get-Font $headFam ($headPt * $px) 'Bold'
    $fSub = Get-Font $headFam (($bodyPt + 1) * $px) 'Bold'
    $fFoot = Get-Font $bodyFam (($bodyPt - 2) * $px)
    $textW = $w - 2 * $m
    $adv = (Get-LineHeight $doc $fBody) * 1.08
    $footY = $h - $m * 0.6
    $yMax = $footY - $adv

    $y = $m
    $y = Add-Paragraph $doc $fHead '#000000' $m $y $textW (Get-Next 'heading') ((Get-LineHeight $doc $fHead) * 1.05) $yMax
    $y += $adv * 0.8
    $p = 0
    while ($y + $adv -lt $yMax) {
        if ($p -gt 0 -and $p % 3 -eq 0) {
            $y += $adv * 0.4
            $y = Add-Paragraph $doc $fSub '#000000' $m $y $textW (Get-Next 'heading') ((Get-LineHeight $doc $fSub) * 1.05) $yMax
            $y += $adv * 0.2
        }
        $y = Add-Paragraph $doc $fBody '#000000' $m $y $textW (Get-Prose 5) $adv $yMax -Justify:$Justify
        $y += $adv * 0.5
        $p++
    }
    $foot = 'Seite 1 von 3'
    $fw = Measure-Line $doc $fFoot $foot
    [void](Add-TextLine $doc $fFoot '#000000' (($w - $fw) / 2) $footY $foot)
    Save-Doc $doc (Join-Path $OutDir 'scan_clean')
}

# ---------------------------------------------------------------- main

$sw = [System.Diagnostics.Stopwatch]::StartNew()
Write-Host "Output: $([System.IO.Path]::GetFullPath($OutDir))"
Build-UiSet 1.0 'ui100'
Build-UiSet 1.5 'ui150'
Build-Screen 'screen100_light' 1.0 $Light $HintClear
Build-Screen 'screen150_dark' 1.5 $Dark $HintSmooth
Build-Page 'scan300_times' 300 'Times New Roman' 11 'Arial' 16 2.5 -Justify -offset 0
Build-Page 'scan200_arial' 200 'Arial' 10 'Arial' 14 2.0 -offset 40
if ($script:Substitutions.Count -gt 0) {
    Write-Warning ("Font substitutions: " + (($script:Substitutions | Select-Object -Unique) -join '; '))
}
Write-Host ("Done in {0:0.0} s" -f $sw.Elapsed.TotalSeconds)
