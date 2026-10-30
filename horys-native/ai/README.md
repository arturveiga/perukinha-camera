# Acompanhamento local de pessoas

No desktop, abra uma câmera e ative **Acompanhar pessoa com IA**. Clique em uma
caixa para fixar o alvo; o direcional manual e a parada geral cancelam a IA.
O acompanhamento começa desligado em cada abertura do aplicativo.

## Instalação

Windows, na raiz `horys-native`:

```powershell
.\ai\setup.ps1
```

Linux:

```sh
python3 -m venv ai/.venv
ai/.venv/bin/python -m pip install -r ai/requirements.txt
ai/.venv/bin/python ai/setup_model.py
```

O setup baixa o modelo oficial YOLOX nano, verifica SHA-256 e carrega o grafo
ONNX antes de aceitar o arquivo. A execução posterior funciona offline.
Distribua a pasta `ai` junto do aplicativo, ou defina `HORYS_AI_DIR`.
`HORYS_AI_PYTHON` permite escolher um Python com as dependências instaladas.

## Implementação e limites

- ONNX Runtime CPU, YOLOX nano com entrada 416×416 e ByteTrack. O frame 640×360
  recebe letterbox; as coordenadas voltam ao vídeo original. WinML não foi integrado.
- Até 10 submissões/s por câmera; frames antigos são descartados. Um resultado
  com mais de 250 ms não autoriza movimento.
- Alvo central ou maior, seleção por ID, persistência e filtro exponencial.
  Zona morta central de 15%, com limiar de entrada maior para reduzir oscilações.
- Pulsos de 80–200 ms, intervalo mínimo de 550 ms entre movimentos automáticos.
  O servidor aplica o prazo de parada mesmo se a interface travar. Paradas de
  emergência têm prioridade sobre o limite normal de comandos.
- Perda de foco, intervenção manual, falha da sessão e falta de resultados
  interrompem o acompanhamento. Direções podem ser invertidas por câmera.
- Horários usam o relógio local do computador. Máscaras são relativas ao
  enquadramento: movem-se com a imagem, não representam zonas fixas do ambiente.
  Elas excluem pixels da IA e do overlay, **não ocultam o vídeo gravado**.
- Não há reconhecimento facial nem identidade persistente após reiniciar o
  rastreador. A IA não salva frames. Auditoria local guarda início/fim e motivo.

## Verificação

```powershell
ai/.venv/Scripts/python.exe -m unittest discover -s ai -p test_worker.py
ai/.venv/Scripts/python.exe ai/worker.py --benchmark 80
cargo test --manifest-path desktop/Cargo.toml
cargo test --workspace
```

Na máquina de desenvolvimento, benchmark isolado de 80 inferências sintéticas
atingiu aproximadamente 72 FPS em CPU. Isso não mede FPS de quatro câmeras,
latência de rede ou consumo total do aplicativo. Cinco testes Python cobrem
rastreamento, perda de frames, máscaras e protocolo real do subprocesso.

Permanecem necessários ensaios físicos de dois minutos com pessoas caminhando,
oclusões e quatro câmeras simultâneas para medir latência, CPU total, IDF1/HOTA
e confirmar a parada mecânica e a calibração dos eixos em cada modelo.

## Fontes e licenças

- [YOLOX](https://github.com/Megvii-BaseDetection/YOLOX): Apache-2.0,
  Copyright 2021–2022 Megvii Inc.; modelo `yolox_nano.onnx`, release 0.1.1rc0.
- [Supervision](https://github.com/roboflow/supervision): MIT,
  Copyright 2022 Roboflow; implementação ByteTrack usada pelo worker.
- [ONNX Runtime](https://github.com/microsoft/onnxruntime): MIT.

As licenças completas das dependências Python estão nos respectivos pacotes
instalados. Preserve os avisos ao redistribuir bibliotecas e modelo.
