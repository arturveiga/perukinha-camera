"""Download explicit and separate from inference; runtime is fully offline."""
from pathlib import Path
import hashlib
import urllib.request

ROOT = Path(__file__).resolve().parent
URL = 'https://github.com/Megvii-BaseDetection/YOLOX/releases/download/0.1.1rc0/yolox_nano.onnx'
SHA256 = 'c789161ed43c8269fcd4e67c67eeeb4e80c622da2eb296a20bc6007bd18a0b7d'

if __name__ == '__main__':
    folder = ROOT / 'models'
    folder.mkdir(exist_ok=True)
    model = folder / 'yolox_nano.onnx'
    if not model.exists():
        temporary = folder / 'yolox_nano.onnx.part'
        urllib.request.urlretrieve(URL, temporary)
        if hashlib.sha256(temporary.read_bytes()).hexdigest() != SHA256:
            raise ValueError('Checksum do modelo inesperado; download não instalado')
        # Validate the graph before promoting the download.
        import onnxruntime as ort
        ort.InferenceSession(str(temporary), providers=['CPUExecutionProvider'])
        temporary.replace(model)
    digest = hashlib.sha256(model.read_bytes()).hexdigest()
    if digest != SHA256: raise ValueError('Checksum do modelo instalado inválido')
    print(f'Modelo: {model.name}; SHA256: {digest}')
