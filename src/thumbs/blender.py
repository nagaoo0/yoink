# runs inside blender: reads "source<tab>model" lines, answers behind a token,
# since importers print what they like
import ctypes
import json
import os
import sys
import traceback
from ctypes import wintypes

import bpy

TOKEN, PROBE = sys.argv[sys.argv.index("--") + 1:]
# longest side of a texture in the model
SIDE = 1024
NO_GEOMETRY = "no geometry in the file"


def say(text):
    os.write(1, f"\n{TOKEN} {text}\n".encode())


# drops this process to low integrity for good: windows then refuses it, and any
# process it starts, every write to ordinary files, while reading still works
def lower_integrity():
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    advapi = ctypes.WinDLL("advapi32", use_last_error=True)

    class Label(ctypes.Structure):
        _fields_ = [("sid", ctypes.c_void_p), ("attributes", wintypes.DWORD)]

    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    advapi.OpenProcessToken.argtypes = [wintypes.HANDLE, wintypes.DWORD,
                                        ctypes.POINTER(wintypes.HANDLE)]
    advapi.ConvertStringSidToSidW.argtypes = [wintypes.LPCWSTR,
                                              ctypes.POINTER(ctypes.c_void_p)]
    advapi.GetLengthSid.argtypes = [ctypes.c_void_p]
    advapi.SetTokenInformation.argtypes = [wintypes.HANDLE, ctypes.c_int,
                                           ctypes.c_void_p, wintypes.DWORD]
    token, sid = wintypes.HANDLE(), ctypes.c_void_p()
    # adjust default and query; 25 is TokenIntegrityLevel, 0x20 marks an integrity sid
    if not (
        advapi.OpenProcessToken(kernel.GetCurrentProcess(), 0x88, ctypes.byref(token))
        and advapi.ConvertStringSidToSidW("S-1-16-4096", ctypes.byref(sid))
        and advapi.SetTokenInformation(
            token, 25, ctypes.byref(Label(sid, 0x20)),
            ctypes.sizeof(Label) + advapi.GetLengthSid(sid))
    ):
        raise ctypes.WinError(ctypes.get_last_error())


def prove_lowered():
    attempt = os.path.join(PROBE, "write")
    try:
        open(attempt, "w").close()
    except PermissionError:
        return
    os.remove(attempt)
    raise RuntimeError("still able to write to ordinary files")


def run(operator, **options):
    # options differ between blender versions
    known = operator.get_rna_type().properties.keys()
    if "FINISHED" not in operator(**{k: v for k, v in options.items() if k in known}):
        raise RuntimeError("cancelled")


# also lets go of the source and its memory
def empty():
    run(bpy.ops.wm.read_factory_settings, use_empty=True)


def load(path):
    if path.lower().endswith(".abc"):
        run(bpy.ops.wm.alembic_import, filepath=path, as_background_job=False)
    else:
        # packed: unpacked textures would be written to disk
        run(bpy.ops.wm.usd_import, filepath=path, import_textures_mode="IMPORT_PACK",
            import_cameras=False, import_lights=False, import_proxy=False)
    bpy.context.scene.frame_set(bpy.context.scene.frame_start)


def shrink_textures():
    trees = [m.node_tree for m in bpy.data.materials if m.node_tree]
    trees += list(bpy.data.node_groups)
    images = {n.image for t in trees for n in t.nodes if n.type == "TEX_IMAGE" and n.image}
    for image in images:
        width, height = image.size
        longest = max(width, height)
        if longest > SIDE:
            try:
                image.scale(max(1, width * SIDE // longest), max(1, height * SIDE // longest))
            except RuntimeError:
                traceback.print_exc()


def export(path):
    shrink_textures()
    run(bpy.ops.export_scene.gltf, filepath=path, export_format="GLB",
        use_renderable=True, use_visible=True, use_active_scene=True,
        export_apply=True, export_gn_mesh=True,
        export_animations=False, export_skins=False, export_morph=False)
    with open(path, "rb") as model:
        length = int.from_bytes(model.read(20)[12:16], "little")
        return "meshes" in json.loads(model.read(length))


def convert(source, model):
    try:
        empty()
        load(source)
    except Exception:
        traceback.print_exc()
        return "err Blender could not read the file"
    try:
        return "ok" if export(model) else "err " + NO_GEOMETRY
    except Exception:
        traceback.print_exc()
        return "err Blender could not convert the model"


# nothing is read before this: an error here ends blender without "ready"
lower_integrity()
prove_lowered()
# a crash should end the process, not wait behind a dialog
ctypes.windll.kernel32.SetErrorMode(3)
say("ready")
for line in sys.stdin.buffer:
    answer = convert(*line.decode().rstrip("\r\n").split("\t"))
    empty()
    say(answer)
