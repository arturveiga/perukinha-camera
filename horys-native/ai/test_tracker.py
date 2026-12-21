import unittest

from tracker import Controller, SETTLE, STUCK_PULSES

CONFIG = {'largest': False, 'invert_x': False, 'invert_y': False}


def person(x, y, id=1):
    # Box whose aim point (30% from the top) is exactly (x, y).
    return {'id': id, 'bbox': [x - 0.05, y - 0.12, x + 0.05, y + 0.28], 'confidence': 0.9}


class ControllerTests(unittest.TestCase):
    def test_waits_for_video_to_settle_between_pulses(self):
        c = Controller()
        self.assertEqual(c.update([person(0.9, 0.5)], 0.0, CONFIG), 'right')
        self.assertIsNone(c.update([person(0.9, 0.5)], SETTLE / 2, CONFIG))

    def test_aims_at_upper_body_not_box_centre(self):
        # Box centre is low (0.6) but the upper body (0.44) is already centred.
        c = Controller()
        tall = {'id': 1, 'bbox': [0.45, 0.2, 0.55, 1.0], 'confidence': 0.9}
        self.assertIsNone(c.update([tall], 0.0, CONFIG))

    def test_direction_at_mechanical_limit_is_blocked(self):
        c = Controller()
        t = 0.0
        pulses = []
        for _ in range(STUCK_PULSES + 2):
            pulses.append(c.update([person(0.95, 0.5)], t, CONFIG))
            t += SETTLE + 0.1
        # The image never changes: after STUCK_PULSES useless pulses, stop.
        self.assertEqual(pulses[:STUCK_PULSES], ['right'] * STUCK_PULSES)
        self.assertEqual(pulses[STUCK_PULSES:], [None, None])


if __name__ == '__main__':
    unittest.main()
