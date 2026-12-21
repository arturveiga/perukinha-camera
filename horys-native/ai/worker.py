"""Offline YOLOX + ByteTrack worker. stdin: JSON header + RGBA; stdout: JSON.

No network access, image recording, face identification or camera credentials.
Model output is the raw official YOLOX ONNX export (decode_in_inference=False).
"""
import argparse
import json
import sys
import time
from pathlib import Path

import cv2
import numpy as np
import onnxruntime as ort
import supervision as sv

cv2.setNumThreads(1)


class Detector:
    def __init__(self, model, provider='CPUExecutionProvider', threads=2):
        if provider not in ort.get_available_providers():
            raise ValueError(f'Execution provider indisponível: {provider}')
        options = ort.SessionOptions()
        options.intra_op_num_threads = threads
        options.inter_op_num_threads = 1
        options.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
        options.enable_mem_pattern = provider != 'DmlExecutionProvider'
        self.session = ort.InferenceSession(str(model), sess_options=options,
                                           providers=[provider, 'CPUExecutionProvider'] if provider != 'CPUExecutionProvider' else [provider])
        self.input = self.session.get_inputs()[0]
        shape = self.input.shape
        if len(shape) != 4 or shape[0:2] != [1, 3] or not all(isinstance(n, int) for n in shape):
            raise ValueError('Esperado YOLOX com entrada fixa [1,3,H,W]')
        self.height, self.width = shape[2:]
        grids, strides = [], []
        for stride in (8, 16, 32):
            y, x = np.mgrid[:self.height // stride, :self.width // stride]
            grids.append(np.stack((x, y), axis=-1).reshape(-1, 2))
            strides.append(np.full((x.size, 1), stride))
        self.grid = np.concatenate(grids)
        self.strides = np.concatenate(strides)

    def detect(self, rgba, zones=()):
        h, w = rgba.shape[:2]
        bgr = cv2.cvtColor(rgba, cv2.COLOR_RGBA2BGR)
        # Private zones are removed before inference, not just hidden overlays.
        for x1, y1, x2, y2 in zones:
            bgr[int(y1*h):int(np.ceil(y2*h)), int(x1*w):int(np.ceil(x2*w))] = 114
        ratio = min(self.width / w, self.height / h)
        scaled = cv2.resize(bgr, (int(w * ratio), int(h * ratio)))
        padded = np.full((self.height, self.width, 3), 114, dtype=np.uint8)
        padded[:scaled.shape[0], :scaled.shape[1]] = scaled
        tensor = np.ascontiguousarray(padded.transpose(2, 0, 1), dtype=np.float32)[None]
        output = self.session.run(None, {self.input.name: tensor})[0][0]
        if output.shape != (len(self.grid), 85):
            raise ValueError(f'Saída incompatível com YOLOX COCO: {output.shape}')
        # COCO class zero is person. Preserve low confidence boxes for ByteTrack.
        scores = output[:, 4] * output[:, 5]
        # Drop boxes the model thinks are some other object (bottle, chair...)
        # even when the person score alone would pass.
        is_person = output[:, 5:].argmax(axis=1) == 0
        keep = np.flatnonzero(np.isfinite(output).all(axis=1) & is_person & (scores > 0.1))
        raw = output[keep]
        centers = (raw[:, :2] + self.grid[keep]) * self.strides[keep]
        sizes = np.exp(np.clip(raw[:, 2:4], -16, 16)) * self.strides[keep]
        boxes = np.concatenate((centers - sizes/2, centers + sizes/2), axis=1) / ratio
        boxes[:, [0, 2]] = boxes[:, [0, 2]].clip(0, w)
        boxes[:, [1, 3]] = boxes[:, [1, 3]].clip(0, h)
        scores = scores[keep]
        valid = (boxes[:, 2] > boxes[:, 0]) & (boxes[:, 3] > boxes[:, 1])
        for x1, y1, x2, y2 in zones:
            # Reject boxes touching the masked zone, including partial overlap.
            valid &= ~((boxes[:, 0] < x2*w) & (boxes[:, 2] > x1*w) &
                       (boxes[:, 1] < y2*h) & (boxes[:, 3] > y1*h))
        detections = sv.Detections(xyxy=boxes[valid].astype(np.float32),
                                   confidence=scores[valid].astype(np.float32),
                                   class_id=np.zeros(np.count_nonzero(valid), dtype=int))
        return detections.with_nms(threshold=0.45)


class Tracker:
    def __init__(self):
        # library scales lost_track_buffer by fps/30: 30 -> 1 second at 10fps.
        # Objects are already rejected by the person-argmax filter in detect().
        self.tracker = sv.ByteTrack(track_activation_threshold=0.4,
                                    lost_track_buffer=30, frame_rate=10,
                                    minimum_consecutive_frames=2)
        self.last = time.monotonic()
        self.generation = 0

    def update(self, detections, now=None):
        now = time.monotonic() if now is None else now
        # Stalls over 3 s drop every track (short video hiccups keep the IDs). Shorter gaps are NOT padded with empty
        # frames: on a busy server (~3 fps) padding broke every new track
        # before minimum_consecutive_frames was reached.
        if now - self.last > 3.0:
            self.tracker.reset()
            self.generation += 1
        self.last = now
        result = self.tracker.update_with_detections(detections)
        # Never reuse an ID after a reset: a pinned target must not become a
        # different person after the schedule, input or inference was paused.
        result.tracker_id = result.tracker_id + self.generation * 1_000_000
        return result


def validate_header(header):
    if header.get('width') != 640 or header.get('height') != 360:
        raise ValueError('Quadro deve ser RGBA 640x360')
    zones = header.get('zones', [])
    if len(zones) > 16:
        raise ValueError('Máximo de 16 zonas')
    for box in zones:
        if len(box) != 4 or not all(isinstance(v, (int, float)) and np.isfinite(v) for v in box):
            raise ValueError('Zona inválida')
        if not (0 <= box[0] < box[2] <= 1 and 0 <= box[1] < box[3] <= 1):
            raise ValueError('Coordenadas da zona inválidas')
    return zones


def read_exact(stream, count):
    result = bytearray()
    while len(result) < count:
        chunk = stream.read(count - len(result))
        if not chunk:
            raise EOFError('Quadro incompleto')
        result.extend(chunk)
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--model', type=Path, default=Path(__file__).parent / 'models/yolox_nano.onnx')
    parser.add_argument('--provider', default='CPUExecutionProvider')
    parser.add_argument('--benchmark', type=int, default=0)
    args = parser.parse_args()
    detector = Detector(args.model, args.provider)
    if args.benchmark:
        frame = np.full((360, 640, 4), 114, np.uint8)
        for _ in range(3): detector.detect(frame)
        start = time.perf_counter()
        for _ in range(args.benchmark): detector.detect(frame)
        elapsed = time.perf_counter() - start
        print(json.dumps({'iterations': args.benchmark, 'fps': args.benchmark / elapsed,
                          'provider': detector.session.get_providers(),
                          'shape': detector.input.shape}))
        return
    tracker = Tracker()
    print(json.dumps({'ready': True, 'provider': detector.session.get_providers()[0]}), flush=True)
    while True:
        line = sys.stdin.buffer.readline(8193)
        if not line: return
        if len(line) > 8192 or not line.endswith(b'\n'): raise ValueError('Cabeçalho inválido')
        header = json.loads(line)
        zones = validate_header(header)
        data = read_exact(sys.stdin.buffer, 640 * 360 * 4)
        frame = np.frombuffer(data, np.uint8).reshape(360, 640, 4)
        start = time.perf_counter()
        detections = tracker.update(detector.detect(frame, zones))
        tracks = [{'id': int(track_id), 'bbox': (box / [640, 360, 640, 360]).tolist(),
                   'confidence': float(conf)}
                  for box, conf, track_id in zip(detections.xyxy, detections.confidence, detections.tracker_id)]
        print(json.dumps({'tracks': tracks, 'inference_ms': (time.perf_counter() - start) * 1000}), flush=True)


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print(json.dumps({'error': str(error)}), flush=True)
        sys.exit(1)
