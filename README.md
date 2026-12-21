# Horys Camera

Cliente aberto e local para câmeras **Yi IoT** (a família vendida com o app
"Yi IoT" / Kami, inclusive sob outras marcas). Vê o vídeo, move o PTZ, grava em
disco e segue uma pessoa com IA, sem depender do app oficial.

Tudo em Rust, mais um worker de IA em Python. Licença MIT.

> **Status:** projeto pessoal, funcional em casa com 4 câmeras. Não é um
> produto pronto. Espere ter que ler código e ajustar coisas.

---

## Sumário

- [Por que existe](#por-que-existe)
- [Compatibilidade](#compatibilidade)
- [Como funciona](#como-funciona)
- [Estrutura do repositório](#estrutura-do-repositório)
- [Começo rápido](#começo-rápido)
- [Credenciais das câmeras](#credenciais-das-câmeras)
- [Servidor (`horys-server`)](#servidor-horys-server)
- [App desktop](#app-desktop)
- [Acompanhamento de pessoas (IA)](#acompanhamento-de-pessoas-ia)
- [Deploy 24 h no Linux](#deploy-24-h-no-linux)
- [Problemas comuns](#problemas-comuns)
- [Desenvolvimento e testes](#desenvolvimento-e-testes)
- [Segurança](#segurança)
- [Aviso legal](#aviso-legal)
- [Licença](#licença)

---

## Por que existe

As câmeras Yi IoT **não falam RTSP nem ONVIF**. O único caminho até o vídeo é
o protocolo P2P proprietário **PPPP/CS2** (o mesmo SDK usado por muitas
câmeras chinesas baratas), com o protocolo **TNP** por cima. Clientes abertos
como o YooFree, o go2rtc e o Frigate não conseguem abrir essas câmeras
direto.

O Horys reimplementa esse caminho em Rust: descoberta, relay, handshake
autenticado, canal de dados confiável (DRW), autenticação IOCTRL, vídeo H.264
cifrado e comandos de PTZ. Com isso as câmeras viram um stream HTTP/HLS comum,
que qualquer navegador ou ferramenta consegue ler.

## Compatibilidade

**Testado de verdade:** quatro câmeras Yi IoT com **modelo de firmware
`10000`**, incluindo PTZ de marcas diferentes. O nome na caixa varia. O que
importa é a câmera aparecer no app Yi IoT e usar PPPP/TNP.

**Pode funcionar, sem teste:** outras câmeras Yi/Kami que usam PPPP/TNP.

**Não funciona:** câmeras só RTSP/ONVIF, câmeras Xiaomi (Mi Home) e câmeras
Yi com firmware alternativo (yi-hack). Essas já têm RTSP e não precisam do
Horys.

| Recurso | Estado |
|---|---|
| Vídeo H.264 1280×720 ao vivo | ✅ |
| Áudio AAC | ✅ |
| PTZ (cima, baixo, esquerda, direita, parar) | ✅ |
| Posição "casa" e retorno | ✅ |
| Gravação MP4 em segmentos com retenção | ✅ |
| Painel web (HLS) | ✅ |
| App desktop Windows/Linux com grade de câmeras | ✅ |
| Seguir pessoa com IA (YOLOX + ByteTrack) | ✅, ainda sem homologação longa |
| Conexão direta P2P sem relay | ⚠️ parcial; o relay é o caminho principal |
| Obter credenciais sem conta Yi | ❌ (veja [Credenciais](#credenciais-das-câmeras)) |

## Como funciona

```text
           ┌───────────── nuvem Yi / CS2 ─────────────┐
           │  servidores bootstrap  ──►  servidor relay │
           └───────────────▲──────────────────▲────────┘
                           │ UDP PPPP         │ UDP PPPP
 ┌──────────┐              │                  │
 │ câmera   │◄─────────────┘                  │
 │ Yi IoT   │                                 │
 └──────────┘                                 │
                                  ┌───────────┴───────────┐
                                  │      horys-server      │  Linux ou Windows
                                  │  sessão PPPP por câmera│
                                  │  vídeo + PTZ + gravação│
                                  └──┬──────────┬──────────┘
                     HTTP :8790      │          │  HTTP (resultados)
              ┌──────────────────────┘          └──────────────┐
      ┌───────┴────────┐  ┌──────────────┐          ┌──────────┴────────┐
      │ navegador (HLS)│  │ app desktop  │          │ horys-tracker (IA)│
      └────────────────┘  └──────────────┘          └───────────────────┘
```

Passos de uma conexão:

1. O `initString` da câmera é decodificado e vira a lista de servidores
   bootstrap daquela família de dispositivos (`decode_server_string`).
2. O cliente pede ao bootstrap a lista de relays (`0x87`).
3. Login no relay assinado com HMAC-SHA1 da connect key (`0x70`→`0x71`,
   `0x74`→`0x75`).
4. Alocação de rota no relay (`0x80`→`0x82`) e entrada na sala (`0x83`/`0x85`).
5. Handshake da sessão com a câmera, autenticado dos dois lados (`0x50`/`0x51`).
6. Daí em diante, canal DRW confiável (`0xd0` dados, `0xd1` ack), com
   reordenação por número de sequência.
7. Por cima do DRW vem o TNP: autenticação IOCTRL com a senha de
   visualização, pedido de vídeo, PTZ. Os quadros H.264 chegam cifrados com
   AES-128, e a chave sai da senha de visualização.

Também existe o **modo AP**: a câmera recém-resetada abre uma rede Wi-Fi
`CAM_...` e responde em `192.168.10.1`. O Horys usa esse modo para
diagnóstico e preview sem nuvem (`examples/ap_stream.rs`).

Os detalhes de cada pacote estão comentados em
[`horys-native/crates/horys-pppp/src/wire.rs`](horys-native/crates/horys-pppp/src/wire.rs)
e [`relay.rs`](horys-native/crates/horys-pppp/src/relay.rs), com exemplos em
hexadecimal tirados de capturas reais.

## Estrutura do repositório

```text
horys-native/
├── crates/
│   ├── horys-core/     TNP: pacotes, IOCTRL, AES, comandos de vídeo/PTZ, QR de pareamento
│   ├── horys-pppp/     transporte PPPP/CS2: discovery, relay, handshake, DRW
│   └── horys-server/   servidor HTTP: HLS, H.264 cru, áudio, PTZ, gravação, painel web
├── desktop/            app nativo Rust/egui (Windows/Linux): grade, zoom, PTZ, IA, pareamento
├── ai/                 worker de IA em Python (YOLOX nano ONNX + ByteTrack) e homing
├── deploy/             units systemd e exemplo de .env
├── config/             yi-devices.example.json
├── scripts/            build, deploy e manutenção (PowerShell/sh)
└── tools/              captura de tráfego para engenharia reversa (Windows)
```

## Começo rápido

Requisitos:

- Rust estável ([rustup](https://rustup.rs/)).
- Windows: Visual Studio Build Tools com **Desktop development with C++**.
- Linux: `build-essential`, `pkg-config`.
- FFmpeg no `PATH`, usado pelo HLS e pela gravação.
- Python 3.10+, só para a IA.

```powershell
git clone https://github.com/arturveiga/perukinha-camera.git
cd perukinha-camera/horys-native
.\scripts\build.ps1          # Linux/macOS: ./scripts/build.sh
```

1. Crie `~/.horys-camera/yi-devices.json` a partir de
   [`config/yi-devices.example.json`](horys-native/config/yi-devices.example.json)
   (veja a próxima seção).
2. Suba o servidor:
   ```powershell
   cargo run --release -p horys-server
   ```
3. Abra `http://127.0.0.1:8790/` no navegador.

## Credenciais das câmeras

Cada câmera precisa de cinco valores. **Todos vêm da sua conta Yi IoT**: a
câmera precisa estar pareada no app oficial pelo menos uma vez.

```json
{
  "devices": [
    {
      "name": "Quintal",
      "p2pid": "TNPXXX-000000-XXXXX",
      "initString": "CONFIGURACAO_FORNECIDA_PELO_DISPOSITIVO",
      "license": "CHAVE:LICENCA",
      "viewPassword": "SENHA_DE_VISUALIZACAO",
      "p2pEncrypt": true
    }
  ]
}
```

| Campo | O que é |
|---|---|
| `name` | Nome livre. Vira o `{nome}` das rotas HTTP. |
| `p2pid` | ID PPPP da câmera (`PREFIXO-SERIAL-SUFIXO`). |
| `initString` | Texto codificado (letras `A`–`P`) com os servidores bootstrap. |
| `license` | `connectkey:licença`. A parte antes do `:` assina o relay. |
| `viewPassword` | Senha de visualização. Autentica o TNP e gera a chave AES do vídeo. |
| `p2pEncrypt` | `true` na maioria. Define se a senha vai em HMAC ou em claro. |

**Como obter:** a API da nuvem Yi (`/v4/devices/list`) devolve esses campos
para uma sessão logada. O script
[`scripts/refresh-view-passwords.ps1`](horys-native/scripts/refresh-view-passwords.ps1)
mostra a chamada assinada. Ele espera no mesmo JSON os campos de sessão
`base`, `userid`, `token` e `token_secret`. **O login que gera essa sessão não
está no repositório.** Para reproduzir, capture o tráfego do app Yi IoT com a
sua própria conta e copie os campos. Contribuições de um login limpo são
bem-vindas.

> ⚠️ Este arquivo dá acesso total ao vídeo das suas câmeras. Nunca versione,
> e use `chmod 600` no servidor. O `.gitignore` já ignora `secrets/`.

## Servidor (`horys-server`)

Binário único, sem interface. Mantém **uma sessão PPPP por câmera**, dividida
entre vídeo, PTZ e gravação.

Rotas principais (porta fixa `8790`):

| Rota | Uso |
|---|---|
| `GET /` | Painel web com as câmeras |
| `GET /health` | Verificação de vida |
| `GET /api/cameras` | Lista de câmeras (sem credenciais) |
| `GET /cameras/{nome}/hls/stream.m3u8` | Vídeo ao vivo HLS |
| `GET /cameras/{nome}/live.h264` | H.264 cru (bom para `ffplay` ou go2rtc) |
| `GET /cameras/{nome}/audio.aac` | Áudio |
| `POST /cameras/{nome}/ptz/{up\|down\|left\|right\|stop}` | PTZ |
| `POST /cameras/{nome}/home`, `/home/return` | Salvar e voltar à posição casa |
| `GET /cameras/{nome}/recordings` | Lista e download das gravações |
| `GET/POST /cameras/{nome}/settings`, `/tracking`, `/ai/status` | Ajustes e IA |

```powershell
curl.exe --output quintal.h264 http://127.0.0.1:8790/cameras/Quintal/live.h264
curl.exe -X POST http://127.0.0.1:8790/cameras/Quintal/ptz/left
```

Variáveis de ambiente:

| Variável | Padrão | Descrição |
|---|---|---|
| `HORYS_CAMERA_CONFIG` | `~/.horys-camera/yi-devices.json` | JSON das câmeras |
| `HORYS_BIND_HOST` | `127.0.0.1` | `0.0.0.0` expõe na rede local |
| `HORYS_RECORD_DIR` | `~/Horys Camera/Gravacoes` | Pasta das gravações; vazio desliga |
| `HORYS_SEGMENT_SECONDS` | `3600` | Duração de cada MP4 |
| `HORYS_RETENTION_HOURS` | `0` (guarda tudo) | Apaga gravações mais velhas |
| `HORYS_LIVE_DIR` | `live/` na raiz do repo (caminho fixado na compilação) | Segmentos HLS efêmeros; defina em produção |
| `HORYS_SETTINGS_FILE` | `horys-settings.json` ao lado da config | Ajustes por câmera (IA, inversão etc.) |
| `HORYS_FFMPEG` | `ffmpeg` no PATH | Caminho do FFmpeg |

## App desktop

App nativo Rust/egui, sem WebView, para Windows e Linux. Ele **conecta a um
`horys-server`** (local ou em outra máquina da rede) e mostra:

- grade com todas as câmeras e zoom em uma;
- PTZ por botões, inversão de eixo por câmera;
- liga e desliga a IA, escolhe o alvo, máscaras e horários;
- gera o **QR de pareamento** Wi-Fi da Yi, para adicionar câmera nova sem o app.

```powershell
cd horys-native/desktop
cargo run --release
```

O endereço do servidor é configurado na própria tela, ou por
`HORYS_SERVER_URL`. Mais em [`desktop/README.md`](horys-native/desktop/README.md).

## Acompanhamento de pessoas (IA)

Roda ao lado do servidor, como serviço `horys-tracker`. Pega quadros, detecta
pessoas com **YOLOX nano (ONNX Runtime, CPU)**, mantém a identidade com
**ByteTrack** e manda pulsos curtos de PTZ para manter o alvo no centro.
Quando perde a pessoa, volta para a posição casa (homing).

- Tudo local. Nenhum quadro sai da máquina e nenhum quadro é salvo.
- Vem desligado por padrão. Mexer no PTZ manualmente cancela a IA.
- O servidor força a parada do motor mesmo se a IA travar.

Instalação e limites em [`ai/README.md`](horys-native/ai/README.md).
Requisitos e decisões de projeto em
[`automatacaoia.md`](horys-native/automatacaoia.md).

## Deploy 24 h no Linux

Guia completo em [`deploy/README.md`](horys-native/deploy/README.md). Resumo:

```bash
cd horys-native
cargo build --release -p horys-server
sudo useradd --system --home /opt/horys --shell /usr/sbin/nologin horys
sudo install -d -o horys -g horys /opt/horys /var/lib/horys/gravacoes /var/lib/horys/live
sudo install -o horys -g horys target/release/horys-server /opt/horys/
sudo install -o horys -g horys -m 600 ~/yi-devices.json /opt/horys/
sudo install -m 600 deploy/horys-server.env.example /opt/horys/horys-server.env
sudo cp deploy/horys-server.service deploy/horys-tracker.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now horys-server
```

Os scripts em `scripts/` (`deploy-tracker.ps1`, `fix-cameras.ps1` etc.)
automatizam isso a partir do Windows por SSH. O `-Remote usuario@ip` é
obrigatório. Os botões de manutenção do app desktop usam o usuário SSH da
variável `HORYS_SSH_USER`; sem ela, perguntam no terminal.

## Problemas comuns

**Câmera presa em "conectando", mas funciona no app Yi.**
A senha de visualização mudou, o que acontece após reiniciar ou atualizar a
câmera. Rode `scripts/refresh-view-passwords.ps1`, copie o JSON para o
servidor e reinicie o `horys-server` (`scripts/fix-cameras.ps1` faz tudo).

**`nenhum relay aceitou o login`.**
`license` errada, ou a câmera está em outra conta. Confira a parte antes do
`:`.

**`HMAC do handshake R2P inválido`.**
A connect key não é a da câmera.

**Vídeo atrasa cada vez mais.**
O cliente reinicia a sessão sozinho quando passa de 2 MiB atrasado. Se
acontece sempre, a banda até o relay é o gargalo.

**HLS não abre.**
FFmpeg ausente. Instale ou aponte `HORYS_FFMPEG`.

## Desenvolvimento e testes

```powershell
cd horys-native
cargo test --workspace
cargo test --manifest-path desktop/Cargo.toml
ai/.venv/Scripts/python.exe -m unittest discover -s ai -p "test_*.py"
```

Exemplos úteis em `crates/horys-pppp/examples/`:

- `relay_probe.rs`: testa só a descoberta e o relay de uma câmera.
- `native_stream.rs`: abre a sessão completa e grava o H.264.
- `ap_stream.rs`: vídeo direto pelo modo AP `CAM_...`.

**Engenharia reversa:** os formatos foram confirmados por análise estática da
biblioteca PPPP do app Android e por capturas `pktmon`/pcap (`tools/`). As
capturas, os APKs e as anotações **não estão no repositório** de propósito,
porque contêm credenciais e material de terceiros. Os testes guardam só os
trechos de pacote necessários, já anonimizados.

Contribuições: abra uma issue com modelo e firmware da câmera e o log do
`horys-server`. Apague das capturas o `p2pid`, a `license` e a senha.

## Segurança

- A API HTTP **não tem autenticação**. Deixe `HORYS_BIND_HOST=127.0.0.1` ou
  exponha só na rede local. **Nunca** abra a porta 8790 para a internet: use
  VPN (WireGuard, Tailscale).
- O JSON de credenciais dá acesso ao vídeo. Guarde com permissão `600`.
- A conexão continua passando pelos relays da nuvem CS2/Yi. O vídeo vai
  cifrado com a senha de visualização, mas a nuvem vê os metadados da conexão.

## Aviso legal

Projeto independente, sem ligação com Yi, Kami, Xiaomi ou CS2 Network. As
marcas pertencem aos donos. A engenharia reversa foi feita para
interoperabilidade com câmeras do próprio autor. Use só com câmeras suas.

## Licença

[MIT](LICENSE). Componentes de terceiros da IA (YOLOX Apache-2.0,
Supervision MIT, ONNX Runtime MIT) estão listados em
[`ai/README.md`](horys-native/ai/README.md).
