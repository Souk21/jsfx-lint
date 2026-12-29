//! Symbols of a document and its imports, found by the worker the last time it was linted.
//!
//! A file that is imported can use the symbols of the one that imports it, and of its other imports. So if a document is
//! imported by other open ones, the requests about it are answered from their programs. Otherwise, it's on its own.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lsp_types::{Range as LspRange, Url};

use super::code::{Code, Slider, parse_sliders, split_sections};
use super::position;
use crate::file::File;
use crate::line_table::LineTable;
use crate::program::Program;

pub struct ProgramSymbols {
    /// In the order in which they run
    codes: Vec<Code>,
    /// Path of each file, as it's written in `codes`, by canonical path
    paths: HashMap<PathBuf, String>,
    /// Path of each imported file, by canonical path of the file that contains the `import`, and path as it's written
    imports: HashMap<(PathBuf, String), String>,
    /// `None` if it's not on disk
    entry_path: Option<String>,
    entry_canonical_path: Option<PathBuf>,
    entry_metas: Metas,
}

/// The lines before the first section
struct Metas {
    text: String,
    lines: LineTable,
}

impl ProgramSymbols {
    pub fn new(program: &Program) -> Self {
        let entry = program.files.first();
        let raw = entry.map_or("", |file| &file.raw);
        let (metas_end, _) = split_sections(raw);
        let text = raw.get(..metas_end).unwrap_or_default().to_string();
        let mut imports = HashMap::new();
        for import in &program.imports {
            if let Some(found) = &import.found {
                let importer = File::canonical_path(&import.importer);
                // If a file has the same line several times, the first one is the one that usually loads something
                imports
                    .entry((importer, import.path.clone()))
                    .or_insert_with(|| found.clone());
            }
        }
        Self {
            codes: Code::from_program(program),
            paths: program
                .files
                .iter()
                .filter_map(|file| file.full_path.as_ref())
                .map(|path| (File::canonical_path(path), path.clone()))
                .collect(),
            imports,
            entry_path: entry.and_then(|file| file.full_path.clone()),
            entry_canonical_path: entry
                .and_then(|file| file.full_path.as_ref())
                .map(|path| File::canonical_path(path)),
            entry_metas: Metas {
                lines: LineTable::new(&text),
                text,
            },
        }
    }

    pub fn has_imports(&self) -> bool {
        self.paths
            .keys()
            .any(|path| Some(path) != self.entry_canonical_path.as_ref())
    }

    fn contains(&self, canonical_path: &Path) -> bool {
        self.paths.contains_key(canonical_path)
    }

    /// Returns the path of the file that an `import` refers to. It depends on the previous imports of the program.
    pub fn find_import(&self, importer: &Path, import_path: &str) -> Option<&str> {
        let key = (importer.to_path_buf(), import_path.to_string());
        self.imports.get(&key).map(String::as_str)
    }

    /// The other files, for requests about the entry file
    pub fn linked_to_entry(&self) -> Linked<'_> {
        self.linked_to(self.entry_path.as_ref(), None)
    }

    /// The other files, for requests about an import. `None` if it's not imported.
    pub fn linked_to_import(&self, canonical_path: &Path) -> Option<Linked<'_>> {
        let path = self.paths.get(canonical_path)?;
        let effect = self.entry_path.as_ref().map(|path| Effect {
            path,
            metas: &self.entry_metas,
        });
        Some(self.linked_to(Some(path), effect))
    }

    fn linked_to<'a>(&'a self, path: Option<&String>, effect: Option<Effect<'a>>) -> Linked<'a> {
        let is_document = |code: &Code| code.path.as_ref() == path;
        let position = self.codes.iter().position(is_document);
        let (before, after) = self
            .codes
            .split_at_checked(position.unwrap_or(self.codes.len()))
            .unwrap_or_default();
        let without_document =
            |codes: &'a [Code]| codes.iter().filter(|code| !is_document(code)).collect();
        Linked {
            before: without_document(before),
            after: without_document(after),
            effect,
        }
    }
}

pub type Programs = HashMap<Url, Arc<ProgramSymbols>>;

/// Returns the open documents that import this one (directly or not), and that no other one imports. Sorted by URI.
/// Files that import each other are ignored, as neither is the main one.
pub fn importers_of<'a>(
    uri: &Url,
    canonical_path: &Path,
    programs: &'a Programs,
) -> Vec<(&'a Url, &'a Arc<ProgramSymbols>)> {
    let mut importers: Vec<_> = all_importers_of(uri, canonical_path, programs)
        .filter(|(importer, program)| {
            let path = program.entry_canonical_path.as_ref();
            path.is_none_or(|path| all_importers_of(importer, path, programs).next().is_none())
        })
        .collect();
    importers.sort_by_key(|(importer, _)| *importer);
    importers
}

fn all_importers_of<'a>(
    uri: &Url,
    canonical_path: &Path,
    programs: &'a Programs,
) -> impl Iterator<Item = (&'a Url, &'a Arc<ProgramSymbols>)> {
    let own = programs.get(uri);
    programs.iter().filter(move |(other, program)| {
        let is_imported_back = || {
            let path = program.entry_canonical_path.as_ref();
            path.is_some_and(|path| own.is_some_and(|own| own.contains(path)))
        };
        *other != uri && program.contains(canonical_path) && !is_imported_back()
    })
}

/// The other files of the program of a document
#[derive(Default)]
pub struct Linked<'a> {
    /// Runs before the document, e.g. its imports
    pub before: Vec<&'a Code>,
    /// Runs after the start of the document, e.g. the effect that imports it
    pub after: Vec<&'a Code>,
    /// Set if the document is an import
    pub effect: Option<Effect<'a>>,
}

impl<'a> Linked<'a> {
    pub fn codes(&self) -> impl Iterator<Item = &'a Code> {
        self.before.iter().chain(&self.after).copied()
    }

    /// Sliders of the effect, if the document is an import
    pub fn effect_sliders(&self) -> impl Iterator<Item = Slider<'a>> + use<'a> {
        self.effect.into_iter().flat_map(|effect| {
            parse_sliders(&effect.metas.text).map(move |slider| Slider {
                path: Some(effect.path),
                ..slider
            })
        })
    }
}

/// The effect that imports a document
#[derive(Clone, Copy)]
pub struct Effect<'a> {
    path: &'a String,
    metas: &'a Metas,
}

impl<'a> Effect<'a> {
    /// `range` is in the metadata
    pub fn to_range(self, range: Range<usize>) -> LspRange {
        let to_position = |idx| {
            let (line, column) = self.metas.lines.line_and_utf16_col(&self.metas.text, idx);
            position(line, column)
        };
        LspRange::new(to_position(range.start), to_position(range.end))
    }

    /// Line that contains a byte index of the metadata
    pub fn line_at(self, idx: usize) -> &'a str {
        let (line_idx, _) = self.metas.lines.line_at(idx);
        self.metas.lines.line(&self.metas.text, line_idx)
    }
}
