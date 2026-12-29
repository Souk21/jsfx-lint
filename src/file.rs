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
    str,
};
use walkdir::WalkDir;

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

pub enum FindImportRealPathResult {
    Found(String),
    NotFound,
}
pub enum FindImportResult {
    Found(Rc<File>),
    /// The file is the entry file, or was already imported (directly or not)
    AlreadyImported,
    NotFound,
    /// The file exists, but it can't be read, or `eel_pp` can't be run
    Unreadable(Box<dyn Error>),
}

impl File {
    pub fn from_filesystem(
        full_path: String,
        short_path: String,
        is_entry: bool,
    ) -> Result<Self, Box<dyn Error>> {
        let raw =
            fs::read_to_string(&full_path).map_err(|error| format!("{full_path}: {error}"))?;
        Self::from_source(full_path, short_path, raw, is_entry)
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
        fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path))
    }

    /// Finds and loads an import, unless it's in `visited` (canonical paths). Adds it to `visited` if it was loaded.
    pub fn find_import(
        fx_path: &str,
        import_path: &str,
        open_files: &OpenFiles,
        visited: &mut HashSet<PathBuf>,
    ) -> FindImportResult {
        let found_import_path = Self::find_import_real_path(fx_path, import_path);
        let FindImportRealPathResult::Found(full_path) = found_import_path else {
            return FindImportResult::NotFound;
        };
        let canonical_path = Self::canonical_path(&full_path);
        if visited.contains(&canonical_path) {
            return FindImportResult::AlreadyImported;
        }
        let short_path = import_path.to_string();
        let file = match open_files.texts.get(&canonical_path) {
            Some(text) => Self::from_source(full_path, short_path, text.clone(), false),
            None => Self::from_filesystem(full_path, short_path, false),
        };
        match file {
            Ok(file) => {
                visited.insert(canonical_path);
                FindImportResult::Found(Rc::new(file))
            }
            // Not added to `visited`, so that every `import` of this file is reported
            Err(error) => FindImportResult::Unreadable(error),
        }
    }

    pub fn find_import_real_path(fx_path: &str, import_path: &str) -> FindImportRealPathResult {
        fn remove_leftmost_component(path: &str) -> String {
            let mut iter = Path::new(path).iter();
            iter.next();
            iter.collect::<PathBuf>().to_string_lossy().to_string()
        }
        let import_path = Path::new(import_path);
        let Some(parent_dir) = Path::new(fx_path).parent() else {
            return FindImportRealPathResult::NotFound;
        };
        // https://askjf.com/index.php?q=7154s
        // If you specify a relative_path, e.g a/b/c.jsfx-inc
        if import_path.is_relative() {
            // it first looks for path_of_calling_code/a/b/c.jsfx-inc, then path_of_calling_code/b/c.jsfx-inc then path_of_calling_code/c.jsfx-inc.
            let mut path = import_path.to_string_lossy().to_string();
            while !path.is_empty() {
                let relative_path: PathBuf = parent_dir.join(Path::new(&path));
                if relative_path.exists() {
                    return FindImportRealPathResult::Found(
                        relative_path.to_string_lossy().to_string(),
                    );
                }
                path = remove_leftmost_component(&path);
            }
        } else if import_path.parent().is_none() {
            // If you specify a filename only, e.g. c.jsfx-inc, it first looks in path_of_calling_code/c.jsfx-inc.
            let relative_path = parent_dir.join(import_path);
            if relative_path.exists() {
                return FindImportRealPathResult::Found(
                    relative_path.to_string_lossy().to_string(),
                );
            }
        }
        if let Some(file_name) = import_path.file_name() {
            // If the above paths are not found, then it does a recursive search of the JSFX Effects directory for the file in question,
            // ignoring any relative path. The recursive search is a bit random in the order,
            // if you have foo/c.jsfx-inc and foo/bar/way/down/deep/c.jsfx-inc, it could return either depending on the filesystem.
            for entry in WalkDir::new(parent_dir).into_iter().filter_map(Result::ok) {
                if entry.file_name() == file_name {
                    return FindImportRealPathResult::Found(
                        entry.into_path().to_string_lossy().to_string(),
                    );
                }
            }
            let jsfx_path = Self::jsfx_effects_path();
            let Some(jsfx_path) = jsfx_path else {
                return FindImportRealPathResult::NotFound;
            };
            if !jsfx_path.exists() {
                return FindImportRealPathResult::NotFound;
            }
            for entry in WalkDir::new(jsfx_path).into_iter().filter_map(Result::ok) {
                if entry.file_name() == file_name {
                    return FindImportRealPathResult::Found(
                        entry.into_path().to_string_lossy().to_string(),
                    );
                }
            }
        }
        FindImportRealPathResult::NotFound
    }

    fn jsfx_effects_path() -> Option<PathBuf> {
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
            return Ok(Ok(str::from_utf8(&output).unwrap_or_default().to_string()));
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
        let mut buf = String::new();
        std::io::BufReader::new(std::io::stdin().lock()).read_to_string(&mut buf)?;
        Self::from_str(&buf)
    }
}
