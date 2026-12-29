use std::path::PathBuf;
use std::rc::Rc;

use uuid::Uuid;

use crate::{
    IssueKind,
    file::{File, OpenFiles},
    issue::IssueTracker,
    program::Program,
};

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

    fn program(&self, entry: &str, issues: &mut IssueTracker) -> Program {
        let path = self.0.join(entry).to_string_lossy().to_string();
        let file = Rc::new(File::from_filesystem(path, entry.to_string(), true).unwrap());
        Program::from_file(&file, issues)
    }

    /// Returns the issues, and the files that the chunks of @init come from (in order)
    fn lint(&self, entry: &str) -> (IssueTracker, Vec<String>) {
        let mut issues = IssueTracker::new();
        let program = self.program(entry, &mut issues);
        program.run_lints(&mut issues);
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

#[test]
fn imported_chunks_and_sections_are_ordered() {
    let dir = TempDir::new(&[
        (
            "a.jsfx",
            "desc:a\nimport b.jsfx-inc\nimport c.jsfx-inc\n@gfx\ng = 1;\n@init\na1 = 1;\n@init\na2 = 1;\n",
        ),
        (
            "b.jsfx-inc",
            "@block\nb = 1;\n@init\nb1 = 1;\n@block\nb = 2;\n@init\nb2 = 1;\n",
        ),
        ("c.jsfx-inc", "@sample\nc = 1;\n@init\nc1 = 1;\n"),
    ]);
    let program = dir.program("a.jsfx", &mut IssueTracker::new());
    let chunks = |kind: &str| -> Vec<(String, usize)> {
        program.sections[kind]
            .chunks
            .iter()
            .map(|chunk| (chunk.file.get_printable_path().to_string(), chunk.line_pos))
            .collect()
    };
    let expected = |chunks: &[(&str, usize)]| -> Vec<(String, usize)> {
        chunks.iter().map(|(f, l)| (f.to_string(), *l)).collect()
    };
    assert_eq!(
        chunks("init"),
        expected(&[
            ("b.jsfx-inc", 2),
            ("b.jsfx-inc", 6),
            ("c.jsfx-inc", 2),
            ("a.jsfx", 5),
            ("a.jsfx", 7),
        ])
    );
    assert_eq!(
        chunks("block"),
        expected(&[("b.jsfx-inc", 0), ("b.jsfx-inc", 4)])
    );
    let kinds: Vec<_> = program.sections.keys().copied().collect();
    assert_eq!(kinds, ["init", "sample", "block", "gfx"]);
}

#[test]
fn whitespace_around_import_path() {
    let dir = TempDir::new(&[
        ("a.jsfx", "desc:a\nimport   b.jsfx-inc \t\n@init\nfb();\n"),
        // Like in the official implementation, this looks for a file whose name starts with a tab
        ("tab.jsfx", "desc:tab\nimport\tb.jsfx-inc\n@init\nx = 1;\n"),
        ("b.jsfx-inc", "@init\nfunction fb()\t(\t2;\t);\n"),
    ]);
    let (issues, init_files) = dir.lint("a.jsfx");
    assert_eq!(init_files, ["b.jsfx-inc", "a.jsfx"]);
    assert!(!issues.has(&IssueKind::ImportNotFound));
    let (issues, _) = dir.lint("tab.jsfx");
    assert!(issues.has(&IssueKind::ImportNotFound));
}

#[test]
fn unreadable_import() {
    let dir = TempDir::new(&[
        (
            "a.jsfx",
            "desc:a\nimport bad.jsfx-inc\nimport b.jsfx-inc\n@init\nfb();\n",
        ),
        (
            "b.jsfx-inc",
            "import bad.jsfx-inc\n@init\nfunction fb() (1;);\n",
        ),
    ]);
    // Exists, but can't be read as a file
    std::fs::create_dir(dir.0.join("bad.jsfx-inc")).unwrap();
    let (issues, init_files) = dir.lint("a.jsfx");
    // The rest is still linted
    assert_eq!(init_files, ["b.jsfx-inc", "a.jsfx"]);
    assert!(!issues.has(&IssueKind::UnknownFunction));
    // Every import of the file is reported
    let mut locations: Vec<_> = issues
        .into_issues()
        .iter()
        .filter(|issue| issue.kind == IssueKind::ImportUnreadable)
        .map(|issue| {
            assert!(issue.text.contains("bad.jsfx-inc"), "{}", issue.text);
            let location = &issue.location;
            let file = location.file.get_printable_path().to_string();
            (file, location.line_col.start_line)
        })
        .collect();
    locations.sort();
    assert_eq!(
        locations,
        [("a.jsfx".to_string(), 1), ("b.jsfx-inc".to_string(), 0)]
    );
}

#[test]
fn preprocessor_error_in_import() {
    let dir = TempDir::new(&[
        ("a.jsfx", "desc:a\nimport b.jsfx-inc\n@init\nx = 1;\n"),
        ("b.jsfx-inc", "@init\n<? x = (; ?>\n"),
    ]);
    let issues = dir.lint("a.jsfx").0.into_issues();
    let issue = issues
        .iter()
        .find(|issue| issue.kind == IssueKind::PreprocessorError)
        .unwrap();
    assert_eq!(issue.location.file.get_printable_path(), "b.jsfx-inc");
    assert_eq!(issue.location.line_col.start_line, 1);
}

/// The disk is only used to find the files, and to read the ones that are not open
#[test]
fn unsaved_text() {
    let dir = TempDir::new(&[
        ("a.jsfx", "desc:a\n@init\nold();\n"),
        ("sub/b.jsfx-inc", "@init\nold();\n"),
        ("c.jsfx-inc", "@init\nold();\n"),
        ("d.jsfx-inc", "@init\nfunction fd() (1;);\n"),
    ]);
    let path = |name: &str| dir.0.join(name).to_string_lossy().to_string();
    let mut open_files = OpenFiles::new();
    open_files.insert(
        &path("sub/b.jsfx-inc"),
        "import ../c.jsfx-inc\n@init\nfunction fb() (fc(););\n".into(),
    );
    // The same file, with its path written differently
    open_files.insert(&path("sub/../c.jsfx-inc"), "@init\nold();\n".into());
    open_files.insert(
        &path("c.jsfx-inc"),
        "import d.jsfx-inc\n@init\nfunction fc() (fd(););\n".into(),
    );
    let source = "desc:a\nimport sub/b.jsfx-inc\n@init\nfb();\n";
    let file = File::from_source(path("a.jsfx"), "a.jsfx".into(), source.into(), true).unwrap();
    let mut issues = IssueTracker::new();
    let program = Program::from_file_with_open_files(&Rc::new(file), &open_files, &mut issues);
    program.run_lints(&mut issues);
    let init_files: Vec<_> = program.sections["init"]
        .chunks
        .iter()
        .map(|chunk| chunk.file.get_printable_path())
        .collect();
    assert_eq!(
        init_files,
        ["d.jsfx-inc", "../c.jsfx-inc", "sub/b.jsfx-inc", "a.jsfx"]
    );
    assert!(!issues.has(&IssueKind::UnknownFunction));
    assert!(!issues.has(&IssueKind::ImportNotFound));
}

#[test]
fn tabs_are_kept() {
    let source = "desc:a\n@init\n\tfoo();\n";
    let dir = TempDir::new(&[("a.jsfx", source)]);
    let path = dir.0.join("a.jsfx").to_string_lossy().to_string();
    let file = File::from_filesystem(path, "a.jsfx".into(), true).unwrap();
    assert_eq!(file.raw, source);
}

#[test]
fn not_utf8() {
    let dir = TempDir::new(&[("a.jsfx", "")]);
    // In Latin-1
    let source = b"desc:\xe9\nimport b.jsfx-inc\n@init\n/* \xe9 */ foo();\nbar();\n";
    std::fs::write(dir.0.join("a.jsfx"), source).unwrap();
    let import = b"@init\n// \xb0\nfunction foo() (1;);\n<? printf(\"/*%c*/ x = 1;\", 200); ?>\n";
    std::fs::write(dir.0.join("b.jsfx-inc"), import).unwrap();
    let mut issues = IssueTracker::new();
    let program = dir.program("a.jsfx", &mut issues);
    program.run_lints(&mut issues);
    assert!(!issues.has(&IssueKind::ImportUnreadable));
    // Only `bar`
    assert_eq!(issues.count(&IssueKind::UnknownFunction), 1);
    // The output of the preprocessor is not dropped
    assert!(program.files[1].processed.contains("x = 1;"));
}

#[test]
fn search_order() {
    let dir = TempDir::new(&[
        ("fx/a.jsfx", ""),
        ("fx/near.inc", ""),
        ("fx/lib/near.inc", ""),
        ("fx/lib/below.inc", ""),
        ("Effects/near.inc", ""),
        ("Effects/x/lib/deep.inc", ""),
        ("Effects/lib/Exact.inc", ""),
        ("Effects/.hidden/dot.inc", ""),
        ("Effects/.dot.inc", ""),
        ("Effects/name.inc/file.inc", ""),
    ]);
    let fx = dir.0.join("fx/a.jsfx").to_string_lossy().to_string();
    let effects = dir.0.join("Effects");
    let search = |import: &str| -> Option<String> {
        let path = File::search_import(&fx, import, Some(&effects))?;
        let path = path.strip_prefix(&dir.0).unwrap();
        Some(path.to_string_lossy().replace('\\', "/"))
    };
    let found = |path: &str| Some(path.to_string());
    // Next to the file, without the first directories if needed
    assert_eq!(search("lib/near.inc"), found("fx/lib/near.inc"));
    assert_eq!(search("other/lib/near.inc"), found("fx/lib/near.inc"));
    assert_eq!(search("other\\near.inc"), found("fx/near.inc"));
    assert_eq!(search("/near.inc"), found("fx/near.inc"));
    // The other directories next to the file are not searched
    assert_eq!(search("below.inc"), None);
    // From the Effects directory
    assert_eq!(search("lib/Exact.inc"), found("Effects/lib/Exact.inc"));
    // Anywhere in the Effects directory, ignoring the case and the directories
    assert_eq!(search("DEEP.inc"), found("Effects/x/lib/deep.inc"));
    assert_eq!(search("../y/deep.inc"), found("Effects/x/lib/deep.inc"));
    // Hidden files and directories are ignored
    assert_eq!(search("dot.inc"), None);
    assert_eq!(search(".dot.inc"), found("Effects/.dot.inc"));
    assert_eq!(search("y/.dot.inc"), None);
    // Not a file
    assert_eq!(search("name.inc"), None);
    assert_eq!(search("/"), found("fx"));
    assert_eq!(File::search_import(&fx, "deep.inc", None), None);
}

/// Like in the official implementation, imports are searched next to the last file that was loaded
#[test]
fn searched_next_to_the_last_loaded_file() {
    let lib = "@init\nfunction in_lib() (1;);\n";
    let near = "@init\nfunction near() (1;);\n";
    let dir = TempDir::new(&[
        (
            "a.jsfx",
            "desc:a\nimport lib/b.inc\nimport c.inc\n@init\nin_lib();\n",
        ),
        ("first.jsfx", "desc:a\nimport c.inc\n@init\nnear();\n"),
        // The last one is the import of the import
        (
            "nested.jsfx",
            "desc:a\nimport nested.inc\nimport c.inc\n@init\nin_lib();\n",
        ),
        ("nested.inc", "import lib/b.inc\n@init\nx = 1;\n"),
        // The second import of `d.inc` doesn't load it again, so `lib/b.inc` is still the last one
        (
            "again.jsfx",
            "desc:a\nimport d.inc\nimport lib/b.inc\nimport ../d.inc\nimport c.inc\n@init\nin_lib();\n",
        ),
        ("d.inc", "@init\ny = 1;\n"),
        ("c.inc", near),
        ("lib/b.inc", "@init\nz = 1;\n"),
        ("lib/c.inc", lib),
    ]);
    for entry in ["a.jsfx", "first.jsfx", "nested.jsfx", "again.jsfx"] {
        let (issues, _) = dir.lint(entry);
        assert!(!issues.has(&IssueKind::UnknownFunction), "{entry}");
        assert!(!issues.has(&IssueKind::ImportNotFound), "{entry}");
    }
}

/// REAPER would find it by name in the Effects directory, but the effect isn't there
#[test]
fn searched_next_to_the_importer_if_not_found() {
    let dir = TempDir::new(&[
        (
            "a.jsfx",
            "desc:a\nimport lib/b.inc\nimport not-installed.inc\n@init\nfc();\n",
        ),
        ("lib/b.inc", "@init\nz = 1;\n"),
        ("not-installed.inc", "@init\nfunction fc() (1;);\n"),
    ]);
    let (issues, init_files) = dir.lint("a.jsfx");
    assert_eq!(init_files, ["lib/b.inc", "not-installed.inc", "a.jsfx"]);
    assert!(!issues.has(&IssueKind::ImportNotFound));
}

#[cfg(unix)]
#[test]
fn symlinks_in_effects_are_followed() {
    let dir = TempDir::new(&[("repo/linked.inc", ""), ("Effects/a.jsfx", "")]);
    let effects = dir.0.join("Effects");
    std::os::unix::fs::symlink(dir.0.join("repo"), effects.join("link")).unwrap();
    // Must not be followed forever
    std::os::unix::fs::symlink(&effects, effects.join("loop")).unwrap();
    let search = |name: &str| {
        let fx = effects.join("a.jsfx").to_string_lossy().to_string();
        File::search_import(&fx, name, Some(&effects))
    };
    assert_eq!(search("linked.inc"), Some(effects.join("link/linked.inc")));
    assert_eq!(search("missing.inc"), None);
}

#[test]
fn sections_of_nested_imports() {
    let dir = TempDir::new(&[
        (
            "a.jsfx",
            "desc:a\nimport b.inc\nimport d.inc\n@block\na_block = 1;\n",
        ),
        (
            "b.inc",
            "import c.inc\n@slider\nb_slider = 1;\n@block\nb_block = 1;\n",
        ),
        ("c.inc", "@slider\nc_slider = 1;\n"),
        ("d.inc", "@slider\nd_slider = 1;\n@sample\nd_sample = 1;\n"),
    ]);
    let program = dir.program("a.jsfx", &mut IssueTracker::new());
    let mut names: Vec<_> = program.scope.variables.keys().collect();
    names.sort();
    // Only the first `@slider` that is loaded is used, and imports are loaded after their own imports
    assert_eq!(names, ["a_block", "c_slider", "d_sample"]);
}

#[test]
fn import_without_section() {
    for (source, expected) in [
        ("", true),
        ("function f() (1;);\n", true),
        ("@unknown\n", true),
        // `c` is still imported, but the official implementation reports an error
        ("import c.jsfx-inc\n", true),
        ("@init\n", false),
        ("@gfx 10 20\n", false),
        ("<? printf(\"@init\\n\"); ?>\n", false),
        // The preprocessor error is enough
        ("<? ( ?>\n", false),
    ] {
        let dir = TempDir::new(&[
            ("a.jsfx", "desc:a\nimport b.jsfx-inc\n@init\nx = 1;\n"),
            ("b.jsfx-inc", source),
            ("c.jsfx-inc", "@init\ny = 1;\n"),
        ]);
        let (issues, _) = dir.lint("a.jsfx");
        let count = issues.count(&IssueKind::ImportWithoutSection);
        assert_eq!(count, usize::from(expected), "{source}");
    }
}
