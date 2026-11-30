# Converte os desenhos de design/ nos arquivos usados pelo app:
#   app/assets/keep.ico   ícone do executável (16 a 256 px)
#   app/assets/keep.png   ícone da janela
#   app/assets/logo.png   logotipo da tela de entrada
# Rode de novo só se mudar o desenho. Usa o Microsoft Edge para desenhar os SVG.
Add-Type -AssemblyName System.Drawing
$ErrorActionPreference = 'Stop'
$design = (Resolve-Path (Join-Path $PSScriptRoot '..\design')).Path
$assets = Join-Path $PSScriptRoot '..\app\assets'
New-Item -ItemType Directory -Force $assets | Out-Null
$assets = (Resolve-Path $assets).Path
$edge = "${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe"
if (-not (Test-Path $edge)) { $edge = "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe" }
$work = Join-Path ([IO.Path]::GetTempPath()) ("keep-icon-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $work | Out-Null

# Desenha um SVG com fundo transparente no tamanho pedido.
function Render([string]$svg, [int]$width, [int]$height) {
    $name = [IO.Path]::GetFileNameWithoutExtension($svg)
    $source = ([Uri](Join-Path $design $svg)).AbsoluteUri
    $page = Join-Path $work "$name.html"
    Set-Content $page "<!doctype html><body style='margin:0'><img src='$source' style='display:block;width:${width}px;height:${height}px'>" -Encoding utf8
    $shot = Join-Path $work "$name.png"
    # A janela é maior que o desenho, e o excesso é cortado depois.
    $arguments = @('--headless=new', '--disable-gpu', '--hide-scrollbars', '--force-device-scale-factor=1',
        "--user-data-dir=`"$work\perfil`"", '--default-background-color=00000000',
        "--window-size=$($width + 200),$($height + 200)", "--screenshot=`"$shot`"", "`"$(([Uri]$page).AbsoluteUri)`"")
    Start-Process $edge -ArgumentList $arguments -Wait
    for ($i = 0; $i -lt 100 -and -not (Test-Path $shot); $i++) { Start-Sleep -Milliseconds 100 }
    $full = [System.Drawing.Image]::FromFile($shot)
    $cropped = New-Object System.Drawing.Bitmap $width, $height, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($cropped)
    $area = New-Object System.Drawing.Rectangle 0, 0, $width, $height
    $g.DrawImage($full, $area, $area, [System.Drawing.GraphicsUnit]::Pixel)
    $g.Dispose(); $full.Dispose()
    $cropped
}

function Resize($bitmap, [int]$size) {
    $result = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($result)
    $g.InterpolationMode = 'HighQualityBicubic'
    $g.PixelOffsetMode = 'HighQuality'
    $g.CompositingQuality = 'HighQuality'
    $wrap = New-Object System.Drawing.Imaging.ImageAttributes
    $wrap.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY)
    $g.DrawImage($bitmap, (New-Object System.Drawing.Rectangle 0, 0, $size, $size), 0, 0, $bitmap.Width, $bitmap.Height, [System.Drawing.GraphicsUnit]::Pixel, $wrap)
    $g.Dispose()
    $result
}

function Png($bitmap) {
    $stream = New-Object System.IO.MemoryStream
    $bitmap.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
    return , $stream.ToArray()
}

# Tamanhos pequenos em bitmap (o formato que todo o Windows entende); 128 e 256 em PNG.
function Dib($bitmap) {
    $size = $bitmap.Width
    $stream = New-Object System.IO.MemoryStream
    $w = New-Object System.IO.BinaryWriter $stream
    $w.Write([uint32]40); $w.Write([int32]$size); $w.Write([int32]($size * 2))
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]0)
    $w.Write([uint32]0); $w.Write([int32]0); $w.Write([int32]0); $w.Write([uint32]0); $w.Write([uint32]0)
    for ($y = $size - 1; $y -ge 0; $y--) {
        for ($x = 0; $x -lt $size; $x++) {
            $c = $bitmap.GetPixel($x, $y)
            $w.Write([byte]$c.B); $w.Write([byte]$c.G); $w.Write([byte]$c.R); $w.Write([byte]$c.A)
        }
    }
    # Máscara de 1 bit, linhas alinhadas a 4 bytes; a transparência já vem do alfa.
    $w.Write((New-Object byte[] ([Math]::Ceiling($size / 32) * 4 * $size)))
    $w.Flush()
    return , $stream.ToArray()
}

try {
    $detailed = Render 'keep-icone.svg' 1024 1024
    # Versão com menos detalhes para os tamanhos pequenos.
    $simple = Render 'keep-icone-pequeno.svg' 1024 1024

    $sizes = 16, 24, 32, 48, 64, 128, 256
    $images = foreach ($size in $sizes) {
        $bitmap = Resize $(if ($size -le 48) { $simple } else { $detailed }) $size
        if ($size -eq 256) { $bitmap.Save((Join-Path $assets 'keep.png'), [System.Drawing.Imaging.ImageFormat]::Png) }
        [byte[]]$bytes = if ($size -ge 128) { Png $bitmap } else { Dib $bitmap }
        $bitmap.Dispose()
        , $bytes
    }

    $out = New-Object System.IO.MemoryStream
    $writer = New-Object System.IO.BinaryWriter $out
    $writer.Write([uint16]0); $writer.Write([uint16]1); $writer.Write([uint16]$sizes.Count)
    $offset = 6 + 16 * $sizes.Count
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $edgeSize = if ($sizes[$i] -ge 256) { 0 } else { $sizes[$i] }
        $writer.Write([byte]$edgeSize); $writer.Write([byte]$edgeSize); $writer.Write([byte]0); $writer.Write([byte]0)
        $writer.Write([uint16]1); $writer.Write([uint16]32)
        $writer.Write([uint32]$images[$i].Length); $writer.Write([uint32]$offset)
        $offset += $images[$i].Length
    }
    foreach ($image in $images) { $writer.Write([byte[]]$image) }
    $writer.Flush()
    [IO.File]::WriteAllBytes((Join-Path $assets 'keep.ico'), $out.ToArray())
    $detailed.Dispose(); $simple.Dispose()

    $logo = Render 'keep-logo.svg' 640 360
    $logo.Save((Join-Path $assets 'logo.png'), [System.Drawing.Imaging.ImageFormat]::Png)
    $logo.Dispose()
    Write-Host "Arquivos gravados em $assets"
} finally {
    Start-Sleep -Milliseconds 500
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}
