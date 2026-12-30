# started by yoink: Houdini runs this as uiready.py once its window is ready.
# also works as: hython this.py
import glob
import json
import os
import re
import shutil

import hou

PICTURES = {"png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr"}
# per type the node inside a geometry object, and what its file parm may be called
FILE = ("file", ("file",))
GLTF = ("gltf", ("gltffile", "filename", "file"))
USD = ("usdimport", ("filepath1", "filepath", "file"))
READERS = {
    "obj": FILE,
    "stl": FILE,
    "ply": FILE,
    "geo": FILE,
    "bgeo": FILE,
    "bgeo.sc": FILE,
    "abc": ("alembic", ("fileName", "filename")),
    "gltf": GLTF,
    "glb": GLTF,
    "usd": USD,
    "usda": USD,
    "usdc": USD,
    "usdz": USD,
}


def kind_of(path):
    if path.lower().endswith(".bgeo.sc"):
        return "bgeo.sc"
    return os.path.splitext(path)[1][1:].lower()


def node_name(path):
    stem = os.path.basename(path)[: -len(kind_of(path)) - 1]
    name = re.sub(r"[^A-Za-z0-9_]", "_", stem) or "file"
    return "_" + name if name[0].isdigit() else name


def set_first(node, names, value):
    for name in names:
        parm = node.parm(name)
        if parm is not None:
            parm.set(value)
            return
    raise ValueError("this Houdini has no " + " or ".join(names) + " on " + node.type().name())


def check(node):
    try:
        node.cook(force=True)
    except hou.OperationFailed:
        if not node.errors():
            raise
    if node.errors():
        raise ValueError("; ".join(node.errors()))


def check_geometry(node):
    check(node)
    geometry = node.geometry()
    if geometry is None or not geometry.intrinsicValue("pointcount"):
        raise ValueError("nothing was imported")


def read_model(geo, path):
    node_type, parms = READERS[kind_of(path)]
    node = geo.createNode(node_type)
    set_first(node, parms, path)
    check_geometry(node)


def show_picture(geo, path):
    try:
        width, height = hou.imageResolution(path)
        aspect = width / height
    except (hou.Error, ZeroDivisionError):
        aspect = 1.0
    grid = geo.createNode("grid")
    grid.parm("orient").set(0)
    grid.parm("sizex").set(aspect)
    grid.parm("sizey").set(1.0)
    uv = geo.createNode("texture")
    uv.setInput(0, grid)
    # flat onto the grid, along z
    for name, value in (("type", "texture"), ("axis", "z")):
        if uv.parm(name) is not None:
            uv.parm(name).set(value)
    shade = geo.createNode("uvquickshade")
    shade.setInput(0, uv)
    set_first(shade, ("texture",), path)
    check_geometry(shade)
    shade.setDisplayFlag(True)
    shade.setRenderFlag(True)


def place(node, scale, turn):
    # on top of what the importer set, such as for the units of an fbx
    node.parm("scale").set(node.parm("scale").eval() * scale)
    node.parm("rx").set(node.parm("rx").eval() + turn)


def import_file(path, scale, turn):
    kind = kind_of(path)
    if not os.path.isfile(path):
        raise ValueError("file not found")
    if kind == "fbx":
        node, messages = hou.hipFile.importFBX(
            path, suppress_save_prompt=True, merge_into_scene=True
        )
        if node is None or not node.children():
            if node is not None:
                node.destroy()
            raise ValueError(messages or "nothing was imported")
        # named after the whole path otherwise
        node.setName(node_name(path), unique_name=True)
        place(node, scale, turn)
        return
    if kind not in READERS and kind not in PICTURES and kind != "hdr":
        raise ValueError("Houdini cannot import this type")
    kind_of_object = "envlight" if kind == "hdr" else "geo"
    top = hou.node("/obj").createNode(kind_of_object, node_name(path))
    try:
        if kind == "hdr":
            set_first(top, ("env_map",), path)
            check(top)
        elif kind in PICTURES:
            show_picture(top, path)
        else:
            read_model(top, path)
            place(top, scale, turn)
    except Exception:
        top.destroy()
        raise


# geometry from an fbx names its part behind the file: rock.fbx#mesh,convertoff
FBX_PART = re.compile(r"(?<=\.fbx)#[^/\\]*$", re.I)


def norm(path):
    return os.path.abspath(path).replace("\\", "/").lower()


def original_of(path, originals):
    found = originals.get(norm(path))
    if found or "<udim>" not in path.lower():
        return found
    first = originals.get(norm(re.sub("<udim>", "1001", path, flags=re.I)))
    if first:
        return os.path.join(os.path.dirname(first), os.path.basename(path)).replace("\\", "/")


def exists(path):
    tiles = re.split("<udim>", path, flags=re.I)
    return bool(glob.glob("[0-9][0-9][0-9][0-9]".join(map(glob.escape, tiles))))


# the scene reads the originals, never writes them. what exists only as a copy
# (textures unpacked from an fbx) has to outlive the next export
def point_at_originals(job):
    originals = {norm(copy): original for copy, original in job["originals"].items()}
    stage = norm(job["folder"]) + "/"

    def staged():
        for parm, path in hou.fileReferences():
            path = parm.eval() if parm is not None else hou.text.expandString(path)
            part = FBX_PART.search(path)
            part = part.group() if part else ""
            path = path[: len(path) - len(part)]
            if path and norm(path).startswith(stage):
                yield parm, path, part

    for parm, path, part in list(staged()):
        original = original_of(path, originals)
        if parm is not None and original:
            try:
                parm.set(original.replace("\\", "/") + part)
            except hou.Error as error:
                # inside a locked asset, which follows the parm above it
                print("yoink: left as is:", parm.path(), error, flush=True)
    if any(exists(path) for _, path, _ in staged()):
        with open(os.path.join(job["folder"], "keep"), "w"):
            pass


def show(failed):
    lines = [f"{os.path.basename(path)}: {why}" for path, why in failed]
    for line in lines:
        print("yoink failed:", line, flush=True)
    if hou.isUIAvailable():
        more = [f"and {len(lines) - 20} more"] if len(lines) > 20 else []
        hou.ui.displayMessage(
            "Some files could not be imported\n\n" + "\n".join(lines[:20] + more),
            severity=hou.severityType.Warning,
            title="Yoink",
        )


def main():
    # taken out, so that nothing Houdini starts imports again
    job_file = os.environ.pop("YOINK_JOB", None)
    if not job_file or not os.path.isfile(job_file):
        return
    with open(job_file, encoding="utf-8") as handle:
        job = json.load(handle)
    shutil.rmtree(os.path.dirname(job_file), ignore_errors=True)
    failed = []
    for path in job["files"]:
        try:
            import_file(path, job["scale"], job["turn"])
        except Exception as error:
            lines = str(error).strip().splitlines() or [type(error).__name__]
            failed.append((path, lines[-1]))
    hou.node("/obj").layoutChildren()
    point_at_originals(job)
    failed += [(name, "Houdini cannot import this type") for name in job["unsupported"]]
    if failed:
        show(failed)


main()
