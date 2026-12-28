"""Bundle one local ONNX graph from RapidOCR, not its runtime or detector."""
from importlib import metadata
from pathlib import Path
import shutil
import subprocess
import sys

from hybrid_ocr import MODEL


def package(folder, *, refresh=False):
    provider = metadata.distribution("rapidocr-onnxruntime")
    source = provider.locate_file(Path("rapidocr_onnxruntime") / "models" / MODEL)
    dest = folder / "weights" / MODEL
    with source.open("rb") as incoming, dest.open("wb" if refresh else "xb") as out:
        shutil.copyfileobj(incoming, out)
    # Validate metadata with the same isolated runtime as the installed worker.
    subprocess.run([folder / "python/python.exe", "-I", "-B", "-c",
        "import hybrid_ocr as h; from pathlib import Path; "
        "rec = h.CountReader(Path(h.__file__).parent/'weights'); rec._open(); "
        "assert all(s in rec.labels for s in 'x0123456789') and "
        "len(rec.labels) == rec.session.get_outputs()[0].shape[-1], 'incompatible OCR dictionary'"],
        check=True, timeout=30)
    print(provider.name, provider.version, MODEL, dest.stat().st_size)


if __name__ == "__main__":
    package(Path(sys.argv[1]).resolve(strict=True))
