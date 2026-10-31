param(
  [string]$ConfigPath = (Join-Path $env:USERPROFILE '.horys-camera\yi-devices.json'),
  [Parameter(Mandatory)][string]$Remote,
  [int]$Port = 22,
  [string]$RemotePath = '/opt/horys/yi-devices.json',
  [switch]$Force
)

# Renova as viewPasswords pela nuvem Yi, envia o yi-devices.json para o
# horys-server remoto e reinicia o serviço. Sem -Force, só envia se mudou algo.
$ErrorActionPreference = 'Stop'

$output = & (Join-Path $PSScriptRoot 'refresh-view-passwords.ps1') -ConfigPath $ConfigPath
Write-Output $output
if (-not $Force -and "$output" -like '*já estão atualizadas*') {
  Write-Output 'Nada para enviar (use -Force para enviar e reiniciar mesmo assim).'
  return
}

scp -P $Port $ConfigPath "${Remote}:/tmp/yi-devices.json"
if ($LASTEXITCODE -ne 0) { throw "scp falhou (código $LASTEXITCODE)." }
ssh -t -p $Port $Remote "sudo install -o horys -g horys -m 600 /tmp/yi-devices.json $RemotePath && rm /tmp/yi-devices.json && sudo systemctl restart horys-server && sleep 3 && systemctl is-active horys-server"
if ($LASTEXITCODE -ne 0) { throw "Falha ao reiniciar o horys-server (código $LASTEXITCODE)." }

Start-Sleep -Seconds 20
$server = ($Remote -split '@')[-1]
Invoke-RestMethod "http://${server}:8790/api/cameras" -TimeoutSec 10 |
  ForEach-Object { $_ } |
  Format-Table name, @{n='estado';e={$_.status.state}}, hls_ready, @{n='detalhe';e={$_.status.detail}} -AutoSize
