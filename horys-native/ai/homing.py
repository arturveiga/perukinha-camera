"""Visual home position: compare the live image with the photo taken when the
home position was set, and measure how far the camera is off.

The server's move journal brings the camera close; this corrects the rest
(motor slack, network jitter) using the only absolute reference available.
"""
import cv2
import numpy as np

# Below this offset (fraction of the frame) the camera is considered home.
TOLERANCE = 0.015
MIN_INLIERS = 15


def gray(rgba):
    return cv2.cvtColor(rgba, cv2.COLOR_RGBA2GRAY)


def offset(reference, current):
    """Translation of the scene in `current` relative to `reference`, as
    (dx, dy) fractions of the frame (dx > 0: content moved right), or None
    when the images do not share enough features (scene changed, night/IR,
    camera too far away)."""
    orb = cv2.ORB_create(1500)
    k1, d1 = orb.detectAndCompute(reference, None)
    k2, d2 = orb.detectAndCompute(current, None)
    if d1 is None or d2 is None or len(k1) < MIN_INLIERS or len(k2) < MIN_INLIERS:
        return None
    matches = cv2.BFMatcher(cv2.NORM_HAMMING, crossCheck=True).match(d1, d2)
    if len(matches) < MIN_INLIERS:
        return None
    src = np.float32([k1[m.queryIdx].pt for m in matches])
    dst = np.float32([k2[m.trainIdx].pt for m in matches])
    transform, inliers = cv2.estimateAffinePartial2D(src, dst, method=cv2.RANSAC,
                                                     ransacReprojThreshold=4.0)
    if transform is None or int(inliers.sum()) < MIN_INLIERS:
        return None
    h, w = reference.shape[:2]
    return float(transform[0, 2]) / w, float(transform[1, 2]) / h


def correction(dx, dy, config):
    """PTZ direction and remaining error (fraction) to bring the scene back.
    Same convention as tracking: content to the right -> pulse 'right'."""
    if abs(dx) >= abs(dy):
        return ('right' if (dx > 0) ^ config['invert_x'] else 'left'), abs(dx)
    return ('down' if (dy > 0) ^ config['invert_y'] else 'up'), abs(dy)
