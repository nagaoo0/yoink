# search the Yoink library from the 3d view and import what is picked. yoink-cli does the
# searching and makes the copies and the import script, the same one Yoink's "send" uses
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import textwrap
import threading

import bpy
import bpy.utils.previews

# same as BLENDER_TYPES in src/export.rs
BLENDER_TYPES = (
    "blend fbx obj gltf glb stl ply usd usda usdc usdz abc "
    "png jpg jpeg tga bmp tif tiff exr hdr webp dds psd wav mp3 ogg flac aif aiff"
).split()
PAGE = 24
# what a tile's buttons do, and their tooltips
USES = {
    "add": "Add to the scene",
    "material": "Make a material of the texture set",
    "world": "Use as world lighting",
}


# what the panel shows. made anew each time the add-on is enabled
class State:
    def __init__(self):
        # threads put (function, arguments) here for the timer to call
        self.answers = queue.Queue()
        self.files = []
        self.total = 0
        self.offset = 0
        self.status = ""
        # number of the newest search, the answers of older ones are dropped
        self.search = 0
        self.searching = Run()
        self.opening = False
        self.importing = False
        self.thumbs = None
        self.previews = bpy.utils.previews.new()


state = None


def find_cli():
    local = os.environ.get("LOCALAPPDATA")
    data = os.environ.get("YOINK_DATA") or (local and os.path.join(local, "Yoink"))
    places = [bpy.context.preferences.addons[__package__].preferences.cli]
    if data:
        try:
            with open(os.path.join(data, "cli-path.txt"), encoding="utf-8-sig") as handle:
                places.append(handle.read().strip())
        except OSError:
            pass
    if local:
        places.append(os.path.join(local, "Programs", "Yoink", "yoink-cli.exe"))
    for path in places:
        if path and os.path.isfile(bpy.path.abspath(path)):
            return bpy.path.abspath(path)
    return shutil.which("yoink-cli")


# one run of yoink-cli
class Run:
    process = None
    stopped = False

    def stop(self):
        self.stopped = True
        if self.process:
            self.process.kill()


# runs yoink-cli on a thread, `done` gets its json or its error on the main thread
def ask(arguments, done):
    cli = find_cli()
    answers = state.answers
    run = Run()

    def work():
        try:
            # starting it takes a quarter of a second, too long for the main thread
            process = subprocess.Popen(
                [cli, *arguments, "--json"],
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                encoding="utf-8",
                errors="replace",
                creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
            )
            run.process = process
            # stopped while it was starting
            if run.stopped:
                process.kill()
            out, problems = process.communicate()
            if process.returncode:
                error = problems.strip().removeprefix("error: ")
                answers.put((done, None, error or "yoink-cli failed"))
            else:
                answers.put((done, json.loads(out), None))
        except Exception as error:
            answers.put((done, None, str(error)))

    if cli:
        threading.Thread(target=work, daemon=True).start()
    else:
        done(None, "Yoink was not found")
    return run


def search(offset=0):
    wm = bpy.context.window_manager
    state.searching.stop()
    state.search += 1
    number = state.search
    state.status = "Searching..."
    if not state.thumbs:
        state.thumbs = tempfile.mkdtemp(prefix="yoink-thumbs-")
    # a leading dash would be read as an option
    words = [word.lstrip("-") for word in wm.yoink_search.split()]
    arguments = ["search", *filter(None, words)]
    arguments += ["--limit", str(PAGE), "--offset", str(offset), "--thumbs", state.thumbs]
    if wm.yoink_type != "all":
        arguments += ["--type", wm.yoink_type]
    for extension in BLENDER_TYPES:
        arguments += ["--ext", extension]

    def done(found, error):
        if number != state.search:
            return
        state.status = error or ""
        state.previews.clear()
        state.files = found["files"] if found else []
        state.total = found["total"] if found else 0
        state.offset = offset
        for file in state.files:
            thumb = file.get("thumb")
            if thumb and thumb not in state.previews:
                state.previews.load(thumb, thumb, "IMAGE")

    state.searching = ask(arguments, done)


# the window and 3d view that were clicked in, or others when those are gone
def view(window, area):
    windows = list(bpy.context.window_manager.windows)
    if window not in windows:
        window = windows[0] if windows else None
    areas = list(window.screen.areas) if window else []
    if area not in areas or area.type != "VIEW_3D":
        area = next((a for a in areas if a.type == "VIEW_3D"), None)
    region = next((r for r in area.regions if r.type == "WINDOW"), None) if area else None
    return bpy.context.temp_override(window=window, area=area, region=region)


# the way Yoink's bridge runs it in an open Blender
def run_script(script, job):
    old = sys.argv
    sys.argv = ["blender", "--", job]
    try:
        with open(script, encoding="utf-8") as handle:
            code = handle.read()
        names = {"__name__": "__yoink_job__", "__file__": script}
        exec(compile(code, script, "exec"), names)
        return names["failed"]
    finally:
        sys.argv = old


# `meshes` are the names of the objects that get the material, instead of a sphere
def import_staged(staged, use, meshes):
    if bpy.context.mode != "OBJECT":
        raise RuntimeError("Switch to object mode to import")
    targets = [bpy.data.objects[name] for name in meshes if name in bpy.data.objects]
    with open(staged["job"], encoding="utf-8") as handle:
        job = json.load(handle)
    job["at"] = list(bpy.context.scene.cursor.location)
    if targets:
        job["sphere"] = False
    if use == "world":
        job["world"] = True
    with open(staged["job"], "w", encoding="utf-8") as handle:
        json.dump(job, handle)
    objects = set(bpy.data.objects)
    images = set(bpy.data.images)
    materials = set(bpy.data.materials)
    # the script pushes the "Yoink import" undo step itself
    failed = run_script(staged["script"], staged["job"])

    layer = bpy.context.view_layer
    new = [o for o in set(bpy.data.objects) - objects if o.name in layer.objects]
    if new:
        for obj in layer.objects:
            obj.select_set(False)
        for obj in new:
            obj.select_set(True)
        layer.objects.active = next((o for o in new if not o.parent), new[0])
    made = list(set(bpy.data.materials) - materials)
    if targets and made:
        for obj in targets:
            if obj.material_slots:
                obj.active_material = made[0]
            else:
                obj.data.materials.append(made[0])
        # the script's step was taken before this, a later undo would lose it
        bpy.ops.ed.undo_push(message="Yoink import")
    problems = [f"{os.path.basename(path)}: {why}" for path, why in failed]
    # the script packs every texture it finds
    missing = [
        image.name
        for image in set(bpy.data.images) - images
        if image.source in {"FILE", "TILED"} and not image.packed_file
    ]
    if missing:
        problems.append("Textures not found: " + ", ".join(sorted(missing)))
    if use == "world" and not failed and bpy.context.space_data:
        # material preview shows a light of its own unless told otherwise
        shading = bpy.context.space_data.shading
        shading.use_scene_world = shading.use_scene_world_render = True
        if shading.type not in {"MATERIAL", "RENDERED"}:
            problems.append("World lighting set. Switch to Material Preview to see it")
    return "; ".join(problems)


def clean_up(staged):
    shutil.rmtree(staged["folder"], ignore_errors=True)

    def real(path):
        return os.path.normcase(os.path.realpath(bpy.path.abspath(path)))

    inside = os.path.join(real(staged["copies"]), "")
    # an animation cache is read from its file for as long as the scene lives
    if not any(real(cache.filepath).startswith(inside) for cache in bpy.data.cache_files):
        shutil.rmtree(staged["copies"], ignore_errors=True)


def start_import(path, use, window, area, meshes):
    name = os.path.basename(path)
    state.importing = True
    state.status = f"Importing {name}..."

    def done(staged, error):
        state.importing = False
        if staged:
            try:
                with view(window, area):
                    error = import_staged(staged, use, meshes)
            except Exception as why:
                error = str(why)
            finally:
                clean_up(staged)
        state.status = error or ""

    arguments = ["stage", path, "--to", "blender"]
    ask(arguments + ["--material"] if use == "material" else arguments, done)


def drain():
    changed = False
    if state.opening:
        state.opening = False
        search()
        changed = True
    while not state.answers.empty():
        done, result, error = state.answers.get()
        done(result, error)
        changed = True
    if changed:
        for window in bpy.context.window_manager.windows:
            for area in window.screen.areas:
                if area.type == "VIEW_3D":
                    area.tag_redraw()
    return 0.1


class YoinkPreferences(bpy.types.AddonPreferences):
    bl_idname = __package__

    cli: bpy.props.StringProperty(
        name="Path to yoink-cli",
        description="Leave empty to find Yoink by itself",
        subtype="FILE_PATH",
    )

    def draw(self, context):
        self.layout.prop(self, "cli")


class YOINK_OT_search(bpy.types.Operator):
    bl_idname = "yoink.search"
    bl_label = "Search"
    bl_description = "Search the Yoink library"

    offset: bpy.props.IntProperty()

    def execute(self, context):
        search(self.offset)
        return {"FINISHED"}


class YOINK_OT_add(bpy.types.Operator):
    bl_idname = "yoink.add"
    bl_label = "Add"

    path: bpy.props.StringProperty()
    use: bpy.props.EnumProperty(items=[(use, tip, "") for use, tip in USES.items()])

    @classmethod
    def description(cls, context, properties):
        return f"{USES[properties.use]}\n{properties.path}"

    @classmethod
    def poll(cls, context):
        if context.mode != "OBJECT":
            cls.poll_message_set("Switch to object mode to import")
            return False
        return not state.importing

    def execute(self, context):
        meshes = []
        if self.use == "material":
            meshes = [o.name for o in context.selected_objects if o.type == "MESH"]
        start_import(self.path, self.use, context.window, context.area, meshes)
        return {"FINISHED"}


class YOINK_PT_panel(bpy.types.Panel):
    bl_label = "Yoink"
    bl_space_type = "VIEW_3D"
    bl_region_type = "UI"
    bl_category = "Yoink"

    def draw(self, context):
        layout = self.layout
        width = context.region.width / context.preferences.system.ui_scale

        def wrapped(text):
            for line in textwrap.wrap(text, max(20, int(width / 7)), max_lines=6):
                layout.label(text=line)

        if not find_cli():
            wrapped(
                "Yoink was not found. Start Yoink once, "
                "or set the path in the add-on preferences."
            )
            button = layout.operator("preferences.addon_show", text="Open preferences")
            button.module = __package__
            return
        # the first page, asked for by the timer since draw must not change anything
        if not state.search:
            state.opening = True

        wm = context.window_manager
        row = layout.row(align=True)
        row.prop(wm, "yoink_search", text="", icon="VIEWZOOM")
        row.operator("yoink.search", text="", icon="FILE_REFRESH").offset = state.offset
        layout.prop(wm, "yoink_type", text="")
        if state.status:
            wrapped(state.status)
        elif state.search and not state.total:
            layout.label(text="Nothing found")

        columns = max(1, int(width / 85))
        grid = layout.grid_flow(row_major=True, columns=columns, even_columns=True)
        icons = bpy.types.UILayout.bl_rna.functions["prop"].parameters["icon"].enum_items
        for file in state.files:
            tile = grid.box().column()
            preview = state.previews.get(file.get("thumb", ""))
            tile.template_icon(preview.icon_id if preview else icons["FILE"].value, scale=3.8)
            tile.label(text=file["name"])
            buttons = tile.row(align=True)
            if file["kind"] == "Texture":
                choices = [("", "IMAGE_REFERENCE", "add"), ("", "MATERIAL", "material")]
                if file["extension"] in {"hdr", "exr"}:
                    choices.append(("", "WORLD", "world"))
            else:
                choices = [("Add", "NONE", "add")]
            for text, icon, use in choices:
                button = buttons.operator("yoink.add", text=text, icon=icon)
                button.path = file["path"]
                button.use = use

        if state.total:
            row = layout.row(align=True)
            back = row.row()
            back.enabled = state.offset > 0
            previous = back.operator("yoink.search", text="", icon="TRIA_LEFT")
            previous.offset = max(0, state.offset - PAGE)
            last = min(state.offset + PAGE, state.total)
            row.label(text=f"{state.offset + 1}-{last} of {state.total}")
            more = row.row()
            more.enabled = last < state.total
            more.operator("yoink.search", text="", icon="TRIA_RIGHT").offset = state.offset + PAGE


CLASSES = (YoinkPreferences, YOINK_OT_search, YOINK_OT_add, YOINK_PT_panel)


def register():
    global state
    state = State()
    for cls in CLASSES:
        bpy.utils.register_class(cls)
    bpy.types.WindowManager.yoink_search = bpy.props.StringProperty(
        name="Search",
        description="Words to look for",
        update=lambda self, context: search(),
    )
    bpy.types.WindowManager.yoink_type = bpy.props.EnumProperty(
        name="Type",
        items=[
            ("all", "All", ""),
            ("model", "Models", ""),
            ("texture", "Textures", ""),
            ("work", "Work files", ""),
            ("audio", "Audio", ""),
        ],
        update=lambda self, context: search(),
    )
    bpy.app.timers.register(drain, persistent=True)


def unregister():
    if bpy.app.timers.is_registered(drain):
        bpy.app.timers.unregister(drain)
    del bpy.types.WindowManager.yoink_search
    del bpy.types.WindowManager.yoink_type
    for cls in reversed(CLASSES):
        bpy.utils.unregister_class(cls)
    state.searching.stop()
    bpy.utils.previews.remove(state.previews)
    if state.thumbs:
        shutil.rmtree(state.thumbs, ignore_errors=True)
