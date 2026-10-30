[CmdletBinding()]
param(
    [string]$DeviceId = "T000000-000000-00000",
    [int]$Seconds = 10,
    [string]$Output = "yi-ap-live.h264"
)

$ErrorActionPreference = "Stop"
$repoRoot = Split-Path -Parent $PSScriptRoot
$nativeRoot = Join-Path $repoRoot "horys-native"
$outputPath = if ([IO.Path]::IsPathRooted($Output)) {
    $Output
} else {
    Join-Path $repoRoot $Output
}

Write-Host "Capturando diretamente da camera $DeviceId (sem Internet/nuvem)..."
Push-Location $nativeRoot
try {
    cargo run -p horys-pppp --example ap_stream -- $DeviceId $Seconds $outputPath
    if ($LASTEXITCODE -ne 0) {
        throw "A captura LAN falhou (codigo $LASTEXITCODE)."
    }
}
finally {
    Pop-Location
}

Write-Host "Video salvo em: $outputPath"
