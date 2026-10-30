# Deploy do horys-server

O `horys-server` é um binário único e headless. Ele serve o painel web (em `/`),
o vídeo ao vivo (HLS), o controle PTZ e as gravações em disco. Serve para rodar
24 h no Ubuntu Server e também localmente no Windows/Linux.

## Ubuntu Server (systemd, 24 h)

Pré-requisitos: `ffmpeg` instalado (`sudo apt install -y ffmpeg`).

```bash
# 1. Compilar (em qualquer máquina Linux x86_64 com Rust estável)
cd horys-native
cargo build --release -p horys-server     # gera target/release/horys-server

# 2. Instalar no servidor
sudo useradd --system --home /opt/horys --shell /usr/sbin/nologin horys || true
sudo mkdir -p /opt/horys /var/lib/horys/gravacoes /var/lib/horys/live
sudo cp target/release/horys-server /opt/horys/
sudo cp ../secrets/yi-devices.json /opt/horys/           # credenciais das câmeras
sudo cp deploy/horys-server.env.example /opt/horys/horys-server.env
sudo cp deploy/horys-server.service /etc/systemd/system/
sudo chown -R horys:horys /opt/horys /var/lib/horys
sudo chmod 600 /opt/horys/horys-server.env /opt/horys/yi-devices.json

# 3. Revisar /opt/horys/horys-server.env (pastas, retenção, bind)

# 4. Ligar
sudo systemctl daemon-reload
sudo systemctl enable --now horys-server
sudo systemctl status horys-server
journalctl -u horys-server -f            # acompanhar logs
```

O painel fica em `http://<ip-do-servidor>:8790/`.

## Windows (uso local)

```powershell
cd horys-native
# Sobe o servidor com gravação ligada (padrão: C:\horys-gravacoes, segmentos de 1 h)
.\scripts\run-server.ps1
# Teste rápido com segmentos de 1 minuto e retenção de 24 h:
.\scripts\run-server.ps1 -SegmentSeconds 60 -RetentionHours 24
```

Abra `http://127.0.0.1:8790/` no navegador.

### Windows como serviço (início automático)

Para rodar 24 h no Windows sem janela de terminal, registre como serviço com o
[WinSW](https://github.com/winsw/winsw) ou `sc.exe`. Exemplo com `sc.exe`:

```powershell
# Defina as variáveis de ambiente de máquina uma vez (como administrador):
[Environment]::SetEnvironmentVariable('HORYS_RECORD_DIR','D:\horys-gravacoes','Machine')
[Environment]::SetEnvironmentVariable('HORYS_SEGMENT_SECONDS','3600','Machine')
[Environment]::SetEnvironmentVariable('HORYS_CAMERA_CONFIG','C:\horys\yi-devices.json','Machine')
# Crie o serviço apontando para o binário release:
sc.exe create HorysServer binPath= "C:\horys\horys-server.exe" start= auto
sc.exe start HorysServer
```

## Variáveis de ambiente

| Variável | Padrão | Descrição |
|---|---|---|
| `HORYS_CAMERA_CONFIG` | `secrets/yi-devices.json` | JSON com câmeras e credenciais |
| `HORYS_RECORD_DIR` | (vazio = sem gravação) | Pasta base das gravações |
| `HORYS_SEGMENT_SECONDS` | `3600` | Duração de cada segmento MP4 |
| `HORYS_RETENTION_HOURS` | `0` (ilimitado) | Idade máxima antes de apagar |
| `HORYS_LIVE_DIR` | `../../live` | Pasta efêmera dos segmentos HLS |
| `HORYS_BIND_HOST` | `127.0.0.1` | `0.0.0.0` expõe na rede |
| `HORYS_FFMPEG` | `ffmpeg` no PATH | Caminho do executável FFmpeg |

Segredos ficam apenas no `HORYS_CAMERA_CONFIG`; a API (`/api/cameras`) e os logs
não expõem credenciais.
