use std::{collections::HashMap, rc::Rc};

use cfgrammar::TIdx;
use lrpar::Lexeme;
use uuid::Uuid;

use crate::{
    File,
    access::walker::Unreachable,
    functions::{Fun, FunCall},
    grammar,
    located_ast::LocatedAst,
    rcsubstring::RcSubString,
};
mod chunk;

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

fn get_repair_str(er: &lrpar::ParseError<lrlex::DefaultLexeme, u32>) -> String {
    let mut repair_str = String::new();
    let repair_sequences = er.repairs();
    let repair_sequence = repair_sequences.first();
    if let Some(repair_seq) = repair_sequence {
        repair_str = String::from("Try to");
        for (i, repair) in repair_seq.iter().enumerate() {
            let comma = if i == repair_seq.len() - 1 { "" } else { "," };
            match repair {
                lrpar::ParseRepair::Insert(token) => {
                    repair_str = format!(
                        "{} insert {:?}{comma}",
                        repair_str,
                        grammar::token_epp(*token).unwrap_or("")
                    );
                }
                lrpar::ParseRepair::Delete(lexeme) => {
                    repair_str = format!(
                        "{} delete {:?}{comma}",
                        repair_str,
                        grammar::token_epp(TIdx(lexeme.tok_id())).unwrap_or("")
                    );
                }
                lrpar::ParseRepair::Shift(lexeme) => {
                    repair_str = format!(
                        "{} shift {:?}{comma}",
                        repair_str,
                        grammar::token_epp(TIdx(lexeme.tok_id())).unwrap_or("")
                    );
                }
            }
        }
        repair_str = format!("({repair_str})");
    }
    repair_str
}
