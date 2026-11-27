//! CIR: representación intermedia tipada de CLS para el backend AOT.
//!
//! El CIR es deliberadamente pequeño y explícito:
//!
//! - funciones con parámetros, locales con tipo y bloques básicos;
//! - instrucciones de tres direcciones (`ValueId`) con `Span` de origen;
//! - terminadores explícitos (`return`, `jump`, `branch`, `unreachable`).
//!
//! No es SSA puro: las variables viven en locales mutables (`LocalGet` /
//! `LocalSet`). Eso evita PHIs en el lowering inicial y permite que LLVM los
//! promueva a registros con `mem2reg`/optimizaciones. Los temporales sí son
//! valores de un solo uso.
//!
//! El módulo incluye un verificador (`validate`) que comprueba:
//!
//! - CFG (bloques alcanzables, terminadores y targets válidos);
//! - dominancia de los valores usados;
//! - tipos de operandos, locales, llamadas y retornos.
//!
//! El CIR no depende de LLVM ni de inkwell: se puede construir y validar en
//! cualquier build portable.

#![forbid(unsafe_code)]

pub mod ir;
pub mod lower;

pub use ir::{
    validate, BinOp, Block, BlockId, CirError, CmpOp, ConstValue, Extern, Function, Inst, InstKind,
    Local, LocalId, Module, Param, TermKind, Terminator, Ty, UnOp, ValueId,
};
pub use lower::{lower_module, LowerError, LowerOptions};
