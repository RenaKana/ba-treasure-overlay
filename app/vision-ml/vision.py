"""Read real pixels. The optional DirectML session runs the full board only."""

import json
import os
from pathlib import Path
import subprocess
from time import perf_counter

import cv2
import numpy as np
import onnxruntime as ort

from synth import BLOCKED, COVER, EMPTY, S, STATES


def layout(exe, path):
    # Reuse the desktop locator, badges and HUD, not its card masks, cell
    # predictions, completed rectangles, partial placements or solver state.
    # Cold start with the same three observations as the native replay:
    # the initial reference can be pending on the first observation.
    raw = subprocess.check_output(
        [str(exe.resolve()), "--inspect-sequence", *([str(path.resolve())] * 3)],
        timeout=60,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    rows = raw.splitlines()
    if len(rows) != 3:
        raise ValueError("Expected a desktop build with --inspect-sequence support")
    return model_header(json.loads(rows[-1]))


def model_header(frame):
    header = {
        k: frame[k]
        for k in (
            "board",
            "content_rect_px",
            "frame_size",
            "shapes",
            "counts",
            "finish",
            "remaining",
            "present",
        )
    }
    # The model receives an absolute board rect. Only its card crops use
    # this transform. Older inspectors report one canvas for both.
    if frame.get("card_canvas") is not None:
        header["content_rect_px"] = frame["card_canvas"]
    if frame.get("verify_remaining"):
        header["verify_remaining"] = True
    return header


def read_image(path):
    im = cv2.imdecode(np.fromfile(str(path), dtype=np.uint8), cv2.IMREAD_COLOR)
    if im is None:
        raise ValueError(f"Cannot decode {path}")
    return cv2.cvtColor(im, cv2.COLOR_BGR2RGB)


class GeometryError(ValueError):
    """The locator has not supplied a usable crop for this image."""


class RegionFrame:
    """Lossless packed RGBA views with full-screen pixel coordinates."""
    def __init__(self, width, height, regions, stream):
        self.shape = (height, width, 3)
        self.parts = []
        for left, top, right, bottom in regions:
            if not (0 <= left < right <= width and 0 <= top < bottom <= height):
                raise GeometryError("Invalid input region")
            w, h = right-left, bottom-top
            data = stream.read(w*h*4)
            if len(data) != w*h*4:
                raise EOFError("Incomplete RGBA region")
            view = np.frombuffer(data, np.uint8).reshape(h, w, 4)
            self.parts.append((left, top, right, bottom, view))

    def crop(self, x0, y0, x1, y1):
        for left, top, right, bottom, view in self.parts:
            if left <= x0 and top <= y0 and right >= x1 and bottom >= y1:
                return view[y0-top:y1-top, x0-left:x1-left, :3]
        raise GeometryError("Reader crop outside the transported regions")


def board_tile(image, header, index):
    """Native RGB at the same rounded edges as the reader, without resampling."""
    h, w = image.shape[:2]
    x, y, width, height = np.asarray(header["board"]) * [w, h, w, h]
    bw, bh = width / 9, height / 5
    return crop_pixels(image, x + index % 9 * bw, y + index // 9 * bh, bw, bh)


def crop_pixels(image, x, y, width, height):
    h, w = image.shape[:2]
    x0, x1 = round(x), round(x + width)
    y0, y1 = round(y), round(y + height)
    if not (0 <= x0 < x1 <= w and 0 <= y0 < y1 <= h):
        raise GeometryError("Crop outside the screenshot")
    if isinstance(image, RegionFrame):
        return image.crop(x0, y0, x1, y1)
    return image[y0:y1, x0:x1]


def views(image, header):
    h, w = image.shape[:2]
    if (
        not header["present"]
        or not header["board"]
        or not header["content_rect_px"]
        or header["frame_size"] != [w, h]
    ):
        raise GeometryError("Board unavailable or frame size mismatch")

    def resize(raw):
        return cv2.resize(raw, (S, S), interpolation=cv2.INTER_AREA)

    cells = [resize(board_tile(image, header, i)) for i in range(45)]
    # Same bottom anchoring / 1920 x 1080 virtual canvas as vision_dynamic.rs.
    cx, cy, cw, ch = header["content_rect_px"]
    if cw <= 0 or ch <= 0:
        raise GeometryError("Invalid game content rectangle")
    if abs(cw / ch - 4 / 3) < 0.001:
        cy, ch = cy + ch - cw * 9 / 16, cw * 9 / 16
    sx, sy = cw / 1920, ch / 1080
    cards = [resize(crop_pixels(image, cx + k * sx, cy + 880 * sy, 154 * sx, 124 * sy))
             for k in (182, 389, 595)]
    return np.stack(cells + cards)


def softmax(x):
    e = np.exp(x - x.max(axis=1, keepdims=True))
    return e / e.sum(axis=1, keepdims=True)


def light_cut(tile):
    """Reject a hard, nearly edge-to-edge white overlay on an exposed item.

    A thin glint on a blade is not enough: require a sustained bright band
    at least a quarter tile wide as well as the abrupt jump. Ignore seams.
    """
    white = tile[4:-4, 4:-4].min(2).astype(np.float32)
    span = len(white) // 4
    for turn in range(4):
        v = np.rot90(white, turn)
        band = cv2.blur(v, (1, span), anchor=(0, 0))[span:-span]
        rise = v[span:-span] - v[span - 2 : -span - 2]
        if ((band > 210) & (rise > 32)).mean(1).max() > 0.90:
            return True
    return False


class Inference:
    def __init__(self, folder: Path, threads=4):
        cv2.setNumThreads(1)
        opt = ort.SessionOptions()
        opt.intra_op_num_threads = threads
        opt.add_session_config_entry("session.intra_op.allow_spinning", "0")

        def open_stage(name):
            return ort.InferenceSession(
                os.fspath(folder / (name + ".onnx")), opt, providers=["CPUExecutionProvider"]
            )

        self.reader = open_stage("reader")
        self.gpu_reader = None
        self.scorer = open_stage("compare")
        # Historical exports contain only reader/compare. A new export that
        # declares the verifier must not silently run without its weights.
        manifest = folder / "model.json"
        info = json.loads(manifest.read_text(encoding="utf8")) if manifest.is_file() else {}
        self.floor = open_stage("floor") if "floor" in info.get("parameters_by_stage", {}) else None
        self.pose = None
        if "pose" in info.get("parameters_by_stage", {}):
            from pose import PoseHead
            self.pose = PoseHead(folder / "pose.npz")
            if self.pose.parameters != info["parameters_by_stage"]["pose"]:
                raise ValueError("Incompatible visual pose weights")
        self.neural_ms = 0.0

    def prepare_directml(self, folder, device):
        """Called only in a separate, disposable GPU worker. No silent EP fallback."""
        from contextlib import redirect_stdout
        from io import StringIO
        provider = "DmlExecutionProvider"
        if provider not in ort.get_available_providers():
            raise RuntimeError("DirectML execution provider is unavailable")
        opt = ort.SessionOptions()
        opt.enable_mem_pattern = False
        opt.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL
        opt.intra_op_num_threads = 4
        opt.add_session_config_entry("session.intra_op.allow_spinning", "0")
        opt.add_session_config_entry("session.disable_cpu_ep_fallback", "1")
        # DirectML compiles a single fixed shape. The rare small edge retries
        # stay on the CPU rather than rebuilding a GPU graph mid-recognition.
        opt.add_free_dimension_override_by_name("batch", 48)
        # The ORT Python wrapper can print fallback diagnostics to stdout;
        # stdout here is exclusively the JSON protocol with the desktop.
        diagnostics = StringIO()
        try:
            with redirect_stdout(diagnostics):
                session = ort.InferenceSession(
                    os.fspath(folder / "reader.onnx"), opt,
                    providers=[(provider, {"device_id": device})],
                )
        except Exception as exc:
            detail = diagnostics.getvalue().strip()
            if detail:
                raise RuntimeError(f"DirectML: {detail}\n{exc}") from exc
            raise
        session.disable_fallback()
        if session.get_providers()[0] != provider:
            raise RuntimeError("DirectML could not initialize the selected GPU")
        self.gpu_reader = session
        self.encode(np.zeros((48, S, S, 3), dtype=np.uint8))
        return provider

    def encode(self, pixels, cards=3):
        self.neural_ms = 0.0
        if self.gpu_reader is not None or len(pixels) != 48 or cards != 3:
            probs, rgba, self.quality = self._encode(pixels, cards)
            return probs, rgba
        # 45 cells + 3 cards. Four equal batches limit the reader's
        # activation arena without changing the graph or numerical precision.
        batches = [self._encode(pixels[i:i+12], 3 if i == 36 else 0) for i in range(0,48,12)]
        probs, rgba, quality = zip(*batches)
        self.quality = np.concatenate(quality) if quality[0] is not None else None
        return np.concatenate(probs), np.concatenate(rgba)

    def _encode(self, pixels, cards):
        rgb = np.float32(pixels) / 255
        x = np.empty((len(rgb), 4, *rgb.shape[1:3]), np.float32)
        x[:, :3] = rgb.transpose(0, 3, 1, 2)
        x[:, :3] *= 2
        x[:, :3] -= 1
        x[:, 3] = 0
        if cards:
            x[-cards:, 3] = 1
        t = perf_counter()
        gpu = self.gpu_reader if len(pixels) == 48 and cards == 3 else None
        reader = gpu if gpu is not None else self.reader
        logits, mask, *checks = reader.run(None, {"input": x})
        if gpu is not None and not all(np.isfinite(arr).all() for arr in (logits, mask, *checks)):
            raise RuntimeError("DirectML returned non-finite board predictions")
        self.neural_ms += (perf_counter() - t) * 1000
        quality = softmax(checks[0]) if checks else None
        alpha = 1 / (1 + np.exp(np.clip(-mask.transpose(0, 2, 3, 1), -60, 60)))
        return softmax(logits), np.concatenate([rgb * alpha, alpha], axis=3), quality

    def _review_floor(self, pixels, cells, probs):
        # A second opinion only when the reader voted empty and corruption
        # vetoed it. A floor vote can never erase a reader fragment or turn
        # an explicit obstruction, cover or completed silhouette into floor.
        indices = [i for i, state in enumerate(cells) if state == "blocked" and probs[i, EMPTY] > 0.5]
        if not indices or self.floor is None:
            return []
        x = np.float32(pixels[indices]) / 127.5 - 1
        start = perf_counter()
        (votes,) = self.floor.run(None, {"input": np.ascontiguousarray(x.transpose(0, 3, 1, 2))})
        self.neural_ms += (perf_counter() - start) * 1000
        reviews = []
        for i, vote in zip(indices, votes, strict=True):
            clear, corrupt, _ = self.quality[i]
            # Compare the calibrated floor logit with the quality head's log
            # odds. Keep both original scores available for disagreement logs.
            accepted = bool(vote > 0 and clear > corrupt * np.exp(-vote) and not light_cut(pixels[i]))
            if accepted:
                cells[i] = "empty"
            reviews.append(dict(index=i, logit=round(float(vote), 6), accepted=accepted))
        return reviews

    def _check_cover_edges(self, image, header, cells, probs):
        # Fractional grid origins can mix an adjacent exposed edge into a
        # printed cover. Only retry clean tiles whose runner-up was cover.
        remaining = header.get("remaining")
        covered = cells.count("unknown")
        # When checking a fallback fraction, evaluate suspect edges solely
        # from the tile pixels. The HUD must not choose which count wins.
        blind = header.get("verify_remaining", False)
        if not blind and (type(remaining) is not int or remaining <= covered):
            return
        indices = [
            i for i, state in enumerate(cells)
            if state == "blocked" and self.quality[i, 0] > 0.5
            and probs[i].argmax() == BLOCKED and probs[i, :BLOCKED].argmax() == COVER
        ]
        if not indices or (not blind and len(indices) != remaining - covered):
            return
        # Remove one source pixel (the rounding uncertainty) from each edge.
        inner = [board_tile(image, header, i)[1:-1, 1:-1] for i in indices]
        if not all(tile.size for tile in inner):
            return
        retry = np.stack([cv2.resize(tile, (S, S), interpolation=cv2.INTER_AREA) for tile in inner])
        second, _, quality = self._encode(retry, 0)
        if np.all(second[:, COVER] > 0.5) and np.all(quality[:, 0] > 0.5):
            probs[indices] = second
            self.quality[indices] = quality
            for i in indices:
                cells[i] = "unknown"

    def compare(self, queries, references):
        x = np.empty((len(queries), 8, *queries.shape[1:3]), np.float32)
        x[:, :4] = queries.transpose(0, 3, 1, 2)
        x[:, 4:] = references.transpose(0, 3, 1, 2)
        t = perf_counter()
        (scores,) = self.scorer.run(None, {"input": x})
        self.neural_ms += (perf_counter() - t) * 1000
        return scores

    def read(self, image, header):
        pixels = views(image, header)
        probs, rgba = self.encode(pixels)
        cells = [STATES[i] for i in probs[:45].argmax(axis=1)]
        self.floor_review = []
        if self.quality is not None:
            for i, (_, corrupt, gray) in enumerate(self.quality[:45]):
                if corrupt > 0.5:
                    cells[i] = "blocked"
                elif gray > 0.5 and cells[i] in ("fragment", "blocked"):
                    # The shape tiling check must still account for the whole
                    # silhouette. A covered/empty observation cannot be added.
                    cells[i] = "completed"
            self.floor_review = self._review_floor(pixels, cells, probs)
            self._check_cover_edges(image, header, cells, probs)
        for i, cell in enumerate(cells):
            if cell == "fragment" and light_cut(pixels[i]):
                cells[i] = "blocked"
        return cells, probs[:45], rgba, pixels
