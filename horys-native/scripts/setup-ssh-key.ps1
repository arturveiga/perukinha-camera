param([Parameter(Mandatory)][string]$Remote)

# Libera o login SSH por chave no servidor (pede a senha uma última vez).
# Depois disso o deploy só pede a senha do sudo.
$ErrorActionPreference = 'Stop'
$key = Join-Path $env:USERPROFILE '.ssh\id_ed25519'
if (-not (Test-Path "$key.pub")) {
  New-Item -ItemType Directory -Force (Split-Path $key) | Out-Null
  ssh-keygen -t ed25519 -N '""' -f $key -q
}
Get-Content "$key.pub" | ssh $Remote 'mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys'
if ($LASTEXITCODE -ne 0) { throw "Falha ao enviar a chave (código $LASTEXITCODE)." }
ssh -o BatchMode=yes $Remote 'echo Login por chave OK'
