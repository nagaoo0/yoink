# sent to the editor by yoink; JOB_FILE is put in front of this by the sender
import json
import os
import re

import unreal

FOLDER = "/Game/Yoink"
MODELS = (".fbx", ".obj", ".gltf", ".glb", ".usd", ".usda", ".usdc", ".usdz", ".abc")


def bring(path, taken):
    if not os.path.isfile(path):
        return "failed", "file not found"
    stem, extension = os.path.splitext(os.path.basename(path))
    base = name = re.sub(r"[^\w-]+", "_", stem)
    model = extension.lower() in MODELS
    # two files of one name in one send must not count as the same asset
    number = 1
    while (model, name.lower()) in taken:
        number += 1
        name = f"{base}_{number}"
    taken.add((model, name.lower()))
    assets = unreal.get_editor_subsystem(unreal.EditorAssetSubsystem)
    # a model brings meshes and materials named after its insides, so each one gets its own
    # folder, or they would collide with those of other files
    if model:
        folder = f"{FOLDER}/{name}"
        # list_assets also sees unsaved ones, does_directory_contain_assets does not
        there = assets.does_directory_exist(folder) and bool(assets.list_assets(folder))
    else:
        folder = FOLDER
        there = assets.does_asset_exist(f"{FOLDER}/{name}")
    if there:
        return "there", ""
    task = unreal.AssetImportTask()
    task.set_editor_property("filename", path)
    task.set_editor_property("destination_path", folder)
    task.set_editor_property("destination_name", name)
    task.set_editor_property("automated", True)
    task.set_editor_property("replace_existing", False)
    task.set_editor_property("save", False)
    unreal.AssetToolsHelpers.get_asset_tools().import_asset_tasks([task])
    if not task.get_editor_property("imported_object_paths"):
        if extension.lower().startswith(".usd"):
            return "failed", "Unreal did not import it, is the USD Importer plugin enabled?"
        return "failed", "Unreal did not import it, see the Output Log"
    return "done", ""


with open(JOB_FILE, encoding="utf-8") as handle:
    job = json.load(handle)
results = []
taken = set()
for path in job["files"]:
    try:
        state, why = bring(path, taken)
    except Exception as error:
        state, why = "failed", str(error)
    results.append([os.path.basename(path), state, why])
with open(job["report"], "w", encoding="utf-8") as handle:
    json.dump(results, handle)
