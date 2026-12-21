param(
    [ValidateSet('Reconnect','Transfer')][string]$Action,
    [ipaddress]$ServerIp,
    [string]$User = $env:HORYS_SSH_USER
)
$ErrorActionPreference = 'Stop'
try {
    if (-not $User) { $User = Read-Host "Usuário SSH em $ServerIp (defina HORYS_SSH_USER para não perguntar)" }
    if (-not $User) { throw "Usuário SSH não informado." }
    $remote = "$User@$ServerIp"
    Write-Host "Conectando ao servidor Horys em $ServerIp..." -ForegroundColor Cyan
    ssh -o StrictHostKeyChecking=yes -o BatchMode=yes -o ConnectTimeout=8 $remote 'systemctl cat horys-server > /dev/null'
    if ($LASTEXITCODE) { throw "Não foi possível validar o servidor Horys em $ServerIp por SSH." }
    if ($Action -eq 'Reconnect') {
        & "$PSScriptRoot\fix-cameras.ps1" -Remote $remote -Force
    } else {
        & "$PSScriptRoot\Mover-Horys.ps1" -ServerIp $ServerIp -User $User
        Read-Host 'Pressione Enter para fechar'
    }
} catch {
    Write-Host $_.Exception.Message -ForegroundColor Red
    Read-Host 'Pressione Enter para fechar'
    exit 1
}
exit 0
