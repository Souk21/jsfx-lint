//! Lexer and parser generated from `grammar/` by `build.rs`

// Generated code can't follow our lints. The actions in `eel2.y` only index lists that have at least one element.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
#![allow(clippy::unreachable, clippy::expect_used, clippy::string_slice)]

use lrlex::lrlex_mod;
use lrpar::lrpar_mod;

lrlex_mod!("../grammar/eel2.l");
lrpar_mod!("../grammar/eel2.y");

pub use eel2_l::lexerdef;
pub use eel2_y::{parse, token_epp};
