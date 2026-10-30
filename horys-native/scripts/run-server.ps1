<#
    Inicia o horys-server nativo (Windows) com gravação em disco ativada.

    Ajuste as variáveis abaixo conforme necessário:
      -RecordDir        pasta onde as gravações serão salvas (padrão: C:\horys-gravacoes)
      -SegmentSeconds   duração de cada arquivo em segundos (padrão: 3600 = 1 hora; use 60 para teste)
      -RetentionHours   apaga gravações mais antigas que isso (padrão: 0 = guardar tudo)

    Exemplo de teste rápido (segmentos de 1 minuto, mantém 24 h):
      .\run-server.ps1 -SegmentSeconds 60 -RetentionHours 24
#>
param(
    [string]$RecordDir = 'C:\horys-gravacoes',
    [int]$SegmentSeconds = 3600,
    [int]$RetentionHours = 0
)

$ErrorActionPreference = 'Stop'
$originalLocation = Get-Location
trap {
    Set-Location $originalLocation
    break
}
Set-Location (Resolve-Path (Join-Path $PSScriptRoot '..'))

# Ativa o ambiente MSVC se o linker não estiver no PATH.
$linker = Get-Command link.exe -ErrorAction SilentlyContinue
if (-not $linker) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($vsPath) {
            Import-Module (Join-Path $vsPath 'Common7\Tools\Microsoft.VisualStudio.DevShell.dll')
            Enter-VsDevShell -VsInstallPath $vsPath -SkipAutomaticLocation | Out-Null
        }
    }
}

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
$cargoPath = if ($cargo) { $cargo.Source } else { Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe' }

New-Item -ItemType Directory -Force $RecordDir | Out-Null

$env:HORYS_RECORD_DIR = $RecordDir
$env:HORYS_SEGMENT_SECONDS = "$SegmentSeconds"
$env:HORYS_RETENTION_HOURS = "$RetentionHours"

Write-Host "Gravando em: $RecordDir (segmentos de $SegmentSeconds s, retenção $RetentionHours h)" -ForegroundColor Cyan
Write-Host "Servidor em http://127.0.0.1:8790  |  live: /cameras/{nome}/hls/stream.m3u8" -ForegroundColor Cyan

& $cargoPath run --release -p horys-server
$result = $LASTEXITCODE
Set-Location $originalLocation
exit $result
