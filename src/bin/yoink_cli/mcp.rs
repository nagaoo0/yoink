//! yoink-cli mcp: the same read actions over MCP on stdio

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use base64::Engine;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::Deserialize;
use yoink::tools::{self, SearchRequest, Snapshot};

#[derive(Clone)]
pub struct YoinkServer {
    data_dir: PathBuf,
    cache: Arc<Mutex<Cache>>,
}

#[derive(Default)]
struct Cache {
    snapshot: Option<Arc<Snapshot>>,
    stamp: Option<[FileStamp; 2]>,
}

type FileStamp = (Option<SystemTime>, u64);

fn stamp(dir: &Path) -> [FileStamp; 2] {
    ["index.db", "index.db-wal"].map(|name| {
        std::fs::metadata(dir.join(name)).map_or((None, 0), |m| (m.modified().ok(), m.len()))
    })
}

impl YoinkServer {
    pub fn new(data_dir: PathBuf) -> YoinkServer {
        YoinkServer {
            data_dir,
            cache: Arc::default(),
        }
    }

    fn snapshot(&self) -> Result<Arc<Snapshot>, String> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let now = stamp(&self.data_dir);
        if cache.snapshot.is_none() || cache.stamp != Some(now) {
            let fresh = Snapshot::load_from(&self.data_dir)?;
            cache.snapshot = Some(Arc::new(fresh));
            cache.stamp = Some(now);
        }
        Ok(cache.snapshot.clone().expect("snapshot was just loaded"))
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchParams {
    /// words to find in paths, names and tags; 'ext:fbx' or '.fbx' narrows by extension, '#tag' by tag
    #[serde(default)]
    pub query: Option<String>,
    /// only this type: model, texture, audio, video, work, engine, material, document, archive, code or other
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    /// only this extension, with or without the dot
    #[serde(default)]
    pub extension: Option<String>,
    /// only files below this folder
    #[serde(default)]
    pub folder: Option<String>,
    /// only files carrying this tag
    #[serde(default)]
    pub tag: Option<String>,
    /// only files in this collection, by name or id
    #[serde(default)]
    pub collection: Option<String>,
    /// how many files to return, 50 by default
    #[serde(default)]
    pub limit: Option<usize>,
    /// how many matches to skip, for the next page
    #[serde(default)]
    pub offset: Option<usize>,
    /// relevance (default), name, type, extension, size or modified
    #[serde(default)]
    pub sort: Option<String>,
    /// largest or last first
    #[serde(default)]
    pub descending: Option<bool>,
    /// include code files, which are hidden by default
    #[serde(default)]
    pub code: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct PathParams {
    /// full path as a search result gives it
    pub path: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct EmptyParams {}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CopyParams {
    /// full paths of the files to copy
    pub files: Vec<String>,
    /// folder to copy into, outside the library, or inside it with Yoink running and changes allowed
    pub to: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SendParams {
    /// full paths of the files to send
    pub files: Vec<String>,
    /// blender (default) opens a new Blender window, unreal sends to an open Unreal editor,
    /// houdini, maya and painter each open a new window of that program
    #[serde(default)]
    pub to: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TagParams {
    /// tag name; a new one is created
    pub name: String,
    /// full paths of the files
    pub files: Vec<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CollectParams {
    /// collection name; one is created when it does not exist yet and files are added
    pub name: String,
    /// full paths to add to the collection
    #[serde(default)]
    pub add: Vec<String>,
    /// full paths to take out of the collection
    #[serde(default)]
    pub remove: Vec<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct LinkParams {
    /// full path of the first file
    pub a: String,
    /// full path of the second file
    pub b: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct MovePair {
    /// full path of the file or folder now
    pub from: String,
    /// full path where it should go, inside the library and on the same drive
    pub to: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct MoveParams {
    /// every move in one list
    pub moves: Vec<MovePair>,
    /// left out for a trial run; then send the list again with the code the trial gave
    #[serde(default)]
    pub code: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UndoParams {
    /// number of the move to undo; without it nothing changes and the last move is named
    #[serde(default)]
    pub id: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DuplicateParams {
    /// ignore files smaller than this many bytes
    #[serde(default)]
    pub min_size: Option<u64>,
    /// how many groups to return, 50 by default
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DownloadParams {
    /// full paths of Git LFS stand-in files to download
    pub files: Vec<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct QueueDeleteParams {
    /// full paths of files or folders to suggest for deletion
    pub files: Vec<String>,
    /// why they should go; shown to the person who decides
    #[serde(default)]
    pub reason: Option<String>,
    /// true takes the suggestion back instead of adding one
    #[serde(default)]
    pub remove: bool,
}

impl From<SearchParams> for SearchRequest {
    fn from(p: SearchParams) -> SearchRequest {
        SearchRequest {
            text: p.query.unwrap_or_default(),
            kinds: p
                .kind
                .into_iter()
                .flat_map(|k| k.split(',').map(str::to_owned).collect::<Vec<_>>())
                .collect(),
            extensions: p.extension.into_iter().collect(),
            folder: p.folder,
            tags: p.tag.into_iter().collect(),
            collection: p.collection,
            limit: p.limit.unwrap_or(50),
            offset: p.offset.unwrap_or(0),
            sort: p.sort,
            descending: p.descending.unwrap_or(false),
            show_code: p.code.unwrap_or(false),
        }
    }
}

#[tool_router]
impl YoinkServer {
    /// Find files in the Yoink asset library by words, type, extension, folder, tag or collection.
    /// Returns up to 50 files at a time with the total and the count per type. Files missing from
    /// disk are left out. Works whether or not Yoink is running.
    #[tool]
    fn search(&self, Parameters(params): Parameters<SearchParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        let result = tools::search(&snapshot, &params.into())?;
        Ok(serde_json::to_string(&result).unwrap_or_default())
    }

    /// Size, date, tags, collections, linked files and missing textures of one file, by its full path.
    /// Works whether or not Yoink is running.
    #[tool]
    fn show(&self, Parameters(params): Parameters<PathParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        let result = tools::show(&snapshot, &params.path)?;
        Ok(serde_json::to_string(&result).unwrap_or_default())
    }

    /// The thumbnail of one file, up to 512 pixels, made on the spot if Yoink has not made it yet.
    /// Returns the picture itself and its size. Works whether or not Yoink is running.
    #[tool]
    fn preview(
        &self,
        Parameters(params): Parameters<PathParams>,
    ) -> Result<CallToolResult, String> {
        let snapshot = self.snapshot()?;
        let made = tools::preview(&snapshot, &params.path)?;
        let data = base64::engine::general_purpose::STANDARD.encode(&made.png);
        let facts = serde_json::json!({
            "path": made.path,
            "width": made.width,
            "height": made.height,
            "mime_type": "image/png",
        });
        Ok(CallToolResult::success(vec![
            ContentBlock::text(facts.to_string()),
            ContentBlock::image(data, "image/png"),
        ]))
    }

    /// Library folders with their subfolders and file counts, and the names of collections and
    /// tags with how many files each holds. Use search to get the files of one. Works whether or not Yoink is running.
    #[tool]
    fn lists(&self, Parameters(_): Parameters<EmptyParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        let result = tools::lists(&snapshot);
        Ok(serde_json::to_string(&result).unwrap_or_default())
    }

    /// Copies files and the textures they name into a folder, keeping their places so models
    /// still find their textures. Never replaces a file that is already there. A folder outside
    /// the library works whether or not Yoink is running; one inside it needs Yoink running with
    /// 'Let coding agents make changes' on.
    #[tool]
    fn copy(&self, Parameters(params): Parameters<CopyParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        tools::copy_assets(&snapshot, &params.files, &params.to)
    }

    /// Sends copies of files to a new Blender window, to an open Unreal editor, or to a new window
    /// of Houdini, Maya or Substance Painter, like the Export button. The original files are left
    /// alone.
    #[tool]
    fn send(&self, Parameters(params): Parameters<SendParams>) -> Result<String, String> {
        let to = params.to.unwrap_or_else(|| "blender".into());
        tools::send_assets(&params.files, &to)
    }

    /// Adds a tag to files. Needs Yoink running with 'Let coding agents make changes' on.
    #[tool]
    fn tag(&self, Parameters(params): Parameters<TagParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        tools::tag(&self.data_dir, &snapshot, &params.name, &params.files, true)?;
        Ok(format!(
            "tagged {} file(s) with '{}'",
            params.files.len(),
            params.name
        ))
    }

    /// Removes a tag from files. Needs Yoink running with 'Let coding agents make changes' on.
    #[tool]
    fn untag(&self, Parameters(params): Parameters<TagParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        tools::tag(
            &self.data_dir,
            &snapshot,
            &params.name,
            &params.files,
            false,
        )?;
        Ok(format!(
            "untagged {} file(s) from '{}'",
            params.files.len(),
            params.name
        ))
    }

    /// Creates a collection, or adds files to one and takes files out of it. Needs Yoink running
    /// with 'Let coding agents make changes' on.
    #[tool]
    fn collect(&self, Parameters(params): Parameters<CollectParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        let changed = params.add.len() + params.remove.len();
        tools::collect(
            &self.data_dir,
            &snapshot,
            &params.name,
            &params.add,
            &params.remove,
        )?;
        Ok(format!(
            "updated collection '{}' ({} file(s) changed)",
            params.name, changed
        ))
    }

    /// Links two files by hand, or removes a hand link. Needs Yoink running with 'Let coding
    /// agents make changes' on.
    #[tool]
    fn link(&self, Parameters(params): Parameters<LinkParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        tools::link(&self.data_dir, &snapshot, &params.a, &params.b, true)?;
        Ok("linked the two files".into())
    }

    /// Removes a hand link between two files, or hides a suggested one. Needs Yoink running with
    /// 'Let coding agents make changes' on.
    #[tool]
    fn unlink(&self, Parameters(params): Parameters<LinkParams>) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        tools::link(&self.data_dir, &snapshot, &params.a, &params.b, false)?;
        Ok("unlinked the two files".into())
    }

    /// Renames or moves files and whole folders inside the library, on one drive, and makes new
    /// folders as needed. Tags, collections and links follow. Without a code this is a trial run:
    /// nothing changes and it returns a plan with a code, name clashes and models that would lose
    /// a texture. Only models near the moved files are checked, for up to 15 seconds, so a model
    /// elsewhere that names one by its full path is not noticed. Send the same list again with that code to make the moves. Never replaces a
    /// file. Needs Yoink running with 'Let coding agents make changes' on.
    #[tool(name = "move")]
    fn move_files(&self, Parameters(params): Parameters<MoveParams>) -> Result<String, String> {
        let moves = params.moves.into_iter().map(|m| (m.from, m.to)).collect();
        let answer = tools::move_files(&self.data_dir, moves, params.code)?;
        Ok(serde_json::to_string_pretty(&answer).unwrap_or_default())
    }

    /// Puts back everything the move with this number changed. Without a number it changes
    /// nothing and answers with the number of the last move. An item no longer at its new place,
    /// while something else is at its old one, is left out and named under `skipped`. Nothing is
    /// undone when a file has been moved again since, or when both places of an item are taken.
    /// Needs Yoink running with 'Let coding agents make changes' on.
    #[tool]
    fn undo(&self, Parameters(params): Parameters<UndoParams>) -> Result<String, String> {
        let answer = tools::undo(&self.data_dir, params.id)?;
        Ok(serde_json::to_string_pretty(&answer).unwrap_or_default())
    }

    /// Finds indexed files that have exactly the same size, largest wasted space first.
    /// Same size is a hint, not proof: open them with preview before deleting anything.
    #[tool]
    fn duplicates(
        &self,
        Parameters(params): Parameters<DuplicateParams>,
    ) -> Result<String, String> {
        let snapshot = self.snapshot()?;
        let found = tools::duplicates(
            &snapshot,
            params.min_size.unwrap_or(1),
            params.limit.unwrap_or(50),
        );
        Ok(serde_json::to_string(&found).unwrap_or_default())
    }

    /// Downloads Git LFS stand-in files from their server so they become the real files. Needs
    /// Yoink running with 'Let coding agents make changes' on.
    #[tool]
    fn download(&self, Parameters(params): Parameters<DownloadParams>) -> Result<String, String> {
        let done = tools::download_lfs(&self.data_dir, &params.files)?;
        Ok(
            serde_json::to_string_pretty(&serde_json::json!({"downloaded": done}))
                .unwrap_or_default(),
        )
    }

    /// Suggests files or folders for deletion, with a reason, or takes a suggestion back. Nothing
    /// is deleted: they go into the 'Queued for deletion' list in Yoink, where only the person at
    /// the window can Delete (to the Recycle Bin) or Keep them. 'Used by' lists only models near
    /// the file, checked for up to 15 seconds, so a model elsewhere that names it by its full path
    /// is not noticed. Needs Yoink running with 'Let coding agents make changes' on.
    #[tool(name = "queue-delete")]
    fn queue_delete(
        &self,
        Parameters(params): Parameters<QueueDeleteParams>,
    ) -> Result<String, String> {
        let answer =
            tools::queue_delete(&self.data_dir, params.files, params.reason, params.remove)?;
        Ok(serde_json::to_string_pretty(&answer).unwrap_or_default())
    }
}

#[tool_handler]
impl ServerHandler for YoinkServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Yoink is a desktop asset browser. Use search to find assets, show for details and \
             linked files, preview to look at a thumbnail, and lists for folders, collections and \
             tags. Every file path is an absolute path on this PC. These read actions work whether \
             or not Yoink is running. Do not open library files directly, since other programs can \
             write beside them: use copy or send. Changes need Yoink running with 'Let coding \
             agents make changes' on. move is a trial run until you send its code back. \
             queue-delete only suggests; the person at the window decides.",
        )
    }
}

pub fn serve(data_dir: PathBuf) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))?;
    runtime.block_on(async move {
        let server = YoinkServer::new(data_dir);
        let running = server
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|e| format!("cannot start the MCP server on stdio: {e:?}"))?;
        running
            .waiting()
            .await
            .map_err(|e| format!("the MCP server stopped: {e}"))?;
        Ok(())
    })
}
