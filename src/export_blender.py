# started by yoink: blender ... --python this.py -- job.json
import json
import math
import os
import re
import shutil
import sys

import bmesh
import bpy
from mathutils import Matrix

IMAGES = {"png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr", "hdr", "webp", "dds", "psd"}
SOUNDS = {"wav", "mp3", "ogg", "flac", "aif", "aiff"}
# which maps a packed one holds, in red, green and blue
PACKED = {
    "orm": ("occlusion", "roughness", "metal"),
    "rma": ("roughness", "metal", "occlusion"),
    "mra": ("metal", "roughness", "occlusion"),
}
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


# scale, turn and move what an import brought, by its topmost objects
def place(new, name, scale, turn, at):
    matrix = Matrix.Translation(at) @ Matrix.Rotation(math.radians(turn), 4, "X") @ Matrix.Scale(scale, 4)
    holder = None
    for obj in [o for o in new if o.parent not in new]:
        # keys and constraints would overwrite the object's own place, so a parent has it
        if obj.animation_data or obj.constraints:
            if holder is None:
                holder = bpy.data.objects.new(name, None)
                holder.matrix_basis = matrix
                bpy.context.scene.collection.objects.link(holder)
            obj.parent = holder
        else:
            obj.matrix_basis = matrix @ obj.matrix_basis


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


# lights the scene with an hdri, in a world of its own
def add_world(path):
    image = bpy.data.images.load(path, check_existing=True)
    if not image.size[0]:
        bpy.data.images.remove(image)
        raise ValueError("not a picture Blender can read")
    scene = bpy.context.scene
    # the user's own world stays in the file, one of these goes with the next save
    if scene.world and not scene.world.get("yoink"):
        scene.world.use_fake_user = True
    world = bpy.data.worlds.new(os.path.splitext(os.path.basename(path))[0])
    world["yoink"] = True
    if not world.node_tree:
        world.use_nodes = True
    nodes = world.node_tree.nodes
    nodes.clear()
    chain = [
        nodes.new("ShaderNode" + kind)
        for kind in ("TexCoord", "Mapping", "TexEnvironment", "Background", "OutputWorld")
    ]
    for column, node in enumerate(chain):
        node.location.x = 250 * column
    chain[2].image = image
    sockets = ("Generated", "Vector"), ("Vector", "Vector"), ("Color", "Color"), (0, 0)
    for left, right, (out, into) in zip(chain, chain[1:], sockets):
        world.node_tree.links.new(left.outputs[out], right.inputs[into])
    scene.world = world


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


# Blender goes by the path kept with the packed data
def unpacks_to(image, path):
    image.filepath_raw = path
    for packed in image.packed_files:
        packed.filepath = path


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
            unpacks_to(image, "//textures/" + name)
    for sound in set(bpy.data.sounds) - sounds:
        if not sound.packed_file:
            sound.pack()


def load_map(path, role):
    image = bpy.data.images.load(path)
    if not image.size[0]:
        bpy.data.images.remove(image)
        raise ValueError("not a picture Blender can read")
    space = "Non-Color"
    if role in {"color", "emissive"}:
        linear = os.path.splitext(path)[1].lower() in (".exr", ".hdr")
        space = "Linear Rec.709" if linear else "sRGB"
    try:
        image.colorspace_settings.name = space
    except TypeError as error:  # a colour setup of the user's own without it
        print("yoink:", error, flush=True)
    image.pack()
    return image


def build_material(name, images, directx):
    material = bpy.data.materials.new(name)
    material.use_fake_user = True
    if not material.node_tree:
        material.use_nodes = True
    nodes = material.node_tree.nodes
    nodes.clear()
    link = material.node_tree.links.new

    def node(kind, x, y, **settings):
        new = nodes.new(kind)
        new.location = x, y
        for key, value in settings.items():
            setattr(new, key, value)
        return new

    def inverted(value, x, y):
        math = node("ShaderNodeMath", x, y, operation="SUBTRACT")
        math.inputs[0].default_value = 1.0
        link(value, math.inputs[1])
        return math.outputs[0]

    shader = node("ShaderNodeBsdfPrincipled", 0, 0)
    output = node("ShaderNodeOutputMaterial", 350, 0)
    link(shader.outputs["BSDF"], output.inputs["Surface"])
    file_name = re.sub(r'[<>:"/\\|?*]', "_", material.name)
    textures = {}
    for row, (role, image) in enumerate(images.items()):
        # sets often share file names, so the material's name goes in front
        extension = os.path.splitext(image.filepath)[1]
        unpacks_to(image, f"//textures/{file_name}_{role}{extension}")
        texture = node("ShaderNodeTexImage", -1100, 300 - 300 * row, image=image, label=role)
        textures[role] = texture.outputs["Color"], texture.location.y

    # what feeds each use, with its height in the layout. a map of its own wins over a channel
    uses = {}
    for packed, holds in PACKED.items():
        if packed in textures:
            value, y = textures[packed]
            split = node("ShaderNodeSeparateColor", -750, y)
            link(value, split.inputs[0])
            for channel, role in enumerate(holds):
                uses.setdefault(role, (split.outputs[channel], y))
    if "gloss" in textures and "roughness" not in textures:
        value, y = textures["gloss"]
        uses["roughness"] = inverted(value, -750, y), y
    uses.update(textures)

    inputs = {
        "color": "Base Color",
        "roughness": "Roughness",
        "metal": "Metallic",
        "opacity": "Alpha",
        "emissive": "Emission Color",
    }
    for role, socket in inputs.items():
        if role in uses:
            link(uses[role][0], shader.inputs[socket])
    if "emissive" in uses:
        shader.inputs["Emission Strength"].default_value = 1.0
    if "occlusion" in uses and "color" in uses:
        mix = node("ShaderNodeMix", -300, 300, data_type="RGBA", blend_type="MULTIPLY")
        sockets = {s.identifier: s for s in [*mix.inputs, *mix.outputs]}
        sockets["Factor_Float"].default_value = 1.0
        link(uses["color"][0], sockets["A_Color"])
        link(uses["occlusion"][0], sockets["B_Color"])
        link(sockets["Result_Color"], shader.inputs["Base Color"])
    if "normal" in uses:
        value, y = uses["normal"]
        if directx:
            split = node("ShaderNodeSeparateColor", -850, y)
            link(value, split.inputs[0])
            join = node("ShaderNodeCombineColor", -450, y)
            link(split.outputs[0], join.inputs[0])
            link(inverted(split.outputs[1], -650, y), join.inputs[1])
            link(split.outputs[2], join.inputs[2])
            value = join.outputs[0]
        normal = node("ShaderNodeNormalMap", -250, y)
        link(value, normal.inputs["Color"])
        link(normal.outputs["Normal"], shader.inputs["Normal"])
    if "height" in uses:
        value, y = uses["height"]
        height = node("ShaderNodeDisplacement", 0, -750)
        height.inputs["Scale"].default_value = 0.05
        height.inputs["Midlevel"].default_value = 0.5
        link(value, height.inputs["Height"])
        link(height.outputs["Displacement"], output.inputs["Displacement"])
    return material


# a smooth ball to see the material on, the texture twice around and once down.
# at the 3d cursor, like anything new in Blender, and the next ones beside it
def add_sphere(material, number):
    mesh = bpy.data.meshes.new(material.name)
    shape = bmesh.new()
    uvs = shape.loops.layers.uv.new("UVMap")
    bmesh.ops.create_uvsphere(shape, u_segments=64, v_segments=32, radius=1.0, calc_uvs=True)
    for face in shape.faces:
        face.smooth = True
        for loop in face.loops:
            loop[uvs].uv.x *= 2.0
    shape.to_mesh(mesh)
    shape.free()
    mesh.materials.append(material)
    ball = bpy.data.objects.new(material.name, mesh)
    ball.location = bpy.context.scene.cursor.location
    ball.location.x += 2.2 * number
    bpy.context.scene.collection.objects.link(ball)


def add_material(spec, number, failed, sphere):
    images = {}
    for entry in spec["maps"]:
        try:
            images[entry["role"]] = load_map(entry["path"], entry["role"])
        except Exception as error:
            why = str(error).strip().splitlines()[-1]
            failed.append((entry["path"], f"{why} (left out of {spec['name']})"))
    material = build_material(spec["name"], images, spec["directx"])
    if sphere:
        add_sphere(material, number)


# the plugin adds `at`, `sphere` and `world` to the job
def run(files, materials, scale=1.0, turn=0, at=(0, 0, 0), sphere=True, world=False):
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
                (add_world if world else add_image)(path)
            elif kind in SOUNDS:
                add_sound(path)
            else:
                import_model(path, kind)
                if set(bpy.data.objects) == before:
                    raise ValueError("nothing was imported")
            # a picture is only moved
            size, angle = (1, 0) if kind in IMAGES else (scale, turn)
            if kind not in SOUNDS and (size != 1 or angle or any(at)):
                place(set(bpy.data.objects) - before, os.path.basename(path), size, angle, at)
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
    # after keep, which would move their unpack paths
    for number, spec in enumerate(materials):
        try:
            add_material(spec, number, failed, sphere)
        except Exception as error:
            failed.append((spec["name"], str(error).strip()))
        print("yoink: material", spec["name"], flush=True)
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
    wanted = json.load(handle)
# the folder holds this script and the job, made for this one start.
# the bridge removes its own, after Yoink has seen it
if fresh:
    shutil.rmtree(os.path.dirname(job), ignore_errors=True)
if fresh:
    failed = run(**wanted)
else:
    # a timer has no window of its own, and importers refuse to run without one
    with bpy.context.temp_override(window=bpy.context.window_manager.windows[0]):
        failed = run(**wanted)
        # one step, so that ctrl z takes the import back
        # without the ball the plugin still has to use the material, and pushes after that
        if wanted.get("sphere", True):
            bpy.ops.ed.undo_push(message="Yoink import")
if failed:
    show(failed)
