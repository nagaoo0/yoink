# installed by yoink into Blender's user scripts startup folder: lets a running Blender take
# files from yoink. a timer looks for a job folder written by yoink and runs the job's script.
import json
import os
import shutil
import sys
import tempfile
import time

import bpy

BRIDGE = os.path.join(tempfile.gettempdir(), "yoink-blender-bridge")
_seen = set()
_last = [0.0]


def _tick():
    now = time.time()
    if now - _last[0] < 0.4:
        return 0.2
    _last[0] = now
    try:
        names = os.listdir(BRIDGE)
    except OSError:
        return 0.2
    for name in names:
        if name in _seen:
            continue
        folder = os.path.join(BRIDGE, name)
        job_file = os.path.join(folder, "request.json")
        try:
            with open(job_file, encoding="utf-8") as handle:
                request = json.load(handle)
        except (OSError, ValueError):
            continue
        _seen.add(name)
        script = request.get("script")
        job = request.get("job")
        if not script or not job or not os.path.isfile(script):
            continue
        try:
            # "x" lets only one of several open Blenders claim the job
            with open(os.path.join(folder, "ack"), "x", encoding="utf-8") as handle:
                handle.write(str(os.getpid()))
        except OSError:
            continue
        old = sys.argv
        sys.argv = ["blender", "--", job]
        try:
            with open(script, encoding="utf-8") as handle:
                code = handle.read()
            globals_dict = {"__name__": "__yoink_job__", "__file__": script}
            exec(compile(code, script, "exec"), globals_dict)
        except Exception as error:  # a bad job must not stop the timer
            print("yoink bridge job failed:", error, flush=True)
        finally:
            sys.argv = old
            shutil.rmtree(folder, ignore_errors=True)
    return 0.2


if not bpy.app.background:
    bpy.app.timers.register(_tick, first_interval=1.0, persistent=True)
