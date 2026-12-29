# started by yoink: a new Substance Painter loads this as a startup module
import json
import os
import shutil

import substance_painter.exception
import substance_painter.project
import substance_painter.resource

try:
    from PySide6 import QtCore, QtWidgets
except ImportError:
    from PySide2 import QtCore, QtWidgets

MODELS = {"fbx", "obj", "ply", "dae", "usd", "usda", "usdc", "usdz", "abc", "gltf", "glb"}

job = None
timer = None
box = None


def kind_of(path):
    return os.path.splitext(path)[1][1:].lower()


def usage(path):
    usages = substance_painter.resource.Usage
    return {"hdr": usages.ENVIRONMENT, "sbsar": usages.BASE_MATERIAL}.get(
        kind_of(path), usages.TEXTURE
    )


def reason(error):
    lines = str(error).strip().splitlines() or [type(error).__name__]
    return lines[-1]


def show(failed):
    global box
    lines = [f"{os.path.basename(path)}: {why}" for path, why in failed]
    for line in lines:
        print("yoink failed:", line, flush=True)
    if not lines:
        return
    more = [f"and {len(lines) - 20} more"] if len(lines) > 20 else []
    box = QtWidgets.QMessageBox()
    box.setWindowTitle("Yoink")
    box.setText("Some files could not be imported\n\n" + "\n".join(lines[:20] + more))
    # not exec, which would hold up Painter
    box.show()


def import_resources(paths, add, failed):
    for path in paths:
        try:
            add(path, usage(path))
        except Exception as error:
            failed.append((path, reason(error)))
    show(failed)


def run(already_open):
    failed = [(name, "Substance Painter cannot import this type") for name in job["unsupported"]]
    if already_open:
        failed += [(path, "a project is already open, left as it is") for path in job["files"]]
        show(failed)
        return
    resources = substance_painter.resource
    model = next((path for path in job["files"] if kind_of(path) in MODELS), None)
    others = [path for path in job["files"] if path != model]
    if not model:
        import_resources(others, resources.import_session_resource, failed)
        return
    try:
        substance_painter.project.create(mesh_file_path=model)
    except Exception as error:
        failed.append((model, reason(error)))
        failed += [(path, "not imported without the model") for path in others]
        show(failed)
        return
    # the project remembers this copy, to load the mesh again later
    with open(os.path.join(job["folder"], "keep"), "w"):
        pass
    substance_painter.project.execute_when_not_busy(
        lambda: import_resources(others, resources.import_project_resource, failed)
    )


def poll():
    try:
        already_open = substance_painter.project.is_open()
    except substance_painter.exception.ServiceNotFoundError:
        # still starting
        return
    timer.stop()
    run(already_open)


def start_plugin():
    global job, timer
    # taken out, so that this happens once
    job_file = os.environ.pop("YOINK_JOB", None)
    if not job_file or not os.path.isfile(job_file):
        return
    with open(job_file, encoding="utf-8") as handle:
        job = json.load(handle)
    shutil.rmtree(os.path.dirname(job_file), ignore_errors=True)
    timer = QtCore.QTimer()
    timer.timeout.connect(poll)
    timer.start(500)


def close_plugin():
    if timer:
        timer.stop()


start_plugin()
