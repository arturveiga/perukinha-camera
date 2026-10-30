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

New-Item -ItemType Directory -Path $resolvedOutput -Force | Out-Null
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$etl = Join-Path $resolvedOutput "pairing-$stamp.etl"
$metadata = Join-Path $resolvedOutput "pairing-$stamp-network.txt"

Get-NetAdapter | Format-Table Name, InterfaceDescription, Status, MacAddress, LinkSpeed -AutoSize | Out-File $metadata
Get-NetIPConfiguration | Format-List | Out-File $metadata -Append
Get-DnsClientCache | Format-Table Entry, Name, Data, Type, Status -AutoSize | Out-File $metadata -Append

# `pktmon stop` returns a non-zero status when no capture is active. That is
# the expected state before a fresh capture, so do not let PowerShell promote
# its informational stderr output to a terminating error.
$previousErrorActionPreference = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
& pktmon stop *> $null
$ErrorActionPreference = $previousErrorActionPreference
pktmon start --capture --pkt-size 0 --file-name $etl

Write-Host "Captura iniciada: $etl"
Write-Host 'Faça somente o experimento planejado. Ao terminar, execute scripts\stop-yi-lan-capture.ps1.'
