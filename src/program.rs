use std::rc::Rc;

use indexmap::IndexMap;

use crate::functions::{Depth, Fun};
use crate::{
    file::{File, OpenFiles},
    first_pass::FirstPass,
    issue::{Issue, IssueTracker},
    lints,
    meta::Meta,
    scopes::GlobalScope,
    section::Section,
    symbols,
};

pub struct Program {
    pub metas: Vec<Meta>,
    /// In the same order as `SECTION_KINDS` (@init first)
    pub sections: IndexMap<&'static str, Section>,
    pub scope: GlobalScope,
    /// The entry file, then all the imported ones
    pub files: Vec<Rc<File>>,
    /// Paths as they are written in the `import` lines of all the files, including the ones that were not found
    pub import_paths: Vec<String>,
}

impl Program {
    /// Runs the lints. `issues` contains the ones already found by `from_file`.
    /// Returns all the issues to show to the user, sorted.
    pub fn lint(&self, mut issues: IssueTracker) -> Vec<Issue> {
        self.run_lints(&mut issues);
        issues.into_issues()
    }
    /// Only adds to `issues`, including the ones that are not shown to the user
    pub(crate) fn run_lints(&self, issues: &mut IssueTracker) {
        for lint in lints::get() {
            lint(self, issues);
        }
    }
    pub fn from_file(entry_file: &Rc<File>, issues: &mut IssueTracker) -> Self {
        Self::from_file_with_open_files(entry_file, &OpenFiles::new(), issues)
    }
    /// Same as `from_file`, but imports that are in `open_files` are not read from the disk
    pub fn from_file_with_open_files(
        entry_file: &Rc<File>,
        open_files: &OpenFiles,
        issues: &mut IssueTracker,
    ) -> Self {
        // First pass is EEL to AST and metas parsing.
        let mut first_pass = FirstPass::from_file_recursive(entry_file, open_files, issues);
        // Second pass is resolving symbols (create scopes, collect functions, ...)
        let scope = symbols::collect(&mut first_pass);
        Self {
            metas: first_pass.metas,
            sections: first_pass.sections,
            scope,
            files: first_pass.files,
            import_paths: first_pass.import_paths,
        }
    }
    pub fn has_top_level_calls(&self, fun_def: &Rc<Fun>) -> bool {
        self.sections.values().any(|section| {
            section.fun_calls.iter().any(|call| {
                matches!(call.depth, Depth::TopLevel)
                    && call
                        .fun
                        .as_ref()
                        .is_some_and(|called_fun| called_fun.uuid == fun_def.uuid)
            })
        })
    }
}
