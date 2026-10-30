$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$venv = Join-Path $root '.venv'
if (!(Test-Path "$venv/Scripts/python.exe")) {
    python -m venv $venv
    if ($LASTEXITCODE -ne 0) { throw 'Falha criando ambiente Python' }
}
& "$venv/Scripts/python.exe" -m pip install -r "$root/requirements.txt"
if ($LASTEXITCODE -ne 0) { throw 'Falha instalando dependências da IA' }
& "$venv/Scripts/python.exe" "$root/setup_model.py"
if ($LASTEXITCODE -ne 0) { throw 'Falha preparando o modelo' }
