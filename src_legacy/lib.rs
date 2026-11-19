//! The hkl compiler. See SPEC.md for the language.

pub mod ast;
pub mod borrowck;
pub mod codegen;
pub mod diag;
pub mod dump;
pub mod driver;
pub mod expand;
pub mod lexer;
pub mod link;
pub mod parser;
pub mod resolve;
pub mod token;
pub mod typeck;
