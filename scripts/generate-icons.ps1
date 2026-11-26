<#
.SYNOPSIS
  Generates the app's placeholder icon set (MSIX tile assets + AppIcon.ico).

.DESCRIPTION
  Draws a simple mark (two opposing arrows on a rounded teal square) with GDI+,
  so no fonts or design tools are needed. Output goes to
  app-windows\Dindufiles.App\Assets. Replace with designed artwork before a
  polished Store launch; file names and sizes must stay the same.
#>
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$out = Join-Path (Split-Path -Parent $PSScriptRoot) 'app-windows\Dindufiles.App\Assets'
New-Item -ItemType Directory -Force $out | Out-Null

$teal = [System.Drawing.Color]::FromArgb(255, 14, 116, 144)

function New-Mark([int]$w, [int]$h, [bool]$plate, [double]$markScale = 0.62, [bool]$light = $false) {
    $bmp = New-Object System.Drawing.Bitmap $w, $h, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.Clear([System.Drawing.Color]::Transparent)
    $s = [Math]::Min($w, $h)
    $cx = $w / 2.0; $cy = $h / 2.0
    if ($plate) {
        $r = $s * 0.22
        $x = $cx - $s / 2.0; $y = $cy - $s / 2.0
        $path = New-Object System.Drawing.Drawing2D.GraphicsPath
        $path.AddArc($x, $y, 2 * $r, 2 * $r, 180, 90)
        $path.AddArc($x + $s - 2 * $r, $y, 2 * $r, 2 * $r, 270, 90)
        $path.AddArc($x + $s - 2 * $r, $y + $s - 2 * $r, 2 * $r, 2 * $r, 0, 90)
        $path.AddArc($x, $y + $s - 2 * $r, 2 * $r, 2 * $r, 90, 90)
        $path.CloseFigure()
        $g.FillPath((New-Object System.Drawing.SolidBrush $teal), $path)
        $fg = [System.Drawing.Color]::White
    } else {
        # Unplated: white for dark taskbars, teal for light ones.
        $fg = $(if ($light) { $teal } else { [System.Drawing.Color]::White })
    }
    # Two arrows: upper points right, lower points left.
    $m = $s * $markScale
    $len = $m; $th = [Math]::Max(1.5, $m * 0.13); $head = $m * 0.30
    $brush = New-Object System.Drawing.SolidBrush $fg
    foreach ($dir in 1, -1) {
        $yy = $cy + ($(if ($dir -eq 1) { -1 } else { 1 })) * $m * 0.2
        $x0 = $cx - $len / 2.0; $x1 = $cx + $len / 2.0
        if ($dir -eq 1) {
            $g.FillRectangle($brush, [single]$x0, [single]($yy - $th / 2), [single]($len - $head * 0.6), [single]$th)
            $pts = @([System.Drawing.PointF]::new($x1, $yy), [System.Drawing.PointF]::new($x1 - $head, $yy - $head * 0.75), [System.Drawing.PointF]::new($x1 - $head, $yy + $head * 0.75))
        } else {
            $g.FillRectangle($brush, [single]($x0 + $head * 0.6), [single]($yy - $th / 2), [single]($len - $head * 0.6), [single]$th)
            $pts = @([System.Drawing.PointF]::new($x0, $yy), [System.Drawing.PointF]::new($x0 + $head, $yy - $head * 0.75), [System.Drawing.PointF]::new($x0 + $head, $yy + $head * 0.75))
        }
        $g.FillPolygon($brush, [System.Drawing.PointF[]]$pts)
    }
    $g.Dispose()
    return $bmp
}

function Save-Png($bmp, [string]$name) {
    $bmp.Save((Join-Path $out $name), [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

# MSIX visual assets (names and sizes as in the Windows App SDK blank-app template).
Save-Png (New-Mark 50 50 $true 0.66) 'StoreLogo.png'
Save-Png (New-Mark 300 300 $true) 'Square150x150Logo.scale-200.png'
Save-Png (New-Mark 88 88 $true 0.66) 'Square44x44Logo.scale-200.png'
Save-Png (New-Mark 24 24 $false 0.9) 'Square44x44Logo.targetsize-24_altform-unplated.png'
Save-Png (New-Mark 48 48 $false 0.9) 'Square44x44Logo.targetsize-48_altform-unplated.png'
Save-Png (New-Mark 48 48 $false 0.9 $true) 'Square44x44Logo.targetsize-48_altform-lightunplated.png'
Save-Png (New-Mark 620 300 $true 0.6) 'Wide310x150Logo.scale-200.png'
Save-Png (New-Mark 1240 600 $false 0.5 $true) 'SplashScreen.scale-200.png'

# Multi-resolution .ico with PNG-compressed entries (supported since Windows Vista).
$sizes = 16, 24, 32, 48, 64, 256
$images = foreach ($sz in $sizes) {
    $bmp = New-Mark $sz $sz $true 0.66
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    , $ms.ToArray()
}
$ico = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter $ico
$bw.Write([uint16]0); $bw.Write([uint16]1); $bw.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $sz = $sizes[$i]
    $dim = $(if ($sz -ge 256) { 0 } else { $sz })
    $bw.Write([byte]$dim); $bw.Write([byte]$dim); $bw.Write([byte]0); $bw.Write([byte]0)
    $bw.Write([uint16]1); $bw.Write([uint16]32)
    $bw.Write([uint32]$images[$i].Length); $bw.Write([uint32]$offset)
    $offset += $images[$i].Length
}
foreach ($img in $images) { $bw.Write($img) }
$bw.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $out 'AppIcon.ico'), $ico.ToArray())
$bw.Dispose()

Get-ChildItem $out | ForEach-Object { '{0,-58} {1,8} bytes' -f $_.Name, $_.Length }
