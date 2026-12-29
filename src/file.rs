#[cfg(test)]
use crate::{issue::IssueTracker, program::Program};
use crate::{
    line_table::LineTable,
    preprocessor::{self, PreprocessorError},
    rcsubstring::RcSubString,
};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::process::Stdio;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

/// In the path of an `import`, on every platform
const PATH_SEPARATORS: [char; 2] = ['/', '\\'];

#[derive(Debug, PartialEq, Eq, Hash)]
pub struct File {
    pub full_path: Option<String>,
    pub short_path: Option<String>,
    pub raw: String,
    pub processed: RcSubString,
    /// Lines of `raw`
    pub raw_lines: LineTable,
    /// Lines of `processed`
    pub processed_lines: LineTable,
    pub is_entry: bool,
    pub pp_chunks: Vec<preprocessor::Chunk>,
    /// If set, `processed` is the same as `raw`, and must not be parsed
    pub pp_error: Option<PreprocessorError>,
}

/// Text of the files open in an editor, used instead of the one on disk when they are imported
#[derive(Debug, Default)]
pub struct OpenFiles {
    /// By canonical path
    texts: HashMap<PathBuf, String>,
}

impl OpenFiles {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a file, or replaces its text
    pub fn insert(&mut self, path: &str, text: String) {
        self.texts.insert(File::canonical_path(path), text);
    }
}

pub enum LoadImportResult {
    Loaded(Rc<File>),
    /// The file is the entry file, or was already imported (directly or not)
    AlreadyImported,
    /// The file exists, but it can't be read, or `eel_pp` can't be run
    Unreadable(Box<dyn Error>),
}

/// The official implementation doesn't check the encoding, and some effects are in Latin-1.
/// Invalid bytes are replaced in the same way as in most editors, so that positions are the same.
pub(crate) fn decode(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

impl File {
    pub fn from_filesystem(
        full_path: String,
        short_path: String,
        is_entry: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let raw = fs::read(&full_path).map_err(|error| format!("{full_path}: {error}"))?;
        Self::from_source(full_path, short_path, decode(raw), is_entry)
    }

    /// Creates a file from its text, which can be different from the one on disk (e.g. unsaved changes in an editor).
    /// `full_path` is used to find imports.
    pub fn from_source(
        full_path: String,
        short_path: String,
        raw: String,
        is_entry: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let mut file = Self::from_str(&raw).map_err(|error| format!("{full_path}: {error}"))?;
        file.full_path = Some(full_path);
        file.short_path = Some(short_path);
        file.is_entry = is_entry;
        Ok(file)
    }

    pub fn from_str(source: &str) -> Result<Self, Box<dyn Error>> {
        let (processed, pp_chunks, pp_error) = match preprocessor::preprocess(source)? {
            Ok((processed, chunks)) => (processed, chunks, None),
            Err(error) => (source.to_string(), Vec::new(), Some(error)),
        };
        Ok(Self {
            full_path: None,
            short_path: None,
            raw_lines: LineTable::new(source),
            processed_lines: LineTable::new(&processed),
            processed: RcSubString::from_str(&processed),
            raw: String::from(source),
            is_entry: true,
            pp_chunks,
            pp_error,
        })
    }

    pub fn from_cli_arg(arg: &String) -> Result<Self, Box<dyn Error>> {
        let file_path = arg;
        let parent_path = Path::new(file_path)
            .parent()
            .map_or("", |parent| parent.to_str().unwrap_or(""));
        let short_path = file_path
            .strip_prefix(parent_path)
            .unwrap_or(file_path)
            .into();
        Self::from_filesystem(file_path.to_string(), short_path, true)
    }

    /// Creates a File from a string, preprocesses it, and runs the linter with the default configuration.
    #[cfg(test)]
    pub fn lint_with_default_config(source: &str) -> (Program, IssueTracker) {
        let file = Rc::new(Self::from_str(source).unwrap());
        let mut issues = IssueTracker::new();
        let program = Program::from_file(&file, &mut issues);
        program.run_lints(&mut issues);
        (program, issues)
    }

    /// Identifies a file on disk, however its path is written (`a/../b`, symlinks, ...)
    pub fn canonical_path(path: &str) -> PathBuf {
        fs::canonicalize(path).unwrap_or_else(|_| {
            // It may not exist yet, or anymore
            let path = Path::new(path);
            let parent = path.parent().and_then(|dir| fs::canonicalize(dir).ok());
            match (parent, path.file_name()) {
                (Some(parent), Some(name)) => parent.join(name),
                _ => path.to_path_buf(),
            }
        })
    }

    /// Loads an import found by `find_import`, unless it's in `visited` (canonical paths). Adds it to `visited` if it was loaded.
    pub fn load_import(
        full_path: String,
        import_path: &str,
        open_files: &OpenFiles,
        visited: &mut HashSet<PathBuf>,
    ) -> LoadImportResult {
        let canonical_path = Self::canonical_path(&full_path);
        if visited.contains(&canonical_path) {
            return LoadImportResult::AlreadyImported;
        }
        let short_path = import_path.to_string();
        let file = match open_files.texts.get(&canonical_path) {
            Some(text) => Self::from_source(full_path, short_path, text.clone(), false),
            None => Self::from_filesystem(full_path, short_path, false),
        };
        match file {
            Ok(file) => {
                visited.insert(canonical_path);
                LoadImportResult::Loaded(Rc::new(file))
            }
            // Not added to `visited`, so that every `import` of this file is reported
            Err(error) => LoadImportResult::Unreadable(error),
        }
    }

    /// Returns the path of an import. Like in the official implementation, it's searched next to the last file that was
    /// loaded, which is not always `importer_path`, the one that contains the `import`.
    pub fn find_import(
        last_loaded_path: &str,
        importer_path: &str,
        import_path: &str,
    ) -> Option<String> {
        let effects_dir = Self::jsfx_effects_path();
        Self::search_import(last_loaded_path, import_path, effects_dir.as_deref())
            // REAPER finds these files by name, if the effect is in the Effects directory. It may not be installed there.
            .or_else(|| Self::search_next_to(importer_path, import_path))
            .map(|path| path.to_string_lossy().to_string())
    }

    fn search_next_to(file_path: &str, import_path: &str) -> Option<PathBuf> {
        let dir = Path::new(file_path).parent()?;
        Self::import_candidates(dir, import_path).find(|path| path.exists())
    }

    /// Same as `effectLoadState::load` and `scanForEffect` in the official implementation
    pub(crate) fn search_import(
        last_loaded_path: &str,
        import_path: &str,
        effects_dir: Option<&Path>,
    ) -> Option<PathBuf> {
        if let Some(path) = Self::search_next_to(last_loaded_path, import_path) {
            return Some(path);
        }

        // Then a/b/c in the Effects directory
        let effects_dir = effects_dir?;
        if !import_path.contains("..") {
            let full_path = Self::join_import(effects_dir, import_path);
            if full_path.is_file() {
                return Some(full_path);
            }
        }

        // Then any file named c in there. The order depends on the filesystem.
        let name = Self::import_name(import_path);
        WalkDir::new(effects_dir)
            .min_depth(1)
            .follow_links(true)
            .into_iter()
            .filter_entry(|entry| !entry.file_name().as_encoded_bytes().starts_with(b"."))
            .filter_map(Result::ok)
            .find(|entry| {
                !entry.file_type().is_dir() && entry.file_name().eq_ignore_ascii_case(name)
            })
            .map(walkdir::DirEntry::into_path)
    }

    /// Where an import can be next to a file, by priority. For a/b/c: a/b/c, b/c, then c.
    pub(crate) fn import_candidates(
        dir: &Path,
        import_path: &str,
    ) -> impl Iterator<Item = PathBuf> {
        let first = Some(import_path).filter(|path| !path.is_empty());
        std::iter::successors(first, |path| {
            let (_, path) = path.split_once(PATH_SEPARATORS)?;
            (!path.is_empty()).then_some(path)
        })
        .map(move |path| Self::join_import(dir, path))
    }

    /// `join` would ignore the directory if the path was absolute
    fn join_import(dir: &Path, import_path: &str) -> PathBuf {
        dir.join(import_path.trim_start_matches(PATH_SEPARATORS))
    }

    /// Name of the file in the path of an `import`
    pub(crate) fn import_name(import_path: &str) -> &str {
        import_path
            .rsplit(PATH_SEPARATORS)
            .next()
            .unwrap_or(import_path)
    }

    pub(crate) fn jsfx_effects_path() -> Option<PathBuf> {
        if cfg!(target_os = "windows") {
            let app_data = std::env::var_os("APPDATA")?;
            Some(PathBuf::from(app_data).join("REAPER").join("Effects"))
        } else if cfg!(target_os = "linux") {
            let home = std::env::var("HOME").ok()?;
            Some(PathBuf::from(home).join(".config/REAPER/Effects"))
        } else if cfg!(target_os = "macos") {
            let home = std::env::var("HOME").ok()?;
            Some(PathBuf::from(home).join("Library/Application Support/REAPER/Effects"))
        } else {
            None
        }
    }

    fn eel_pp_path() -> Result<PathBuf, Box<dyn Error>> {
        let name = if cfg!(target_os = "windows") {
            "eel_pp.exe"
        } else if cfg!(target_os = "linux") || cfg!(target_os = "macos") {
            "eel_pp"
        } else {
            return Err("Unsupported target os".into());
        };
        if cfg!(test) {
            // The directory of the test executable depends on the version of Cargo
            return Ok(Path::new(env!("OUT_DIR")).join(name));
        }
        // For now, the eel_pp binary is required to be in the same directory (or the parent, see below) as the executable
        let binary_path = std::env::current_exe()?;
        // Also check in the parent dir (useful for development, as sometimes the binary ends up in the deps/ directory)
        binary_path
            .ancestors()
            .skip(1)
            .take(2)
            .map(|dir| dir.join(name))
            .find(|path| path.exists())
            .ok_or_else(|| "eel_pp not found in the same directory as the executable".into())
    }

    /// Runs `eel_pp` on `source`. The outer error is a failure to run it, and the inner one is an error in `source`.
    /// Taking longer than `timeout` is an error in `source`, as a `<? ?>` block can contain an endless loop.
    pub fn run_eel_pp(
        source: &str,
        timeout: Duration,
    ) -> Result<Result<String, String>, Box<dyn Error>> {
        let path = Self::eel_pp_path()?;
        let mut command = std::process::Command::new(path)
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = command.stdin.take().ok_or("Failed to open eel_pp stdin")?;
        let mut stdout = command
            .stdout
            .take()
            .ok_or("Failed to open eel_pp stdout")?;
        let mut stderr = command
            .stderr
            .take()
            .ok_or("Failed to open eel_pp stderr")?;
        let string = source.to_string();
        std::thread::spawn(move || {
            // This fails if eel_pp exits before reading everything. What it did output is still used.
            let _ = stdin.write_all(string.as_bytes());
        });
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut output = Vec::new();
            let mut errors = Vec::new();
            // Errors are short, so they can't fill the pipe and block `eel_pp` while its output is read
            let result = stdout
                .read_to_end(&mut output)
                .and_then(|_| stderr.read_to_end(&mut errors))
                .map(|_| (output, errors));
            // This fails if the timeout was reached, and nobody is waiting for the output anymore
            let _ = sender.send(result);
        });
        let output = receiver.recv_timeout(timeout);
        if output.is_err() {
            // Also closes the pipes, which ends both threads
            command.kill()?;
        }
        // Always wait, to not leave a zombie process
        command.wait()?;
        let Ok(output) = output else {
            return Ok(Err(format!(
                "the preprocessor took more than {} seconds, there may be an endless loop",
                timeout.as_secs_f32()
            )));
        };
        let (output, errors) = output?;
        let errors = String::from_utf8_lossy(&errors);
        let error = errors.trim();
        if error.is_empty() {
            return Ok(Ok(decode(output)));
        }
        // e.g. "Error: 12: preprocessor: syntax error". The line is wrong after a multiline block, so it's removed.
        let message = error
            .strip_prefix("Error: ")
            .and_then(|error| error.split_once(": "))
            .map_or(error, |(_, message)| message);
        let message = message.strip_prefix("preprocessor: ").unwrap_or(message);
        Ok(Err(message.to_string()))
    }

    pub fn get_printable_path(&self) -> &str {
        self.short_path
            .as_deref()
            .or(self.full_path.as_deref())
            .unwrap_or_default()
    }

    pub fn from_stdin() -> Result<Self, Box<dyn Error>> {
        let mut buf = Vec::new();
        std::io::stdin().lock().read_to_end(&mut buf)?;
        Self::from_str(&decode(buf))
    }
}
