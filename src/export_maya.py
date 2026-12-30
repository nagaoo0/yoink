# started by yoink: a new Maya runs this through -command
import json
import os
import re
import shutil

import maya.utils

PICTURES = {"png", "jpg", "jpeg", "tga", "bmp", "tif", "tiff", "exr", "hdr", "psd"}
SCENES = {"ma": "mayaAscii", "mb": "mayaBinary"}
PLUGINS = {
    "obj": "objExport",
    "fbx": "fbxmaya",
    "abc": "AbcImport",
    "usd": "mayaUsdPlugin",
    "usda": "mayaUsdPlugin",
    "usdc": "mayaUsdPlugin",
    "usdz": "mayaUsdPlugin",
}
FILE_TYPES = {"obj": "OBJ", "fbx": "FBX"}
# what a place2dTexture hands to its file node, under the same names
PLACEMENT = (
    "coverage translateFrame rotateFrame mirrorU mirrorV stagger wrapU wrapV repeatUV offset "
    "rotateUV noiseUV vertexUvOne vertexUvTwo vertexUvThree vertexCameraOne"
).split()


def yoink_name(path):
    name = re.sub(r"[^A-Za-z0-9_]", "_", os.path.splitext(os.path.basename(path))[0]) or "file"
    return "_" + name if name[0].isdigit() else name


def import_model(cmds, path, kind):
    if kind in PLUGINS:
        # for this session only, the user's autoload list stays as it is
        cmds.loadPlugin(PLUGINS[kind], quiet=True)
    elif kind not in SCENES:
        raise ValueError("Maya cannot import this type")
    before = set(cmds.ls(long=True))
    if kind in SCENES:
        cmds.file(
            path,
            i=True,
            type=SCENES[kind],
            executeScriptNodes=False,
            ignoreVersion=True,
            mergeNamespacesOnClash=False,
            namespace=yoink_name(path),
        )
    elif kind == "abc":
        cmds.AbcImport(path, mode="import")
    else:
        if kind == "fbx":
            import maya.mel

            maya.mel.eval("FBXImportMode -v add")
        cmds.file(path, i=True, type=FILE_TYPES.get(kind, "USD Import"))
    if not set(cmds.ls(long=True)) - before:
        raise ValueError("nothing was imported")


# the new top nodes go under one that holds the scale and turn
def place(cmds, path, before, scale, turn):
    new = [node for node in cmds.ls(assemblies=True, long=True) if node not in before]
    if not new:
        return
    holder = cmds.createNode("transform", name=yoink_name(path))
    cmds.parent(new, holder)
    cmds.setAttr(f"{holder}.scale", scale, scale, scale)
    cmds.setAttr(f"{holder}.rotateX", turn)


def add_picture(cmds, path):
    node = cmds.shadingNode("file", asTexture=True, isColorManaged=True, name=yoink_name(path))
    place = cmds.shadingNode("place2dTexture", asUtility=True)
    for name in PLACEMENT:
        cmds.connectAttr(f"{place}.{name}", f"{node}.{name}")
    cmds.connectAttr(f"{place}.outUV", f"{node}.uvCoord")
    cmds.connectAttr(f"{place}.outUvFilterSize", f"{node}.uvFilterSize")
    cmds.setAttr(f"{node}.fileTextureName", path, type="string")


def norm(path):
    return os.path.abspath(path).replace("\\", "/").lower()


def original_of(path, originals):
    found = originals.get(norm(path))
    if found or "<udim>" not in path.lower():
        return found
    first = originals.get(norm(re.sub("<udim>", "1001", path, flags=re.I)))
    if first:
        return os.path.join(os.path.dirname(first), os.path.basename(path))


# the scene reads the originals, never writes them. what exists only as a copy
# (textures unpacked from an fbx) has to outlive the next export
def point_at_originals(cmds, job):
    originals = {norm(copy): original for copy, original in job["originals"].items()}
    stage = norm(job["folder"]) + "/"
    keep = False
    for node_type, attribute in (("file", "fileTextureName"), ("AlembicNode", "abc_File")):
        # an unknown type, as AlembicNode before its plugin is loaded, lists nothing
        if node_type not in cmds.allNodeTypes():
            continue
        for node in cmds.ls(type=node_type) or []:
            plug = f"{node}.{attribute}"
            path = cmds.getAttr(plug) or ""
            if not path or not norm(path).startswith(stage):
                continue
            original = original_of(path, originals)
            if not original:
                keep = keep or "<" in path or os.path.exists(path)
                continue
            try:
                # a new path makes Maya guess the colour space again
                space = cmds.getAttr(f"{node}.colorSpace") if node_type == "file" else None
                cmds.setAttr(plug, original.replace("\\", "/"), type="string")
                if space:
                    cmds.setAttr(f"{node}.colorSpace", space, type="string")
            except RuntimeError as error:
                print("yoink: left as is:", plug, error, flush=True)
                keep = True
    # other nodes that read files, such as image planes and scene references
    used = cmds.file(query=True, list=True) or []
    if keep or any(norm(path).startswith(stage) for path in used):
        with open(os.path.join(job["folder"], "keep"), "w"):
            pass


def show(cmds, failed):
    lines = [f"{os.path.basename(path)}: {why}" for path, why in failed]
    for line in lines:
        print("yoink failed:", line, flush=True)
    if not cmds.about(batch=True):
        more = [f"and {len(lines) - 20} more"] if len(lines) > 20 else []
        cmds.confirmDialog(
            title="Yoink",
            message="Some files could not be imported\n\n" + "\n".join(lines[:20] + more),
            button=["OK"],
        )


def run(job):
    import maya.cmds as cmds

    failed = []
    for path in job["files"]:
        kind = os.path.splitext(path)[1][1:].lower()
        try:
            if not os.path.isfile(path):
                raise ValueError("file not found")
            if kind in PICTURES:
                add_picture(cmds, path)
            else:
                before = set(cmds.ls(assemblies=True, long=True))
                import_model(cmds, path, kind)
                if job["scale"] != 1 or job["turn"]:
                    place(cmds, path, before, job["scale"], job["turn"])
        except Exception as error:
            lines = str(error).strip().splitlines() or [type(error).__name__]
            failed.append((path, lines[-1]))
    point_at_originals(cmds, job)
    failed += [(name, "Maya cannot import this type") for name in job["unsupported"]]
    if failed:
        show(cmds, failed)


def start():
    # taken out, so that nothing Maya starts imports again
    job_file = os.environ.pop("YOINK_JOB", None)
    if not job_file or not os.path.isfile(job_file):
        return
    with open(job_file, encoding="utf-8") as handle:
        job = json.load(handle)
    shutil.rmtree(os.path.dirname(job_file), ignore_errors=True)
    # the window is still being built while -command runs
    maya.utils.executeDeferred(lambda: run(job))


start()
