# runs inside blender: reads "source<tab>result" lines, answers behind a token,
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
# and of a video frame
FRAME = 512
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


# the sequencer also gets the colours of ten bit video right
def middle_frame(source, picture):
    scene = bpy.context.scene
    editor = scene.sequence_editor_create()
    strips = editor.strips if hasattr(editor, "strips") else editor.sequences
    strip = strips.new_movie("video", source, 1, 1)
    width, height = strip.elements[0].orig_width, strip.elements[0].orig_height
    scale = min(1, FRAME / max(width, height))
    render = scene.render
    # blender renders nothing smaller than four pixels
    render.resolution_x = max(4, round(width * scale))
    render.resolution_y = max(4, round(height * scale))
    render.resolution_percentage = 100
    strip.transform.scale_x = render.resolution_x / width
    strip.transform.scale_y = render.resolution_y / height
    scene.view_settings.view_transform = "Standard"
    render.film_transparent = True
    render.image_settings.file_format = "PNG"
    render.image_settings.color_mode = "RGBA"
    render.filepath = picture
    # many clips start out black or empty
    scene.frame_set(1 + strip.frame_final_duration // 2)
    run(bpy.ops.render.render, write_still=True)


def convert(source, result):
    if result.endswith(".png"):
        try:
            empty()
            middle_frame(source, result)
            return "ok"
        except Exception:
            traceback.print_exc()
            return "err neither Windows nor Blender can read this video"
    try:
        empty()
        load(source)
    except Exception:
        traceback.print_exc()
        return "err Blender could not read the file"
    try:
        return "ok" if export(result) else "err " + NO_GEOMETRY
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
