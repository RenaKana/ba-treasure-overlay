"""Local inference over the desktop RGBA stream. No capture archive."""

import json
from pathlib import Path
import sys


def send(**event):
    sys.stdout.buffer.write(json.dumps(event, ensure_ascii=False).encode("utf8") + b"\n")
    sys.stdout.buffer.flush()


def serve(device=None):
    import numpy as np
    import onnxruntime
    from recognize import analyze
    from vision import Inference, RegionFrame
    from hybrid_ocr import CountReader

    onnxruntime.disable_telemetry_events()
    weights = Path(__file__).resolve().parent / "weights"
    model = Inference(weights)
    counts = CountReader(weights)
    if device is None:
        send(event="ready")
    else:
        provider = model.prepare_directml(weights, device)
        send(event="ready", provider=provider)
    stream = sys.stdin.buffer
    while line := stream.readline():
        packet = json.loads(line)
        header = packet["header"]
        width, height = header["frame_size"]
        regions = packet.get("regions")
        if regions is None:
            data = stream.read(width * height * 4)
            if len(data) != width * height * 4:
                raise EOFError("Incomplete RGBA frame")
            image = np.frombuffer(data, np.uint8).reshape(height, width, 4)[:, :, :3]
        else:
            image = RegionFrame(width, height, regions, stream)
        if packet["action"] == "read_count":
            # Failed or unavailable optional OCR must not kill board inference.
            try:
                value = counts.read(image)
            except Exception as error:
                send(event="count", result={"error": f"{type(error).__name__}: {error}"})
            else:
                send(event="count", result={"value": value})
        elif packet["action"] == "predict":
            result = analyze(model, image, header, detail=True)
            if regions is not None:
                # Only fields used by the primary lane and review UI.
                result = {key:result[key] for key in ("cells","placements","status","reason","preview") if key in result}
            send(event="prediction", result=result)
        elif packet["action"] in ("compare", "review"):
            send(event="skipped")
        else:
            raise ValueError("Unknown model request")
        del image
        if regions is None:
            del data


if __name__ == "__main__":
    try:
        import argparse
        parser = argparse.ArgumentParser()
        parser.add_argument("--directml", type=int)
        serve(parser.parse_args().directml)
    except Exception as exc:
        send(event="error", message=f"{type(exc).__name__}: {exc}")
        sys.exit(1)
