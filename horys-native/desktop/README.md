# Horys Camera Desktop

Aplicativo nativo para Windows e Linux. A interface é desenhada por Rust/egui
e o vídeo H.264 é decodificado pelo FFmpeg diretamente para texturas RGBA. Não
há WebView nem dependência de HLS.

## Recursos

- grade de todas as câmeras;
- clique em uma câmera para ampliar;
- controles PTZ em direcional (mouse ou teclado), com parada ao soltar;
- áudio ao vivo da câmera com botão Ouvir/Silenciar;
- inicia e encerra o `horys-server` local;
- escolha da pasta de gravações;
- padrão portátil: `~/Horys Camera/Gravacoes` (`%USERPROFILE%` no Windows);
- configuração persistida em `%APPDATA%/HorysCamera/desktop.json` no Windows e
  `~/.config/HorysCamera/desktop.json` no Linux.

## QR code após reset

Use **Gerar QR code / configurar câmera** na barra superior. Informe SSID e
senha Wi-Fi 2,4 GHz e clique em **Gerar QR com minha conta Yi**. O aplicativo
usa a sessão em `HORYS_CAMERA_CONFIG` ou `~/.horys-camera/yi-devices.json` para
obter uma chave temporária. A senha fica somente em memória; fechar a janela
limpa o formulário. O QR é retirado da tela após dois minutos.

Gere o QR no momento do pareamento. Ele não serve como backup permanente e não
reseta câmeras. Este fluxo ainda depende da nuvem Yi. A janela não confirma
automaticamente que a câmera concluiu o vínculo; confirme na câmera e atualize
as credenciais locais após o pareamento. Uma sessão expirada precisa de novo
login pelo fluxo existente `REA/tools/yi-cloud.ps1`.

## IA

Consulte [instalação, controles e limites](../ai/README.md).

## Validação de áudio e vídeo — 2026-10-26

Corrigidos descarte indevido dos P-frames, acúmulo de quadros da interface e
detecção de atraso que confundia diferença entre relógios com latência.
Áudio TNP v2 agora decifra todos os blocos AES completos e é solicitado ao
abrir a escuta. A câmera Quintal entregou vídeo e permitiu executar IA ao vivo,
mas não entregou fluxo de áudio nos testes HTTP/FFprobe. Ouvir câmera ainda
precisa de diagnóstico físico/protocolo nessa unidade; não foi homologado.
As demais unidades apresentaram espera por primeiro quadro ou falha de relay.
Não há medição conclusiva de latência ponta a ponta das quatro câmeras.

## Compilar o aplicativo

Primeiro compile o serviço e depois o aplicativo:

```powershell
cd horys-native
cargo build --release -p horys-server
cd desktop
cargo build --release
```

O aplicativo procura `horys-server.exe` ao lado do executável e também na pasta
`target/release` do workspace durante o desenvolvimento. Os caminhos podem ser
sobrescritos com `HORYS_SERVER`, `HORYS_FFMPEG` e `HORYS_FFPLAY`.
