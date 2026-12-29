# Yoink

![Yoink — Every asset. One search.](assets/social-preview.png)

Yoink is a desktop asset browser for Windows, for people who make games, 3D, CGI and visual effects. You point it at the folders where your files are, and it lets you find them by name, look at them and send them where you need them.

It is written in Rust, with the user interface built on [Rune](https://github.com/anomalyco/rune).

## What it can do

- Index several folders, each shown as its own source, and keep the index up to date as files change. Remove a source or add a parent folder without losing tags, favourites or collections.
- Search as you type, by words in the path or in tags. `#word` matches tags, `ext:fbx` or `.fbx` matches a file type. Search also finds synonyms from the tag vocabulary (`wood = wooden, timber, planks`: any of them finds the others), common spelling variants (`color` and `colour`, `gray` and `grey`, `aluminum` and `aluminium`), and words with small typos (like `wodden` for `wooden`) when nothing matches exactly. Filter by kind or by extension. Switch between grid and list view.
- Search by look: describe a picture, or choose "Find similar" on a file, and files are listed by how their thumbnail looks. The model for it, [TinyCLIP](https://github.com/microsoft/Cream/tree/main/TinyCLIP), is built in and runs on your PC.
- Show thumbnails for images, 3D models, audio, Blender files, Unreal packages, Substance and Houdini files.
- Preview 3D models, images, audio and video. Press Space on a file.
- Keep favourite folders, collections and tags.
- Find duplicates: files with the same content in all your folders, biggest first. You pick the copies to queue for deletion, and see which are used by a model or sit in an Unreal project or git repository.
- Check models: finds models with missing textures or material files, very many triangles or no UVs, and makes a collection of them. It only reads your files. FBX, OBJ, glTF, STL, PLY, DAE and Blender files are checked (Blender files for missing files only), Unreal packages, USD and Alembic are not.
- Settings window for AI tagging: the local Ollama connection (address, model, test connection), the tagging rules and the tag vocabulary, saved for `scripts/tag_library.py`.
- Show files linked to the selected one: paths written inside it (FBX, OBJ and MTL, glTF, blend, Unreal packages) and files with a matching name. You can also link two files yourself.
- Drag files out to other programs.
- Find a file from inside any program with quick search.
- Copy files to a folder, open them in a program you add, or send them to Blender, a running Unreal Editor, Houdini, Maya or Substance Painter. These use temporary copies and stay on your PC. For Unreal, Python remote execution has to be enabled in the editor. Houdini, Maya and Substance Painter open in a new window each time, and nothing is installed into them. Houdini and Maya scenes then point at your original files. Copies that a scene or Painter project still needs stay in `%TEMP%\yoink-export`.
- Recognise texture sets by the names common texture sites use, show them on a sphere, and send them to Blender or Unreal as ready materials.
- Read Unreal packages (.uasset, .umap): the thumbnail saved in the package, its class and engine version, and the packages it needs.
- Show the git repositories in your folders with their branch, mark files that are changed, new or in conflict, and filter by those marks. Git LFS files that are not downloaded yet are marked too, and can be downloaded. Files that git ignores are left out, with a switch for each repository to show them. Needs Git installed.
- Closing the window keeps Yoink in the tray. It goes on making thumbnails at low priority; pause or resume from the tray menu.
- A short logo intro plays at start. It can be turned off in the About panel.

![Yoink library view with search, filters, asset grid, preview and linked files](assets/readme-library.png)

*The library view: search, filters, previews and linked files in one window.*

## Supported file types

Every file in your folders is listed and can be searched. Thumbnails and previews exist for these:

| Type | Thumbnail | Preview |
| --- | --- | --- |
| PNG, JPG, TGA, TIFF, EXR, HDR, PSD, PSB, SVG, BMP, GIF, WebP, DDS | yes | yes |
| WAV, MP3, OGG, AIFF, FLAC, M4A, AAC | yes | yes, with playback |
| FBX, OBJ, glTF, GLB, STL, PLY, DAE | yes | yes, 3D |
| blend | yes | the thumbnail, larger |
| USD, USDA, USDC, USDZ, Alembic | yes, needs Blender installed | the thumbnail, larger |
| uasset, umap | yes, when the package holds one | the thumbnail, larger |
| spsm, spmsk, sppr, spp, sbs, sbsar | yes, when a picture is saved in or beside the file | the thumbnail, larger |
| hip, hiplc, hipnc, hda, hdalc, hdanc, otl | digital assets with an icon | the thumbnail, larger |
| geo, bgeo, bgeo.sc | yes | the thumbnail, larger |
| MP4, MOV, AVI, MKV, WEBM, WMV, M4V | yes, first frame through the Windows shell | plays, with sound |

Some variants of a format may not be read. Scene files such as `.hip` have no stored picture, so they show no thumbnail. A Substance project without a saved picture is drawn from the model it carries.

Files are grouped for filtering as models, textures, audio, video, work files, engine files, materials, documents, archives, code and other. Video files get a first-frame thumbnail and play in the preview when Windows can read the codec. Most work files (for example Maya, Max, Houdini scenes, Cinema 4D) are listed, without a thumbnail.

## Install

Once a release is published, download `Yoink-<version>-setup.exe` from the [Releases page](https://github.com/nagaoo0/yoink/releases) and run it. It installs for your user only and needs no admin rights. The installer is not signed, so Windows may warn you before it runs.

At most once a day, when it starts or is opened from the tray, an installed Yoink asks GitHub for the newest version number. Nothing about you or your library is sent; GitHub sees your IP address, like any site does. Nothing is downloaded until you press "Update and restart". You can turn the daily check off in the About panel, which also has a "Check for updates" button.

Uninstalling removes the program. It asks whether to also delete your tags, collections, settings and thumbnails, and keeps them unless you say yes. Your own files are not touched.

## Build and run

You need:

- Windows 11, 64-bit. Older versions of Windows are not tested.
- [Rust](https://rustup.rs). The version is set in `rust-toolchain.toml` and rustup fetches it.
- The Visual Studio Build Tools with the C++ workload.
- Git and an internet connection for the first build, to download the dependencies.
- Blender, only for USD and Alembic thumbnails and for sending files to Blender.
- Houdini, Maya or Substance Painter, only for sending files to them.

Then, in the project folder:

```
cargo run --release
```

The program is written to `target\release\yoink.exe`.

To run the tests:

```
cargo test
```

To build the installer yourself, install [Inno Setup 7](https://jrsoftware.org/isinfo.php) and after the release build run `ISCC.exe /DAppVersion=0.1.0 /DBinDir=target\release installer\yoink.iss`. It is written to `target\installer`.

## Quick search

Press Win+Shift+Y in any program to open a small search window at the top of the screen. Type, then drag a file straight into the program below. Enter shows the picked file in Explorer and Esc closes the window. It searches your whole library, whatever the main window is showing.

It works while Yoink is running, also from the tray, and there is a "Quick search" item in the tray menu. To change the shortcut or turn it off, open Settings and go to "Quick search".

## Coding agents and the command line

![Yoink CLI and MCP server for coding agents](assets/readme-agents.png)

The build also makes `yoink-cli.exe`, a command line tool for the same library. It works whether Yoink is open or closed:

```
yoink-cli search "rusty metal" --type texture --limit 10
yoink-cli show "D:\Library\Props\barrel.fbx"
yoink-cli preview "D:\Library\Props\barrel.fbx" --out barrel.png
yoink-cli lists
yoink-cli copy "D:\Library\Props\barrel.fbx" --to D:\MyGame\Import
```

Add `--json` to any command for output a script can read. `yoink-cli mcp` runs the same actions as an MCP server over stdio for coding agents: `search`, `show`, `preview`, `lists`, `copy`, `send`, `tag`, `untag`, `collect`, `link`, `unlink`, `move` and `undo`.

Changing tags, collections and links, moving files, and copying into the library needs Yoink running with "Let coding agents make changes" turned on in the About panel, which opens a listener on this PC only. `move` first gives a trial run with how many files would move, name clashes and models that would lose a texture, and only moves after the same list is sent again with its code; `undo --id N` puts move number N back, and without a number it only says which move was last. Agents cannot delete files, and nothing ever replaces an existing file. `queue-delete` only adds suggestions to the "Queued for deletion" list in Yoink, where the person at the window chooses Delete, which asks once more and uses the Windows Recycle Bin, or Keep.

`yoink-cli export` writes the whole library as JSON Lines, one object per file on disk with its path, folder, type, size and existing tags; add `--links` to include the files each one is linked to (this reads model, work and engine files, so it takes longer). It works with Yoink closed.

### Tagging a large library with a local model

![Yoink local AI tagging settings and tag plan preview](assets/readme-ai-tagging.png)

`scripts/tag_library.py` (Python 3.10 or newer, standard library only) tags a library in two ways: **automatic rules** that need no model and read the file name, folder structure, type, extension and linked or missing files, and an optional local model served by [Ollama](https://ollama.com) or [LM Studio](https://lmstudio.ai). It then applies the reviewed plan in batches through `yoink-cli`. There is no API key and no per-file cost; a model is sent each file's path inside the library, folder, type and size, the name of its library folder, the names of its linked and missing files and, when tagged files are included, its existing tags, plus a preview picture only when a vision model is set.

The server, the model, the rules, the automatic rules and the vocabulary are set in Yoink's **Settings** window (top bar):

- **Local AI**: the server (*Ollama* or *LM Studio*), its address, the model, an optional *Vision model*, and *Test connection*, which asks the server which models it has and lets you pick one of them for either model field. With *LM Studio* the address starts as `http://127.0.0.1:1234`; start LM Studio's local server in its Developer tab (or run `lms server start`) and the models are LM Studio's ids, like `qwen/qwen3-8b`. An address pasted with `/v1` on the end is taken as it is.
- **Tagging rules**: the instructions sent to the model with every file (`{max_tags}` becomes the number of tags picked below), how many tags a file may get, and whether files that already have tags are looked at too (only new tags are added).
- **Automatic rules (no model)**: deterministic rules that run first, with no model needed. Each line is `[target:] pattern => tag, tag`, for example `folder: kitbash => kitbash`, `name: crate | crates & kind: model => crate, prop` or `name: re:(?<![a-z])lod[ _-]?\d+ & kind: model => lod`. Targets are `any` (file name, folders, linked and missing names; the default), `name`, `stem`, `folder`, `path`, `ext`, `kind` (Yoink's type: `model`, `texture`, `material`, `work file`, `engine file`, `document`, `audio`, `video`, `code`...), `root`, `linked` and `missing`. Case does not matter, and camelCase, `_`, `-`, `.`, spaces and `&` break words, so `hard surface` matches `HardSurface`, `hard_surface` and `hard-surface`; matching is whole-word with simple plurals (`crate` matches `crates`, `foot` matches `feet`). Use `|` for alternatives, `&` between conditions, and `re:` for a regular expression. Only tags in the vocabulary are kept; others are skipped with a warning. The built-in list in `scripts/tag_auto_rules.txt` has 524 rules covering collection/style and role folders, texture-map names, materials, styles and conditions, props, furniture, buildings, vehicles, weapons, tools, machines, characters, nature, and document, audio, video, code and material kinds. Clear the list to turn automatic rules off.
- **Vocabulary**: 535 tags across folders and kinds, materials, styles and conditions, props, furniture, buildings, vehicles, weapons, tools and technology, characters and creatures, nature and terrain, textures, 2D and UI, and media. One tag per line, optionally `wood = wooden, timber` to list other words that mean the same; search uses these aliases too. Lowercase and hyphenated only. The model may only answer with tags from this list, so it cannot invent tags or spellings.

*Save* writes `tagging.json` in `%LOCALAPPDATA%\Yoink` beside the index. The script reads it automatically (including `YOINK_DATA` when set), so flags are only needed to override a setting for one run: `--provider lmstudio`, `--host`, `--model`, `--vision-model`, `--auto-rules PATH`, `--vocab PATH` and others. A fresh install starts from `scripts/tag_rules.txt`, `scripts/tag_auto_rules.txt` and `scripts/tag_vocab.txt`, with Ollama at `http://127.0.0.1:11434`. Settings saved before automatic rules existed still get the built-in automatic rules; an empty automatic-rules list stays empty.

Automatic tags run before any model pass and are added in rule order (top to bottom). They count toward the per-file tag limit, so a file whose automatic tags already fill `max_tags` is not sent to the model. `--auto-only` (also `--no-llm`) writes a plan using only automatic rules and never contacts a model server, even if one is down; `--no-auto` skips the automatic rules and lets only the model tag files; `--auto-rules PATH` reads a different rule file for one run.

The script speaks to Ollama's `/api/chat` (with `format` set to the tag schema) and to LM Studio's OpenAI-compatible `/v1/chat/completions` (with `response_format` as a JSON schema); LM Studio answers the same structured tag list, and pictures are sent as `image_url` data URLs. `--keep-alive` and `--think` apply to Ollama only. For Ollama the context window is set to 8192 tokens so the whole vocabulary and instructions fit.

Pictures are only sent when a **Vision model** is set (for example `ollama pull gemma3:4b`, then pick it under *Installed models, click one for the vision model*). The script first tags by names and automatic rules; then, only for files that are still untagged after those passes or have generic names like `IMG_0042.png`, `mesh_01.fbx` or `untitled`, it has `yoink-cli preview` make the thumbnail and sends that picture to the vision model with the same vocabulary. Vision tags come after automatic tags and before any extra tags from the names pass, deduplicated and trimmed to the limit. Files Yoink has no thumbnail for are skipped and counted. `--vision-all` looks at every file that has a preview, `--no-vision` skips pictures for one run, and `--vision-model NAME` overrides the setting. Answers from the two models are cached separately, so adding or changing the vision model does not repeat the names pass.

```
ollama pull qwen3:8b
yoink-cli export --links > library.jsonl
python scripts\tag_library.py --in library.jsonl --auto-only
python scripts\tag_library.py --in library.jsonl --sample 300
python scripts\tag_library.py --in library.jsonl
python scripts\tag_library.py --in library.jsonl --apply
```

The first runs only write `tag_plan.jsonl` so you can read what would be tagged; automatic rules are free and their tags appear first, and model answers are cached in `tag_cache.jsonl`, so running again only asks about new or changed files, or files whose rules or vocabulary you changed. For an automatic-rules-only plan, run `--auto-only` to write the plan, then `--apply` alone (or add `--apply` to the `--auto-only` run once you trust the rules). `--apply` needs Yoink running with "Let coding agents make changes" turned on. Run `python scripts\tag_library.py --help` for the other options.

## Your files

Yoink reads your files to index them and to make thumbnails. It never edits what is inside them, except when a Git LFS file is downloaded, and it only moves, renames or deletes files when you allow it:

- Coding agents can move or rename files only while "Let coding agents make changes" is on. `undo` with the number of a move puts it back.
- Files queued for deletion stay where they are until you choose Delete and confirm it, which sends them to the Windows Recycle Bin. A file the Recycle Bin cannot take is left alone.
- Downloading a Git LFS file, with the Download button in the details panel, replaces its small stand-in with the real file. Coding agents can do this too, but only while that setting is on.
- "Copy to folder" writes copies to a folder you choose, outside the folders Yoink lists.
- Sending to Blender, Unreal, Houdini, Maya or Substance Painter uses temporary copies.
- "Open in" and drag and drop hand your original files to another program. What that program does with them is up to it.

## Where data is stored

The index, settings, AI tagging settings and thumbnail cache are in `%LOCALAPPDATA%\Yoink` (`index.db`, `settings.json`, `tagging.json`, `thumbs.db`, `hashes.db`, `health.db`). Search by look keeps `looks.db` there too, about 0.55 KB per file. Set the `YOINK_DATA` environment variable to use another folder. Deleting the folder resets Yoink, including your tags and collections, and does not touch your files.

## Known limits

- Windows only.
- Typed search looks at paths and tags; only search by look goes by the thumbnail, and nothing reads the text inside files.
- Videos play only when Windows can decode them; some codecs need a Windows extension, and ProRes is not supported.
- Cooked or encrypted Unreal packages cannot be read.
- Sending to Maya has never been tried in a real Maya. In Houdini 22 the import was tried without a window, and in Substance Painter 12 only with an OBJ, PNG, HDR and SBSAR.
- Tested on a library of about 47,000 files. Much larger libraries have not been tried.
- The maps of a material have to be in one folder, and each UDIM tile is a material of its own.
- Height maps are not shown on the sphere and not connected in Unreal.
- Early version. The installer is not signed.

## Licence

Copyright (C) 2026 [Mihajlo Ciric](https://mihajlociric.com).

Yoink is free software under the GNU General Public License, version 3. In plain words:

- You may use it for anything, including paid work. The licence does not cover your own assets.
- You may change it and share it.
- If you share it or a version you changed, you must share the source code too, under the same licence.
- You must keep the credit to Mihajlo Ciric and the link to mihajlociric.com, in the source and in the About panel.
- There is no warranty.

This summary is not the licence. The exact terms are in [LICENSE](LICENSE) and [NOTICE](NOTICE). Licences of the software and fonts inside Yoink are in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
