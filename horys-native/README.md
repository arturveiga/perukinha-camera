# Horys Camera

Cliente aberto e local para câmeras Yi IoT compatíveis. O projeto contém um
aplicativo nativo para Windows/Linux e um serviço headless opcional.

## Compatibilidade confirmada

Testado fisicamente com quatro câmeras **Yi IoT modelo de firmware `10000`**,
incluindo unidades PTZ comercializadas sob marcas diferentes no ecossistema
Yi IoT. Como os nomes impressos na caixa variam por fabricante, a confirmação
de compatibilidade deve ser feita pelo protocolo/identidade retornada pela API.

Protocolos e formatos implementados:

- PPPP/CS2 (`F1`, `D1` e `D2`) para descoberta, sessão direta e relay;
- TNP v1/v2 para vídeo e mensagens de controle;
- autenticação IOCTRL e comandos de vídeo/PTZ;
- vídeo H.264 1280×720;
- descoberta LAN UDP na porta 32108;
- bootstrap/relay dinâmico usando `InitString` e `License` da câmera;
- modo AP Yi `CAM_...` em `192.168.10.1:6000` para diagnóstico e preview;
- API HTTP local, HLS opcional e gravação MP4 fragmentada.

Outros modelos TNP/PPPP podem funcionar, mas devem ser considerados não
testados. ONVIF, RTSP puro e câmeras Xiaomi que não usam o backend Yi IoT não
são suportados atualmente.

## Requisitos

- Rust estável via [rustup](https://rustup.rs/).
- Windows 10/11 x86_64 com Visual Studio Build Tools e a carga **Desktop development with C++**.
- Linux x86_64 com glibc (Ubuntu 22.04 ou mais recente).
- No Linux: `build-essential` e `pkg-config` para as futuras integrações nativas.
- FFmpeg para decodificação, HLS e gravação.

## Compilar e testar

Windows PowerShell:

```powershell
.\scripts\build.ps1
```

Linux/macOS:

```bash
./scripts/build.sh
```

Copie `config/yi-devices.example.json` para
`~/.horys-camera/yi-devices.json`, preencha com as credenciais da sua câmera e
inicie o servidor:

```text
cargo run -p horys-server
```

O caminho pode ser substituído pela variável `HORYS_CAMERA_CONFIG`. O bind padrão é
`127.0.0.1:8790`. Verifique com `GET /health` e consuma o H.264 nativo em
`GET /cameras/{nome}/live.h264`, por exemplo:

```powershell
curl.exe --output quintal.h264 http://127.0.0.1:8790/cameras/Quintal/live.h264
```

Rotas disponíveis:

- `GET /health`
- `GET /api/cameras`
- `GET /cameras/{nome}/live.h264`
- `GET /cameras/{nome}/hls/stream.m3u8`
- `POST /cameras/{nome}/ptz/{up|down|left|right|stop}`

Stream e PTZ reutilizam um único worker e uma única sessão PPPP por câmera.
Cada câmera deve fornecer também o `initString` retornado pela API TNP. O cliente
decodifica essa configuração e usa os servidores bootstrap corretos para a família
do dispositivo, sem depender de endpoints fixos capturados de outra câmera.
O HLS requer FFmpeg; `HORYS_FFMPEG` pode apontar para um executável específico e
`HORYS_LIVE_DIR` altera o diretório dos segmentos.

As gravações usam por padrão `~/Horys Camera/Gravacoes` tanto no Windows quanto
no Linux. `HORYS_RECORD_DIR` escolhe outra pasta; um valor vazio desativa a
gravação. O aplicativo desktop oferece um seletor visual e persiste a escolha.

Se uma câmera continuar acessível pelo relay mas responder com falha de autenticação,
renove as credenciais com `..\yi-cloud.ps1`; a senha de visualização pode mudar após
reinicialização ou atualização da câmera.

## Estrutura

- `horys-core`: pacotes TNP, autenticação, criptografia e comandos.
- `horys-pppp`: transporte PPPP/CS2 relay nativo, com descoberta dinâmica, handshake autenticado e DRW confiável.
- `horys-server`: API HTTP e stream H.264 headless.
- `desktop`: aplicativo Rust/egui nativo, sem WebView, com grade, ampliação,
  PTZ e escolha da pasta de gravações.

Nenhuma credencial, captura de rede, APK, firmware ou material de engenharia
reversa deve ser enviado ao repositório público. Veja `.gitignore`.

## Aplicativo nativo

```powershell
cargo build --release -p horys-server
cd desktop
cargo build --release
```

Copie `horys-server.exe` para a mesma pasta de `horys-desktop.exe` ao montar uma
distribuição. Durante o desenvolvimento, o app também encontra o binário no
`target/release` do workspace.

