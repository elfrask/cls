//! Tipos, instrucciones y verificador del CIR.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use cls_core::error::Span;

pub type ValueId = u32;
pub type BlockId = u32;
pub type LocalId = u32;

/// Tipo de un valor CIR.
///
/// `Bool` y `Char` se representan como `i32` en la ABI (igual que el backend
/// WASM); `Int` es `i64` y `Float` es `f64`. `Void` sólo es válido como tipo de
/// retorno de función/llamada, nunca como valor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ty {
    Int,
    Float,
    Bool,
    Char,
    Void,
}

impl Ty {
    pub fn is_numeric(self) -> bool {
        matches!(self, Ty::Int | Ty::Float)
    }

    pub fn is_i32(self) -> bool {
        matches!(self, Ty::Bool | Ty::Char)
    }

    pub fn is_scalar(self) -> bool {
        self != Ty::Void
    }

    /// Valor cero del tipo (para inicializar locales sin inicializador).
    pub fn zero(self) -> Option<ConstValue> {
        match self {
            Ty::Int => Some(ConstValue::Int(0)),
            Ty::Float => Some(ConstValue::Float(0.0f64.to_bits())),
            Ty::Bool => Some(ConstValue::Bool(false)),
            Ty::Char => Some(ConstValue::Char(0)),
            Ty::Void => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Ty::Int => "Int",
            Ty::Float => "Float",
            Ty::Bool => "Bool",
            Ty::Char => "Char",
            Ty::Void => "Void",
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Constante de un valor escalar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConstValue {
    Int(i64),
    /// Bits IEEE-754 de un `f64` (para mantener `Copy` y comparación estable).
    Float(u64),
    Bool(bool),
    Char(u32),
}

impl ConstValue {
    pub fn ty(self) -> Ty {
        match self {
            ConstValue::Int(_) => Ty::Int,
            ConstValue::Float(_) => Ty::Float,
            ConstValue::Bool(_) => Ty::Bool,
            ConstValue::Char(_) => Ty::Char,
        }
    }

    pub fn float(value: f64) -> Self {
        ConstValue::Float(value.to_bits())
    }

    pub fn as_f64(self) -> Option<f64> {
        match self {
            ConstValue::Float(bits) => Some(f64::from_bits(bits)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

impl BinOp {
    pub fn is_arithmetic(self) -> bool {
        matches!(
            self,
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Pow
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::Pow => "**",
            BinOp::And => "&",
            BinOp::Or => "|",
            BinOp::Xor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CmpOp {
    pub fn name(self) -> &'static str {
        match self {
            CmpOp::Eq => "==",
            CmpOp::Ne => "!=",
            CmpOp::Lt => "<",
            CmpOp::Le => "<=",
            CmpOp::Gt => ">",
            CmpOp::Ge => ">=",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
}

impl UnOp {
    pub fn name(self) -> &'static str {
        match self {
            UnOp::Neg => "-",
            UnOp::Not => "!",
            UnOp::BitNot => "~",
        }
    }
}

/// Instrucción de tres direcciones.
///
/// `dst` es `None` para instrucciones sin resultado (`LocalSet` o una llamada
/// `Void`). El tipo del resultado se deriva de `Inst::dst_ty`.
#[derive(Debug, Clone)]
pub enum InstKind {
    /// Lee el parámetro `index` de la función.
    Param(usize),
    Const(ConstValue),
    LocalGet {
        local: LocalId,
    },
    LocalSet {
        local: LocalId,
        value: ValueId,
    },
    Bin {
        op: BinOp,
        ty: Ty,
        lhs: ValueId,
        rhs: ValueId,
    },
    Cmp {
        op: CmpOp,
        ty: Ty,
        lhs: ValueId,
        rhs: ValueId,
    },
    Un {
        op: UnOp,
        ty: Ty,
        value: ValueId,
    },
    Cast {
        from: Ty,
        to: Ty,
        value: ValueId,
    },
    Call {
        callee: String,
        args: Vec<ValueId>,
        ret: Ty,
    },
}

#[derive(Debug, Clone)]
pub struct Inst {
    pub kind: InstKind,
    pub dst: Option<ValueId>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TermKind {
    Return(Option<ValueId>),
    Jump(BlockId),
    Branch {
        cond: ValueId,
        then_block: BlockId,
        else_block: BlockId,
    },
    Unreachable,
}

#[derive(Debug, Clone)]
pub struct Terminator {
    pub kind: TermKind,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct Block {
    pub label: String,
    pub insts: Vec<Inst>,
    pub terminator: Option<Terminator>,
}

#[derive(Debug, Clone)]
pub struct Local {
    pub name: Option<String>,
    pub ty: Ty,
    /// Local opaco: existe para la ABI (p. ej. `args: String[]` de `main`) pero
    /// el lowering F2 prohíbe leerlo/escribirlo porque su representación aún no
    /// está implementada.
    pub opaque: bool,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
    pub local: LocalId,
}

#[derive(Debug, Clone)]
pub struct Function {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Ty,
    pub locals: Vec<Local>,
    pub blocks: Vec<Block>,
    pub span: Span,
}

impl Function {
    pub fn local(&self, id: LocalId) -> Option<&Local> {
        self.locals.get(id as usize)
    }

    pub fn block(&self, id: BlockId) -> Option<&Block> {
        self.blocks.get(id as usize)
    }

    pub fn signature(&self) -> (Vec<Ty>, Ty) {
        (self.params.iter().map(|p| p.ty).collect(), self.ret)
    }
}

/// Declaración de una función externa (runtime AOT, libc, ...).
#[derive(Debug, Clone)]
pub struct Extern {
    pub name: String,
    pub params: Vec<Ty>,
    pub ret: Ty,
}

#[derive(Debug, Clone)]
pub struct Module {
    pub name: String,
    pub functions: Vec<Function>,
    pub externs: Vec<Extern>,
}

impl Module {
    pub fn function(&self, name: &str) -> Option<&Function> {
        self.functions.iter().find(|function| function.name == name)
    }

    pub fn signature(&self, name: &str) -> Option<(Vec<Ty>, Ty)> {
        if let Some(function) = self.function(name) {
            return Some(function.signature());
        }
        self.externs
            .iter()
            .find(|external| external.name == name)
            .map(|external| (external.params.clone(), external.ret))
    }
}

impl Inst {
    /// Tipo del valor producido por la instrucción (si produce uno).
    pub fn dst_ty(&self, function: &Function) -> Option<Ty> {
        match &self.kind {
            InstKind::Param(_) => {
                // El lowering asigna el dst de Param al tipo del parámetro; el
                // verificador comprueba el índice contra la firma.
                None
            }
            InstKind::Const(value) => Some(value.ty()),
            InstKind::LocalGet { local } => function.local(*local).map(|local| local.ty),
            InstKind::LocalSet { .. } => None,
            InstKind::Bin { ty, .. } => Some(*ty),
            InstKind::Cmp { .. } => Some(Ty::Bool),
            InstKind::Un { op, ty, .. } => {
                if *op == UnOp::Not {
                    Some(Ty::Bool)
                } else {
                    Some(*ty)
                }
            }
            InstKind::Cast { to, .. } => Some(*to),
            InstKind::Call { ret, .. } => {
                if *ret == Ty::Void {
                    None
                } else {
                    Some(*ret)
                }
            }
        }
    }
}

/// Error del verificador CIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CirError {
    pub message: String,
    pub function: Option<String>,
    pub block: Option<BlockId>,
    pub span: Option<Span>,
}

impl CirError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            function: None,
            block: None,
            span: None,
        }
    }

    fn in_function(mut self, function: &Function) -> Self {
        self.function = Some(function.name.clone());
        self
    }

    fn at(mut self, span: Span) -> Self {
        self.span = Some(span);
        self
    }
}

impl fmt::Display for CirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(function) = &self.function {
            write!(f, "en '{}'", function)?;
            if let Some(block) = self.block {
                write!(f, " (bloque #{block})")?;
            }
            write!(f, ": ")?;
        }
        f.write_str(&self.message)
    }
}

/// Verifica un módulo CIR completo.
///
/// Devuelve todos los errores encontrados (no se detiene en el primero) para
/// que el backend pueda reportarlos juntos.
pub fn validate(module: &Module) -> Result<(), Vec<CirError>> {
    let mut errors = Vec::new();

    let mut signatures: BTreeMap<&str, (Vec<Ty>, Ty)> = BTreeMap::new();
    for function in &module.functions {
        let params = function.params.iter().map(|p| p.ty).collect::<Vec<_>>();
        if signatures
            .insert(function.name.as_str(), (params, function.ret))
            .is_some()
        {
            errors.push(
                CirError::new(format!("función duplicada '{}'", function.name)).at(function.span),
            );
        }
    }
    for external in &module.externs {
        if signatures
            .insert(
                external.name.as_str(),
                (external.params.clone(), external.ret),
            )
            .is_some()
        {
            errors.push(CirError::new(format!(
                "símbolo duplicado '{}' (función y extern)",
                external.name
            )));
        }
    }

    for function in &module.functions {
        validate_function(function, &signatures, &mut errors);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn validate_function(
    function: &Function,
    signatures: &BTreeMap<&str, (Vec<Ty>, Ty)>,
    errors: &mut Vec<CirError>,
) {
    let errors_before = errors.len();
    let push = |errors: &mut Vec<CirError>, message: String, span: Option<Span>| {
        let mut error = CirError::new(message).in_function(function);
        if let Some(span) = span {
            error = error.at(span);
        }
        errors.push(error);
    };

    if function.blocks.is_empty() {
        push(
            errors,
            "la función no tiene bloques".to_owned(),
            Some(function.span),
        );
        return;
    }

    // 1. Terminadores y targets.
    let block_count = function.blocks.len() as u32;
    for (block_id, block) in function.blocks.iter().enumerate() {
        let block_id = block_id as u32;
        match &block.terminator {
            None => push(
                errors,
                format!(
                    "el bloque '{}({})' no tiene terminador",
                    block.label, block_id
                ),
                None,
            ),
            Some(terminator) => match terminator.kind {
                TermKind::Jump(target) if target >= block_count => push(
                    errors,
                    format!("salto a bloque inexistente #{target}"),
                    Some(terminator.span),
                ),
                TermKind::Branch {
                    then_block,
                    else_block,
                    ..
                } => {
                    if then_block >= block_count {
                        push(
                            errors,
                            format!("rama a bloque inexistente #{then_block}"),
                            Some(terminator.span),
                        );
                    }
                    if else_block >= block_count {
                        push(
                            errors,
                            format!("rama a bloque inexistente #{else_block}"),
                            Some(terminator.span),
                        );
                    }
                }
                _ => {}
            },
        }
    }
    if errors[errors_before..]
        .iter()
        .any(|error| error.message.contains("bloque inexistente"))
    {
        // Sin un CFG consistente no tiene sentido seguir con dominancia.
        return;
    }

    // 2. Definiciones de valores.
    let mut defs: HashMap<ValueId, (BlockId, usize, Ty)> = HashMap::new();
    for (block_id, block) in function.blocks.iter().enumerate() {
        let block_id = block_id as u32;
        for (inst_index, inst) in block.insts.iter().enumerate() {
            let Some(dst) = inst.dst else { continue };
            let ty = match &inst.kind {
                InstKind::Param(index) => match function.params.get(*index) {
                    Some(param) => param.ty,
                    None => {
                        push(
                            errors,
                            format!("Param({index}) fuera de rango"),
                            Some(inst.span),
                        );
                        continue;
                    }
                },
                _ => match inst.dst_ty(function) {
                    Some(ty) => ty,
                    None => {
                        push(
                            errors,
                            format!(
                                "la instrucción '{}' no produce un valor pero tiene dst",
                                inst_name(&inst.kind)
                            ),
                            Some(inst.span),
                        );
                        continue;
                    }
                },
            };
            if let Some((previous_block, previous_index, _)) =
                defs.insert(dst, (block_id, inst_index, ty))
            {
                push(
                    errors,
                    format!(
                        "valor %{dst} definido dos veces (bloques #{previous_block}/#{block_id}, \
                         índices {previous_index}/{inst_index})"
                    ),
                    Some(inst.span),
                );
            }
        }
    }

    // 3. CFG y alcanzabilidad.
    let mut successors: Vec<Vec<BlockId>> = vec![Vec::new(); function.blocks.len()];
    for (block_id, block) in function.blocks.iter().enumerate() {
        if let Some(terminator) = &block.terminator {
            match &terminator.kind {
                TermKind::Jump(target) => successors[block_id].push(*target),
                TermKind::Branch {
                    then_block,
                    else_block,
                    ..
                } => {
                    successors[block_id].push(*then_block);
                    successors[block_id].push(*else_block);
                }
                _ => {}
            }
        }
    }
    let reachable = reachable_blocks(&successors);
    if !reachable.contains(&0) {
        push(
            errors,
            "el bloque de entrada #0 es inalcanzable".to_owned(),
            None,
        );
    }

    // 4. Dominadores (sólo bloques alcanzables).
    let dominators = compute_dominators(&successors, &reachable);

    // 5. Usos de valores.
    let check_use = |value: ValueId,
                     block: BlockId,
                     inst_index: usize,
                     span: Span,
                     errors: &mut Vec<CirError>| {
        let Some((def_block, def_index, _)) = defs.get(&value).copied() else {
            push(
                errors,
                format!("uso de %{value} sin definición"),
                Some(span),
            );
            return;
        };
        if def_block == block {
            if def_index >= inst_index {
                push(
                    errors,
                    format!(
                        "uso de %{value} antes de su definición en el mismo bloque \
                         ({def_index} >= {inst_index})"
                    ),
                    Some(span),
                );
            }
            return;
        }
        if reachable.contains(&block) {
            if !dominators[block as usize].contains(&def_block) {
                push(
                    errors,
                    format!(
                        "el valor %{value} del bloque #{def_block} no domina al bloque #{block}"
                    ),
                    Some(span),
                );
            }
        } else {
            push(
                errors,
                format!(
                    "el bloque #{block} es inalcanzable pero usa %{value} definido en #{def_block}"
                ),
                Some(span),
            );
        }
    };

    for (block_id, block) in function.blocks.iter().enumerate() {
        let block_id = block_id as u32;
        for (inst_index, inst) in block.insts.iter().enumerate() {
            let mut use_value = |value: ValueId| {
                check_use(value, block_id, inst_index, inst.span, errors);
            };
            match &inst.kind {
                InstKind::Param(_) | InstKind::Const(_) => {}
                InstKind::LocalGet { local } => {
                    if function.local(*local).is_none() {
                        push(
                            errors,
                            format!("LocalGet de local inexistente #{local}"),
                            Some(inst.span),
                        );
                    }
                }
                InstKind::LocalSet { local, value } => {
                    use_value(*value);
                    if function.local(*local).is_none() {
                        push(
                            errors,
                            format!("LocalSet de local inexistente #{local}"),
                            Some(inst.span),
                        );
                    }
                }
                InstKind::Bin { lhs, rhs, .. } => {
                    use_value(*lhs);
                    use_value(*rhs);
                }
                InstKind::Cmp { lhs, rhs, .. } => {
                    use_value(*lhs);
                    use_value(*rhs);
                }
                InstKind::Un { value, .. } | InstKind::Cast { value, .. } => {
                    use_value(*value);
                }
                InstKind::Call { args, .. } => {
                    for arg in args {
                        use_value(*arg);
                    }
                }
            }
        }
        if let Some(terminator) = &block.terminator {
            match &terminator.kind {
                TermKind::Return(Some(value)) => {
                    check_use(*value, block_id, block.insts.len(), terminator.span, errors)
                }
                TermKind::Branch { cond, .. } => {
                    check_use(*cond, block_id, block.insts.len(), terminator.span, errors)
                }
                _ => {}
            }
        }
    }

    // 6. Tipos de instrucciones.
    let value_ty = |value: ValueId| defs.get(&value).map(|(_, _, ty)| *ty);
    for (block_id, block) in function.blocks.iter().enumerate() {
        let block_id = block_id as u32;
        for inst in &block.insts {
            match &inst.kind {
                InstKind::Param(index) => {
                    let expected = function.params.get(*index).map(|param| param.ty);
                    if let (Some(dst), Some(expected)) = (inst.dst, expected) {
                        let actual = value_ty(dst);
                        if actual != Some(expected) {
                            push(
                                errors,
                                format!(
                                    "Param({index}) produce {:?} pero el parámetro es {expected}",
                                    actual
                                ),
                                Some(inst.span),
                            );
                        }
                    }
                }
                InstKind::Const(value) => {
                    if let Some(dst) = inst.dst {
                        if value_ty(dst) != Some(value.ty()) {
                            push(
                                errors,
                                "el tipo del dst no coincide con la constante".to_owned(),
                                Some(inst.span),
                            );
                        }
                    }
                }
                InstKind::LocalGet { local } => {
                    if let (Some(dst), Some(local)) = (inst.dst, function.local(*local)) {
                        if value_ty(dst) != Some(local.ty) {
                            push(
                                errors,
                                format!(
                                    "LocalGet produce {:?} pero el local es {}",
                                    value_ty(dst),
                                    local.ty
                                ),
                                Some(inst.span),
                            );
                        }
                    }
                }
                InstKind::LocalSet { local, value } => {
                    if let Some(local) = function.local(*local) {
                        if value_ty(*value) != Some(local.ty) {
                            push(
                                errors,
                                format!("LocalSet a {} recibe {:?}", local.ty, value_ty(*value)),
                                Some(inst.span),
                            );
                        }
                    }
                }
                InstKind::Bin { op, ty, lhs, rhs } => {
                    validate_bin(*op, *ty, *lhs, *rhs, &value_ty, inst.span, errors);
                }
                InstKind::Cmp { op, ty, lhs, rhs } => {
                    if !matches!(ty, Ty::Int | Ty::Float | Ty::Bool | Ty::Char) {
                        push(
                            errors,
                            format!("comparación sobre tipo no escalar {ty}"),
                            Some(inst.span),
                        );
                    }
                    if value_ty(*lhs) != Some(*ty) || value_ty(*rhs) != Some(*ty) {
                        push(
                            errors,
                            format!(
                                "comparación {} entre {:?} y {:?}, se esperaba {ty}",
                                op.name(),
                                value_ty(*lhs),
                                value_ty(*rhs)
                            ),
                            Some(inst.span),
                        );
                    }
                    if inst.dst.and_then(value_ty) != Some(Ty::Bool) {
                        push(
                            errors,
                            "el resultado de una comparación debe ser Bool".to_owned(),
                            Some(inst.span),
                        );
                    }
                }
                InstKind::Un { op, ty, value } => {
                    let expected = match op {
                        UnOp::Not => Ty::Bool,
                        UnOp::Neg => *ty,
                        UnOp::BitNot => Ty::Int,
                    };
                    if value_ty(*value) != Some(expected) {
                        push(
                            errors,
                            format!(
                                "unario {} espera {expected}, recibió {:?}",
                                op.name(),
                                value_ty(*value)
                            ),
                            Some(inst.span),
                        );
                    }
                    let result = if *op == UnOp::Not { Ty::Bool } else { *ty };
                    if inst.dst.and_then(value_ty) != Some(result) {
                        push(
                            errors,
                            format!("el resultado de {} debe ser {result}", op.name()),
                            Some(inst.span),
                        );
                    }
                }
                InstKind::Cast { from, to, value } => {
                    if value_ty(*value) != Some(*from) {
                        push(
                            errors,
                            format!(
                                "cast declara from={from} pero el valor es {:?}",
                                value_ty(*value)
                            ),
                            Some(inst.span),
                        );
                    }
                    if !matches!(
                        (*from, *to),
                        (Ty::Int, Ty::Float)
                            | (Ty::Float, Ty::Int)
                            | (Ty::Int, Ty::Bool)
                            | (Ty::Bool, Ty::Int)
                            | (Ty::Int, Ty::Char)
                            | (Ty::Char, Ty::Int)
                    ) {
                        push(
                            errors,
                            format!("cast no soportado: {from} -> {to}"),
                            Some(inst.span),
                        );
                    }
                    if inst.dst.and_then(value_ty) != Some(*to) {
                        push(
                            errors,
                            "el dst del cast no coincide con el tipo destino".to_owned(),
                            Some(inst.span),
                        );
                    }
                }
                InstKind::Call { callee, args, ret } => match signatures.get(callee.as_str()) {
                    None => push(
                        errors,
                        format!("llamada a símbolo desconocido '{callee}'"),
                        Some(inst.span),
                    ),
                    Some((params, expected_ret)) => {
                        if params.len() != args.len() {
                            push(
                                errors,
                                format!(
                                    "'{callee}' espera {} argumentos, recibió {}",
                                    params.len(),
                                    args.len()
                                ),
                                Some(inst.span),
                            );
                        }
                        for (index, (arg, param)) in args.iter().zip(params.iter()).enumerate() {
                            if value_ty(*arg) != Some(*param) {
                                push(
                                    errors,
                                    format!(
                                        "argumento {index} de '{callee}' es {:?}, se esperaba \
                                             {param}",
                                        value_ty(*arg)
                                    ),
                                    Some(inst.span),
                                );
                            }
                        }
                        if ret != expected_ret {
                            push(
                                errors,
                                format!(
                                    "la llamada a '{callee}' declara ret={ret} pero la firma \
                                         dice {expected_ret}"
                                ),
                                Some(inst.span),
                            );
                        }
                        let has_dst = inst.dst.is_some();
                        if (*expected_ret == Ty::Void) == has_dst {
                            push(
                                errors,
                                format!(
                                    "dst incompatible con el retorno {expected_ret} de \
                                         '{callee}'"
                                ),
                                Some(inst.span),
                            );
                        }
                    }
                },
            }
        }

        if let Some(terminator) = &block.terminator {
            match &terminator.kind {
                TermKind::Return(value) => match (function.ret, value) {
                    (Ty::Void, None) => {}
                    (Ty::Void, Some(_)) => push(
                        errors,
                        "return con valor en función Void".to_owned(),
                        Some(terminator.span),
                    ),
                    (ret, None) => push(
                        errors,
                        format!("return sin valor en función {ret}"),
                        Some(terminator.span),
                    ),
                    (ret, Some(value)) => {
                        if value_ty(*value) != Some(ret) {
                            push(
                                errors,
                                format!("return de {:?} en función {ret}", value_ty(*value)),
                                Some(terminator.span),
                            );
                        }
                    }
                },
                TermKind::Branch { cond, .. } => {
                    if value_ty(*cond) != Some(Ty::Bool) {
                        push(
                            errors,
                            format!(
                                "condición de branch es {:?}, se esperaba Bool",
                                value_ty(*cond)
                            ),
                            Some(terminator.span),
                        );
                    }
                }
                TermKind::Jump(_) | TermKind::Unreachable => {}
            }
        }
        let _ = block_id;
    }
}

fn validate_bin(
    op: BinOp,
    ty: Ty,
    lhs: ValueId,
    rhs: ValueId,
    value_ty: &impl Fn(ValueId) -> Option<Ty>,
    span: Span,
    errors: &mut Vec<CirError>,
) {
    let push = |errors: &mut Vec<CirError>, message: String| {
        errors.push(CirError::new(message).at(span));
    };

    if value_ty(lhs) != Some(ty) || value_ty(rhs) != Some(ty) {
        push(
            errors,
            format!(
                "{} espera operandos {ty}, recibió {:?} y {:?}",
                op.name(),
                value_ty(lhs),
                value_ty(rhs)
            ),
        );
    }

    let valid = match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem | BinOp::Pow => {
            ty.is_numeric()
        }
        BinOp::And | BinOp::Or | BinOp::Xor => matches!(ty, Ty::Int | Ty::Bool),
        BinOp::Shl | BinOp::Shr => ty == Ty::Int,
    };
    if !valid {
        push(
            errors,
            format!("operación {} no válida para {ty}", op.name()),
        );
    }
}

fn reachable_blocks(successors: &[Vec<BlockId>]) -> HashSet<BlockId> {
    let mut reachable = HashSet::new();
    let mut stack = vec![0u32];
    while let Some(block) = stack.pop() {
        if !reachable.insert(block) {
            continue;
        }
        if let Some(next) = successors.get(block as usize) {
            stack.extend(next.iter().copied());
        }
    }
    reachable
}

fn compute_dominators(
    successors: &[Vec<BlockId>],
    reachable: &HashSet<BlockId>,
) -> Vec<HashSet<BlockId>> {
    let mut predecessors: Vec<Vec<BlockId>> = vec![Vec::new(); successors.len()];
    for (block, next) in successors.iter().enumerate() {
        for target in next {
            if let Some(preds) = predecessors.get_mut(*target as usize) {
                preds.push(block as BlockId);
            }
        }
    }

    let all: HashSet<BlockId> = reachable.iter().copied().collect();
    let mut dominators = vec![HashSet::new(); successors.len()];
    for block in reachable {
        dominators[*block as usize] = if *block == 0 {
            let mut only_entry = HashSet::new();
            only_entry.insert(0);
            only_entry
        } else {
            all.clone()
        };
    }

    loop {
        let mut changed = false;
        for block in reachable {
            if *block == 0 {
                continue;
            }
            let preds: Vec<BlockId> = predecessors[*block as usize]
                .iter()
                .copied()
                .filter(|pred| reachable.contains(pred))
                .collect();
            let mut next = if preds.is_empty() {
                HashSet::new()
            } else {
                let mut intersection = dominators[preds[0] as usize].clone();
                for pred in &preds[1..] {
                    intersection.retain(|candidate| dominators[*pred as usize].contains(candidate));
                }
                intersection
            };
            next.insert(*block);
            if next != dominators[*block as usize] {
                dominators[*block as usize] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    dominators
}

fn inst_name(inst: &InstKind) -> &'static str {
    match inst {
        InstKind::Param(_) => "param",
        InstKind::Const(_) => "const",
        InstKind::LocalGet { .. } => "local.get",
        InstKind::LocalSet { .. } => "local.set",
        InstKind::Bin { .. } => "bin",
        InstKind::Cmp { .. } => "cmp",
        InstKind::Un { .. } => "un",
        InstKind::Cast { .. } => "cast",
        InstKind::Call { .. } => "call",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span() -> Span {
        Span::new(1, 1, 1, 1)
    }

    fn function_with(blocks: Vec<Block>, ret: Ty) -> Function {
        Function {
            name: "f".to_owned(),
            params: Vec::new(),
            ret,
            locals: Vec::new(),
            blocks,
            span: span(),
        }
    }

    fn ret_block(value: Option<ConstValue>) -> Block {
        let mut insts = Vec::new();
        let mut ret_value = None;
        if let Some(value) = value {
            insts.push(Inst {
                kind: InstKind::Const(value),
                dst: Some(0),
                span: span(),
            });
            ret_value = Some(0);
        }
        Block {
            label: "entry".to_owned(),
            insts,
            terminator: Some(Terminator {
                kind: TermKind::Return(ret_value),
                span: span(),
            }),
        }
    }

    #[test]
    fn accepts_a_minimal_function() {
        let module = Module {
            name: "m".to_owned(),
            functions: vec![function_with(
                vec![ret_block(Some(ConstValue::Int(42)))],
                Ty::Int,
            )],
            externs: Vec::new(),
        };
        assert_eq!(validate(&module), Ok(()));
    }

    #[test]
    fn rejects_missing_terminator() {
        let module = Module {
            name: "m".to_owned(),
            functions: vec![function_with(
                vec![Block {
                    label: "entry".to_owned(),
                    insts: Vec::new(),
                    terminator: None,
                }],
                Ty::Void,
            )],
            externs: Vec::new(),
        };
        let errors = validate(&module).expect_err("debe fallar");
        assert!(errors.iter().any(|e| e.message.contains("terminador")));
    }

    #[test]
    fn rejects_use_of_undefined_value() {
        let module = Module {
            name: "m".to_owned(),
            functions: vec![function_with(
                vec![Block {
                    label: "entry".to_owned(),
                    insts: Vec::new(),
                    terminator: Some(Terminator {
                        kind: TermKind::Return(Some(99)),
                        span: span(),
                    }),
                }],
                Ty::Int,
            )],
            externs: Vec::new(),
        };
        let errors = validate(&module).expect_err("debe fallar");
        assert!(errors.iter().any(|e| e.message.contains("sin definición")));
    }

    #[test]
    fn rejects_non_dominating_use() {
        // entry: branch cond -> then / else
        // then: const %0; jump end
        // else: jump end
        // end: return %0  (no domina)
        let module = Module {
            name: "m".to_owned(),
            functions: vec![function_with(
                vec![
                    Block {
                        label: "entry".to_owned(),
                        insts: vec![Inst {
                            kind: InstKind::Const(ConstValue::Bool(true)),
                            dst: Some(0),
                            span: span(),
                        }],
                        terminator: Some(Terminator {
                            kind: TermKind::Branch {
                                cond: 0,
                                then_block: 1,
                                else_block: 2,
                            },
                            span: span(),
                        }),
                    },
                    Block {
                        label: "then".to_owned(),
                        insts: vec![Inst {
                            kind: InstKind::Const(ConstValue::Int(1)),
                            dst: Some(1),
                            span: span(),
                        }],
                        terminator: Some(Terminator {
                            kind: TermKind::Jump(3),
                            span: span(),
                        }),
                    },
                    Block {
                        label: "else".to_owned(),
                        insts: Vec::new(),
                        terminator: Some(Terminator {
                            kind: TermKind::Jump(3),
                            span: span(),
                        }),
                    },
                    Block {
                        label: "end".to_owned(),
                        insts: Vec::new(),
                        terminator: Some(Terminator {
                            kind: TermKind::Return(Some(1)),
                            span: span(),
                        }),
                    },
                ],
                Ty::Int,
            )],
            externs: Vec::new(),
        };
        let errors = validate(&module).expect_err("debe fallar");
        assert!(errors.iter().any(|e| e.message.contains("no domina")));
    }

    #[test]
    fn rejects_call_with_wrong_arity() {
        let module = Module {
            name: "m".to_owned(),
            functions: vec![function_with(
                vec![Block {
                    label: "entry".to_owned(),
                    insts: vec![Inst {
                        kind: InstKind::Call {
                            callee: "cls_rt_print_i64".to_owned(),
                            args: Vec::new(),
                            ret: Ty::Void,
                        },
                        dst: None,
                        span: span(),
                    }],
                    terminator: Some(Terminator {
                        kind: TermKind::Return(None),
                        span: span(),
                    }),
                }],
                Ty::Void,
            )],
            externs: vec![Extern {
                name: "cls_rt_print_i64".to_owned(),
                params: vec![Ty::Int],
                ret: Ty::Void,
            }],
        };
        let errors = validate(&module).expect_err("debe fallar");
        assert!(errors.iter().any(|e| e.message.contains("argumentos")));
    }

    #[test]
    fn rejects_return_type_mismatch() {
        let module = Module {
            name: "m".to_owned(),
            functions: vec![function_with(
                vec![ret_block(Some(ConstValue::Float(0.0f64.to_bits())))],
                Ty::Int,
            )],
            externs: Vec::new(),
        };
        let errors = validate(&module).expect_err("debe fallar");
        assert!(errors.iter().any(|e| e.message.contains("return de")));
    }
}
