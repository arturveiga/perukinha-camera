import unittest

import cv2
import numpy as np

import homing

CONFIG = {'invert_x': False, 'invert_y': False}


def scene():
    # Textured synthetic scene with plenty of ORB features.
    rng = np.random.default_rng(1)
    image = np.zeros((500, 900), np.uint8)
    for _ in range(250):
        x, y = int(rng.integers(0, 880)), int(rng.integers(0, 480))
        cv2.rectangle(image, (x, y), (x + int(rng.integers(5, 40)), y + int(rng.integers(5, 40))),
                      int(rng.integers(40, 255)), -1)
    return image


def view(image, x, y):
    return image[y:y + 360, x:x + 640].copy()


class HomingTests(unittest.TestCase):
    def test_same_view_is_home(self):
        image = scene()
        dx, dy = homing.offset(view(image, 100, 60), view(image, 100, 60))
        self.assertLess(max(abs(dx), abs(dy)), homing.TOLERANCE)

    def test_camera_turned_left_needs_right(self):
        # Camera points 64 px further left: the scene appears shifted right.
        image = scene()
        dx, dy = homing.offset(view(image, 100, 60), view(image, 36, 60))
        self.assertAlmostEqual(dx, 64 / 640, delta=0.01)
        self.assertAlmostEqual(dy, 0, delta=0.01)
        self.assertEqual(homing.correction(dx, dy, CONFIG)[0], 'right')

    def test_camera_tilted_down_needs_up(self):
        # Camera points 36 px lower: the scene appears shifted up.
        image = scene()
        dx, dy = homing.offset(view(image, 100, 60), view(image, 100, 96))
        self.assertAlmostEqual(dy, -36 / 360, delta=0.01)
        self.assertEqual(homing.correction(dx, dy, CONFIG)[0], 'up')

    def test_unrelated_image_is_rejected(self):
        blank = np.full((360, 640), 128, np.uint8)
        self.assertIsNone(homing.offset(view(scene(), 100, 60), blank))


if __name__ == '__main__':
    unittest.main()
