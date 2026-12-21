param([Parameter(Mandatory)][ipaddress]$ServerIp, [Parameter(Mandatory)][string]$User, [switch]$ListOnly)
$ErrorActionPreference = 'Stop'
$lock = [IO.File]::Open('D:\CAMERA\.transfer.lock','OpenOrCreate','ReadWrite','None')
try {
$ErrorActionPreference = 'Stop'
$server = "$User@$ServerIp"
$root = '/var/lib/horys/gravacoes'
$destination = 'D:\CAMERA'
$sshOptions = @('-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes', '-o', 'ConnectTimeout=10')

Write-Host "Consultando gravacoes em $ServerIp e $destination..." -ForegroundColor Cyan
$local = @(Get-ChildItem -LiteralPath $destination -File -Recurse | Where-Object Extension -in '.mp4','.ts')
Write-Host "No PC ($destination) - $($local.Count) videos"
foreach ($item in $local) {
    Write-Host ('  {0,9:N1} MiB  {1}' -f ($item.Length / 1MB), $item.FullName)
}

# Classify both groups in one scan using the original age filter.
$rows = & ssh @sshOptions $server "find '$root' -xdev -type f \( -name '*.mp4' -o -name '*.ts' \) \( -mmin +120 -printf 'fila %s %p\n' -o -printf 'recente %s %p\n' \)"
if ($LASTEXITCODE -ne 0) { throw 'Falha ao listar gravações no Ubuntu.' }
Write-Host "No servidor ($ServerIp) - $(@($rows | Where-Object { $_ }).Count) videos"
$queue = @(
    foreach ($row in ($rows | Sort-Object { ($_ -split ' ',3)[2] })) {
        if ($row -cnotmatch '^(fila|recente) (\d+) (/var/lib/horys/gravacoes/(?:[A-Za-z0-9_-]+/)+[A-Za-z0-9_.-]+\.(mp4|ts))$') {
            Write-Warning "Ignorado: $row"
            continue
        }
        $file = $Matches[3]
        $relative = $file.Substring($root.Length + 1)
        Write-Host ('  {0,-8} {1,9:N1} MiB  {2}' -f $Matches[1], ([long]$Matches[2] / 1MB), $relative)
        if ($Matches[1] -eq 'fila') { $file }
    }
)
Write-Host "Na fila: $($queue.Count). Videos recentes ficam no servidor por pelo menos 2 horas." -ForegroundColor Cyan
if ($ListOnly) { return }
$i = 0
foreach ($file in $queue) {
    $i++
    $relative = $file.Substring($root.Length + 1)
    Write-Host "[$i/$($queue.Count)] $relative - verificando origem..." -ForegroundColor Cyan
    $target = Join-Path $destination ($relative.Replace('/', '\'))
    $temporary = "$target.horys-partial"
    $remoteHash = & ssh @sshOptions $server "sha256sum -- '$file'"
    if ($LASTEXITCODE -ne 0 -or $remoteHash -notmatch '^([0-9a-f]{64})\s') { throw "Falha ao verificar origem: $file" }
    $expected = $Matches[1]

    if (!(Test-Path -LiteralPath $target -PathType Leaf)) {
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $target))
        Write-Host "Copiando para $target..."
        & scp @sshOptions "${server}:$file" "$temporary"
        if ($LASTEXITCODE -ne 0) { throw "Falha na transferência: $file" }
        Write-Host "Conferindo copia..."
        if ((Get-FileHash -LiteralPath $temporary).Hash -ne $expected) { throw "Cópia incompleta: $file" }
        [IO.File]::Move($temporary, $target)
    }
    Write-Host "Verificando arquivo final em $target..."
    if ((Get-FileHash -LiteralPath $target).Hash -ne $expected) { throw "Conflito no destino: $target" }
    Write-Host "Copia confirmada. Removendo origem..."
    & ssh @sshOptions $server "sudo -n -u horys /usr/local/sbin/horys-remove-verified '$relative' '$expected'"
    if ($LASTEXITCODE -ne 0) { throw "Cópia verificada. Remoção recusada no Ubuntu: $file" }
}

Write-Host "Concluido: $i de $($queue.Count) videos em $destination." -ForegroundColor Green
} finally { $lock.Dispose() }

