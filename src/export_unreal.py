# run in the editor by yoink, which sets JOB_FILE first
import json
import os
import re
import shutil

import unreal

FOLDER = "/Game/Yoink"
MODELS = (".fbx", ".obj", ".gltf", ".glb", ".usd", ".usda", ".usdc", ".usdz", ".abc")
# which maps a packed one holds, in red, green and blue
PACKED = {
    "orm": ("occlusion", "roughness", "metal"),
    "rma": ("roughness", "metal", "occlusion"),
    "mra": ("metal", "roughness", "occlusion"),
}
# where a map goes. height and specular are only imported
INPUTS = {
    "color": "MP_BASE_COLOR",
    "normal": "MP_NORMAL",
    "roughness": "MP_ROUGHNESS",
    "metal": "MP_METALLIC",
    "occlusion": "MP_AMBIENT_OCCLUSION",
    "emissive": "MP_EMISSIVE_COLOR",
    "opacity": "MP_OPACITY_MASK",
}


# two of one name in one send must not count as the same asset
def unused(stem, own_folder, taken):
    base = name = re.sub(r"[^\w-]+", "_", stem)
    number = 1
    while (own_folder, name.lower()) in taken:
        number += 1
        name = f"{base}_{number}"
    taken.add((own_folder, name.lower()))
    return name


def filled(folder):
    assets = unreal.get_editor_subsystem(unreal.EditorAssetSubsystem)
    # list_assets also sees unsaved ones, does_directory_contain_assets does not
    return assets.does_directory_exist(folder) and bool(assets.list_assets(folder))


# scale and turn for the importers that take them
def placed(kind, scale, turn):
    stack = unreal.InterchangePipelineStackOverride()
    pipeline = unreal.InterchangeGenericAssetsPipeline()
    pipeline.set_editor_property("import_offset_uniform_scale", float(scale))
    # unreal mirrors y on import, so this roll takes the source's y to its z
    rotation = unreal.Rotator(roll=float(turn), pitch=0.0, yaw=0.0)
    pipeline.set_editor_property("import_offset_rotation", rotation)
    stack.add_pipeline(pipeline)
    if kind in (".gltf", ".glb") and hasattr(unreal, "InterchangeGLTFPipeline"):
        stack.add_pipeline(unreal.InterchangeGLTFPipeline())
    return stack


def import_file(path, folder, name):
    task = unreal.AssetImportTask()
    task.set_editor_property("filename", path)
    task.set_editor_property("destination_path", folder)
    task.set_editor_property("destination_name", name)
    task.set_editor_property("automated", True)
    task.set_editor_property("replace_existing", False)
    task.set_editor_property("save", False)
    kind = os.path.splitext(path)[1].lower()
    scale, turn = job["scale"], job["turn"]
    # unreal stands fbx and gltf up by itself, once more would tip them over
    if kind != ".obj" and turn > 0:
        turn = 0
    if kind in (".fbx", ".obj", ".gltf", ".glb") and (scale != 1 or turn):
        task.set_editor_property("options", placed(kind, scale, turn))
    unreal.AssetToolsHelpers.get_asset_tools().import_asset_tasks([task])
    return task.get_editor_property("imported_object_paths")


def bring(path, taken):
    if not os.path.isfile(path):
        return "failed", "file not found"
    stem, extension = os.path.splitext(os.path.basename(path))
    model = extension.lower() in MODELS
    name = unused(stem, model, taken)
    # a model brings meshes and materials named after its insides, so each one gets its own
    # folder, or they would collide with those of other files
    if model:
        folder = f"{FOLDER}/{name}"
        there = filled(folder)
    else:
        folder = FOLDER
        assets = unreal.get_editor_subsystem(unreal.EditorAssetSubsystem)
        there = assets.does_asset_exist(f"{FOLDER}/{name}")
    if there:
        return "there", ""
    if not import_file(path, folder, name):
        if extension.lower().startswith(".usd"):
            return "failed", "Unreal did not import it, is the USD Importer plugin enabled?"
        return "failed", "Unreal did not import it, see the Output Log"
    return "done", ""


# the texture asset set up for its use, and the sampler that reads it
def import_texture(path, role, folder, name, directx):
    paths = import_file(path, folder, name)
    if not paths:
        raise ValueError("Unreal did not import it")
    assets = unreal.get_editor_subsystem(unreal.EditorAssetSubsystem)
    texture = assets.load_asset(paths[0])
    # an .hdr may arrive as a cube map
    if not isinstance(texture, unreal.Texture2D):
        raise ValueError("Unreal did not import it as a flat texture")
    if role in ("color", "emissive"):
        linear = os.path.splitext(path)[1].lower() in (".exr", ".hdr")
        texture.set_editor_property("srgb", not linear)
        return texture, "SAMPLERTYPE_LINEAR_COLOR" if linear else "SAMPLERTYPE_COLOR"
    compression = "TC_NORMALMAP" if role == "normal" else "TC_MASKS"
    settings = getattr(unreal.TextureCompressionSettings, compression)
    texture.set_editor_property("compression_settings", settings)
    texture.set_editor_property("srgb", False)
    if role != "normal":
        return texture, "SAMPLERTYPE_MASKS"
    # unreal reads green pointing down, as directx has it
    texture.set_editor_property("flip_green_channel", not directx)
    return texture, "SAMPLERTYPE_NORMAL"


# a sample per map, wired to the inputs. returns what could not be wired
def wire(material, textures):
    library = unreal.MaterialEditingLibrary

    def node(kind, x):
        return library.create_material_expression(material, kind, x, 0)

    samples = {}
    for role, (texture, sampler) in textures.items():
        sample = node(unreal.MaterialExpressionTextureSample, -800)
        # the texture first, setting it picks a sampler type of its own
        sample.set_editor_property("texture", texture)
        sample.set_editor_property("sampler_type", getattr(unreal.MaterialSamplerType, sampler))
        samples[role] = sample

    # what feeds each use. a map of its own wins over a channel of a packed one
    uses = {}
    for packed, holds in PACKED.items():
        if packed in samples:
            for channel, role in zip("RGB", holds):
                uses.setdefault(role, (samples[packed], channel))
    if "gloss" in samples and "roughness" not in samples:
        invert = node(unreal.MaterialExpressionOneMinus, -400)
        library.connect_material_expressions(samples["gloss"], "R", invert, "")
        uses["roughness"] = invert, ""
    for role, sample in samples.items():
        uses[role] = sample, "RGB" if role in ("color", "normal", "emissive") else "R"

    if "opacity" in uses:
        material.set_editor_property("blend_mode", unreal.BlendMode.BLEND_MASKED)
    failed = []
    for role, target in INPUTS.items():
        if role in uses:
            source, output = uses[role]
            target = getattr(unreal.MaterialProperty, target)
            if not library.connect_material_property(source, output, target):
                failed.append(f"{role} not connected")
    library.layout_material_expressions(material)
    library.recompile_material(material)
    return failed


def make_material(spec, taken):
    name = unused(spec["name"], True, taken)
    folder = f"{FOLDER}/{name}"
    if filled(folder):
        return "there", ""
    textures = {}
    failed = []
    for entry in spec["maps"]:
        role, path = entry["role"], entry["path"]
        try:
            texture_name = f"T_{name}_{role}"
            textures[role] = import_texture(path, role, folder, texture_name, spec["directx"])
        except Exception as error:
            failed.append(f"{os.path.basename(path)}: {error}")
    if not textures:
        return "failed", ", ".join(failed) or "no maps"
    material = unreal.AssetToolsHelpers.get_asset_tools().create_asset(
        f"M_{name}", folder, unreal.Material, unreal.MaterialFactoryNew()
    )
    if not material:
        return "failed", "Unreal did not make the material, see the Output Log"
    failed += wire(material, textures)
    return "done", ", ".join(failed)


def project_file(name):
    content = unreal.Paths.convert_relative_path_to_full(unreal.Paths.project_content_dir())
    return content + name.removeprefix("/Game/") + ".uasset"


def version(text):
    return tuple(int(number) for number in re.findall(r"\d+", text)[:2])


def newer(package):
    engine = package["engine"]
    return bool(engine) and version(engine) > version(unreal.SystemLibrary.get_engine_version())


# what an imported package is still without, for its row
def lacking(package):
    assets = unreal.get_editor_subsystem(unreal.EditorAssetSubsystem)
    texts = [
        f"needs {name}, which was not found"
        for name in package["missing"]
        if not assets.does_asset_exist(name)
    ]
    texts += [
        f"needs {need['name']}, saved by a newer Unreal"
        for need in package["needs"]
        if newer(need) and not os.path.isfile(project_file(need["name"]))
    ]
    if len(texts) > 3:
        texts[3:] = [f"and {len(texts) - 3} more"]
    return ", ".join(texts)


# copies a package and what it needs to the same places under Content, never over a file
def bring_package(package):
    if os.path.isfile(project_file(package["name"])):
        return "there", ""
    if newer(package):
        why = f"saved by Unreal {package['engine']}, which is newer than this one"
        return "failed", why
    copied = {}
    held = []
    loaded = False
    try:
        for source in [*package["needs"], package]:
            target = project_file(source["name"])
            if newer(source) or os.path.isfile(target):
                continue
            os.makedirs(os.path.dirname(target), exist_ok=True)
            copied[target] = source["name"]
            shutil.copyfile(source["file"], target)
        registry = unreal.AssetRegistryHelpers.get_asset_registry()
        registry.scan_files_synchronous(list(copied), True)
        assets = unreal.get_editor_subsystem(unreal.EditorAssetSubsystem)
        loaded = assets.load_asset(package["name"])
    finally:
        if not loaded:
            # unreal has the files of a failed load open until they are unloaded
            packages = [unreal.find_package(name) for name in copied.values()]
            unreal.EditorLoadingAndSavingUtils.unload_packages([p for p in packages if p])
            for target, name in copied.items():
                try:
                    if os.path.isfile(target):
                        os.remove(target)
                except OSError:
                    held.append(name)
    if not loaded:
        why = "Unreal could not open it, see the Output Log"
        if held:
            why += f". Still in use, delete after a restart: {', '.join(held)}"
        return "failed", why
    return "done", lacking(package)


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
for spec in job["materials"]:
    try:
        state, why = make_material(spec, taken)
    except Exception as error:
        state, why = "failed", str(error)
    results.append([spec["name"], state, why])
for package in job.get("packages", []):
    try:
        state, why = bring_package(package)
    except Exception as error:
        state, why = "failed", str(error)
    results.append([package["name"], state, why])
for name, why in job.get("refused", []):
    results.append([name, "failed", why])
with open(job["report"], "w", encoding="utf-8") as handle:
    json.dump(results, handle)
