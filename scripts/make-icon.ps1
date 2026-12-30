# 从 assets/icon-source.png 生成图标变体：
#   assets/icon.png        透明底、橙色图形（Release 窗口图标、exe 资源）
#   assets/icon-debug.png  透明底、紫色图形（Debug 窗口图标）
#   assets/icon-white.png  透明底、纯白图形（深色标题栏用）
#   assets/app.ico         16/24/32/48/64/128/256 多尺寸（Release）
#   assets/app-debug.ico   16/24/32/48/64/128/256 多尺寸（Debug）
# 源图是深色圆角底板 + 橙色图形，这里按亮度把底变透明、图形统一成一个颜色，确定性去底。
# 纯 PowerShell + System.Drawing，不依赖编译器，也不需要额外的图像库。

param(
    [string]$Source = "$PSScriptRoot\..\assets\icon-source.png",
    [string]$OutDir = "$PSScriptRoot\..\assets"
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing.Common

$PngFormat = [System.Drawing.Imaging.ImageFormat]::Png
$PixelFmt = [System.Drawing.Imaging.PixelFormat]::Format32bppArgb
$LockRead = [System.Drawing.Imaging.ImageLockMode]::ReadOnly
$LockWrite = [System.Drawing.Imaging.ImageLockMode]::WriteOnly

function Get-ScaledBitmap([System.Drawing.Bitmap]$Bitmap, [int]$Size) {
    $dst = New-Object System.Drawing.Bitmap($Size, $Size, $PixelFmt)
    $g = [System.Drawing.Graphics]::FromImage($dst)
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)
    $g.DrawImage($Bitmap, 0, 0, $Size, $Size)
    $g.Dispose()
    return $dst
}

# 按亮度把底透明化，图形统一成 $R/$G/$B。
function Convert-FlatColor([System.Drawing.Bitmap]$Bitmap, [int]$R, [int]$G, [int]$B) {
    $w = $Bitmap.Width
    $h = $Bitmap.Height
    $rect = New-Object System.Drawing.Rectangle(0, 0, $w, $h)
    $data = $Bitmap.LockBits($rect, $LockRead, $PixelFmt)
    $stride = $data.Stride
    $buf = New-Object byte[] ($stride * $h)
    [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $buf, 0, $buf.Length)
    $Bitmap.UnlockBits($data)

    for ($y = 0; $y -lt $h; $y++) {
        $row = $y * $stride
        for ($x = 0; $x -lt $w; $x++) {
            $i = $row + $x * 4
            $pb = $buf[$i]; $pg = $buf[$i + 1]; $pr = $buf[$i + 2]
            # 底板是中性深灰（三通道接近），图形是高饱和橙：用色度区分，比亮度稳，
            # 不会把圆角底板的边缘一起算成图形。
            $hi = $pr; if ($pg -gt $hi) { $hi = $pg }; if ($pb -gt $hi) { $hi = $pb }
            $lo = $pr; if ($pg -lt $lo) { $lo = $pg }; if ($pb -lt $lo) { $lo = $pb }
            $chroma = $hi - $lo
            $a = ($chroma - 14.0) / 50.0
            if ($a -lt 0.0) { $a = 0.0 } elseif ($a -gt 1.0) { $a = 1.0 }
            $buf[$i] = [byte]$B
            $buf[$i + 1] = [byte]$G
            $buf[$i + 2] = [byte]$R
            $buf[$i + 3] = [byte][math]::Round($a * 255.0)
        }
    }

    $out = New-Object System.Drawing.Bitmap($w, $h, $PixelFmt)
    $od = $out.LockBits($rect, $LockWrite, $PixelFmt)
    $obuf = New-Object byte[] ($od.Stride * $h)
    for ($y = 0; $y -lt $h; $y++) {
        [Array]::Copy($buf, $y * $stride, $obuf, $y * $od.Stride, $w * 4)
    }
    [System.Runtime.InteropServices.Marshal]::Copy($obuf, 0, $od.Scan0, $obuf.Length)
    $out.UnlockBits($od)
    return $out
}

# 裁掉四周透明边，留一点呼吸位，输出正方形。
function Get-Trimmed([System.Drawing.Bitmap]$Bitmap, [int]$PaddingPercent) {
    $w = $Bitmap.Width
    $h = $Bitmap.Height
    $rect = New-Object System.Drawing.Rectangle(0, 0, $w, $h)
    $data = $Bitmap.LockBits($rect, $LockRead, $PixelFmt)
    $stride = $data.Stride
    $buf = New-Object byte[] ($stride * $h)
    [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $buf, 0, $buf.Length)
    $Bitmap.UnlockBits($data)

    $minX = $w; $minY = $h; $maxX = -1; $maxY = -1
    for ($y = 0; $y -lt $h; $y++) {
        $row = $y * $stride
        for ($x = 0; $x -lt $w; $x++) {
            if ($buf[$row + $x * 4 + 3] -gt 8) {
                if ($x -lt $minX) { $minX = $x }
                if ($x -gt $maxX) { $maxX = $x }
                if ($y -lt $minY) { $minY = $y }
                if ($y -gt $maxY) { $maxY = $y }
            }
        }
    }
    if ($maxX -lt 0) { return $Bitmap }

    $side = [math]::Max($maxX - $minX + 1, $maxY - $minY + 1)
    $pad = [int][math]::Round($side * $PaddingPercent / 100.0)
    $box = $side + $pad * 2
    $ox = $pad + ($side - ($maxX - $minX + 1)) / 2.0
    $oy = $pad + ($side - ($maxY - $minY + 1)) / 2.0

    $dst = New-Object System.Drawing.Bitmap($box, $box, $PixelFmt)
    $g = [System.Drawing.Graphics]::FromImage($dst)
    $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)
    $dest = New-Object System.Drawing.RectangleF(($ox - $minX), ($oy - $minY), $w, $h)
    $g.DrawImage($Bitmap, $dest)
    $g.Dispose()
    return $dst
}

$sourcePath = (Resolve-Path $Source).Path
$original = New-Object System.Drawing.Bitmap($sourcePath)
# 先在 512 上处理：源图 1536，最终最大只要 256，够用且循环快很多。
$work = Get-ScaledBitmap $original 512
$original.Dispose()

foreach ($variant in @(
        @{ Name = 'icon.png'; R = 247; G = 76; B = 0 },
        @{ Name = 'icon-debug.png'; R = 139; G = 92; B = 246 },
        @{ Name = 'icon-white.png'; R = 255; G = 255; B = 255 }
    )) {
    $flat = Convert-FlatColor $work $variant.R $variant.G $variant.B
    $trimmed = Get-Trimmed $flat 4
    $out = Join-Path $OutDir $variant.Name
    $final = Get-ScaledBitmap $trimmed 512
    $final.Save($out, $PngFormat)
    $final.Dispose()
    if (-not [object]::ReferenceEquals($trimmed, $flat)) { $trimmed.Dispose() }
    $flat.Dispose()
    "wrote $out"
}
$work.Dispose()

# 多尺寸 ICO，每个条目存 PNG（Windows Vista 起支持）。
# 每个 PNG 变体对应一枚 ICO：橙色 icon.png → app.ico（Release），紫色 icon-debug.png → app-debug.ico（Debug）。
$sizes = 16, 24, 32, 48, 64, 128, 256

function New-IcoFromPng([string]$PngPath, [string]$IcoPath) {
    $baseImage = New-Object System.Drawing.Bitmap($PngPath)
    $blobs = @()
    foreach ($size in $sizes) {
        $scaled = Get-ScaledBitmap $baseImage $size
        $ms = New-Object System.IO.MemoryStream
        $scaled.Save($ms, $PngFormat)
        $blobs += , $ms.ToArray()
        $ms.Dispose()
        $scaled.Dispose()
    }
    $baseImage.Dispose()

    $fs = [System.IO.File]::Create($IcoPath)
    $bw = New-Object System.IO.BinaryWriter($fs)
    $bw.Write([uint16]0); $bw.Write([uint16]1); $bw.Write([uint16]$sizes.Count)
    $offset = 6 + 16 * $sizes.Count
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $size = $sizes[$i]
        $dim = if ($size -ge 256) { [byte]0 } else { [byte]$size }
        $bw.Write($dim); $bw.Write($dim)
        $bw.Write([byte]0); $bw.Write([byte]0)
        $bw.Write([uint16]1); $bw.Write([uint16]32)
        $bw.Write([uint32]$blobs[$i].Length)
        $bw.Write([uint32]$offset)
        $offset += $blobs[$i].Length
    }
    foreach ($blob in $blobs) { $bw.Write($blob) }
    $bw.Flush(); $bw.Dispose(); $fs.Dispose()
    "wrote $IcoPath ($((Get-Item $IcoPath).Length) bytes)"
}

New-IcoFromPng (Join-Path $OutDir 'icon.png') (Join-Path $OutDir 'app.ico')
New-IcoFromPng (Join-Path $OutDir 'icon-debug.png') (Join-Path $OutDir 'app-debug.ico')
