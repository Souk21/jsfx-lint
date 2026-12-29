use std::path::PathBuf;
use std::rc::Rc;

use uuid::Uuid;

use crate::{IssueKind, file::File, issue::IssueTracker, program::Program};

/// Temporary directory, removed when dropped
struct TempDir(PathBuf);

impl TempDir {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = Self(std::env::temp_dir().join(format!("jsfx-lint-{}", Uuid::new_v4())));
        for (name, source) in files {
            let path = dir.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        }
        dir
    }

    /// Returns the issues, and the files that the chunks of @init come from (in order)
    fn lint(&self, entry: &str) -> (IssueTracker, Vec<String>) {
        let path = self.0.join(entry).to_string_lossy().to_string();
        let file = Rc::new(File::from_filesystem(path, entry.to_string(), true).unwrap());
        let mut issues = IssueTracker::new();
        let program = Program::from_file(&file, &mut issues).unwrap();
        program.lint(&mut issues);
        let init_files = program.sections["init"]
            .chunks
            .iter()
            .map(|chunk| chunk.file.get_printable_path().to_string())
            .collect();
        (issues, init_files)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn import_cycle() {
    let dir = TempDir::new(&[
        (
            "a.jsfx",
            "desc:a\nimport b.jsfx-inc\n@init\nfunction fa() (1;);\nfb();\n",
        ),
        ("b.jsfx-inc", "import a.jsfx\n@init\nfunction fb() (2;);\n"),
    ]);
    let (issues, init_files) = dir.lint("a.jsfx");
    assert_eq!(init_files, ["b.jsfx-inc", "a.jsfx"]);
    assert!(!issues.has(&IssueKind::UnknownFunction));
    assert!(!issues.has(&IssueKind::ImportNotFound));
}

#[test]
fn self_import() {
    let dir = TempDir::new(&[("a.jsfx", "desc:a\nimport a.jsfx\n@init\nx = 1;\n")]);
    assert_eq!(dir.lint("a.jsfx").1, ["a.jsfx"]);
}

#[test]
fn cycle_between_imports_with_different_paths() {
    // The entry file is not part of the cycle, and the paths get longer at each step if they are not normalized
    let dir = TempDir::new(&[
        ("a.jsfx", "desc:a\nimport sub/b.jsfx-inc\n@init\nx = 1;\n"),
        ("sub/b.jsfx-inc", "import ../c.jsfx-inc\n@init\ny = 1;\n"),
        ("c.jsfx-inc", "import sub/b.jsfx-inc\n@init\nz = 1;\n"),
    ]);
    let (_, init_files) = dir.lint("a.jsfx");
    assert_eq!(init_files, ["../c.jsfx-inc", "sub/b.jsfx-inc", "a.jsfx"]);
}

#[test]
fn shared_import_is_loaded_once() {
    let dir = TempDir::new(&[
        (
            "a.jsfx",
            "desc:a\nimport b.jsfx-inc\nimport c.jsfx-inc\n@init\nx = 1;\n",
        ),
        ("b.jsfx-inc", "import d.jsfx-inc\n@init\nfd();\n"),
        ("c.jsfx-inc", "import d.jsfx-inc\n@init\nfd();\n"),
        ("d.jsfx-inc", "@init\nfunction fd() (1;);\n@bad\n"),
    ]);
    let (issues, init_files) = dir.lint("a.jsfx");
    assert_eq!(
        init_files,
        ["d.jsfx-inc", "b.jsfx-inc", "c.jsfx-inc", "a.jsfx"]
    );
    assert!(!issues.has(&IssueKind::UnknownFunction));
    assert_eq!(issues.count(&IssueKind::UnknownSection), 1);
}
