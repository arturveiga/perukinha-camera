[CmdletBinding()]
param(
    [string]$CameraHost = "192.168.10.1",
    [int]$Port = 6000,
    [int]$TimeoutSeconds = 10
)

$ErrorActionPreference = "Stop"

$epochSeconds = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds().ToString()
$request = [ordered]@{
    operator = "ap_preview"
    time = $epochSeconds
} | ConvertTo-Json -Compress

$client = [System.Net.Sockets.TcpClient]::new()
try {
    Write-Host "Conectando a $CameraHost`:$Port..."
    $connect = $client.ConnectAsync($CameraHost, $Port)
    if (-not $connect.Wait([TimeSpan]::FromSeconds($TimeoutSeconds))) {
        throw "Tempo esgotado. Conecte o PC ao Wi-Fi CAM_... da camera e tente novamente."
    }

    $stream = $client.GetStream()
    $stream.ReadTimeout = $TimeoutSeconds * 1000
    $stream.WriteTimeout = $TimeoutSeconds * 1000

    $requestBytes = [Text.Encoding]::UTF8.GetBytes($request)
    $stream.Write($requestBytes, 0, $requestBytes.Length)
    $stream.Flush()
    Write-Host "Enviado: $request"

    $buffer = [byte[]]::new(65536)
    $response = [Text.StringBuilder]::new()
    do {
        try {
            $read = $stream.Read($buffer, 0, $buffer.Length)
        }
        catch [System.IO.IOException] {
            break
        }
        if ($read -gt 0) {
            [void]$response.Append([Text.Encoding]::UTF8.GetString($buffer, 0, $read))
        }
    } while ($read -gt 0 -and $stream.DataAvailable)

    if ($response.Length -eq 0) {
        throw "A camera aceitou a conexao, mas nao respondeu dentro do prazo."
    }

    $raw = $response.ToString()
    Write-Host "Resposta bruta:"
    Write-Output $raw

    try {
        $parsed = $raw | ConvertFrom-Json
        Write-Host "`nResposta interpretada:"
        $parsed | Format-List *
    }
    catch {
        Write-Warning "A resposta nao era um JSON completo."
    }
}
finally {
    $client.Dispose()
}
