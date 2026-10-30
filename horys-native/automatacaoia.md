# Automação por IA: detecção e acompanhamento de pessoas

## Estado da implementação — 2026-10-26

Pipeline local YOLOX nano/ONNX Runtime CPU + ByteTrack implementado em `ai/`,
integrado ao desktop com seleção por ID, máscaras, horários, controle por pulsos,
parada no servidor e auditoria. A IA permanece desligada por padrão.
Veja [instalação e evidências](ai/README.md). A entrada oficial do modelo é
416×416 com letterbox; WinML continua pendente. Os critérios físicos de
latência, CPU com quatro câmeras e rastreamento por dois minutos ainda não
foram homologados. O restante deste documento conserva os requisitos originais.

## Objetivo

Adicionar ao Horys um modo opcional em que uma câmera PTZ detecta uma pessoa,
mantém sua identidade entre quadros e move o enquadramento suavemente para
conservá-la perto do centro. Todo o processamento deve ser local; nenhum frame
precisa sair do computador.

## Arquitetura recomendada

1. O decodificador já usado pelo app entrega um frame reduzido (por exemplo,
   640×360) ao pipeline de IA entre 5 e 10 vezes por segundo.
2. Um detector ONNX retorna somente caixas da classe `person`, confiança e
   coordenadas.
3. ByteTrack associa as detecções no tempo e fornece um ID estável. Ele é uma
   boa primeira versão porque recupera objetos parcialmente ocultos usando
   também detecções de baixa confiança.
4. Um seletor escolhe o alvo: maior pessoa, pessoa mais próxima do centro ou
   alvo escolhido pelo usuário. Nunca trocar de pessoa imediatamente; aplicar
   uma janela de persistência.
5. Um controlador calcula o erro entre o centro da caixa e o centro do vídeo.
   Fora de uma zona morta, envia pulsos PTZ curtos; dentro dela, envia `stop`.
6. O movimento deve ter limite de frequência, velocidade e duração, além de
   `stop` obrigatório quando o alvo some, a sessão cai ou o usuário intervém.

Fluxo:

```text
H.264 -> frame RGB -> detector de pessoas -> ByteTrack -> seletor de alvo
      -> filtro de movimento -> controlador PTZ -> câmera
```

## Runtime de inferência

Para Windows, usar ONNX Runtime via **WinML** é a opção preferida atualmente:
ele escolhe dinamicamente CPU/GPU/NPU e aceita `VideoFrame`. DirectML ainda é
suportado, mas está em manutenção sustentada. No Linux, usar ONNX Runtime CPU,
CUDA ou OpenVINO conforme o hardware.

Fontes:

- [ONNX Runtime para Windows e recomendação WinML](https://onnxruntime.ai/docs/get-started/with-windows.html)
- [Execution Providers do ONNX Runtime](https://onnxruntime.ai/docs/execution-providers/)
- [DirectML Execution Provider](https://onnxruntime.ai/docs/execution-providers/DirectML-ExecutionProvider.html)
- [ByteTrack, artigo ECCV 2022](https://www.ecva.net/papers/eccv_2022/papers_ECCV/papers/136820001.pdf)
- [Rastreamento e configuração ByteTrack/BoT-SORT](https://docs.ultralytics.com/modes/track/)

## Etapas de implementação

### 1. Telemetria PTZ

- medir quanto a imagem desloca para cada pulso `left/right/up/down`;
- descobrir limites mecânicos e comportamento de `stop` por modelo;
- registrar apenas métricas, nunca credenciais ou imagens por padrão.

### 2. Detector

- escolher um modelo pequeno com licença compatível com o repositório;
- exportar para ONNX com entrada fixa, inicialmente 640×384;
- criar benchmark CPU/GPU e exigir pelo menos 8 inferências/s em uma câmera;
- manter o modelo fora do Git quando a licença ou o tamanho exigirem download.

### 3. Rastreador

- implementar ByteTrack como módulo independente do detector;
- conservar tracks perdidos por 0,5–1,5 s para lidar com oclusões;
- adicionar testes com gravações autorizadas e métricas IDF1/HOTA simplificadas;
- avaliar BoT-SORT/ReID somente se houver trocas frequentes de identidade.

### 4. Controle PTZ

- zona morta inicial: 15% centrais da largura e altura;
- pulsos de 80–200 ms, no máximo 4 comandos/s;
- suavização exponencial do centro da pessoa;
- histerese para impedir tremor;
- `stop` após cada pulso e imediatamente quando perder o alvo;
- limites configuráveis e botão de emergência no app.

### 5. Interface

- alternador “Acompanhar pessoa” por câmera;
- clique em uma pessoa para fixar o ID desejado;
- caixas e IDs desenhados como overlay;
- indicador claro quando a câmera está sendo movida pela IA;
- desativação automática quando o usuário usa o PTZ manual.

### 6. Privacidade e segurança

- inferência local por padrão;
- não usar reconhecimento facial na primeira versão;
- não armazenar frames de IA sem consentimento explícito;
- máscara de zonas privadas e horários de funcionamento;
- evento de auditoria para início/fim do acompanhamento;
- recurso desativado por padrão.

## Critérios de aceite da primeira versão

- acompanha uma pessoa por dois minutos sem oscilar continuamente;
- para em até 300 ms após perder o alvo ou desativar o recurso;
- não envia mais de quatro comandos PTZ por segundo;
- mantém a interface responsiva com quatro câmeras;
- funciona offline depois que modelo e dependências estão instalados;
- CPU abaixo de 60% no equipamento-alvo ou aceleração automática disponível;
- testes unitários do controlador não dependem de uma câmera física.

## Decisões pendentes

- modelo ONNX e licença de redistribuição;
- política quando várias pessoas aparecem;
- aceleração mínima exigida no Windows 10 versus Windows 11 24H2+;
- calibração PTZ automática ou perfis por modelo;
- retenção de eventos e integração futura com notificações remotas.
