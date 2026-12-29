use std::{collections::HashMap, rc::Rc};

use uuid::Uuid;

use crate::{
    File,
    access::walker::Unreachable,
    functions::{Fun, FunCall},
    located_ast::LocatedAst,
    rcsubstring::RcSubString,
};
mod chunk;
mod diagnosis;
mod statements;
mod strings;
#[cfg(test)]
mod syntax_error_tests;
mod uncertain_calls;

#[derive(Debug)]
pub struct Section {
    pub kind: &'static str,
    pub chunks: Vec<Chunk>,
    pub fun_defs: Vec<Rc<Fun>>,
    pub fun_calls: Vec<Rc<FunCall>>,
    pub uuid_to_fun_calls: HashMap<Uuid, Rc<FunCall>>,
    /// Including the code of the functions
    pub unreachable: Vec<Unreachable>,
}

#[derive(Debug)]
pub struct Chunk {
    /// 0-based
    pub line_pos: usize,
    pub source: RcSubString,
    pub file: Rc<File>,
    pub params: Option<RcSubString>,
    pub ast: Option<LocatedAst>,
}

impl Section {
    pub fn new(kind: &'static str) -> Self {
        Self {
            kind,
            chunks: Vec::new(),
            fun_defs: Vec::new(),
            fun_calls: Vec::new(),
            uuid_to_fun_calls: HashMap::new(),
            unreachable: Vec::new(),
        }
    }

    pub fn print_ast(&self, indent: usize) {
        let indent = " ".repeat(indent);
        println!("{indent}Section @{}", self.kind);
        for chunk in &self.chunks {
            chunk.print_ast(indent.len() + 3);
        }
    }
}

/// Removes the comment at the end of the params of a `@section` line
pub fn strip_comment(params: &str) -> &str {
    params.split("//").next().unwrap_or_default()
}
