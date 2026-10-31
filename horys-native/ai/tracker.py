"""Headless person tracking for horys-server (Linux service).

horys-server owns the configuration: each camera's `/settings` says whether
tracking is on (`ai_tracking`) and how (zones, schedule, pulse...). This
service follows it, decodes live.h264 only for enabled cameras, runs the
YOLOX + ByteTrack worker, pulses PTZ with an epoch and publishes what it sees
to `/ai/status`. A manual PTZ command bumps the server epoch; our pulses then
fail and the camera is left alone for MANUAL_PAUSE seconds.
"""
import argparse
import json
import logging
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

import numpy as np

from worker import Detector, Tracker

W, H = 640, 360
FRAME_BYTES = W * H * 4
HOME_AFTER = 30.0
MANUAL_PAUSE = 20.0
SETTINGS_EVERY = 3.0
TRACKING_KEYS = ('zones', 'schedule_enabled', 'start_hour', 'end_hour', 'pulse_ms',
                 'invert_x', 'invert_y', 'largest', 'return_home')
log = logging.getLogger('tracker')


def allowed(config, hour):
    if not config['schedule_enabled']:
        return True
    start, end = config['start_hour'], config['end_hour']
    if start == end:
        return False
    return start <= hour < end if start < end else hour >= start or hour < end


def center(track):
    x1, y1, x2, y2 = track['bbox']
    return (x1 + x2) / 2, (y1 + y2) / 2


class Controller:
    """Port of the desktop Controller (desktop/src/ai.rs); keep both in sync."""

    def __init__(self):
        self.target = None
        self.last_seen = None
        self.smooth = None
        self.moving = False
        self.last_pulse = None

    def update(self, tracks, now, config):
        tracked = next((t for t in tracks if t['id'] == self.target), None)
        if tracked is None:
            self.smooth = None
            self.moving = False
            if self.last_seen is not None and now - self.last_seen < 1.2:
                return None
            candidates = [t for t in tracks if t['confidence'] >= 0.5]
            if not candidates:
                return None

            def score(t):
                x1, y1, x2, y2 = t['bbox']
                if config['largest']:
                    return -(x2 - x1) * (y2 - y1)
                cx, cy = center(t)
                return (cx - 0.5) ** 2 + (cy - 0.5) ** 2
            tracked = min(candidates, key=score)
        self.target = tracked['id']
        self.last_seen = now
        cx, cy = center(tracked)
        if self.smooth is not None:
            cx = self.smooth[0] * 0.65 + cx * 0.35
            cy = self.smooth[1] * 0.65 + cy * 0.35
        self.smooth = (cx, cy)
        dx, dy = cx - 0.5, cy - 0.5
        threshold = 0.075 if self.moving else 0.095
        self.moving = max(abs(dx), abs(dy)) > threshold
        if not self.moving or (self.last_pulse is not None and now - self.last_pulse < 0.55):
            return None
        self.last_pulse = now
        if abs(dx) >= abs(dy):
            return 'right' if (dx > 0) ^ config['invert_x'] else 'left'
        return 'down' if (dy > 0) ^ config['invert_y'] else 'up'

    def visible(self, tracks):
        return any(t['id'] == self.target for t in tracks)


class Restart(Exception):
    """Settings changed or tracking was switched off."""


class Camera(threading.Thread):
    def __init__(self, api, name, model, provider, ffmpeg):
        super().__init__(daemon=True, name=name)
        self.api, self.name = api, name
        self.model, self.provider, self.ffmpeg = model, provider, ffmpeg
        self.quoted = urllib.parse.quote(name, safe='')
        self.frame = None
        self.lock = threading.Lock()
        self.decoding = threading.Event()
        self.process = None

    def call(self, method, path, body=None, timeout=2):
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(f'{self.api}/cameras/{self.quoted}/{path}', data=data,
                                         method=method, headers={'Content-Type': 'application/json'})
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return json.loads(response.read() or b'{}')

    def settings(self):
        return self.call('GET', 'settings')

    def status(self, text, tracks=(), target=None, inference_ms=0.0):
        try:
            self.call('PUT', 'ai/status', {'text': text, 'tracks': list(tracks), 'target': target,
                                          'inference_ms': inference_ms, 'updated': time.time()})
        except OSError:
            pass

    def decode(self):
        url = f'{self.api}/cameras/{self.quoted}/live.h264'
        while True:
            self.decoding.wait()
            self.process = subprocess.Popen(
                [self.ffmpeg, '-hide_banner', '-loglevel', 'error', '-probesize', '32',
                 '-analyzeduration', '0', '-threads', '1', '-flags', 'low_delay',
                 '-f', 'h264', '-i', url, '-vf', f'scale={W}:{H}', '-pix_fmt', 'rgba',
                 '-fps_mode', 'passthrough', '-f', 'rawvideo', 'pipe:1'],
                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            try:
                while self.decoding.is_set():
                    data = self.process.stdout.read(FRAME_BYTES)
                    if len(data) != FRAME_BYTES:
                        time.sleep(2)
                        break
                    with self.lock:
                        self.frame = (data, time.monotonic())
            finally:
                self.process.kill()
                self.process.wait()

    def stop_decoding(self):
        self.decoding.clear()
        if self.process is not None:
            self.process.kill()

    def run(self):
        threading.Thread(target=self.decode, daemon=True, name=f'{self.name}-decode').start()
        detector = None
        while True:
            try:
                config = self.settings()
                if not config.get('ai_tracking'):
                    if self.decoding.is_set():
                        self.stop_decoding()
                        self.status('IA desligada')
                        log.info('%s: acompanhamento desligado', self.name)
                    time.sleep(SETTINGS_EVERY)
                    continue
                detector = detector or Detector(self.model, self.provider)
                self.decoding.set()
                self.track(detector, config)
            except Restart:
                continue
            except Exception as error:
                log.warning('%s: %s; tentando de novo em 5 s', self.name, error)
                self.status(f'Erro na IA: {error}')
                time.sleep(5)

    def pulse(self, direction, epoch, millis):
        self.call('POST', f'ptz/{direction}?pulse_ms={millis}&epoch={epoch}', timeout=1)

    def track(self, detector, config):
        epoch = self.call('POST', 'tracking')['epoch']
        log.info('%s: acompanhamento ativo (epoch %s)', self.name, epoch)
        tracker, controller = Tracker(), Controller()
        moving_until = None
        lost_since, returned_home = None, False
        last_done = None
        checked = time.monotonic()
        frames, people, report = 0, 0, time.monotonic()
        try:
            while True:
                time.sleep(0.1)
                now = time.monotonic()
                if now - checked >= SETTINGS_EVERY:
                    checked = now
                    latest = self.settings()
                    if not latest.get('ai_tracking') or any(latest.get(k) != config.get(k) for k in TRACKING_KEYS):
                        raise Restart()
                if now - report >= 60:
                    log.info('%s: %d quadros, %d com pessoa', self.name, frames, people)
                    frames, people, report = 0, 0, now
                with self.lock:
                    frame = self.frame
                if not allowed(config, time.localtime().tm_hour):
                    self.status('Fora do horário de acompanhamento')
                    frame = None
                elif frame is None or now - frame[1] > 0.25:
                    self.status('Aguardando imagem recente')
                    frame = None
                if frame is None:
                    if moving_until is not None:
                        moving_until = None
                        self.pulse('stop', epoch, 0)
                    continue
                if frame[1] == last_done:
                    continue
                last_done = frame[1]
                rgba = np.frombuffer(frame[0], np.uint8).reshape(H, W, 4)
                start = time.perf_counter()
                detections = tracker.update(detector.detect(rgba, config['zones']))
                inference_ms = (time.perf_counter() - start) * 1000
                tracks = [{'id': int(i), 'bbox': (box / [W, H, W, H]).tolist(), 'confidence': float(c)}
                          for box, c, i in zip(detections.xyxy, detections.confidence, detections.tracker_id)]
                frames += 1
                people += bool(tracks)
                direction = controller.update(tracks, now, config)
                if direction:
                    self.pulse(direction, epoch, config['pulse_ms'])
                    moving_until = now + config['pulse_ms'] / 1000
                elif not controller.visible(tracks) and moving_until is not None:
                    moving_until = None
                    self.pulse('stop', epoch, 0)
                if tracks:
                    lost_since, returned_home = None, False
                elif config['return_home'] and not returned_home:
                    lost_since = lost_since or now
                    if now - lost_since >= HOME_AFTER:
                        returned_home = True
                        controller = Controller()
                        self.call('POST', f'home/return?epoch={epoch}')
                if moving_until is not None and moving_until > now:
                    text = 'IA movendo a câmera'
                elif controller.visible(tracks):
                    text = 'Alvo acompanhado'
                else:
                    text = 'Procurando alvo'
                self.status(f'{len(tracks)} pessoa(s) · {inference_ms:.0f} ms · {text}',
                            tracks, controller.target if controller.visible(tracks) else None, inference_ms)
        except urllib.error.HTTPError as error:
            if '/ptz/' not in error.url:
                raise
            # A manual PTZ took over (new epoch): back off, then resume.
            log.info('%s: PTZ manual assumiu; pausa de %.0f s', self.name, MANUAL_PAUSE)
            self.status('PTZ manual em uso; IA pausada')
            time.sleep(MANUAL_PAUSE)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--api', default='http://127.0.0.1:8790')
    parser.add_argument('--model', type=Path, default=Path(__file__).parent / 'models/yolox_nano.onnx')
    parser.add_argument('--provider', default='CPUExecutionProvider')
    parser.add_argument('--ffmpeg', default='ffmpeg')
    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO, format='%(asctime)s %(message)s')
    api = args.api.rstrip('/')
    while True:
        try:
            with urllib.request.urlopen(f'{api}/api/cameras', timeout=5) as response:
                names = [camera['name'] for camera in json.loads(response.read())]
            break
        except OSError as error:
            log.warning('horys-server indisponível (%s); tentando de novo', error)
            time.sleep(5)
    threads = [Camera(api, name, args.model, args.provider, args.ffmpeg) for name in names]
    for thread in threads:
        thread.start()
    log.info('acompanhando a configuração de %d câmera(s)', len(threads))
    for thread in threads:
        thread.join()


if __name__ == '__main__':
    main()
