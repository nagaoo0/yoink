# started by yoink: blender ... --python this.py -- job.json
import json
import os
import shutil
import sys

import bpy

IMAGES = {"png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr", "hdr", "webp", "dds", "psd"}
SOUNDS = {"wav", "mp3", "ogg", "flac", "aif", "aiff"}


def import_model(path, kind):
    if kind == "fbx":
        if hasattr(bpy.types, "WM_OT_fbx_import"):
            bpy.ops.wm.fbx_import(filepath=path)
        else:
            bpy.ops.import_scene.fbx(filepath=path)
    elif kind == "obj":
        bpy.ops.wm.obj_import(filepath=path)
    elif kind in ("gltf", "glb"):
        bpy.ops.import_scene.gltf(filepath=path)
    elif kind == "stl":
        bpy.ops.wm.stl_import(filepath=path)
    elif kind == "ply":
        bpy.ops.wm.ply_import(filepath=path)
    elif kind in ("usd", "usda", "usdc", "usdz"):
        # packed, never copied to a folder beside the source
        bpy.ops.wm.usd_import(filepath=path, import_textures_mode="IMPORT_PACK")
    elif kind == "abc":
        bpy.ops.wm.alembic_import(filepath=path, as_background_job=False)
    else:
        raise ValueError("Blender cannot import this type")


def add_image(path):
    image = bpy.data.images.load(path, check_existing=True)
    if not image.size[0]:
        bpy.data.images.remove(image)
        raise ValueError("not a picture Blender can read")
    empty = bpy.data.objects.new(os.path.basename(path), None)
    empty.empty_display_type = "IMAGE"
    empty.data = image
    empty.empty_display_size = 2.0
    # upright, facing the front view, several side by side
    empty.rotation_euler.x = 1.5707963
    empty.location.x = 2.2 * sum(o.type == "EMPTY" for o in bpy.context.scene.collection.objects)
    bpy.context.scene.collection.objects.link(empty)


def add_sound(path, channel):
    scene = bpy.context.scene
    editor = scene.sequence_editor_create()
    strips = editor.strips if hasattr(editor, "strips") else editor.sequences
    strip = strips.new_sound(os.path.basename(path), path, channel, scene.frame_start)
    end = strip.right_handle if hasattr(strip, "right_handle") else strip.frame_final_end
    scene.frame_end = max(scene.frame_end, int(end))
    # since 5.0 the sequencer shows the scene the workspace names
    for workspace in bpy.data.workspaces:
        if hasattr(workspace, "sequencer_scene"):
            workspace.sequencer_scene = scene


# appended, never opened, so saving cannot overwrite the source
def append_blend(path):
    with bpy.data.libraries.load(path, link=False) as (source, target):
        target.collections = source.collections
        target.objects = source.objects
    collections = [c for c in target.collections if c]
    objects = [o for o in target.objects if o]
    if not objects and not collections:
        raise ValueError("no objects or collections inside")
    holder = bpy.data.collections.new(os.path.basename(path))
    bpy.context.scene.collection.children.link(holder)
    children = {child for c in collections for child in c.children}
    for collection in collections:
        if collection not in children:
            holder.children.link(collection)
    collected = {o for c in collections for o in c.objects}
    for obj in objects:
        if obj not in collected:
            holder.objects.link(obj)


def remove_default_cube():
    cube = bpy.data.objects.get("Cube")
    if cube and cube.type == "MESH" and len(cube.data.vertices) == 8:
        bpy.data.objects.remove(cube)


# the files imported are copies that do not stay, so the scene must hold what it needs
def keep():
    if bpy.data.libraries:
        bpy.ops.object.make_local(type="ALL")
    for image in bpy.data.images:
        if image.source in {"FILE", "TILED"} and not image.packed_file:
            try:
                image.pack()
            except RuntimeError as error:
                print("yoink: not packed:", image.name, error, flush=True)
        if image.packed_file:
            # where "unpack" would write: beside the saved scene
            name = os.path.basename(bpy.path.abspath(image.filepath)) or image.name
            image.filepath_raw = "//textures/" + name
    for sound in bpy.data.sounds:
        if not sound.packed_file:
            sound.pack()


def run(files):
    remove_default_cube()
    failed = []
    sounds = 0
    for path, original in files:
        kind = os.path.splitext(path)[1][1:].lower()
        before = set(bpy.data.objects)
        caches = set(bpy.data.cache_files)
        try:
            if os.path.basename(path) == path:
                raise ValueError("Blender cannot import this type")
            if not os.path.isfile(path):
                raise ValueError("file not found")
            if kind == "blend":
                append_blend(path)
            elif kind in IMAGES:
                add_image(path)
            elif kind in SOUNDS:
                sounds += 1
                add_sound(path, sounds)
            else:
                import_model(path, kind)
                if set(bpy.data.objects) == before:
                    raise ValueError("nothing was imported")
        except Exception as error:
            lines = str(error).strip().splitlines() or [type(error).__name__]
            failed.append((path, lines[-1]))
        # animation is read from the file as long as the scene lives: the original stays
        if original:
            for cache in set(bpy.data.cache_files) - caches:
                if os.path.basename(cache.filepath) == os.path.basename(original):
                    cache.filepath = original
        new = sorted(o.name for o in set(bpy.data.objects) - before)
        print("yoink:", os.path.basename(path), "->", new, flush=True)
    keep()
    return failed


class YOINK_OT_failed(bpy.types.Operator):
    bl_idname = "yoink.failed"
    bl_label = "Some files could not be imported"
    lines = []

    def invoke(self, context, event):
        return context.window_manager.invoke_props_dialog(self, width=600)

    def draw(self, context):
        for line in self.lines[:20]:
            self.layout.label(text=line)
        if len(self.lines) > 20:
            self.layout.label(text=f"and {len(self.lines) - 20} more")

    def execute(self, context):
        return {"FINISHED"}


def show(failed):
    lines = [f"{os.path.basename(path)}: {why}" for path, why in failed]
    for line in lines:
        print("yoink failed:", line, flush=True)
    if bpy.app.background:
        return
    YOINK_OT_failed.lines = lines
    if getattr(bpy.types, "YOINK_OT_failed", None) is None:
        bpy.utils.register_class(YOINK_OT_failed)

    # the window is not ready while the startup script runs
    def popup():
        with bpy.context.temp_override(window=bpy.context.window_manager.windows[0]):
            bpy.ops.yoink.failed("INVOKE_DEFAULT")

    bpy.app.timers.register(popup, first_interval=0.5)


job = sys.argv[sys.argv.index("--") + 1]
with open(job, encoding="utf-8") as handle:
    files = json.load(handle)
# the folder holds this script and the job, made for this one start
shutil.rmtree(os.path.dirname(job), ignore_errors=True)
failed = run(files)
if failed:
    show(failed)
