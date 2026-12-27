# Yoink

![Yoink — Every asset. One search.](assets/social-preview.png)

Yoink is a desktop asset browser for Windows, for people who make games, 3D, CGI and visual effects. You point it at the folders where your files are, and it lets you find them by name, look at them and send them where you need them.

It is written in Rust, with the user interface built on [Rune](https://github.com/anomalyco/rune).

## What it can do

- Index several folders, each shown as its own source, and keep the index up to date as files change. Remove a source or add a parent folder without losing tags, favourites or collections.
- Search as you type, by words in the path or in tags. `#word` matches tags, `ext:fbx` or `.fbx` matches a file type. Filter by kind or by extension. Switch between grid and list view.
- Show thumbnails for images, 3D models, audio, Blender files, Unreal packages, Substance and Houdini files.
- Preview 3D models, images and audio. Press Space on a file.
- Keep favourite folders, collections and tags.
- Settings window for AI tagging: the local Ollama connection (address, model, test connection), the tagging rules and the tag vocabulary, saved for `scripts/tag_library.py`.
- Show files linked to the selected one: paths written inside it (FBX, OBJ and MTL, glTF, blend, Unreal packages) and files with a matching name. You can also link two files yourself.
- Drag files out to other programs.
- Copy files to a folder, open them in a program you add, or send them to Blender or to a running Unreal Editor. These use temporary copies and stay on your PC. For Unreal, Python remote execution has to be enabled in the editor.
- Read Unreal packages (.uasset, .umap): the thumbnail saved in the package, its class and engine version, and the packages it needs.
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

Some variants of a format may not be read. Scene files such as `.hip` have no stored picture, so they show no thumbnail. A Substance project without a saved picture is drawn from the model it carries.

Files are grouped for filtering as models, textures, audio, video, work files, engine files, materials, documents, archives, code and other. Video and most work files (for example Maya, Max, Houdini scenes, Cinema 4D) are listed, without a thumbnail.

## Build and run

You need:

- Windows 11, 64-bit. Older versions of Windows are not tested.
- [Rust](https://rustup.rs). The version is set in `rust-toolchain.toml` and rustup fetches it.
- The Visual Studio Build Tools with the C++ workload.
- Git and an internet connection for the first build, to download the dependencies.
- Blender, only for USD and Alembic thumbnails and for sending files to Blender.

Then, in the project folder:

```
cargo run --release
```

The program is written to `target\release\yoink.exe`.

To run the tests:

```
cargo test
```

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

Changing tags, collections and links, moving files, and copying into the library needs Yoink running with "Let coding agents make changes" turned on in the About panel, which opens a listener on this PC only. `move` first gives a trial run with how many files would move, name clashes and models that would lose a texture, and only moves after the same list is sent again with its code; `undo` puts a move back. Agents cannot delete files, and nothing ever replaces an existing file. `queue-delete` only adds suggestions to the "Queued for deletion" list in Yoink, where the person at the window chooses Delete (to the Windows Recycle Bin) or Keep.

`yoink-cli export` writes the whole library as JSON Lines, one object per file on disk with its path, folder, type, size and existing tags; add `--links` to include the files each one is linked to (this reads model, work and engine files, so it takes longer). It works with Yoink closed.

### Tagging a large library with a local model

![Yoink local AI tagging settings and tag plan preview](assets/readme-ai-tagging.png)

`scripts/tag_library.py` (Python 3.10 or newer, standard library only) asks a local model served by [Ollama](https://ollama.com) or [LM Studio](https://lmstudio.ai) for tags and then applies them in batches through `yoink-cli`. There is no API key and no per-file cost; only each file's path, folder, type and the names of its linked files are sent, and a preview picture only when a vision model is set.

The server, the model, the rules and the vocabulary are set in Yoink's **Settings** window (top bar):

- **Local AI**: the server (*Ollama* or *LM Studio*), its address, the model, an optional *Vision model*, and *Test connection*, which asks the server which models it has and lets you pick one of them for either model field. With *LM Studio* the address starts as `http://127.0.0.1:1234`; start LM Studio's local server in its Developer tab (or run `lms server start`) and the models are LM Studio's ids, like `qwen/qwen3-8b`. An address pasted with `/v1` on the end is taken as it is.
- **Tagging rules**: the instructions sent to the model with every file (`{max_tags}` becomes the number of tags picked below), how many tags a file may get, and whether files that already have tags are looked at too (only new tags are added).
- **Vocabulary**: one tag per line, optionally `wood = wooden, timber` to list other words that mean the same. The model may only answer with tags from this list, so it cannot invent tags or spellings.

*Save* writes `tagging.json` in `%LOCALAPPDATA%\Yoink` beside the index. The script reads it automatically (including `YOINK_DATA` when set), so flags are only needed to override a setting for one run: `--provider lmstudio`, `--host`, `--model` and `--vision-model` override the server for that run. A fresh install starts from `scripts/tag_rules.txt` and `scripts/tag_vocab.txt`, with Ollama at `http://127.0.0.1:11434`.

The script speaks to Ollama's `/api/chat` (with `format` set to the tag schema) and to LM Studio's OpenAI-compatible `/v1/chat/completions` (with `response_format` as a JSON schema); LM Studio answers the same structured tag list, and pictures are sent as `image_url` data URLs. `--keep-alive` and `--think` apply to Ollama only.

Pictures are only sent when a **Vision model** is set (for example `ollama pull gemma3:4b`, then pick it under *Installed models, click one for the vision model*). The script first tags by names; then, only for files that are still untagged or have generic names like `IMG_0042.png`, `mesh_01.fbx` or `untitled`, it has `yoink-cli preview` make the thumbnail and sends that picture to the vision model with the same vocabulary. Vision tags come first, then any extra tags from the names pass, up to the limit. Files Yoink has no thumbnail for are skipped and counted. `--vision-all` looks at every file that has a preview, `--no-vision` skips pictures for one run, and `--vision-model NAME` overrides the setting. Answers from the two models are cached separately, so adding or changing the vision model does not repeat the names pass.

```
ollama pull qwen3:8b
yoink-cli export --links > library.jsonl
python scripts\tag_library.py --in library.jsonl --sample 300
python scripts\tag_library.py --in library.jsonl
python scripts\tag_library.py --in library.jsonl --apply
```

The first runs only write `tag_plan.jsonl` so you can read what would be tagged; answers are cached in `tag_cache.jsonl`, so running again only asks about new or changed files, or files whose rules or vocabulary you changed. `--apply` needs Yoink running with "Let coding agents make changes" turned on. Run `python scripts\tag_library.py --help` for the other options.

## Your files

Yoink reads your files to index them and to make thumbnails. It does not move, rename, edit or delete the files in your folders.

- "Copy to folder" writes copies to a folder you choose, outside the folders Yoink lists.
- Sending to Blender or Unreal uses temporary copies.
- "Open in" and drag and drop hand your original files to another program. What that program does with them is up to it.

## Where data is stored

The index, settings, AI tagging settings and thumbnail cache are in `%LOCALAPPDATA%\Yoink` (`index.db`, `settings.json`, `tagging.json`, `thumbs.db`). Set the `YOINK_DATA` environment variable to use another folder. Deleting the folder resets Yoink, including your tags and collections, and does not touch your files.

## Known limits

- Windows only.
- Search looks at paths and tags, not at what is inside the files.
- No thumbnails or previews for video.
- Cooked or encrypted Unreal packages cannot be read.
- Tested on a library of about 47,000 files. Much larger libraries have not been tried.
- Early version. There is no installer.

## Licence

Copyright (C) 2026 [Mihajlo Ciric](https://mihajlociric.com).

Yoink is free software under the GNU General Public License, version 3. In plain words:

- You may use it for anything, including paid work. The licence does not cover your own assets.
- You may change it and share it.
- If you share it or a version you changed, you must share the source code too, under the same licence.
- You must keep the credit to Mihajlo Ciric and the link to mihajlociric.com, in the source and in the About panel.
- There is no warranty.

This summary is not the licence. The exact terms are in [LICENSE](LICENSE) and [NOTICE](NOTICE). Licences of the software and fonts inside Yoink are in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
