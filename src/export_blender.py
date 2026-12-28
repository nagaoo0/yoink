# started by yoink: blender ... --python this.py -- job.json
import json
import os
import shutil
import sys

import bpy

IMAGES = {"png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr", "hdr", "webp", "dds", "psd"}
SOUNDS = {"wav", "mp3", "ogg", "flac", "aif", "aiff"}
# the bridge in an open Blender runs this under another name
fresh = __name__ != "__yoink_job__"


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
        options = {"import_textures_mode": "IMPORT_PACK"}
        # a dome light would rewrite the world of the open scene
        known = bpy.ops.wm.usd_import.get_rna_type().properties
        if not fresh and "create_world_material" in known:
            options["create_world_material"] = False
        bpy.ops.wm.usd_import(filepath=path, **options)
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


def add_sound(path):
    scene = bpy.context.scene
    editor = scene.sequence_editor_create()
    strips = editor.strips if hasattr(editor, "strips") else editor.sequences
    channel = 1 + max((s.channel for s in strips), default=0)
    strip = strips.new_sound(os.path.basename(path), path, channel, scene.frame_start)
    if not fresh:
        return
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


# like make_local over the whole scene, but only for what these libraries brought in
def make_local(libraries):
    copies = {}
    changed = True
    while changed:
        changed = False
        for item in [i for library in libraries for i in library.users_id]:
            if item in copies:
                # user_remap skips linked users, so again as more of them turn local
                item.user_remap(copies[item])
                continue
            # does nothing while only linked data uses it, a later pass gets it
            local = item.make_local()
            if local and not local.library:
                changed = True
                if local != item:
                    copies[item] = local
    bpy.data.batch_remove(list(copies))


# the files imported are copies that do not stay, so the scene must hold what it needs.
# what was there before the import is the user's and stays as it is
def keep(libraries, images, sounds):
    make_local(set(bpy.data.libraries) - libraries)
    for image in set(bpy.data.images) - images:
        if image.source in {"FILE", "TILED"} and not image.packed_file:
            try:
                image.pack()
            except RuntimeError as error:
                print("yoink: not packed:", image.name, error, flush=True)
        if image.packed_file:
            # where "unpack" would write: beside the saved scene
            name = os.path.basename(bpy.path.abspath(image.filepath)) or image.name
            image.filepath_raw = "//textures/" + name
    for sound in set(bpy.data.sounds) - sounds:
        if not sound.packed_file:
            sound.pack()


def run(files):
    if fresh:
        remove_default_cube()
    failed = []
    libraries = set(bpy.data.libraries)
    images = set(bpy.data.images)
    sounds = set(bpy.data.sounds)
    scene = bpy.context.scene
    render = scene.render
    for path, original in files:
        kind = os.path.splitext(path)[1][1:].lower()
        before = set(bpy.data.objects)
        caches = set(bpy.data.cache_files)
        timing = scene.frame_start, scene.frame_end, scene.frame_current, render.fps, render.fps_base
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
                add_sound(path)
            else:
                import_model(path, kind)
                if set(bpy.data.objects) == before:
                    raise ValueError("nothing was imported")
        except Exception as error:
            lines = str(error).strip().splitlines() or [type(error).__name__]
            failed.append((path, lines[-1]))
        # importers take these from the file, an open Blender keeps the user's
        if not fresh:
            scene.frame_start, scene.frame_end, scene.frame_current = timing[:3]
            render.fps, render.fps_base = timing[3:]
        # animation is read from the file as long as the scene lives: the original stays
        if original:
            for cache in set(bpy.data.cache_files) - caches:
                if os.path.basename(cache.filepath) == os.path.basename(original):
                    cache.filepath = original
        new = sorted(o.name for o in set(bpy.data.objects) - before)
        print("yoink:", os.path.basename(path), "->", new, flush=True)
    keep(libraries, images, sounds)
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
    # an open Blender may still have the one of an earlier import
    old = getattr(bpy.types, "YOINK_OT_failed", None)
    if old:
        bpy.utils.unregister_class(old)
    bpy.utils.register_class(YOINK_OT_failed)

    # the window is not ready while the startup script runs
    def popup():
        with bpy.context.temp_override(window=bpy.context.window_manager.windows[0]):
            bpy.ops.yoink.failed("INVOKE_DEFAULT")

    bpy.app.timers.register(popup, first_interval=0.5)


job = sys.argv[sys.argv.index("--") + 1]
with open(job, encoding="utf-8") as handle:
    files = json.load(handle)
# the folder holds this script and the job, made for this one start.
# the bridge removes its own, after Yoink has seen it
if fresh:
    shutil.rmtree(os.path.dirname(job), ignore_errors=True)
if fresh:
    failed = run(files)
else:
    # a timer has no window of its own, and importers refuse to run without one
    with bpy.context.temp_override(window=bpy.context.window_manager.windows[0]):
        failed = run(files)
        # one step, so that ctrl z takes the import back
        bpy.ops.ed.undo_push(message="Yoink import")
if failed:
    show(failed)
