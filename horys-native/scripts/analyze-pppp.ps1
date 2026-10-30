$ErrorActionPreference = 'Stop'

$repoRoot = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$libraryCandidate = Join-Path $repoRoot 'artifacts\yi-iot-5.1.8\native-arm64\lib\arm64-v8a\libPPPP_API.so'
if (-not (Test-Path -LiteralPath $libraryCandidate)) {
    throw "Biblioteca não encontrada: $libraryCandidate"
}
$libraryPath = (Resolve-Path -LiteralPath $libraryCandidate).Path
if (-not (Get-Command wsl.exe -ErrorAction SilentlyContinue)) {
    throw 'WSL com readelf e strings é necessário para este inventário.'
}

$linuxPath = '/mnt/' + $libraryPath.Substring(0, 1).ToLowerInvariant() + $libraryPath.Substring(2).Replace('\', '/')
$hash = (Get-FileHash -LiteralPath $libraryPath -Algorithm SHA256).Hash.ToLowerInvariant()
$header = wsl.exe -e readelf -h $linuxPath
$dynamic = wsl.exe -e readelf -d $linuxPath
$symbols = wsl.exe -e readelf --dyn-syms --wide $linuxPath
$strings = wsl.exe -e strings -a -n 4 $linuxPath

[pscustomobject]@{
    Path = $libraryPath
    Sha256 = $hash
    ElfIdentity = @($header | Where-Object { $_ -match 'Class:|Data:|Machine:|Type:' })
    Dependencies = @($dynamic | Where-Object { $_ -match '\(NEEDED\)' })
    PublicApi = @($symbols | Where-Object { $_ -match '\sPPPP_[A-Za-z0-9_]+$' })
    JniApi = @($symbols | Where-Object { $_ -match 'Java_com_p2p_pppp_1api' })
    BootstrapStrings = @($strings | Where-Object { $_ -match 'xiaoyi\.com|Resolve P2PServer|Server[123]:' } | Sort-Object -Unique)
    ProtocolFamilies = @($symbols | Where-Object { $_ -match 'Proto_(Read|Write|Send)_(Hello|P2P|Punch|Rly|ServerConfig|DRW|Alive|Close)' } | Sort-Object -Unique)
} | ConvertTo-Json -Depth 4

