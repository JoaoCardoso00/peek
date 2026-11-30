# Junta as licenças das bibliotecas usadas. O texto vai embutido no keep.exe
# (Configurações > Licenças), então não há arquivos soltos na distribuição.
# Rode de novo ao mudar dependências; o build de publicação sempre regenera.
param([string]$Output = "$PSScriptRoot\..\app\assets\THIRD-PARTY-LICENSES.txt")

$ErrorActionPreference = 'Stop'
$manifest = "$PSScriptRoot\..\app\Cargo.toml"
$metadata = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc --manifest-path $manifest |
    ConvertFrom-Json

# Inclui as bibliotecas baixadas e as cópias ajustadas em app\vendor.
$libraries = $metadata.packages | Where-Object { $_.source -or $_.manifest_path -like '*\vendor\*' }
# Muitas bibliotecas trazem exatamente o mesmo texto; cada texto aparece uma vez só.
$groups = [ordered]@{}
foreach ($package in $libraries | Sort-Object name, version) {
    $root = Split-Path $package.manifest_path
    # Inclui licenças de código C embutido, como a libopus.
    $files = @(Get-ChildItem $root -File | Where-Object { $_.Name -match '^(LICEN[SC]E|COPYING|NOTICE)' } | Sort-Object Name)
    $files += @(Get-ChildItem "$root\opus" -File -ErrorAction SilentlyContinue | Where-Object { $_.Name -eq 'COPYING' })
    # Espaços e quebras de linha são padronizados: o mesmo texto, formatado diferente, conta uma vez.
    $body = ($files | ForEach-Object {
        $raw = [IO.File]::ReadAllText($_.FullName) -replace "`r`n", "`n"
        (($raw -split "`n`n+") | ForEach-Object { ($_ -replace '\s+', ' ').Trim() } | Where-Object { $_ }) -join "`n`n"
    }) -join "`n`n"
    if (-not $body) { $body = "Licença declarada: $($package.license) (sem arquivo de licença no pacote)." }
    if (-not $groups.Contains($body)) { $groups[$body] = New-Object System.Collections.Generic.List[string] }
    $groups[$body].Add("$($package.name) $($package.version) ($($package.license))")
}

$text = New-Object System.Text.StringBuilder
[void]$text.AppendLine("Keep")
[void]$text.AppendLine([IO.File]::ReadAllText("$PSScriptRoot\..\LICENSE"))
[void]$text.AppendLine()
[void]$text.AppendLine("Keep usa as bibliotecas abaixo. Cada texto de licença vale para os pacotes listados acima dele.")
foreach ($entry in $groups.GetEnumerator()) {
    [void]$text.AppendLine()
    [void]$text.AppendLine(('=' * 78))
    foreach ($name in $entry.Value) { [void]$text.AppendLine($name) }
    [void]$text.AppendLine(('-' * 78))
    [void]$text.AppendLine($entry.Key)
}
New-Item -ItemType Directory -Force (Split-Path $Output) | Out-Null
[IO.File]::WriteAllText($Output, $text.ToString().Replace("`r`n", "`n"), (New-Object Text.UTF8Encoding $false))
Write-Host ("Licenças em {0} ({1} textos, {2} pacotes)" -f $Output, $groups.Count, $libraries.Count)
