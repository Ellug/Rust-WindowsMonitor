# Optional design tool. The Rust build only needs the checked-in WinMon.ico.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationCore

function ConvertTo-WinMonDib([Windows.Media.Imaging.BitmapSource] $bitmap) {
    $size = $bitmap.PixelWidth
    $stride = 4 * $size
    $pixels = [byte[]]::new($stride * $size)
    # ICO uses straight BGRA, whereas RenderTargetBitmap is premultiplied.
    $bgra = [Windows.Media.Imaging.FormatConvertedBitmap]::new($bitmap, 'Bgra32', $null, 0)
    $bgra.CopyPixels($pixels, $stride, 0)
    $maskStride = 4 * [int][Math]::Ceiling($size / 32)
    $mask = [byte[]]::new($maskStride * $size)
    $stream = [IO.MemoryStream]::new()
    $dib = [IO.BinaryWriter]::new($stream)
    # BITMAPINFOHEADER includes the height of both the color and AND planes.
    $dib.Write([int]40)
    $dib.Write([int]$size)
    $dib.Write([int](2 * $size))
    $dib.Write([uint16]1)
    $dib.Write([uint16]32)
    $dib.Write([byte[]]::new(24)) # BI_RGB and default size, density and palette
    for ($row = 0; $row -lt $size; $row++) {
        $offset = ($size - 1 - $row) * $stride
        $dib.Write($pixels, $offset, $stride)
        for ($x = 0; $x -lt $size; $x++) {
            if ($pixels[$offset + 4 * $x + 3] -eq 0) {
                $index = $row * $maskStride + ($x -shr 3)
                $mask[$index] = $mask[$index] -bor (128 -shr ($x % 8))
            }
        }
    }
    $dib.Write($mask)
    return ,$stream.ToArray()
}

function New-WinMonTile([int] $size) {
    $visual = [Windows.Media.DrawingVisual]::new()
    $canvas = $visual.RenderOpen()
    $tile = [Windows.Rect]::new(0, 0, $size, $size)
    $radius = $size / 4
    $canvas.DrawRoundedRectangle('#516078', $null, $tile, $radius, $radius)
    $edge = [Math]::Max(1, [Math]::Round($size / 24))
    $tile.Inflate(-$edge, -$edge)
    $shade = [Windows.Media.LinearGradientBrush]::new([Windows.Media.Color]'#202D43', [Windows.Media.Color]'#0B1323', 90.0)
    $canvas.DrawRoundedRectangle($shade, $null, $tile, ($radius-$edge), ($radius-$edge))
    $width = 2 * [Math]::Round($size * 0.08)
    $base = [Math]::Round($size * 0.8125)
    for ($i = 0; $i -lt 3; $i++) {
        $x = [Math]::Round($size * ($i + 1) / 4 - $width / 2)
        $y = [Math]::Round($size * @(0.4375, 0.1875, 0.3125)[$i])
        $bar = [Windows.Rect]::new($x, $y, $width, ($base-$y))
        $color = @('#58F1C6', '#71BEFF', '#C3A2FF')[$i]
        $canvas.DrawRoundedRectangle($color, $null, $bar, ($width/2), ($width/2))
    }
    $canvas.Close()
    $bitmap = [Windows.Media.Imaging.RenderTargetBitmap]::new($size, $size, 96, 96, 'Pbgra32')
    $bitmap.Render($visual)
    # Native 100% small and large icons load directly through User32 without WIC.
    if ($size -in 16, 32) { return ,(ConvertTo-WinMonDib $bitmap) }
    $png = [Windows.Media.Imaging.PngBitmapEncoder]::new()
    $png.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bitmap))
    $stream = [IO.MemoryStream]::new()
    $png.Save($stream)
    return ,$stream.ToArray()
}

# ICONDIR, one 16-byte ICONDIRENTRY per scale, then DIB or PNG payloads.
$sizes = @(16, 20, 24, 32, 40, 48, 64, 256)
$bytes = [IO.MemoryStream]::new()
$ico = [IO.BinaryWriter]::new($bytes)
$ico.Write([byte[]]@(0, 0, 1, 0, $sizes.Count, 0))
$offset = 6 + 16 * $sizes.Count
$images = foreach ($size in $sizes) {
    $image = New-WinMonTile $size
    $dim = $size % 256
    $ico.Write([byte[]]@($dim, $dim, 0, 0, 1, 0, 32, 0))
    $ico.Write([int]$image.Length)
    $ico.Write([int]$offset)
    $offset += $image.Length
    ,$image
}
foreach ($image in $images) { $ico.Write($image) }
[IO.File]::WriteAllBytes("$PSScriptRoot\WinMon.ico", $bytes.ToArray())
