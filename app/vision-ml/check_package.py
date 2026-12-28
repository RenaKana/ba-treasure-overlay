"""A public v0.1.0 fixture exercises both the native locator and packaged CPU worker."""
import json
from pathlib import Path
import subprocess
import sys

import cv2
from vision import layout, read_image


def verify(exe):
    path = Path(__file__).resolve().parents[1] / "src-tauri/tests/fixtures/vision-pc-user-20261008-tracked-ring-30.png"
    header = layout(exe, path)
    image = cv2.cvtColor(read_image(path), cv2.COLOR_RGB2RGBA)
    model = exe.parent / "model"
    request = json.dumps({"action": "predict", "header": header}).encode() + b"\n"
    output = subprocess.check_output(
        [model / "python/python.exe", "-I", "-B", "-u", model / "shadow_worker.py"],
        input=request + image.tobytes(), timeout=60, cwd=model,
    )
    ready, prediction = map(json.loads, output.splitlines())
    if ready != {"event": "ready"} or prediction.get("event") != "prediction":
        raise RuntimeError((ready, prediction))
    result = prediction["result"]
    if result["status"] != "confirmed" or [0, 3, 2, 3, 3] not in result["placements"]:
        raise RuntimeError(result)
    print("Packaged model confirmed the 3x3 ring.")


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(strict=True))
