"""Read a single, already located stock plate; no detector or game state."""
from pathlib import Path
import math

import cv2
import numpy as np
import onnxruntime as ort

# PP-OCRv4 CTC input height. Two height units fit the complete count_region
# (30/37 of 16:9, plus pixel rounding), without 320 columns of padding.
HEIGHT, WIDTH = 48, 96
MODEL = "ch_PP-OCRv4_rec_infer.onnx"


def decode(probabilities, labels):
    """Greedy CTC. Look at BOTH winning scores, never an average or a suffix."""
    ids = probabilities.argmax(axis=1)
    selected = np.flatnonzero((ids != 0) & np.r_[True, ids[1:] != ids[:-1]])
    if len(selected) != 2:
        return None
    first, second = selected
    mark = labels[ids[first]]
    digit = labels[ids[second]]
    if mark not in ("x", "X", "×") or len(digit) != 1 or not (digit.isascii() and digit.isdigit()):
        return None
    # The prefix must beat all other symbols combined; for the actual
    # number require at least 9:1 softmax mass. Physical glyphs and the
    # unchanged two-frame checks are still required by the host.
    if not (probabilities[first, ids[first]] > 0.5 and probabilities[second, ids[second]] >= 0.9):
        return None
    return int(digit)


class CountReader:
    """Lazily share the existing CPU worker. No camera image or answers here."""

    def __init__(self, folder: Path):
        self.path = folder / MODEL
        self.session = None

    def _open(self):
        options = ort.SessionOptions()
        options.intra_op_num_threads = 1
        options.inter_op_num_threads = 1
        options.add_session_config_entry("session.intra_op.allow_spinning", "0")
        session = ort.InferenceSession(str(self.path), options, providers=["CPUExecutionProvider"])
        chars = session.get_modelmeta().custom_metadata_map["character"].splitlines()
        self.labels = [""] + chars + [" "]
        self.key = session.get_inputs()[0].name
        self.session = session

    def read(self, rgb):
        h, w = rgb.shape[:2]
        width = math.ceil(w * HEIGHT / h)
        if width > WIDTH:
            return None  # Do not clip or squeeze a potentially longer number.
        if self.session is None:
            self._open()
        pixels = cv2.resize(rgb[:, :, ::-1], (width, HEIGHT))
        tensor = np.zeros((1, 3, HEIGHT, WIDTH), np.float32)
        tensor[0, :, :, :width] = (pixels.astype(np.float32).transpose(2, 0, 1) / 255 - 0.5) / 0.5
        probabilities = self.session.run(None, {self.key: tensor})[0][0]
        return decode(probabilities, self.labels)
