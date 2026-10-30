$ErrorActionPreference = 'Stop'
$originalLocation = Get-Location
trap {
    Set-Location $originalLocation
    break
}
Set-Location (Resolve-Path (Join-Path $PSScriptRoot '..'))

$linker = Get-Command link.exe -ErrorAction SilentlyContinue
if (-not $linker) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere)) {
        throw 'Visual Studio Build Tools com a carga C++ não foi encontrado.'
    }
    $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (-not $vsPath) {
        throw 'Instale Visual Studio Build Tools com a carga Desktop development with C++.'
    }
    Import-Module (Join-Path $vsPath 'Common7\Tools\Microsoft.VisualStudio.DevShell.dll')
    Enter-VsDevShell -VsInstallPath $vsPath -SkipAutomaticLocation | Out-Null
}

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    $fallback = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (-not (Test-Path -LiteralPath $fallback)) {
        throw 'Cargo não encontrado. Instale o Rust estável em https://rustup.rs/'
    }
    $cargoPath = $fallback
} else {
    $cargoPath = $cargo.Source
}

& $cargoPath fmt --all -- --check
if ($LASTEXITCODE -ne 0) { Set-Location $originalLocation; exit $LASTEXITCODE }
& $cargoPath test --workspace
$result = $LASTEXITCODE
Set-Location $originalLocation
exit $result

