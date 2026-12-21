//! The SQL of Oracle and MySQL: lexer, parser and syntax tree.
//!
//! Each dialect is parsed directly into one tree. The lexer copies nothing;
//! the parser reads tokens without backtracking over what it built, keeps
//! short names and literals inline and allocates only the nodes of the tree.
//! It also bounds the depth of that tree, so that whoever walks one can
//! recurse.
//!
//! [`Parser`] is public down to its tokens: a grammar that belongs to one
//! vendor's frontend reads its words with the same cursor and calls back for
//! expressions, types and queries.

pub mod ast;
mod display;
pub mod keyword;
pub mod lexer;
pub mod parser;
pub mod visit;

pub use keyword::Kw;
pub use lexer::{Dialect, Tk, Token, decode, lex};
pub use parser::{MAX_DEPTH, Parser, too_deep};
pub use smol_str::SmolStr;
