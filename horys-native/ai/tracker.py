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

import cv2
import numpy as np

import homing
from worker import Detector, Tracker

W, H = 640, 360
FRAME_BYTES = W * H * 4
HOME_AFTER = 30.0
MANUAL_PAUSE = 20.0
HOME_DIR = Path(__file__).parent / 'home'
# Fine homing: at most this many correction pulses, waiting for the video to
# show each one. Default gain until measured: frame fraction per ms of motor.
FINE_ATTEMPTS = 8
FINE_SETTLE = 1.5
FINE_GAIN = 0.001
SETTINGS_EVERY = 3.0
# One inference per camera every 0.2 s (5 fps): enough to follow someone
# walking and keeps a 4-core server with 4 cameras below saturation.
INFER_EVERY = 0.2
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


def aim(track):
    """Point to keep centred: upper body, not the box centre. A seated person
    cut by the bottom edge would otherwise pull the camera down forever."""
    x1, y1, x2, y2 = track['bbox']
    return (x1 + x2) / 2, y1 + (y2 - y1) * 0.3


# The video shows a pulse's effect ~1 s later; deciding again sooner acts on
# stale frames and overshoots.
SETTLE = 1.0
# A direction that does not bring the target closer after this many pulses
# is at the mechanical limit; stop pushing it for a while.
STUCK_PULSES = 3
STUCK_BLOCK = 20.0


class Controller:
    """Picks a person and decides PTZ pulses for it."""

    def __init__(self):
        self.target = None
        self.last_seen = None
        self.smooth = None
        self.moving = False
        self.last_pulse = None
        self.pending = None  # (direction, |error| on that axis) of the last pulse
        self.stuck = {}      # direction -> consecutive pulses without progress
        self.blocked = {}    # direction -> time until which it is not used

    def update(self, tracks, now, config):
        tracked = next((t for t in tracks if t['id'] == self.target), None)
        if tracked is None:
            self.smooth = None
            self.moving = False
            self.pending = None
            if self.last_seen is not None and now - self.last_seen < 1.2:
                return None
            candidates = [t for t in tracks if t['confidence'] >= 0.4]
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
        cx, cy = aim(tracked)
        if self.smooth is not None:
            cx = self.smooth[0] * 0.65 + cx * 0.35
            cy = self.smooth[1] * 0.65 + cy * 0.35
        self.smooth = (cx, cy)
        dx, dy = cx - 0.5, cy - 0.5
        threshold = 0.075 if self.moving else 0.095
        self.moving = max(abs(dx), abs(dy)) > threshold
        if not self.moving or (self.last_pulse is not None and now - self.last_pulse < SETTLE):
            return None
        horizontal = 'right' if (dx > 0) ^ config['invert_x'] else 'left'
        vertical = 'down' if (dy > 0) ^ config['invert_y'] else 'up'
        error = {horizontal: abs(dx), vertical: abs(dy)}
        if self.pending is not None:
            last, before = self.pending
            if error.get(last, 0.0) >= before - 0.01:
                self.stuck[last] = self.stuck.get(last, 0) + 1
                if self.stuck[last] >= STUCK_PULSES:
                    self.blocked[last] = now + STUCK_BLOCK
                    self.stuck[last] = 0
            else:
                self.stuck[last] = 0
        options = sorted(((abs(dx), horizontal), (abs(dy), vertical)), reverse=True)
        for size, direction in options:
            if size > threshold and self.blocked.get(direction, 0.0) <= now:
                self.last_pulse = now
                self.pending = (direction, size)
                return direction
        self.pending = None
        return None

    def visible(self, tracks):
        return any(t['id'] == self.target for t in tracks)


class Restart(Exception):
    """Settings changed or tracking was switched off."""


class ManualTakeover(Exception):
    """A manual PTZ command bumped the server epoch."""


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
        # Idle states repeat every loop; send them at most twice per second.
        now = time.monotonic()
        if not tracks and getattr(self, 'last_status', None) == text and now - self.last_status_at < 0.5:
            return
        self.last_status, self.last_status_at = text, now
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

    def home_photo(self):
        safe = ''.join(c if c.isalnum() else '_' for c in self.name)
        return HOME_DIR / f'{safe}.png', HOME_DIR / f'{safe}.json'

    def capture_home(self, set_at):
        """Takes the reference photo once per home position (server stamp)."""
        if not set_at:
            return
        image, stamp = self.home_photo()
        try:
            if json.loads(stamp.read_text())['set_at'] == set_at:
                return
        except (OSError, ValueError, KeyError):
            pass
        with self.lock:
            frame = self.frame
        if frame is None or time.monotonic() - frame[1] > 0.5:
            return  # no fresh image yet; tried again on the next settings check
        HOME_DIR.mkdir(exist_ok=True)
        rgba = np.frombuffer(frame[0], np.uint8).reshape(H, W, 4)
        cv2.imwrite(str(image), homing.gray(rgba))
        stamp.write_text(json.dumps({'set_at': set_at}))
        log.info('%s: foto da posição padrão salva', self.name)

    def fresh_frame(self, after, timeout=5.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            with self.lock:
                frame = self.frame
            if frame is not None and frame[1] > after:
                return np.frombuffer(frame[0], np.uint8).reshape(H, W, 4)
            time.sleep(0.05)
        return None

    def return_home(self, epoch, config):
        """Server replays the move journal; then the photo fixes what is left."""
        self.status('Voltando à posição padrão')
        self.call('POST', f'home/return?epoch={epoch}')
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline and self.call('GET', 'home').get('returning'):
            time.sleep(0.5)
        image, _ = self.home_photo()
        reference = cv2.imread(str(image), cv2.IMREAD_GRAYSCALE)
        if reference is None:
            log.info('%s: sem foto da posição padrão; só o diário de movimentos', self.name)
            return
        time.sleep(FINE_SETTLE)
        gains = {}
        for _ in range(FINE_ATTEMPTS):
            current = self.fresh_frame(time.monotonic())
            found = current is not None and homing.offset(reference, homing.gray(current))
            if not found:
                log.info('%s: imagem não bate com a foto (cena mudou?); ajuste fino cancelado', self.name)
                return
            direction, error = homing.correction(*found, config)
            if error < homing.TOLERANCE:
                log.info('%s: posição padrão confirmada pela foto', self.name)
                return
            millis = int(min(200, max(20, error / gains.get(direction, FINE_GAIN))))
            self.pulse(direction, epoch, millis, fine=True)
            time.sleep(millis / 1000 + FINE_SETTLE)
            after = self.fresh_frame(time.monotonic())
            moved = after is not None and homing.offset(reference, homing.gray(after))
            if moved:
                _, remaining = homing.correction(*moved, config)
                if error - remaining > 0.002:
                    gains[direction] = (error - remaining) / millis
        log.info('%s: ajuste fino parou após %d tentativas', self.name, FINE_ATTEMPTS)

    def run(self):
        threading.Thread(target=self.decode, daemon=True, name=f'{self.name}-decode').start()
        detector = None
        while True:
            try:
                config = self.settings()
                self.capture_home(config.get('home_set_at'))
                if not config.get('ai_tracking'):
                    if self.decoding.is_set():
                        self.stop_decoding()
                        self.status('IA desligada')
                        log.info('%s: acompanhamento desligado', self.name)
                    time.sleep(SETTINGS_EVERY)
                    continue
                detector = detector or Detector(self.model, self.provider, threads=1)
                self.decoding.set()
                self.track(detector, config)
            except Restart:
                continue
            except Exception as error:
                log.warning('%s: %s; tentando de novo em 5 s', self.name, error)
                self.status(f'Erro na IA: {error}')
                time.sleep(5)

    def pulse(self, direction, epoch, millis, fine=False):
        try:
            self.call('POST', f'ptz/{direction}?pulse_ms={millis}&epoch={epoch}'
                      + ('&fine=true' if fine else ''), timeout=1)
        except urllib.error.HTTPError as error:
            # Only a manual takeover pauses tracking; a pulse refused by the
            # rate limit or expired in the queue is just skipped.
            if 'outro controle' in error.read().decode('utf-8', 'replace'):
                raise ManualTakeover() from error

    def track(self, detector, config):
        epoch = self.call('POST', 'tracking')['epoch']
        log.info('%s: acompanhamento ativo (epoch %s)', self.name, epoch)
        tracker, controller = Tracker(), Controller()
        moving_until = None
        lost_since, returned_home = None, False
        last_done, last_infer = None, 0.0
        checked = time.monotonic()
        frames, people, report = 0, 0, time.monotonic()
        try:
            while True:
                time.sleep(0.02)
                now = time.monotonic()
                if now - checked >= SETTINGS_EVERY:
                    checked = now
                    latest = self.settings()
                    self.capture_home(latest.get('home_set_at'))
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
                elif frame is None or now - frame[1] > 0.5:
                    self.status('Aguardando imagem recente')
                    frame = None
                if frame is None:
                    if moving_until is not None:
                        moving_until = None
                        self.pulse('stop', epoch, 0)
                    continue
                if frame[1] == last_done or now - last_infer < INFER_EVERY:
                    continue
                last_done, last_infer = frame[1], now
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
                        self.return_home(epoch, config)
                if moving_until is not None and moving_until > now:
                    text = 'IA movendo a câmera'
                elif controller.visible(tracks):
                    text = 'Alvo acompanhado'
                else:
                    text = 'Procurando alvo'
                self.status(f'{len(tracks)} pessoa(s) · {inference_ms:.0f} ms · {text}',
                            tracks, controller.target if controller.visible(tracks) else None, inference_ms)
        except ManualTakeover:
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
