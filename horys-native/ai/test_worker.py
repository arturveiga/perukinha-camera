import io
import json
import subprocess
import sys
import time
import unittest
from pathlib import Path

import numpy as np
import supervision as sv
from worker import Detector, Tracker, read_exact, validate_header


def detections(score=0.95, x=100):
    return sv.Detections(xyxy=np.array([[x, 50, x+100, 250]], dtype=np.float32),
                         confidence=np.array([score], dtype=np.float32), class_id=np.array([0]))


class TrackingTests(unittest.TestCase):
    def test_identity_survives_low_confidence_and_occlusion(self):
        tracker = Tracker()
        now = time.monotonic()
        ids = []
        for index in range(5):
            result = tracker.update(detections(x=100+index), now+index/10)
            ids.extend(result.tracker_id.tolist())
        identity = ids[-1]
        low = tracker.update(detections(score=0.2, x=105), now+0.5)
        self.assertEqual(low.tracker_id.tolist(), [identity])
        lost = tracker.update(sv.Detections.empty(), now+0.6)
        self.assertEqual(len(lost), 0)  # predictions alone must never move a motor
        recovered = tracker.update(detections(x=108), now+0.8)
        self.assertEqual(recovered.tracker_id.tolist(), [identity])

    def test_tracks_at_slow_frame_rate(self):
        # Busy server: ~3 inferences per second must still confirm a person.
        tracker = Tracker()
        now = time.monotonic()
        counts = [len(tracker.update(detections(), now + i * 0.3)) for i in range(4)]
        self.assertGreater(counts[-1], 0)

    def test_identity_not_reused_after_stall(self):
        tracker = Tracker()
        now = time.monotonic()
        old = None
        for i in range(5):
            result = tracker.update(detections(), now+i/10)
            if len(result): old = result.tracker_id[0]
        for i in range(5):
            result = tracker.update(detections(), now+5+i/10)
        self.assertNotEqual(old, result.tracker_id[0])

    def test_partial_frame_and_invalid_mask_are_rejected(self):
        with self.assertRaises(EOFError): read_exact(io.BytesIO(b'ab'), 10)
        with self.assertRaises(ValueError): validate_header({'width':640,'height':360,'zones':[[0,0,float('nan'),1]]})

    def test_mask_applied_to_tensor_before_inference(self):
        detector = Detector.__new__(Detector)
        detector.height = detector.width = 32
        detector.grid = np.zeros((1, 2))
        detector.strides = np.ones((1, 1))
        detector.input = type('Input', (), {'name':'images'})()
        class Session:
            def run(self, _, inputs):
                self.tensor = inputs['images']
                return [np.zeros((1, 1, 85), dtype=np.float32)]
        detector.session = Session()
        detector.detect(np.full((32,32,4),255,np.uint8), [[0,0,0.5,1]])
        self.assertTrue(np.all(detector.session.tensor[0, :, :, :16] == 114))
        self.assertTrue(np.all(detector.session.tensor[0, :, :, 16:] == 255))

    def test_real_model_pipe_protocol(self):
        root = Path(__file__).parent
        if not (root/'models/yolox_nano.onnx').exists(): self.skipTest('Modelo não instalado')
        frame = np.full((360,640,4),114,np.uint8).tobytes()
        header = json.dumps({'width':640,'height':360,'zones':[]}).encode()+b'\n'
        result = subprocess.run([sys.executable, str(root/'worker.py')], input=(header+frame)*3,
                                capture_output=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stdout+result.stderr)
        messages = [json.loads(line) for line in result.stdout.splitlines()]
        self.assertTrue(messages[0]['ready'])
        self.assertEqual(len(messages), 4)
        self.assertTrue(all(message['tracks']==[] for message in messages[1:]))


if __name__ == '__main__': unittest.main()
