param([Parameter(Mandatory)][ipaddress]$ServerIp, [Parameter(Mandatory)][string]$User, [switch]$ListOnly, [ValidateRange(1,8)][int]$Parallel = 4)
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
# Runs in a runspace: copies and verifies one file. Never removes the source.
$copyWorker = {
    param($file, $target, $server, $sshOptions)
    # ssh/scp warnings on stderr become error records here; only exit codes matter.
    $ErrorActionPreference = 'Continue'
    $temporary = "$target.horys-partial"
    $remoteHash = [string](& ssh -n @sshOptions $server "sha256sum -- '$file'" 2>$null)
    if ($LASTEXITCODE -ne 0 -or $remoteHash -notmatch '^([0-9a-f]{64})\s') { throw "Falha ao verificar origem: $file" }
    $expected = $Matches[1]
    $ErrorActionPreference = 'Stop'
    if (!(Test-Path -LiteralPath $target -PathType Leaf)) {
        [void][IO.Directory]::CreateDirectory((Split-Path -Parent $target))
        $ErrorActionPreference = 'Continue'
        $scpOutput = & scp -q @sshOptions "${server}:$file" "$temporary" 2>&1
        if ($LASTEXITCODE -ne 0) { throw "Falha na transferencia: $file $scpOutput" }
        $ErrorActionPreference = 'Stop'
        if ((Get-FileHash -LiteralPath $temporary).Hash -ne $expected) { throw "Copia incompleta: $file" }
        [IO.File]::Move($temporary, $target)
    }
    if ((Get-FileHash -LiteralPath $target).Hash -ne $expected) { throw "Conflito no destino: $target" }
    $expected
}

$done = 0
$failures = @()
$pool = [runspacefactory]::CreateRunspacePool(1, $Parallel)
$pool.Open()
try {
    Write-Host "Copiando ate $Parallel videos ao mesmo tempo..." -ForegroundColor Cyan
    $pending = @(foreach ($file in $queue) {
        $relative = $file.Substring($root.Length + 1)
        $target = Join-Path $destination ($relative.Replace('/', '\'))
        $shell = [powershell]::Create()
        $shell.RunspacePool = $pool
        [void]$shell.AddScript($copyWorker.ToString()).AddArgument($file).AddArgument($target).AddArgument($server).AddArgument($sshOptions)
        [pscustomobject]@{ Relative = $relative; Shell = $shell; Handle = $shell.BeginInvoke() }
    })
    while ($pending.Count) {
        $ready = @($pending | Where-Object { $_.Handle.IsCompleted })
        if (!$ready.Count) { Start-Sleep -Milliseconds 200; continue }
        $pending = @($pending | Where-Object { $ready -notcontains $_ })
        foreach ($job in $ready) {
            $relative = $job.Relative
            try {
                $expected = [string]($job.Shell.EndInvoke($job.Handle) | Select-Object -Last 1)
                if ($expected -notmatch '^[0-9a-f]{64}$') { throw "Copia sem confirmacao: $relative" }
                Write-Host "Copia confirmada. Removendo origem: $relative"
                # Removals stay sequential. cd / because horys cannot enter the SSH user's home,
                # and find fails when it cannot return to its initial directory.
                & ssh -n @sshOptions $server "cd / && sudo -n -u horys /usr/local/sbin/horys-remove-verified '$relative' '$expected'"
                if ($LASTEXITCODE -ne 0) { throw "Copia verificada, mas a remocao falhou no Ubuntu: $relative" }
                $done++
                Write-Host "[$done/$($queue.Count)] $relative" -ForegroundColor Green
            } catch {
                $failures += $relative
                Write-Host "FALHA $relative - $($_.Exception.GetBaseException().Message)" -ForegroundColor Red
            } finally { $job.Shell.Dispose() }
        }
    }
} finally { $pool.Dispose() }

if ($failures.Count) { throw "$($failures.Count) de $($queue.Count) videos falharam. Rode de novo para tentar outra vez." }
Write-Host "Concluido: $done de $($queue.Count) videos em $destination." -ForegroundColor Green
} finally { $lock.Dispose() }

