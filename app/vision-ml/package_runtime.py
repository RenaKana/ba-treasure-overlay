"""Assemble the Windows CPU/DirectML companion from the local Python installation.

Only the interpreter, standard library and the three inference packages go
into the desktop build. python3XY._pth disables user site, PYTHONPATH, the
registry and the launching directory. No downloads or site customizations.
"""

import argparse
from importlib import metadata, util
import json
from pathlib import Path
import shutil
import subprocess
import sys
from zipfile import ZipFile, ZIP_DEFLATED

HERE = Path(__file__).resolve().parent


def package_path(name):
    return Path(util.find_spec(name).origin).resolve().parent


def runtime(dst, directml_runtime=None):
    if sys.platform != "win32" or sys.implementation.name != "cpython":
        raise RuntimeError("Build with Windows CPython")
    base = Path(sys.base_prefix)
    dll = f"python{sys.version_info.major}{sys.version_info.minor}"
    dst.mkdir()
    for name in [
        "python.exe",
        dll + ".dll",
        "python3.dll",
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "LICENSE.txt",
    ]:
        shutil.copyfile(base / name, dst / name)
    (dst / "DLLs").mkdir()
    for path in (base / "DLLs").iterdir():
        if path.suffix == ".dll" or (path.suffix == ".pyd" and path.stem in sys.stdlib_module_names):
            shutil.copyfile(path, dst / "DLLs" / path.name)
    lib = base / "Lib"
    with ZipFile(dst / (dll + ".zip"), "x", ZIP_DEFLATED) as z:
        for module in sys.stdlib_module_names:
            path = lib / (module + ".py")
            if path.is_file():
                z.write(path, path.name)
            elif (lib / module).is_dir():
                for entry in (lib / module).rglob("*.py"):
                    if not set(entry.parts).intersection({"test", "tests", "__pycache__"}):
                        z.write(entry, entry.relative_to(lib))
    (dst / (dll + "._pth")).write_text(f"{dll}.zip\nDLLs\npackages\n..\n", encoding="ascii")
    packages = dst / "packages"
    packages.mkdir()
    numpy = package_path("numpy")
    ignore = shutil.ignore_patterns("__pycache__", "tests", "*.pyc", "*.pyi", "*.h", "*.lib", "*.pdb")
    shutil.copytree(numpy, packages / "numpy", ignore=ignore)
    shutil.copytree(numpy.parent / "numpy.libs", packages / "numpy.libs")
    meta = metadata.distribution("numpy")
    for entry in meta.files:
        if entry.parts[0].endswith(".dist-info") and "licenses" in entry.parts and ".." not in entry.parts:
            target = packages / "licenses" / "numpy" / Path(*entry.parts[1:])
            target.parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(meta.locate_file(entry), target)
    cv = package_path("cv2")
    (packages / "cv2").mkdir()
    for path in cv.iterdir():
        if path.suffix in {".py", ".pyd"} or path.name.startswith("LICENSE"):
            shutil.copyfile(path, packages / "cv2" / path.name)
    ort = directml_runtime or package_path("onnxruntime")
    shutil.copytree(ort / "capi", packages / "onnxruntime" / "capi", ignore=ignore)
    for name in ["__init__.py", "LICENSE", "ThirdPartyNotices.txt", "Privacy.md"]:
        shutil.copyfile(ort / name, packages / "onnxruntime" / name)


def package(dest, dev=False, directml_runtime=None):
    from package_ocr import package as package_ocr

    info = json.loads((HERE / "weights/model.json").read_text(encoding="utf8"))
    by_stage = info["parameters_by_stage"]
    exported = info["export"]
    if (info["parameters"] != sum(by_stage.values()) or by_stage.get("background", 0) <= 0
            or by_stage.get("floor", 0) <= 0
            or by_stage.get("pose", 0) <= 0
            or by_stage.get("guard", 0) <= 0
            or by_stage["guard"] != exported["guard_parameters"]
            or by_stage["pose"] != exported["pose_parameters"]
            or info["parameters"] - sum(by_stage[k] for k in ("background", "floor", "pose", "guard")) != 2_000_000
            or exported["base_groups"] != 50_000):
        raise ValueError("Expected the multi-theme reader with cover verification and fragment positioning")
    # Only our own debug cache is reusable. Release builds always start fresh.
    marker = dest / ".dev-runtime"
    refresh = dev and marker.is_file()
    if refresh and directml_runtime and not (dest / "python/packages/onnxruntime/capi/DirectML.dll").is_file():
        raise RuntimeError("This debug runtime predates DirectML. Build with a new CARGO_TARGET_DIR.")
    if not refresh:
        dest.mkdir(parents=True, exist_ok=False)
        runtime(dest / "python", directml_runtime)
        if dev:
            marker.touch()
    for name in ("shadow_worker", "vision", "recognize", "placements", "synth", "hybrid_ocr", "pose"):
        shutil.copyfile(HERE / (name + ".py"), dest / (name + ".py"))
    (dest / "weights").mkdir(exist_ok=refresh)
    # Ship only the inference contract, not the full export report.
    manifest = {"parameters": info["parameters"], "parameters_by_stage": by_stage}
    (dest / "weights/model.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf8")
    for name in ("reader.onnx", "compare.onnx", "floor.onnx", "pose.npz"):
        shutil.copyfile(HERE / "weights" / name, dest / "weights" / name)
    package_ocr(dest, refresh=refresh)
    # Verify both providers without requiring GPU hardware at build time.
    required = {"CPUExecutionProvider"}
    if directml_runtime:
        required.add("DmlExecutionProvider")
    subprocess.run(
        [
            dest / "python/python.exe",
            "-I",
            "-B",
            "-c",
            "from pathlib import Path; import vision; "
            "net=vision.Inference(Path(vision.__file__).parent/'weights'); "
            "assert len(net.reader.get_outputs())==3 and net.floor is not None and net.pose is not None; "
            "providers = vision.ort.get_available_providers(); "
            f"assert {required!r}.issubset(providers), providers; "
            "print('CPU model ready. Available providers:', providers)",
        ],
        cwd=dest,
        check=True,
        timeout=30,
    )


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("destination", type=Path)
    p.add_argument("--dev", action="store_true", help="Refresh code and weights in a debug runtime")
    p.add_argument("--directml-runtime", type=Path, help="Isolated onnxruntime package with CPU and DirectML")
    args = p.parse_args()
    package(args.destination.resolve(), dev=args.dev, directml_runtime=args.directml_runtime)
