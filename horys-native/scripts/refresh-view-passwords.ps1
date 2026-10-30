param(
  [string]$ConfigPath = (Join-Path $env:USERPROFILE '.horys-camera\yi-devices.json')
)

$ErrorActionPreference = 'Stop'
$config = Get-Content -LiteralPath $ConfigPath -Raw | ConvertFrom-Json
if (-not $config.token -or -not $config.token_secret -or -not $config.userid) {
  throw 'A configuração não contém uma sessão Yi válida.'
}

$signed = "seq=1&userid=$($config.userid)"
$hmac = [Security.Cryptography.HMACSHA1]::new(
  [Text.Encoding]::UTF8.GetBytes("$($config.token)&$($config.token_secret)"))
$signature = [Convert]::ToBase64String(
  $hmac.ComputeHash([Text.Encoding]::UTF8.GetBytes($signed)))
$url = "$($config.base)/v4/devices/list?seq=1&userid=$([uri]::EscapeDataString([string]$config.userid))&hmac=$([uri]::EscapeDataString($signature))"
$headers = @{
  'x-xiaoyi-appVersion' = 'android_neutral;3799;5.1.7_20260914;com.yunyi.smartcamera'
  'x-xiaoyi-appCountryCode' = 'BR'
  'x-kamihome-appType' = 'ANDROID'
  'User-Agent' = 'neutral/5.1.7_20260914 (SM-G9810; Android 9; pt_BR; samsung)'
}
$response = Invoke-RestMethod -Uri $url -Headers $headers -TimeoutSec 20
if ([string]$response.code -ne '20000') {
  throw "A consulta Yi falhou (código $($response.code))."
}

$changed = @()
foreach ($device in @($response.data)) {
  $saved = $config.devices | Where-Object uid -EQ $device.uid | Select-Object -First 1
  if (-not $saved -or -not $device.password) { continue }
  $uid = [string]$device.uid
  $hex = [string]$device.password
  $encrypted = [byte[]]::new($hex.Length / 2)
  for ($i = 0; $i -lt $encrypted.Length; $i++) {
    $encrypted[$i] = [Convert]::ToByte($hex.Substring($i * 2, 2), 16)
  }
  $aes = [Security.Cryptography.Aes]::Create()
  try {
    $aes.Mode = 'ECB'
    $aes.Padding = 'PKCS7'
    $aes.Key = [Text.Encoding]::ASCII.GetBytes($uid.Substring(0, 16))
    $password = [Text.Encoding]::UTF8.GetString(
      $aes.CreateDecryptor().TransformFinalBlock($encrypted, 0, $encrypted.Length))
  } finally {
    $aes.Dispose()
  }
  if ($saved.viewPassword -cne $password) {
    $saved.viewPassword = $password
    $changed += $saved.name
  }
}

if ($changed.Count -eq 0) {
  Write-Output 'As senhas das câmeras já estão atualizadas.'
  return
}

$target = (Resolve-Path -LiteralPath $ConfigPath).Path
$backup = "$target.bak-$(Get-Date -Format yyyyMMdd-HHmmss)"
Copy-Item -LiteralPath $target -Destination $backup
$temp = "$target.tmp-$([guid]::NewGuid().ToString('N'))"
try {
  $config | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $temp -Encoding utf8
  Move-Item -LiteralPath $temp -Destination $target -Force
} finally {
  if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
}
Write-Output "Senhas renovadas: $($changed -join ', '). Backup: $backup"
