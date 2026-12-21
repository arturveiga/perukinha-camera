param(
  [Parameter(Mandatory)][string]$Remote,
  [int]$Port = 22
)

# Atualiza o horys-server (compilado no próprio servidor) e instala a IA de
# acompanhamento (ai/tracker.py) como serviço systemd horys-tracker.
# Pede a senha do SSH/sudo no terminal.
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..')
$bundle = Join-Path $env:TEMP 'horys-deploy.tar.gz'

# Só o necessário para compilar o servidor e rodar a IA (sem target/ nem .venv).
tar -czf $bundle -C $root Cargo.toml Cargo.lock crates `
  ai/worker.py ai/tracker.py ai/homing.py ai/requirements.txt ai/models/yolox_nano.onnx `
  deploy/horys-tracker.service
if ($LASTEXITCODE -ne 0) { throw "Falha empacotando o código (código $LASTEXITCODE)." }
scp -P $Port $bundle "${Remote}:/tmp/horys-deploy.tar.gz"
if ($LASTEXITCODE -ne 0) { throw "scp falhou (código $LASTEXITCODE)." }

$install = @'
set -e
rm -rf /tmp/horys-src && mkdir -p /tmp/horys-src && cd /tmp/horys-src
tar -xzf /tmp/horys-deploy.tar.gz
sudo apt-get install -y -qq build-essential python3-venv ffmpeg curl libgl1 >/dev/null
if ! command -v cargo >/dev/null && [ ! -x "$HOME/.cargo/bin/cargo" ]; then
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
. "$HOME/.cargo/env" 2>/dev/null || true
echo '>> compilando horys-server (pode levar alguns minutos na primeira vez)'
CARGO_TARGET_DIR=$HOME/.cache/horys-target cargo build --release -q -p horys-server
sudo install -o horys -g horys -m 755 $HOME/.cache/horys-target/release/horys-server /opt/horys/horys-server.new
sudo mv /opt/horys/horys-server.new /opt/horys/horys-server

sudo mkdir -p /opt/horys/ai/models
sudo install -m 644 ai/worker.py ai/tracker.py ai/homing.py ai/requirements.txt /opt/horys/ai/
sudo install -m 644 ai/models/yolox_nano.onnx /opt/horys/ai/models/
sudo install -m 644 deploy/horys-tracker.service /etc/systemd/system/
sudo chown -R horys:horys /opt/horys/ai
# Servidor sem tela: OpenCV headless. Pacotes compilados sem versão fixa (o
# Python do servidor é novo demais para os wheels fixados no Windows);
# supervision continua fixo porque versões novas removeram o ByteTrack.
sed -e 's/^opencv-python==/opencv-python-headless==/' \
    -e '/^\(numpy\|onnxruntime\|opencv-python-headless\)==/s/==.*//' ai/requirements.txt > /tmp/horys-req.txt
sudo -u horys sh -c 'test -x /opt/horys/ai/.venv/bin/python || python3 -m venv /opt/horys/ai/.venv'
sudo -u horys /opt/horys/ai/.venv/bin/pip install -q -r /tmp/horys-req.txt
sudo systemctl daemon-reload
sudo systemctl restart horys-server
sudo systemctl enable horys-tracker >/dev/null
sudo systemctl restart horys-tracker
sleep 15
echo ">> horys-server: $(systemctl is-active horys-server)  horys-tracker: $(systemctl is-active horys-tracker)"
journalctl -u horys-tracker -n 10 --no-pager
rm -rf /tmp/horys-src /tmp/horys-deploy.tar.gz /tmp/horys-req.txt
'@ -replace "`r", ''
ssh -t -p $Port $Remote $install
if ($LASTEXITCODE -ne 0) { throw "Falha no deploy (código $LASTEXITCODE)." }
