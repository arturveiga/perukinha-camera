param(
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '..\artifacts\captures\yi-provisioning-lan')
)

$ErrorActionPreference = 'Stop'

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Execute este script em um PowerShell aberto como Administrador.'
}

$resolvedRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$resolvedOutput = [IO.Path]::GetFullPath($OutputDirectory)
if (-not $resolvedOutput.StartsWith($resolvedRoot, [StringComparison]::OrdinalIgnoreCase)) {
    throw "A pasta de captura deve ficar dentro do projeto: $resolvedRoot"
}

pktmon stop
$latest = Get-ChildItem -LiteralPath $resolvedOutput -Filter 'pairing-*.etl' | Sort-Object LastWriteTime -Descending | Select-Object -First 1
if ($null -eq $latest) {
    throw "Nenhuma captura ETL encontrada em $resolvedOutput"
}

$pcap = [IO.Path]::ChangeExtension($latest.FullName, '.pcapng')
pktmon etl2pcap $latest.FullName --out $pcap
Clear-DnsClientCache
Write-Host "Captura convertida: $pcap"
