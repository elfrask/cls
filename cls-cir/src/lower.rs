//! Lowering AST tipado de CLS al CIR.
//!
//! Esta fase cubre el **subset escalar**: `Int`, `Float`, `Bool`, `Char`,
//! locales, funciones, `if`/`elif`/`else`, `while`, `loop`, `for`, `switch`,
//! `with`, `return`, `break`, `continue`, operadores aritméticos/lógicos/bit a
//! bit, comparaciones, asignaciones, ternario/`if`-expresión y `print`.
//!
//! Quedan fuera (con error explícito y span): strings, arrays, records, clases,
//! enums, `match`, closures, FFI, excepciones, `for each`, CMX y globals
//! mutables. Cada error indica la fase que lo implementará.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use cls_core::error::Span;
use cls_core::frontend::ast::Module as AstModule;
use cls_core::frontend::ast::*;
use cls_core::frontend::token::Operator;
use cls_core::middleware::typeck::expr_span;
use cls_core::middleware::types::{LitVal, Type};

use crate::ir::{
    BinOp, Block as CirBlock, BlockId, CmpOp, ConstValue, Extern, Function, Inst, InstKind, Local,
    LocalId, Module, Param, TermKind, Terminator, Ty, UnOp, ValueId,
};

/// Error de lowering con ubicación y, opcionalmente, una nota accionable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LowerError {
    pub message: String,
    pub span: Option<Span>,
    pub note: Option<String>,
}

impl LowerError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            span: None,
            note: None,
        }
    }

    pub fn at(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span: Some(span),
            note: None,
        }
    }

    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

impl fmt::Display for LowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LowerError {}

/// Opciones del lowering.
#[derive(Debug, Clone)]
pub struct LowerOptions {
    /// Exige `function main(args: String[]) -> int`.
    pub require_main: bool,
    /// Nombre lógico del módulo CIR.
    pub module_name: String,
}

impl Default for LowerOptions {
    fn default() -> Self {
        Self {
            require_main: true,
            module_name: "module".to_owned(),
        }
    }
}

/// Baja un `Module` CLS ya aplanado y tipado a CIR.
pub fn lower_module(
    ast: &AstModule,
    types: &HashMap<Span, Type>,
    target: &Target,
    options: &LowerOptions,
) -> Result<Module, LowerError> {
    let mut collector = Collector::default();
    collector.collect(&ast.statements, "", target)?;

    if options.require_main {
        let main = collector
            .functions
            .iter()
            .find(|function| function.name == "main")
            .ok_or_else(|| {
                LowerError::new("AOT F2 requiere `function main(args: String[]) -> int`")
                    .with_note("el nodo desktop usa `main` como entrypoint")
            })?;
        if main.params.len() != 1 || !main.params_opaque[0] || main.ret != Ty::Int {
            return Err(LowerError::at(
                "la firma de `main` debe ser `(args: String[]) -> int` en AOT F2",
                main.decl.span,
            ));
        }
    }

    let mut signatures = HashMap::new();
    for function in &collector.functions {
        signatures.insert(
            function.name.clone(),
            FnSig {
                params: function.params.clone(),
                ret: function.ret,
                has_defaults: function.has_defaults,
            },
        );
    }

    let mut externs: BTreeMap<String, Extern> = BTreeMap::new();
    let mut functions = Vec::with_capacity(collector.functions.len());
    for info in &collector.functions {
        let mut builder = FuncLower::new(
            info,
            types,
            &signatures,
            &collector.globals,
            &collector.mutable_globals,
            &collector.native_fns,
            target,
            &mut externs,
        )?;
        builder.lower_statements(&info.decl.body.statements, true)?;
        functions.push(builder.finish());
    }

    let module = Module {
        name: options.module_name.clone(),
        functions,
        externs: externs.into_values().collect(),
    };

    if let Err(errors) = crate::ir::validate(&module) {
        let message = errors
            .iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(LowerError::new(format!(
            "el CIR generado no pasó el verificador: {message}"
        )));
    }

    Ok(module)
}

#[derive(Clone)]
struct FnSig {
    params: Vec<Ty>,
    ret: Ty,
    has_defaults: bool,
}

struct FnInfo<'a> {
    name: String,
    namespace: String,
    decl: &'a FunctionDecl,
    params: Vec<Ty>,
    params_opaque: Vec<bool>,
    ret: Ty,
    has_defaults: bool,
}

#[derive(Default)]
struct Collector<'a> {
    functions: Vec<FnInfo<'a>>,
    globals: HashMap<String, (Ty, ConstValue)>,
    mutable_globals: HashSet<String>,
    native_fns: HashSet<String>,
}

impl<'a> Collector<'a> {
    fn collect(
        &mut self,
        statements: &'a [Statement],
        namespace: &str,
        target: &Target,
    ) -> Result<(), LowerError> {
        for statement in statements {
            match statement {
                Statement::FunctionDecl(decl) => {
                    let name = join_ns(namespace, &decl.name);
                    if decl.native.is_some() {
                        self.native_fns.insert(name);
                        continue;
                    }
                    if let Some(previous) =
                        self.functions.iter().find(|function| function.name == name)
                    {
                        return Err(LowerError::at(
                            format!("función '{}' declarada dos veces", name),
                            previous.decl.span,
                        ));
                    }
                    let is_main = name == "main";
                    let (params, params_opaque, ret) =
                        function_signature(decl, is_main).map_err(|mut error| {
                            if error.span.is_none() {
                                error.span = Some(decl.span);
                            }
                            error
                        })?;
                    let has_defaults = decl
                        .params
                        .iter()
                        .any(|param| param.default_value.is_some());
                    self.functions.push(FnInfo {
                        name,
                        namespace: namespace.to_owned(),
                        decl,
                        params,
                        params_opaque,
                        ret,
                        has_defaults,
                    });
                }
                Statement::ConstDecl(decl) => {
                    let name = join_ns(namespace, &decl.name);
                    if let Some(value) = &decl.value {
                        if let Some(constant) = scalar_const(value) {
                            self.globals.insert(name, constant);
                        }
                    }
                }
                Statement::VarDecl(decl) => {
                    self.mutable_globals.insert(join_ns(namespace, &decl.name));
                }
                Statement::When(when) => {
                    if let Some(branch) = when
                        .branches
                        .iter()
                        .find(|branch| target.matches(&branch.cond))
                    {
                        self.collect(&branch.block.statements, namespace, target)?;
                    }
                }
                Statement::ModuleDecl(module) => {
                    let nested = join_ns(namespace, &module.name);
                    self.collect(&module.body, &nested, target)?;
                }
                Statement::NamespaceDecl(module) => {
                    let nested = join_ns(namespace, &module.name);
                    self.collect(&module.body, &nested, target)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn join_ns(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_owned()
    } else {
        format!("{namespace}::{name}")
    }
}

fn function_signature(
    decl: &FunctionDecl,
    is_main: bool,
) -> Result<(Vec<Ty>, Vec<bool>, Ty), LowerError> {
    if !decl.type_params.is_empty() {
        return Err(LowerError::at(
            format!(
                "AOT F2 no soporta funciones genéricas ('{}'); quedan para F4c",
                decl.name
            ),
            decl.span,
        ));
    }
    let mut params = Vec::with_capacity(decl.params.len());
    let mut opaque = Vec::with_capacity(decl.params.len());
    for (index, param) in decl.params.iter().enumerate() {
        let annotation = param.type_ann.as_ref().ok_or_else(|| {
            LowerError::at(
                format!(
                    "el parámetro '{}' de '{}' no tiene anotación de tipo (requerido por AOT)",
                    param.name, decl.name
                ),
                param.span,
            )
        })?;
        let ty = ty_from_annotation(annotation);
        match ty {
            Some(ty) if ty != Ty::Void => {
                params.push(ty);
                opaque.push(false);
            }
            _ if is_main && index == 0 && is_string_array(annotation) => {
                // ABI del entrypoint: el handle de args viaja como i64, pero
                // F2 no puede leerlo (strings = F4a).
                params.push(Ty::Int);
                opaque.push(true);
            }
            _ => {
                return Err(LowerError::at(
                    format!(
                        "AOT F2 sólo soporta parámetros escalares (Int/Float/Bool/Char); \
                         '{}' de '{}' no lo es",
                        param.name, decl.name
                    ),
                    annotation.span,
                )
                .with_note("strings, arrays, records y clases llegan en F4"))
            }
        }
    }
    let ret = match &decl.return_type {
        Some(annotation) => ty_from_annotation(annotation).ok_or_else(|| {
            LowerError::at(
                format!(
                    "AOT F2 sólo soporta retornos escalares (Int/Float/Bool/Char/Void); \
                     el de '{}' no lo es",
                    decl.name
                ),
                annotation.span,
            )
            .with_note("strings, arrays, records y clases llegan en F4")
        })?,
        None => Ty::Void,
    };
    if is_main && ret != Ty::Int {
        return Err(LowerError::at(
            "`main` debe declarar `-> int` en AOT F2",
            decl.span,
        ));
    }
    Ok((params, opaque, ret))
}

fn is_string_array(annotation: &TypeAnnotation) -> bool {
    match &annotation.kind {
        TypeKind::Array(inner) => match &inner.kind {
            TypeKind::String => true,
            TypeKind::Named(name, _) => matches!(name.as_str(), "String" | "string" | "str"),
            _ => false,
        },
        _ => false,
    }
}

fn ty_from_annotation(annotation: &TypeAnnotation) -> Option<Ty> {
    match &annotation.kind {
        TypeKind::Int | TypeKind::I8 | TypeKind::I16 | TypeKind::I32 | TypeKind::I64 => {
            Some(Ty::Int)
        }
        TypeKind::Float | TypeKind::F32 | TypeKind::F64 => Some(Ty::Float),
        TypeKind::Bool => Some(Ty::Bool),
        TypeKind::Char => Some(Ty::Char),
        TypeKind::Void | TypeKind::Empty => Some(Ty::Void),
        TypeKind::Literal(literal) => ty_from_literal_kind(literal),
        TypeKind::Phantom(inner) => ty_from_annotation(inner),
        TypeKind::Named(name, _) => ty_from_name(name),
        _ => None,
    }
}

fn ty_from_literal_kind(literal: &LiteralKind) -> Option<Ty> {
    match literal {
        LiteralKind::Int(_) => Some(Ty::Int),
        LiteralKind::Float(_) => Some(Ty::Float),
        LiteralKind::Bool(_) => Some(Ty::Bool),
        LiteralKind::Char(_) => Some(Ty::Char),
        LiteralKind::Null => Some(Ty::Int),
        LiteralKind::String(_) | LiteralKind::Unknown => None,
    }
}

fn ty_from_name(name: &str) -> Option<Ty> {
    match name {
        "Int" | "int" | "i8" | "i16" | "i32" | "i64" | "integer" => Some(Ty::Int),
        "Float" | "float" | "f32" | "f64" | "double" => Some(Ty::Float),
        "Bool" | "bool" | "Boolean" | "boolean" => Some(Ty::Bool),
        "Char" | "char" => Some(Ty::Char),
        "Void" | "void" | "Empty" | "empty" => Some(Ty::Void),
        _ => None,
    }
}

fn ty_from_cls(ty: &Type) -> Option<Ty> {
    match ty {
        Type::Int | Type::I8 | Type::I16 | Type::I32 | Type::I64 => Some(Ty::Int),
        Type::Float | Type::F32 | Type::F64 => Some(Ty::Float),
        Type::Bool => Some(Ty::Bool),
        Type::Char => Some(Ty::Char),
        Type::Void | Type::Empty => Some(Ty::Void),
        Type::Null => Some(Ty::Int),
        Type::Literal(value) => match value {
            LitVal::Int(_) => Some(Ty::Int),
            LitVal::Float(_) => Some(Ty::Float),
            LitVal::Bool(_) => Some(Ty::Bool),
            LitVal::Str(_) => None,
        },
        Type::Named(name, _) => ty_from_name(name),
        _ => None,
    }
}

fn scalar_const(expression: &Expression) -> Option<(Ty, ConstValue)> {
    let Expression::Literal(literal) = expression else {
        return None;
    };
    let value = literal_const(&literal.kind)?;
    Some((value.ty(), value))
}

fn literal_const(kind: &LiteralKind) -> Option<ConstValue> {
    match kind {
        LiteralKind::Int(value) => Some(ConstValue::Int(*value)),
        LiteralKind::Float(value) => Some(ConstValue::float(*value)),
        LiteralKind::Bool(value) => Some(ConstValue::Bool(*value)),
        LiteralKind::Char(value) => Some(ConstValue::Char(*value as u32)),
        LiteralKind::Null => Some(ConstValue::Int(0)),
        LiteralKind::String(_) | LiteralKind::Unknown => None,
    }
}

#[derive(Clone, Copy)]
struct Value {
    id: ValueId,
    ty: Ty,
}

#[derive(Clone, Copy)]
struct ArrowTarget {
    local: LocalId,
    done: BlockId,
    ty: Ty,
}

struct FuncLower<'a> {
    types: &'a HashMap<Span, Type>,
    signatures: &'a HashMap<String, FnSig>,
    externs: &'a mut BTreeMap<String, Extern>,
    globals: &'a HashMap<String, (Ty, ConstValue)>,
    mutable_globals: &'a HashSet<String>,
    native_fns: &'a HashSet<String>,
    target: &'a Target,
    namespace: String,
    function: Function,
    scopes: Vec<HashMap<String, LocalId>>,
    current: BlockId,
    break_stack: Vec<BlockId>,
    continue_stack: Vec<BlockId>,
    arrow_stack: Vec<ArrowTarget>,
    next_value: ValueId,
}

impl<'a> FuncLower<'a> {
    fn new(
        info: &FnInfo<'a>,
        types: &'a HashMap<Span, Type>,
        signatures: &'a HashMap<String, FnSig>,
        globals: &'a HashMap<String, (Ty, ConstValue)>,
        mutable_globals: &'a HashSet<String>,
        native_fns: &'a HashSet<String>,
        target: &'a Target,
        externs: &'a mut BTreeMap<String, Extern>,
    ) -> Result<Self, LowerError> {
        let mut function = Function {
            name: info.name.clone(),
            params: Vec::with_capacity(info.params.len()),
            ret: info.ret,
            locals: Vec::with_capacity(info.params.len()),
            blocks: vec![CirBlock {
                label: "entry".to_owned(),
                insts: Vec::new(),
                terminator: None,
            }],
            span: info.decl.span,
        };

        for (index, param) in info.decl.params.iter().enumerate() {
            let local = function.locals.len() as LocalId;
            function.locals.push(Local {
                name: Some(param.name.clone()),
                ty: info.params[index],
                opaque: info.params_opaque[index],
            });
            function.params.push(Param {
                name: param.name.clone(),
                ty: info.params[index],
                local,
            });
        }

        let mut builder = Self {
            types,
            signatures,
            externs,
            globals,
            mutable_globals,
            native_fns,
            target,
            namespace: info.namespace.clone(),
            function,
            scopes: vec![HashMap::new()],
            current: 0,
            break_stack: Vec::new(),
            continue_stack: Vec::new(),
            arrow_stack: Vec::new(),
            next_value: 0,
        };

        let params = builder.function.params.clone();
        for (index, param) in params.iter().enumerate() {
            let value = builder.emit_value(InstKind::Param(index), param.ty, info.decl.span);
            builder.emit_set(param.local, value, info.decl.span);
            builder
                .scopes
                .last_mut()
                .expect("scope")
                .insert(param.name.clone(), param.local);
        }

        Ok(builder)
    }

    fn finish(mut self) -> Function {
        for index in 0..self.function.blocks.len() {
            if self.function.blocks[index].terminator.is_some() {
                continue;
            }
            let block = index as BlockId;
            let span = self.function.span;
            if block == self.current {
                // Paridad con el JIT: caer al final de una función no-void
                // devuelve el valor cero (nunca se ejecuta en los casos de
                // `while (true) { return ... }`, pero mantiene el objeto válido).
                let kind = if self.function.ret == Ty::Void {
                    TermKind::Return(None)
                } else {
                    let zero = const_inst(self.function.ret).expect("tipo con cero");
                    let value = self.emit_value(InstKind::Const(zero), self.function.ret, span);
                    TermKind::Return(Some(value))
                };
                self.set_terminator_in(block, kind, span);
            } else {
                self.set_terminator_in(block, TermKind::Unreachable, span);
            }
        }
        self.function
    }

    // == Bloques, valores y locales =====================================

    fn new_block(&mut self, hint: &str) -> BlockId {
        let id = self.function.blocks.len() as BlockId;
        self.function.blocks.push(CirBlock {
            label: format!("{hint}.{id}"),
            insts: Vec::new(),
            terminator: None,
        });
        id
    }

    fn switch_to(&mut self, block: BlockId) {
        self.current = block;
    }

    fn terminated(&self) -> bool {
        self.function.blocks[self.current as usize]
            .terminator
            .is_some()
    }

    fn set_terminator(&mut self, kind: TermKind, span: Span) {
        self.set_terminator_in(self.current, kind, span);
    }

    fn set_terminator_in(&mut self, block: BlockId, kind: TermKind, span: Span) {
        let block = &mut self.function.blocks[block as usize];
        debug_assert!(block.terminator.is_none(), "bloque ya terminado");
        block.terminator = Some(Terminator { kind, span });
    }

    fn emit_value(&mut self, kind: InstKind, ty: Ty, span: Span) -> ValueId {
        debug_assert!(ty != Ty::Void, "emit_value con Void");
        let dst = self.next_value;
        self.next_value += 1;
        self.function.blocks[self.current as usize]
            .insts
            .push(Inst {
                kind,
                dst: Some(dst),
                span,
            });
        dst
    }

    fn emit_void(&mut self, kind: InstKind, span: Span) {
        self.function.blocks[self.current as usize]
            .insts
            .push(Inst {
                kind,
                dst: None,
                span,
            });
    }

    fn new_local(&mut self, name: Option<String>, ty: Ty, opaque: bool) -> LocalId {
        let id = self.function.locals.len() as LocalId;
        self.function.locals.push(Local { name, ty, opaque });
        id
    }

    fn emit_set(&mut self, local: LocalId, value: ValueId, span: Span) {
        self.emit_void(InstKind::LocalSet { local, value }, span);
    }

    fn emit_get(&mut self, local: LocalId, ty: Ty, span: Span) -> Value {
        Value {
            id: self.emit_value(InstKind::LocalGet { local }, ty, span),
            ty,
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn declare(&mut self, name: &str, local: LocalId) {
        self.scopes
            .last_mut()
            .expect("scope")
            .insert(name.to_owned(), local);
    }

    fn lookup(&self, name: &str) -> Option<LocalId> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
    }

    fn lookup_global(&self, name: &str) -> Option<&(Ty, ConstValue)> {
        let qualified = join_ns(&self.namespace, name);
        self.globals
            .get(&qualified)
            .or_else(|| self.globals.get(name))
    }

    // == Sentencias =====================================================

    fn lower_statements(
        &mut self,
        statements: &[Statement],
        scoped: bool,
    ) -> Result<(), LowerError> {
        if scoped {
            self.push_scope();
        }
        for statement in statements {
            if self.terminated() {
                break;
            }
            self.lower_statement(statement)?;
        }
        if scoped {
            self.pop_scope();
        }
        Ok(())
    }

    fn lower_statement(&mut self, statement: &Statement) -> Result<(), LowerError> {
        match statement {
            Statement::VarDecl(decl) | Statement::ConstDecl(decl) => self.lower_var_decl(decl),
            Statement::If(if_statement) => self.lower_if(if_statement),
            Statement::While(while_statement) => self.lower_while(while_statement),
            Statement::Loop(block) => self.lower_loop(block),
            Statement::For(for_statement) => self.lower_for(for_statement),
            Statement::Switch(switch) => self.lower_switch(switch),
            Statement::With(with) => self.lower_with(with),
            Statement::Return(expression) => self.lower_return(expression.as_ref()),
            Statement::Break(span) => {
                let target = self
                    .break_stack
                    .last()
                    .copied()
                    .ok_or_else(|| LowerError::at("`break` fuera de un loop", *span))?;
                self.set_terminator(TermKind::Jump(target), *span);
                Ok(())
            }
            Statement::Continue(span) => {
                let target = self
                    .continue_stack
                    .last()
                    .copied()
                    .ok_or_else(|| LowerError::at("`continue` fuera de un loop", *span))?;
                self.set_terminator(TermKind::Jump(target), *span);
                Ok(())
            }
            Statement::ArrowReturn(arrow) => self.lower_arrow_return(arrow),
            Statement::When(when) => {
                if let Some(branch) = when
                    .branches
                    .iter()
                    .find(|branch| self.matches_target(&branch.cond))
                {
                    self.lower_statements(&branch.block.statements, true)?;
                }
                Ok(())
            }
            Statement::Expression(expression) => {
                self.lower_expr(expression)?;
                Ok(())
            }
            Statement::Import(_)
            | Statement::FromImport(_)
            | Statement::ExportList(_)
            | Statement::Config(_)
            | Statement::Meta(_) => Ok(()),
            Statement::FunctionDecl(function) => Err(LowerError::at(
                format!(
                    "AOT F2 no soporta funciones anidadas ('{}'); movela al scope de módulo",
                    function.name
                ),
                function.span,
            )),
            Statement::ForEach(foreach) => Err(LowerError::at(
                "AOT F2 no soporta `for each`; llega en F4a junto con arrays/iteradores",
                foreach.span,
            )),
            Statement::Try(try_statement) => Err(LowerError::at(
                "AOT F2 no soporta `try/catch/finally`; las excepciones llegan en F4c",
                try_statement.span,
            )),
            Statement::ClassDecl(class) => Err(LowerError::at(
                "AOT F2 no soporta clases; el codegen de clases/vtables llega en F4c",
                class.span,
            )),
            Statement::StructureDecl(structure) => Err(LowerError::at(
                "AOT F2 no soporta `structure`; el layout C llega en F4a/F4b",
                structure.span,
            )),
            Statement::EnumDecl(enumeration) => Err(LowerError::at(
                "AOT F2 no soporta `enum`; llega en F4c",
                enumeration.span,
            )),
            Statement::InterfaceDecl(interface) => Err(LowerError::at(
                "AOT F2 no soporta interfaces en tiempo de ejecución (son compile-time)",
                interface.span,
            )),
            Statement::TypeAlias(alias) => Err(LowerError::at(
                "AOT F2 no soporta alias de tipo en el cuerpo de una función",
                alias.span,
            )),
            Statement::ModuleDecl(module) => Err(LowerError::at(
                "AOT F2 no soporta módulos anidados en el cuerpo de una función",
                module.span,
            )),
            Statement::NamespaceDecl(namespace) => Err(LowerError::at(
                "AOT F2 no soporta namespaces anidados en el cuerpo de una función",
                namespace.span,
            )),
            Statement::DestructureLet(destructure) => Err(LowerError::at(
                "AOT F2 no soporta destructuring; llega en F4c",
                destructure.span,
            )),
            Statement::DestructureClass(destructure) => Err(LowerError::at(
                "AOT F2 no soporta destructuring de clases; llega en F4c",
                destructure.span,
            )),
            Statement::Cmx(cmx) => Err(LowerError::at(
                "AOT F2 no soporta CMX; llega en F4b",
                cmx.span,
            )),
        }
    }

    fn matches_target(&self, condition: &TargetCond) -> bool {
        self.target.matches(condition)
    }

    fn lower_var_decl(&mut self, decl: &VarDecl) -> Result<(), LowerError> {
        let initial = match &decl.value {
            Some(expression) => Some(self.lower_expr_value(expression)?),
            None => None,
        };
        let ty = if let Some(annotation) = &decl.type_ann {
            ty_from_annotation(annotation).ok_or_else(|| {
                LowerError::at(
                    format!(
                        "AOT F2 sólo soporta variables escalares; '{}' no lo es",
                        decl.name
                    ),
                    annotation.span,
                )
                .with_note("strings, arrays, records y clases llegan en F4")
            })?
        } else if let Some(value) = initial {
            value.ty
        } else {
            return Err(LowerError::at(
                format!(
                    "la variable '{}' necesita anotación de tipo o inicializador",
                    decl.name
                ),
                decl.span,
            ));
        };
        if ty == Ty::Void {
            return Err(LowerError::at(
                format!("la variable '{}' no puede ser Void", decl.name),
                decl.span,
            ));
        }
        let local = self.new_local(Some(decl.name.clone()), ty, false);
        self.declare(&decl.name, local);
        let value = match initial {
            Some(value) => self.coerce(value, ty, decl.span)?,
            None => {
                let zero = const_inst(ty).expect("tipo con cero");
                Value {
                    id: self.emit_value(InstKind::Const(zero), ty, decl.span),
                    ty,
                }
            }
        };
        self.emit_set(local, value.id, decl.span);
        Ok(())
    }

    fn lower_if(&mut self, if_statement: &IfStatement) -> Result<(), LowerError> {
        self.lower_if_parts(
            &if_statement.condition,
            &if_statement.then_block,
            &if_statement.elif_branches,
            if_statement.else_block.as_ref(),
            if_statement.span,
        )
    }

    fn lower_if_parts(
        &mut self,
        condition: &Expression,
        then_block: &Block,
        elif_branches: &[ElifBranch],
        else_block: Option<&Block>,
        span: Span,
    ) -> Result<(), LowerError> {
        let cond = self.lower_condition(condition)?;
        let then_bb = self.new_block("if.then");
        let else_bb = self.new_block("if.else");
        let merge_bb = self.new_block("if.end");
        self.set_terminator(
            TermKind::Branch {
                cond: cond.id,
                then_block: then_bb,
                else_block: else_bb,
            },
            span,
        );

        self.switch_to(then_bb);
        self.lower_statements(&then_block.statements, true)?;
        if !self.terminated() {
            self.set_terminator(TermKind::Jump(merge_bb), then_block.span);
        }

        self.switch_to(else_bb);
        if let Some(first) = elif_branches.first() {
            self.lower_if_parts(
                &first.condition,
                &first.block,
                &elif_branches[1..],
                else_block,
                first.span,
            )?;
            if !self.terminated() {
                self.set_terminator(TermKind::Jump(merge_bb), first.span);
            }
        } else if let Some(else_block) = else_block {
            self.lower_statements(&else_block.statements, true)?;
            if !self.terminated() {
                self.set_terminator(TermKind::Jump(merge_bb), else_block.span);
            }
        } else {
            self.set_terminator(TermKind::Jump(merge_bb), span);
        }

        self.switch_to(merge_bb);
        Ok(())
    }

    fn lower_while(&mut self, while_statement: &WhileStatement) -> Result<(), LowerError> {
        let condition_bb = self.new_block("while.cond");
        let body_bb = self.new_block("while.body");
        let exit_bb = self.new_block("while.end");
        self.set_terminator(TermKind::Jump(condition_bb), while_statement.span);

        self.switch_to(condition_bb);
        let cond = self.lower_condition(&while_statement.condition)?;
        self.set_terminator(
            TermKind::Branch {
                cond: cond.id,
                then_block: body_bb,
                else_block: exit_bb,
            },
            expr_span(&while_statement.condition),
        );

        self.break_stack.push(exit_bb);
        self.continue_stack.push(condition_bb);
        self.switch_to(body_bb);
        self.lower_statements(&while_statement.block.statements, true)?;
        if !self.terminated() {
            self.set_terminator(TermKind::Jump(condition_bb), while_statement.block.span);
        }
        self.break_stack.pop();
        self.continue_stack.pop();

        self.switch_to(exit_bb);
        Ok(())
    }

    fn lower_loop(&mut self, block: &Block) -> Result<(), LowerError> {
        let body_bb = self.new_block("loop.body");
        let exit_bb = self.new_block("loop.end");
        self.set_terminator(TermKind::Jump(body_bb), block.span);

        self.break_stack.push(exit_bb);
        self.continue_stack.push(body_bb);
        self.switch_to(body_bb);
        self.lower_statements(&block.statements, true)?;
        if !self.terminated() {
            self.set_terminator(TermKind::Jump(body_bb), block.span);
        }
        self.break_stack.pop();
        self.continue_stack.pop();

        self.switch_to(exit_bb);
        Ok(())
    }

    fn lower_for(&mut self, for_statement: &ForStatement) -> Result<(), LowerError> {
        self.push_scope();
        if let Some(init) = &for_statement.init {
            self.lower_statement(init)?;
            if self.terminated() {
                // `for (return ...; ...)` / `for (break; ...)`: el init ya
                // cortó el flujo; no se emite el loop.
                let exit_bb = self.new_block("for.end");
                self.switch_to(exit_bb);
                self.pop_scope();
                return Ok(());
            }
        }

        let condition_bb = self.new_block("for.cond");
        let body_bb = self.new_block("for.body");
        let update_bb = self.new_block("for.update");
        let exit_bb = self.new_block("for.end");
        self.set_terminator(TermKind::Jump(condition_bb), for_statement.span);

        self.switch_to(condition_bb);
        if let Some(condition) = &for_statement.condition {
            let cond = self.lower_condition(condition)?;
            self.set_terminator(
                TermKind::Branch {
                    cond: cond.id,
                    then_block: body_bb,
                    else_block: exit_bb,
                },
                for_statement.span,
            );
        } else {
            self.set_terminator(TermKind::Jump(body_bb), for_statement.span);
        }

        self.break_stack.push(exit_bb);
        self.continue_stack.push(update_bb);
        self.switch_to(body_bb);
        self.lower_statements(&for_statement.block.statements, true)?;
        if !self.terminated() {
            self.set_terminator(TermKind::Jump(update_bb), for_statement.block.span);
        }
        self.break_stack.pop();
        self.continue_stack.pop();

        self.switch_to(update_bb);
        if let Some(update) = &for_statement.update {
            self.lower_expr(update)?;
        }
        self.set_terminator(TermKind::Jump(condition_bb), for_statement.span);

        self.switch_to(exit_bb);
        self.pop_scope();
        Ok(())
    }

    fn lower_switch(&mut self, switch: &SwitchStatement) -> Result<(), LowerError> {
        let scrutinee = self.lower_expr_value(&switch.value)?;
        let value_local = self.new_local(None, scrutinee.ty, false);
        self.emit_set(value_local, scrutinee.id, switch.span);

        let done_bb = self.new_block("switch.end");
        let mut next_test = self.current;

        for case in &switch.cases {
            if matches!(case.pattern, CasePattern::Default) {
                continue;
            }
            let case_bb = self.new_block("switch.case");
            let miss_bb = self.new_block("switch.next");
            self.switch_to(next_test);

            let current = self.emit_get(value_local, scrutinee.ty, case.span);
            let pattern = match &case.pattern {
                CasePattern::Literal(literal) => {
                    let constant = literal_const(&literal.kind).ok_or_else(|| {
                        LowerError::at(
                            "AOT F2 no soporta patrones `case` con strings/valores dinámicos",
                            literal.span,
                        )
                    })?;
                    Value {
                        id: self.emit_value(InstKind::Const(constant), constant.ty(), literal.span),
                        ty: constant.ty(),
                    }
                }
                CasePattern::Identifier(name) => {
                    if let Some(local) = self.lookup(name) {
                        let ty = self.function.local(local).expect("local").ty;
                        self.emit_get(local, ty, case.span)
                    } else if let Some((ty, constant)) = self.lookup_global(name).copied() {
                        Value {
                            id: self.emit_value(InstKind::Const(constant), ty, case.span),
                            ty,
                        }
                    } else {
                        return Err(LowerError::at(
                            format!("`case {name}` usa una variable no declarada"),
                            case.span,
                        ));
                    }
                }
                CasePattern::Default => unreachable!(),
            };
            if current.ty != pattern.ty {
                return Err(LowerError::at(
                    format!(
                        "`switch` compara {} contra un `case` {}; AOT F2 requiere el mismo tipo",
                        current.ty, pattern.ty
                    ),
                    case.span,
                ));
            }
            let matched = Value {
                id: self.emit_value(
                    InstKind::Cmp {
                        op: CmpOp::Eq,
                        ty: current.ty,
                        lhs: current.id,
                        rhs: pattern.id,
                    },
                    Ty::Bool,
                    case.span,
                ),
                ty: Ty::Bool,
            };
            self.set_terminator(
                TermKind::Branch {
                    cond: matched.id,
                    then_block: case_bb,
                    else_block: miss_bb,
                },
                case.span,
            );

            self.switch_to(case_bb);
            self.lower_statements(&case.block.statements, true)?;
            if !self.terminated() {
                self.set_terminator(TermKind::Jump(done_bb), case.block.span);
            }
            next_test = miss_bb;
        }

        self.switch_to(next_test);
        if let Some(default) = &switch.default {
            self.lower_statements(&default.statements, true)?;
            if !self.terminated() {
                self.set_terminator(TermKind::Jump(done_bb), default.span);
            }
        } else {
            self.set_terminator(TermKind::Jump(done_bb), switch.span);
        }

        self.switch_to(done_bb);
        Ok(())
    }

    fn lower_with(&mut self, with: &WithStatement) -> Result<(), LowerError> {
        let value = self.lower_expr_value(&with.value)?;
        let local = self.new_local(Some(with.name.clone()), value.ty, false);
        self.emit_set(local, value.id, with.span);
        self.push_scope();
        self.declare(&with.name, local);
        self.lower_statements(&with.block.statements, false)?;
        self.pop_scope();
        Ok(())
    }

    fn lower_return(&mut self, expression: Option<&Expression>) -> Result<(), LowerError> {
        let ret = self.function.ret;
        let span = expression
            .map(expr_span)
            .unwrap_or_else(|| self.function.span);
        match (ret, expression) {
            (Ty::Void, None) => {
                self.set_terminator(TermKind::Return(None), span);
                Ok(())
            }
            (Ty::Void, Some(_)) => Err(LowerError::at(
                "esta función devuelve Void: `return` no lleva valor",
                span,
            )),
            (expected, None) => Err(LowerError::at(
                format!("esta función devuelve {expected}: `return` necesita un valor"),
                span,
            )),
            (expected, Some(expression)) => {
                let value = self.lower_expr_value(expression)?;
                let value = self.coerce(value, expected, span)?;
                self.set_terminator(TermKind::Return(Some(value.id)), span);
                Ok(())
            }
        }
    }

    fn lower_arrow_return(&mut self, arrow: &ArrowReturn) -> Result<(), LowerError> {
        if arrow.is_match {
            return Err(LowerError::at(
                "AOT F2 no soporta `match <-`; `match` llega en F4c",
                arrow.span,
            ));
        }
        if arrow.stars == 0 {
            return Err(LowerError::at(
                "`<-` sin `*` no es un arrow-return válido",
                arrow.span,
            ));
        }
        let index = self
            .arrow_stack
            .len()
            .checked_sub(arrow.stars)
            .ok_or_else(|| {
                LowerError::at(
                    format!(
                        "`{}<-` sin un `if`-expresión envolvente",
                        "*".repeat(arrow.stars)
                    ),
                    arrow.span,
                )
            })?;
        let target = self.arrow_stack[index];
        let value = self.lower_expr_value(&arrow.value)?;
        let value = self.coerce(value, target.ty, arrow.span)?;
        self.emit_set(target.local, value.id, arrow.span);
        self.set_terminator(TermKind::Jump(target.done), arrow.span);
        Ok(())
    }

    // == Expresiones ====================================================

    fn lower_expr(&mut self, expression: &Expression) -> Result<Option<Value>, LowerError> {
        match expression {
            Expression::Literal(literal) => {
                let constant = literal_const(&literal.kind).ok_or_else(|| {
                    LowerError::at(
                        "AOT F2 no soporta literales de string; los strings llegan en F4a",
                        literal.span,
                    )
                })?;
                Ok(Some(Value {
                    id: self.emit_value(InstKind::Const(constant), constant.ty(), literal.span),
                    ty: constant.ty(),
                }))
            }
            Expression::Identifier(name, span) => {
                if let Some(local) = self.lookup(name) {
                    let local_ty = self.function.local(local).expect("local").ty;
                    if self.function.local(local).expect("local").opaque {
                        return Err(LowerError::at(
                            format!(
                                "`{name}` es un parámetro opaco en AOT F2 (la representación de \
                                 String[] aún no está implementada)"
                            ),
                            *span,
                        )
                        .with_note("strings y arrays llegan en F4a"));
                    }
                    Ok(Some(self.emit_get(local, local_ty, *span)))
                } else if let Some((ty, constant)) = self.lookup_global(name).copied() {
                    Ok(Some(Value {
                        id: self.emit_value(InstKind::Const(constant), ty, *span),
                        ty,
                    }))
                } else if self.mutable_globals.contains(name)
                    || self
                        .mutable_globals
                        .contains(&join_ns(&self.namespace, name))
                {
                    Err(LowerError::at(
                        format!(
                            "AOT F2 no soporta globals mutables ('{name}'); usá `const` escalar \
                             o pasá el valor como parámetro"
                        ),
                        *span,
                    )
                    .with_note("los globals con storage llegan en F3/F4a"))
                } else {
                    Err(LowerError::at(
                        format!("variable '{}' no declarada", name),
                        *span,
                    ))
                }
            }
            Expression::Parenthesized(inner, _) => self.lower_expr(inner),
            Expression::Binary(binary) => self.lower_binary(binary).map(Some),
            Expression::Unary(unary) => self.lower_unary(unary).map(Some),
            Expression::Call(call) => self.lower_call(call),
            Expression::Assignment(assignment) => self.lower_assignment(assignment).map(Some),
            Expression::Conditional(conditional) => self.lower_conditional(conditional).map(Some),
            Expression::Ternary(ternary) => self.lower_ternary(ternary).map(Some),
            Expression::IfExpr(if_expr) => self.lower_if_expr(if_expr).map(Some),
            Expression::StringInterpolation(interpolation) => Err(LowerError::at(
                "AOT F2 no soporta interpolación de strings; llega en F4a",
                interpolation.span,
            )),
            Expression::Array(array) => Err(LowerError::at(
                "AOT F2 no soporta arrays; el runtime de memoria llega en F4a",
                array.span,
            )),
            Expression::Tuple(tuple) => Err(LowerError::at(
                "AOT F2 no soporta tuplas; el runtime de memoria llega en F4a",
                tuple.span,
            )),
            Expression::Record(record) => Err(LowerError::at(
                "AOT F2 no soporta records; el runtime de memoria llega en F4a",
                record.span,
            )),
            Expression::MemberAccess(member) => Err(LowerError::at(
                format!(
                    "AOT F2 no soporta acceso a miembro ('.{}'); records/clases llegan en F4",
                    member.member
                ),
                member.span,
            )),
            Expression::Index(index) => Err(LowerError::at(
                "AOT F2 no soporta indexado; arrays/strings llegan en F4a",
                index.span,
            )),
            Expression::Match(matched) => Err(LowerError::at(
                "AOT F2 no soporta `match`; llega en F4c",
                matched.span,
            )),
            Expression::ArrowFunction(arrow) => Err(LowerError::at(
                "AOT F2 no soporta closures/arrow functions; llegan en F4c",
                arrow.span,
            )),
            Expression::Cmx(cmx) => Err(LowerError::at(
                "AOT F2 no soporta CMX; llega en F4b",
                cmx.span,
            )),
            Expression::NamespaceAccess(_, _, span) => Err(LowerError::at(
                "AOT F2 no soporta valores namespaced (`ns::miembro`) fuera de una llamada",
                *span,
            )),
            Expression::Await(_, span) => Err(LowerError::at(
                "AOT F2 no soporta `await` (el JIT tampoco lo compila)",
                *span,
            )),
            Expression::Spread(_, span) => {
                Err(LowerError::at("AOT F2 no soporta spread/rest", *span))
            }
        }
    }

    fn lower_expr_value(&mut self, expression: &Expression) -> Result<Value, LowerError> {
        let span = expr_span(expression);
        self.lower_expr(expression)?.ok_or_else(|| {
            LowerError::at(
                "la expresión no produce un valor (¿llamada a función Void?)",
                span,
            )
        })
    }

    fn lower_condition(&mut self, expression: &Expression) -> Result<Value, LowerError> {
        let value = self.lower_expr_value(expression)?;
        self.to_bool(value, expr_span(expression))
    }

    fn lower_binary(&mut self, binary: &BinaryExpr) -> Result<Value, LowerError> {
        use Operator::*;

        // `&&`/`||` (y `&`/`|` sobre Bool) son short-circuit, como el emisor WASM.
        if matches!(binary.op, And | BitAnd | Or | BitOr) {
            let left_ty = self.expr_ty(&binary.left)?;
            let right_ty = self.expr_ty(&binary.right)?;
            if left_ty == Ty::Bool && right_ty == Ty::Bool {
                if matches!(binary.op, And | BitAnd) {
                    let lhs = self.lower_condition(&binary.left)?;
                    return self.lower_short_circuit(true, lhs, &binary.right, binary.span);
                }
                if matches!(binary.op, Or | BitOr) {
                    let lhs = self.lower_condition(&binary.left)?;
                    return self.lower_short_circuit(false, lhs, &binary.right, binary.span);
                }
            }
            if matches!(binary.op, And | Or) {
                return Err(LowerError::at(
                    "`&&`/`||` requieren operandos Bool en AOT F2",
                    binary.span,
                ));
            }
        }

        let lhs = self.lower_expr_value(&binary.left)?;
        let rhs = self.lower_expr_value(&binary.right)?;

        match binary.op {
            StrictEqual | NotEqual | LessThan | LessEqual | GreaterThan | GreaterEqual => {
                let (lhs, rhs, ty) = self.promote_pair(lhs, rhs, binary.span)?;
                let op = match binary.op {
                    StrictEqual => CmpOp::Eq,
                    NotEqual => CmpOp::Ne,
                    LessThan => CmpOp::Lt,
                    LessEqual => CmpOp::Le,
                    GreaterThan => CmpOp::Gt,
                    GreaterEqual => CmpOp::Ge,
                    _ => unreachable!(),
                };
                Ok(Value {
                    id: self.emit_value(
                        InstKind::Cmp {
                            op,
                            ty,
                            lhs: lhs.id,
                            rhs: rhs.id,
                        },
                        Ty::Bool,
                        binary.span,
                    ),
                    ty: Ty::Bool,
                })
            }
            Plus | Minus | Star | Slash | Percent | StarStar => {
                if lhs.ty == Ty::Void || rhs.ty == Ty::Void {
                    return Err(LowerError::at(
                        "operación aritmética sobre una expresión Void",
                        binary.span,
                    ));
                }
                let (lhs, rhs, ty) = self.promote_pair(lhs, rhs, binary.span)?;
                let op = match binary.op {
                    Plus => BinOp::Add,
                    Minus => BinOp::Sub,
                    Star => BinOp::Mul,
                    Slash => BinOp::Div,
                    Percent => BinOp::Rem,
                    StarStar => BinOp::Pow,
                    _ => unreachable!(),
                };
                self.lower_bin_values(op, ty, lhs, rhs, binary.span)
            }
            BitAnd | BitOr | Caret | ShiftLeft | ShiftRight => {
                if lhs.ty != Ty::Int || rhs.ty != Ty::Int {
                    return Err(LowerError::at(
                        "las operaciones bit a bit requieren operandos Int en AOT F2",
                        binary.span,
                    ));
                }
                let op = match binary.op {
                    BitAnd => BinOp::And,
                    BitOr => BinOp::Or,
                    Caret => BinOp::Xor,
                    ShiftLeft => BinOp::Shl,
                    ShiftRight => BinOp::Shr,
                    _ => unreachable!(),
                };
                self.lower_bin_values(op, Ty::Int, lhs, rhs, binary.span)
            }
            Equal => Err(LowerError::at(
                "`=` es asignación; para comparar usá `==`",
                binary.span,
            )),
            Is | In => Err(LowerError::at(
                "AOT F2 no soporta `is`/`in`; llegan con tags/runtime en F4",
                binary.span,
            )),
            And | Or | Not | Question | PlusEqual | MinusEqual | StarEqual | SlashEqual
            | PercentEqual | PlusPlus | MinusMinus | Arrow | FatArrow | ColonColon | DotDot
            | Colon | LessMinus | At | Pipe | Tilde | Backslash => Err(LowerError::at(
                format!(
                    "el operador `{}` no es válido como expresión binaria en AOT F2",
                    operator_name(&binary.op)
                ),
                binary.span,
            )),
        }
    }

    fn lower_short_circuit(
        &mut self,
        is_and: bool,
        lhs: Value,
        right: &Expression,
        span: Span,
    ) -> Result<Value, LowerError> {
        let local = self.new_local(None, Ty::Bool, false);
        let rhs_bb = self.new_block("logical.rhs");
        let short_bb = self.new_block("logical.short");
        let done_bb = self.new_block("logical.end");
        self.set_terminator(
            TermKind::Branch {
                cond: lhs.id,
                then_block: if is_and { rhs_bb } else { short_bb },
                else_block: if is_and { short_bb } else { rhs_bb },
            },
            span,
        );

        self.switch_to(short_bb);
        let short_value = Value {
            id: self.emit_value(InstKind::Const(ConstValue::Bool(!is_and)), Ty::Bool, span),
            ty: Ty::Bool,
        };
        self.emit_set(local, short_value.id, span);
        self.set_terminator(TermKind::Jump(done_bb), span);

        self.switch_to(rhs_bb);
        let rhs = self.lower_condition(right)?;
        self.emit_set(local, rhs.id, span);
        self.set_terminator(TermKind::Jump(done_bb), span);

        self.switch_to(done_bb);
        Ok(self.emit_get(local, Ty::Bool, span))
    }

    fn lower_bin_values(
        &mut self,
        op: BinOp,
        ty: Ty,
        lhs: Value,
        rhs: Value,
        span: Span,
    ) -> Result<Value, LowerError> {
        if op == BinOp::Pow {
            let (name, params) = match ty {
                Ty::Int => ("cls_rt_pow_i64", vec![Ty::Int, Ty::Int]),
                Ty::Float => ("cls_rt_pow_f64", vec![Ty::Float, Ty::Float]),
                _ => return Err(LowerError::at("`**` requiere operandos numéricos", span)),
            };
            return self
                .runtime_call(name, params, ty, vec![lhs.id, rhs.id], span)?
                .ok_or_else(|| LowerError::at("`**` debe devolver un valor", span));
        }

        if matches!(op, BinOp::Div | BinOp::Rem) && ty == Ty::Int {
            return self.lower_checked_int_div(op, lhs, rhs, span);
        }

        // WASM enmascara el contador de shift a 6 bits; LLVM lo considera
        // poison si es >= 64. Replicar la máscara mantiene la semántica.
        let rhs = if matches!(op, BinOp::Shl | BinOp::Shr) && ty == Ty::Int {
            let mask = self.const_value(ConstValue::Int(63), span);
            Value {
                id: self.emit_value(
                    InstKind::Bin {
                        op: BinOp::And,
                        ty: Ty::Int,
                        lhs: rhs.id,
                        rhs: mask.id,
                    },
                    Ty::Int,
                    span,
                ),
                ty: Ty::Int,
            }
        } else {
            rhs
        };

        let id = self.emit_value(
            InstKind::Bin {
                op,
                ty,
                lhs: lhs.id,
                rhs: rhs.id,
            },
            ty,
            span,
        );
        Ok(Value { id, ty })
    }

    fn lower_checked_int_div(
        &mut self,
        op: BinOp,
        lhs: Value,
        rhs: Value,
        span: Span,
    ) -> Result<Value, LowerError> {
        let result_local = self.new_local(None, Ty::Int, false);
        let packed_span = ((span.start_line as i64) << 32) | (span.start_col as i64);
        let span_value = self.const_value(ConstValue::Int(packed_span), span);

        // 1) Divisor cero: trap.
        let zero = self.const_value(ConstValue::Int(0), span);
        let is_zero = Value {
            id: self.emit_value(
                InstKind::Cmp {
                    op: CmpOp::Eq,
                    ty: Ty::Int,
                    lhs: rhs.id,
                    rhs: zero.id,
                },
                Ty::Bool,
                span,
            ),
            ty: Ty::Bool,
        };
        let trap_zero_bb = self.new_block("div.zero");
        let overflow_check_bb = self.new_block("div.overflow_check");
        self.set_terminator(
            TermKind::Branch {
                cond: is_zero.id,
                then_block: trap_zero_bb,
                else_block: overflow_check_bb,
            },
            span,
        );

        self.switch_to(trap_zero_bb);
        self.runtime_call(
            "cls_rt_panic_div_zero",
            vec![Ty::Int],
            Ty::Void,
            vec![span_value.id],
            span,
        )?;
        self.set_terminator(TermKind::Unreachable, span);

        // 2) INT64_MIN / -1: WASM trap en `/`, 0 en `%`; LLVM sdiv/srem es UB.
        self.switch_to(overflow_check_bb);
        let min = self.const_value(ConstValue::Int(i64::MIN), span);
        let neg_one = self.const_value(ConstValue::Int(-1), span);
        let is_min = Value {
            id: self.emit_value(
                InstKind::Cmp {
                    op: CmpOp::Eq,
                    ty: Ty::Int,
                    lhs: lhs.id,
                    rhs: min.id,
                },
                Ty::Bool,
                span,
            ),
            ty: Ty::Bool,
        };
        let is_neg_one = Value {
            id: self.emit_value(
                InstKind::Cmp {
                    op: CmpOp::Eq,
                    ty: Ty::Int,
                    lhs: rhs.id,
                    rhs: neg_one.id,
                },
                Ty::Bool,
                span,
            ),
            ty: Ty::Bool,
        };
        let is_overflow = Value {
            id: self.emit_value(
                InstKind::Bin {
                    op: BinOp::And,
                    ty: Ty::Bool,
                    lhs: is_min.id,
                    rhs: is_neg_one.id,
                },
                Ty::Bool,
                span,
            ),
            ty: Ty::Bool,
        };
        let overflow_bb = self.new_block("div.overflow");
        let compute_bb = self.new_block("div.ok");
        let done_bb = self.new_block("div.end");
        self.set_terminator(
            TermKind::Branch {
                cond: is_overflow.id,
                then_block: overflow_bb,
                else_block: compute_bb,
            },
            span,
        );

        self.switch_to(overflow_bb);
        if op == BinOp::Div {
            self.runtime_call(
                "cls_rt_panic_div_overflow",
                vec![Ty::Int],
                Ty::Void,
                vec![span_value.id],
                span,
            )?;
            self.set_terminator(TermKind::Unreachable, span);
        } else {
            let zero = self.const_value(ConstValue::Int(0), span);
            self.emit_set(result_local, zero.id, span);
            self.set_terminator(TermKind::Jump(done_bb), span);
        }

        self.switch_to(compute_bb);
        let computed = self.emit_value(
            InstKind::Bin {
                op,
                ty: Ty::Int,
                lhs: lhs.id,
                rhs: rhs.id,
            },
            Ty::Int,
            span,
        );
        self.emit_set(result_local, computed, span);
        self.set_terminator(TermKind::Jump(done_bb), span);

        self.switch_to(done_bb);
        Ok(self.emit_get(result_local, Ty::Int, span))
    }

    fn lower_unary(&mut self, unary: &UnaryExpr) -> Result<Value, LowerError> {
        match &unary.op {
            UnaryOp::Negate => {
                let value = self.lower_expr_value(&unary.operand)?;
                let ty = value.ty;
                if !ty.is_numeric() {
                    return Err(LowerError::at(
                        "el operador unario `-` requiere Int o Float",
                        unary.span,
                    ));
                }
                Ok(Value {
                    id: self.emit_value(
                        InstKind::Un {
                            op: UnOp::Neg,
                            ty,
                            value: value.id,
                        },
                        ty,
                        unary.span,
                    ),
                    ty,
                })
            }
            UnaryOp::Not => {
                let value = self.lower_condition(&unary.operand)?;
                Ok(Value {
                    id: self.emit_value(
                        InstKind::Un {
                            op: UnOp::Not,
                            ty: Ty::Bool,
                            value: value.id,
                        },
                        Ty::Bool,
                        unary.span,
                    ),
                    ty: Ty::Bool,
                })
            }
            UnaryOp::BitwiseNot => {
                let value = self.lower_expr_value(&unary.operand)?;
                if value.ty != Ty::Int {
                    return Err(LowerError::at("el operador `~` requiere Int", unary.span));
                }
                Ok(Value {
                    id: self.emit_value(
                        InstKind::Un {
                            op: UnOp::BitNot,
                            ty: Ty::Int,
                            value: value.id,
                        },
                        Ty::Int,
                        unary.span,
                    ),
                    ty: Ty::Int,
                })
            }
            UnaryOp::PostInc | UnaryOp::PostDec | UnaryOp::PreInc | UnaryOp::PreDec => {
                self.lower_inc_dec(unary)
            }
            UnaryOp::TypeOf => Err(LowerError::at(
                "AOT F2 no soporta `typeof` (devuelve String; llega en F4a)",
                unary.span,
            )),
        }
    }

    fn lower_inc_dec(&mut self, unary: &UnaryExpr) -> Result<Value, LowerError> {
        let Expression::Identifier(name, span) = &*unary.operand else {
            return Err(LowerError::at(
                "`++`/`--` sólo se soportan sobre variables",
                unary.span,
            ));
        };
        let local = self
            .lookup(name)
            .ok_or_else(|| LowerError::at(format!("variable '{name}' no declarada"), *span))?;
        let local_info = self.function.local(local).expect("local");
        if local_info.opaque {
            return Err(LowerError::at(
                format!("`{name}` es un parámetro opaco; no se puede incrementar"),
                *span,
            ));
        }
        if local_info.ty != Ty::Int {
            return Err(LowerError::at(
                "`++`/`--` sólo se soportan sobre Int en AOT F2",
                unary.span,
            ));
        }
        let old = self.emit_get(local, Ty::Int, *span);
        let one = self.const_value(ConstValue::Int(1), unary.span);
        let increment = matches!(unary.op, UnaryOp::PostInc | UnaryOp::PreInc);
        let new = Value {
            id: self.emit_value(
                InstKind::Bin {
                    op: if increment { BinOp::Add } else { BinOp::Sub },
                    ty: Ty::Int,
                    lhs: old.id,
                    rhs: one.id,
                },
                Ty::Int,
                unary.span,
            ),
            ty: Ty::Int,
        };
        self.emit_set(local, new.id, unary.span);
        Ok(if matches!(unary.op, UnaryOp::PreInc | UnaryOp::PreDec) {
            new
        } else {
            old
        })
    }

    fn lower_assignment(&mut self, assignment: &AssignmentExpr) -> Result<Value, LowerError> {
        let Expression::Identifier(name, span) = &*assignment.target else {
            return Err(LowerError::at(
                "AOT F2 sólo soporta asignación a variables locales (miembros/índices llegan en F4)",
                assignment.span,
            ));
        };
        let local = self
            .lookup(name)
            .ok_or_else(|| LowerError::at(format!("variable '{name}' no declarada"), *span))?;
        let local_info = self.function.local(local).expect("local");
        if local_info.opaque {
            return Err(LowerError::at(
                format!("`{name}` es un parámetro opaco y no se puede asignar en AOT F2"),
                *span,
            ));
        }
        let ty = local_info.ty;

        let value = match assignment.op {
            Operator::Equal => {
                let value = self.lower_expr_value(&assignment.value)?;
                self.coerce(value, ty, assignment.span)?
            }
            Operator::PlusEqual
            | Operator::MinusEqual
            | Operator::StarEqual
            | Operator::SlashEqual
            | Operator::PercentEqual => {
                let current = self.emit_get(local, ty, assignment.span);
                let rhs = self.lower_expr_value(&assignment.value)?;
                let (current, rhs, op_ty) = self.promote_pair(current, rhs, assignment.span)?;
                let op = match assignment.op {
                    Operator::PlusEqual => BinOp::Add,
                    Operator::MinusEqual => BinOp::Sub,
                    Operator::StarEqual => BinOp::Mul,
                    Operator::SlashEqual => BinOp::Div,
                    Operator::PercentEqual => BinOp::Rem,
                    _ => unreachable!(),
                };
                self.lower_bin_values(op, op_ty, current, rhs, assignment.span)?
            }
            _ => {
                return Err(LowerError::at(
                    "operador de asignación no soportado en AOT F2",
                    assignment.span,
                ))
            }
        };
        self.emit_set(local, value.id, assignment.span);
        Ok(value)
    }

    fn lower_conditional(&mut self, conditional: &ConditionalExpr) -> Result<Value, LowerError> {
        let result_ty = self
            .type_map_ty(conditional.span)
            .or_else(|| self.expr_ty(&conditional.then_expr).ok())
            .ok_or_else(|| LowerError::at("ternario sin tipo de resultado", conditional.span))?;
        if result_ty == Ty::Void {
            return Err(LowerError::at(
                "el ternario no puede producir Void",
                conditional.span,
            ));
        }
        let local = self.new_local(None, result_ty, false);
        let condition = self.lower_condition(&conditional.condition)?;
        let then_bb = self.new_block("ternary.then");
        let else_bb = self.new_block("ternary.else");
        let done_bb = self.new_block("ternary.end");
        self.set_terminator(
            TermKind::Branch {
                cond: condition.id,
                then_block: then_bb,
                else_block: else_bb,
            },
            conditional.span,
        );

        self.switch_to(then_bb);
        let then_value = self.lower_expr_value(&conditional.then_expr)?;
        let then_value = self.coerce(then_value, result_ty, conditional.span)?;
        self.emit_set(local, then_value.id, conditional.span);
        self.set_terminator(TermKind::Jump(done_bb), conditional.span);

        self.switch_to(else_bb);
        let else_value = self.lower_expr_value(&conditional.else_expr)?;
        let else_value = self.coerce(else_value, result_ty, conditional.span)?;
        self.emit_set(local, else_value.id, conditional.span);
        self.set_terminator(TermKind::Jump(done_bb), conditional.span);

        self.switch_to(done_bb);
        Ok(self.emit_get(local, result_ty, conditional.span))
    }

    fn lower_ternary(&mut self, ternary: &TernaryExpr) -> Result<Value, LowerError> {
        let result_ty = self
            .type_map_ty(ternary.span)
            .or_else(|| self.expr_ty(&ternary.then_expr).ok())
            .ok_or_else(|| LowerError::at("ternario sin tipo de resultado", ternary.span))?;
        if result_ty == Ty::Void {
            return Err(LowerError::at(
                "el ternario no puede producir Void",
                ternary.span,
            ));
        }
        let local = self.new_local(None, result_ty, false);
        let condition = self.lower_condition(&ternary.condition)?;
        let then_bb = self.new_block("ternary.then");
        let else_bb = self.new_block("ternary.else");
        let done_bb = self.new_block("ternary.end");
        self.set_terminator(
            TermKind::Branch {
                cond: condition.id,
                then_block: then_bb,
                else_block: else_bb,
            },
            ternary.span,
        );

        self.switch_to(then_bb);
        let then_value = self.lower_expr_value(&ternary.then_expr)?;
        let then_value = self.coerce(then_value, result_ty, ternary.span)?;
        self.emit_set(local, then_value.id, ternary.span);
        self.set_terminator(TermKind::Jump(done_bb), ternary.span);

        self.switch_to(else_bb);
        let else_value = self.lower_expr_value(&ternary.else_expr)?;
        let else_value = self.coerce(else_value, result_ty, ternary.span)?;
        self.emit_set(local, else_value.id, ternary.span);
        self.set_terminator(TermKind::Jump(done_bb), ternary.span);

        self.switch_to(done_bb);
        Ok(self.emit_get(local, result_ty, ternary.span))
    }

    fn lower_if_expr(&mut self, if_expr: &IfExpr) -> Result<Value, LowerError> {
        let result_ty = self
            .type_map_ty(if_expr.span)
            .ok_or_else(|| LowerError::at("`if`-expresión sin tipo de resultado", if_expr.span))?;
        if result_ty == Ty::Void {
            return Err(LowerError::at(
                "la expresión `if` debe devolver un valor: cada rama debe terminarlo con `<-`",
                if_expr.span,
            ));
        }
        let local = self.new_local(None, result_ty, false);
        let condition = self.lower_condition(&if_expr.condition)?;
        let then_bb = self.new_block("ifexpr.then");
        let else_bb = self.new_block("ifexpr.else");
        let done_bb = self.new_block("ifexpr.end");
        self.set_terminator(
            TermKind::Branch {
                cond: condition.id,
                then_block: then_bb,
                else_block: else_bb,
            },
            if_expr.span,
        );

        self.arrow_stack.push(ArrowTarget {
            local,
            done: done_bb,
            ty: result_ty,
        });

        self.switch_to(then_bb);
        self.lower_statements(&if_expr.then_block.statements, true)?;
        if !self.terminated() {
            return Err(LowerError::at(
                "la rama `then` de la expresión `if` debe entregar su valor con `* <-`",
                if_expr.then_block.span,
            ));
        }

        self.switch_to(else_bb);
        self.lower_statements(&if_expr.else_block.statements, true)?;
        if !self.terminated() {
            return Err(LowerError::at(
                "la rama `else` de la expresión `if` debe entregar su valor con `* <-`",
                if_expr.else_block.span,
            ));
        }

        self.arrow_stack.pop();
        self.switch_to(done_bb);
        Ok(self.emit_get(local, result_ty, if_expr.span))
    }

    fn lower_call(&mut self, call: &CallExpr) -> Result<Option<Value>, LowerError> {
        if let Expression::Identifier(name, _) = &*call.callee {
            if matches!(name.as_str(), "int" | "float" | "bool") {
                if call.args.len() != 1 {
                    return Err(LowerError::at(
                        format!("`{name}()` espera exactamente 1 argumento"),
                        call.span,
                    ));
                }
                let value = self.lower_expr_value(&call.args[0])?;
                return match name.as_str() {
                    "int" => match value.ty {
                        Ty::Int => Ok(Some(value)),
                        Ty::Float | Ty::Bool | Ty::Char => {
                            Ok(Some(self.cast_value(value, Ty::Int, call.span)?))
                        }
                        Ty::Void => Err(LowerError::at(
                            "`int()` no acepta una expresión Void",
                            call.span,
                        )),
                    },
                    "float" => match value.ty {
                        Ty::Float => Ok(Some(value)),
                        Ty::Int => Ok(Some(self.cast_value(value, Ty::Float, call.span)?)),
                        _ => Err(LowerError::at(
                            "`float()` sólo acepta Int o Float en AOT F2",
                            call.span,
                        )),
                    },
                    "bool" => Ok(Some(self.to_bool(value, call.span)?)),
                    _ => unreachable!(),
                };
            }
        }

        if is_print_callee(&call.callee) {
            for argument in &call.args {
                let value = self.lower_expr_value(argument)?;
                let (name, params) = match value.ty {
                    Ty::Int => ("cls_rt_print_i64", vec![Ty::Int]),
                    Ty::Float => ("cls_rt_print_f64", vec![Ty::Float]),
                    Ty::Bool => ("cls_rt_print_bool", vec![Ty::Bool]),
                    Ty::Char => ("cls_rt_print_char", vec![Ty::Char]),
                    Ty::Void => {
                        return Err(LowerError::at(
                            "`print` no acepta una expresión Void",
                            call.span,
                        ))
                    }
                };
                self.runtime_call(name, params, Ty::Void, vec![value.id], call.span)?;
            }
            self.runtime_call(
                "cls_rt_print_end",
                Vec::new(),
                Ty::Void,
                Vec::new(),
                call.span,
            )?;
            return Ok(None);
        }

        let callee_name = match &*call.callee {
            Expression::Identifier(name, _) => name.clone(),
            Expression::NamespaceAccess(namespace, member, _) => {
                format!("{namespace}::{member}")
            }
            _ => {
                return Err(LowerError::at(
                    "AOT F2 sólo soporta llamadas directas a funciones; los valores \
                     callable llegan en F4c",
                    call.span,
                ))
            }
        };

        let qualified_callee = join_ns(&self.namespace, &callee_name);
        let (callee_name, signature) = self.resolve_function(&callee_name).ok_or_else(|| {
            if self.native_fns.contains(&callee_name) || self.native_fns.contains(&qualified_callee)
            {
                LowerError::at(
                    format!(
                        "AOT F2 no soporta la función nativa/FFI '{}'; llega en F4b",
                        callee_name
                    ),
                    call.span,
                )
            } else {
                LowerError::at(
                    format!(
                        "función '{}' no encontrada en el módulo aplanado",
                        callee_name
                    ),
                    call.span,
                )
                .with_note("si vive en otro módulo, exportala y compilá con imports aplanados")
            }
        })?;

        if call.args.len() != signature.params.len() {
            let defaults_note =
                if signature.has_defaults && signature.params.len() > call.args.len() {
                    " (los parámetros con default aún no se expanden en AOT F2)"
                } else {
                    ""
                };
            return Err(LowerError::at(
                format!(
                    "'{}' espera {} argumentos, recibió {}{}",
                    callee_name,
                    signature.params.len(),
                    call.args.len(),
                    defaults_note
                ),
                call.span,
            ));
        }

        let mut args = Vec::with_capacity(call.args.len());
        for (argument, expected) in call.args.iter().zip(&signature.params) {
            let value = self.lower_expr_value(argument)?;
            let value = self.coerce(value, *expected, expr_span(argument))?;
            args.push(value.id);
        }

        if signature.ret == Ty::Void {
            self.emit_void(
                InstKind::Call {
                    callee: callee_name,
                    args,
                    ret: Ty::Void,
                },
                call.span,
            );
            Ok(None)
        } else {
            Ok(Some(Value {
                id: self.emit_value(
                    InstKind::Call {
                        callee: callee_name,
                        args,
                        ret: signature.ret,
                    },
                    signature.ret,
                    call.span,
                ),
                ty: signature.ret,
            }))
        }
    }

    // == Utilidades de tipos ============================================

    fn expr_ty(&self, expression: &Expression) -> Result<Ty, LowerError> {
        let span = expr_span(expression);
        match expression {
            Expression::Literal(literal) => ty_from_literal_kind(&literal.kind).ok_or_else(|| {
                LowerError::at(
                    "AOT F2 no soporta literales de string; llegan en F4a",
                    literal.span,
                )
            }),
            Expression::Identifier(name, span) => self
                .identifier_ty(name)
                .ok_or_else(|| LowerError::at(format!("variable '{name}' no declarada"), *span)),
            Expression::Parenthesized(inner, _) => self.expr_ty(inner),
            Expression::Binary(binary) => match binary.op {
                Operator::StrictEqual
                | Operator::NotEqual
                | Operator::LessThan
                | Operator::LessEqual
                | Operator::GreaterThan
                | Operator::GreaterEqual
                | Operator::Is
                | Operator::In => Ok(Ty::Bool),
                Operator::And | Operator::Or => Ok(Ty::Bool),
                Operator::Plus
                | Operator::Minus
                | Operator::Star
                | Operator::Slash
                | Operator::Percent
                | Operator::StarStar => {
                    let left = self.expr_ty(&binary.left)?;
                    let right = self.expr_ty(&binary.right)?;
                    promote_ty(left, right).ok_or_else(|| {
                        LowerError::at(
                            format!(
                                "operación aritmética entre {} y {} no soportada en AOT F2",
                                left, right
                            ),
                            binary.span,
                        )
                    })
                }
                _ => self
                    .type_map_ty(span)
                    .ok_or_else(|| LowerError::at("expresión sin tipo", span)),
            },
            Expression::Unary(unary) => match unary.op {
                UnaryOp::Not => Ok(Ty::Bool),
                UnaryOp::TypeOf => Err(LowerError::at(
                    "AOT F2 no soporta `typeof` (devuelve String; llega en F4a)",
                    unary.span,
                )),
                _ => self.expr_ty(&unary.operand),
            },
            Expression::Conditional(_) | Expression::Ternary(_) | Expression::IfExpr(_) => self
                .type_map_ty(span)
                .ok_or_else(|| LowerError::at("expresión sin tipo en el type map", span)),
            Expression::Call(call) => {
                if let Expression::Identifier(name, _) = &*call.callee {
                    match name.as_str() {
                        "print" => return Ok(Ty::Void),
                        "int" => return Ok(Ty::Int),
                        "float" => return Ok(Ty::Float),
                        "bool" => return Ok(Ty::Bool),
                        _ => {}
                    }
                }
                if let Some((_, ret)) = self.call_signature(call) {
                    return Ok(ret);
                }
                self.type_map_ty(span)
                    .ok_or_else(|| LowerError::at("llamada sin tipo de retorno", span))
            }
            Expression::Assignment(assignment) => self.place_ty(&assignment.target),
            _ => self
                .type_map_ty(span)
                .ok_or_else(|| LowerError::at("expresión sin tipo en el type map", span)),
        }
    }

    fn type_map_ty(&self, span: Span) -> Option<Ty> {
        self.types.get(&span).and_then(ty_from_cls)
    }

    fn identifier_ty(&self, name: &str) -> Option<Ty> {
        if let Some(local) = self.lookup(name) {
            return self.function.local(local).map(|local| local.ty);
        }
        self.lookup_global(name).map(|(ty, _)| *ty)
    }

    fn place_ty(&self, target: &Expression) -> Result<Ty, LowerError> {
        match target {
            Expression::Identifier(name, span) => self
                .identifier_ty(name)
                .ok_or_else(|| LowerError::at(format!("variable '{name}' no declarada"), *span)),
            _ => Err(LowerError::at(
                "AOT F2 sólo soporta asignación a variables locales",
                expr_span(target),
            )),
        }
    }

    fn call_signature(&self, call: &CallExpr) -> Option<(Vec<Ty>, Ty)> {
        match &*call.callee {
            Expression::Identifier(name, _) => self
                .resolve_function(name)
                .map(|(_, signature)| (signature.params, signature.ret)),
            Expression::NamespaceAccess(namespace, member, _) => self
                .signatures
                .get(&format!("{namespace}::{member}"))
                .map(|signature| (signature.params.clone(), signature.ret)),
            _ => None,
        }
    }

    /// Resuelve un nombre de función local o del namespace actual.
    fn resolve_function(&self, name: &str) -> Option<(String, FnSig)> {
        if let Some(signature) = self.signatures.get(name) {
            return Some((name.to_owned(), signature.clone()));
        }
        let qualified = join_ns(&self.namespace, name);
        self.signatures
            .get(&qualified)
            .map(|signature| (qualified, signature.clone()))
    }

    fn promote_pair(
        &mut self,
        lhs: Value,
        rhs: Value,
        span: Span,
    ) -> Result<(Value, Value, Ty), LowerError> {
        let ty = promote_ty(lhs.ty, rhs.ty).ok_or_else(|| {
            LowerError::at(
                format!(
                    "AOT F2 no soporta operaciones entre {} y {} (se esperaba Int/Float)",
                    lhs.ty, rhs.ty
                ),
                span,
            )
        })?;
        let lhs = self.coerce(lhs, ty, span)?;
        let rhs = self.coerce(rhs, ty, span)?;
        Ok((lhs, rhs, ty))
    }

    fn coerce(&mut self, value: Value, to: Ty, span: Span) -> Result<Value, LowerError> {
        if value.ty == to {
            return Ok(value);
        }
        if matches!((value.ty, to), (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int)) {
            return self.cast_value(value, to, span);
        }
        Err(LowerError::at(
            format!("AOT F2 no convierte automáticamente {} a {}", value.ty, to),
            span,
        ))
    }

    fn cast_value(&mut self, value: Value, to: Ty, span: Span) -> Result<Value, LowerError> {
        if value.ty == to {
            return Ok(value);
        }
        if !matches!(
            (value.ty, to),
            (Ty::Int, Ty::Float)
                | (Ty::Float, Ty::Int)
                | (Ty::Int, Ty::Bool)
                | (Ty::Bool, Ty::Int)
                | (Ty::Int, Ty::Char)
                | (Ty::Char, Ty::Int)
        ) {
            return Err(LowerError::at(
                format!("cast no soportado en AOT F2: {} -> {}", value.ty, to),
                span,
            ));
        }
        Ok(Value {
            id: self.emit_value(
                InstKind::Cast {
                    from: value.ty,
                    to,
                    value: value.id,
                },
                to,
                span,
            ),
            ty: to,
        })
    }

    fn to_bool(&mut self, value: Value, span: Span) -> Result<Value, LowerError> {
        match value.ty {
            Ty::Bool => Ok(value),
            Ty::Int | Ty::Char => {
                let zero = self.const_value(
                    if value.ty == Ty::Int {
                        ConstValue::Int(0)
                    } else {
                        ConstValue::Char(0)
                    },
                    span,
                );
                Ok(Value {
                    id: self.emit_value(
                        InstKind::Cmp {
                            op: CmpOp::Ne,
                            ty: value.ty,
                            lhs: value.id,
                            rhs: zero.id,
                        },
                        Ty::Bool,
                        span,
                    ),
                    ty: Ty::Bool,
                })
            }
            Ty::Float => {
                let zero = self.const_value(ConstValue::float(0.0), span);
                Ok(Value {
                    id: self.emit_value(
                        InstKind::Cmp {
                            op: CmpOp::Ne,
                            ty: Ty::Float,
                            lhs: value.id,
                            rhs: zero.id,
                        },
                        Ty::Bool,
                        span,
                    ),
                    ty: Ty::Bool,
                })
            }
            Ty::Void => Err(LowerError::at(
                "una expresión Void no se puede usar como condición",
                span,
            )),
        }
    }

    fn const_value(&mut self, constant: ConstValue, span: Span) -> Value {
        Value {
            id: self.emit_value(InstKind::Const(constant), constant.ty(), span),
            ty: constant.ty(),
        }
    }

    fn runtime_call(
        &mut self,
        name: &str,
        params: Vec<Ty>,
        ret: Ty,
        args: Vec<ValueId>,
        span: Span,
    ) -> Result<Option<Value>, LowerError> {
        let signature = Extern {
            name: name.to_owned(),
            params,
            ret,
        };
        match self.externs.get(name) {
            Some(existing)
                if existing.params != signature.params || existing.ret != signature.ret =>
            {
                return Err(LowerError::at(
                    format!("conflicto de firma para el símbolo runtime '{name}'"),
                    span,
                ))
            }
            Some(_) => {}
            None => {
                self.externs.insert(name.to_owned(), signature);
            }
        }
        if ret == Ty::Void {
            self.emit_void(
                InstKind::Call {
                    callee: name.to_owned(),
                    args,
                    ret: Ty::Void,
                },
                span,
            );
            Ok(None)
        } else {
            Ok(Some(Value {
                id: self.emit_value(
                    InstKind::Call {
                        callee: name.to_owned(),
                        args,
                        ret,
                    },
                    ret,
                    span,
                ),
                ty: ret,
            }))
        }
    }
}

fn promote_ty(left: Ty, right: Ty) -> Option<Ty> {
    match (left, right) {
        (Ty::Int, Ty::Int) => Some(Ty::Int),
        (Ty::Float, Ty::Float) => Some(Ty::Float),
        (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => Some(Ty::Float),
        _ => None,
    }
}

fn const_inst(ty: Ty) -> Option<ConstValue> {
    ty.zero()
}

fn is_print_callee(callee: &Expression) -> bool {
    matches!(callee, Expression::Identifier(name, _) if name == "print")
}

fn operator_name(operator: &Operator) -> &'static str {
    match operator {
        Operator::Plus => "+",
        Operator::Minus => "-",
        Operator::Star => "*",
        Operator::Slash => "/",
        Operator::Percent => "%",
        Operator::StarStar => "**",
        Operator::Equal => "=",
        Operator::NotEqual => "!=",
        Operator::LessThan => "<",
        Operator::GreaterThan => ">",
        Operator::LessEqual => "<=",
        Operator::GreaterEqual => ">=",
        Operator::StrictEqual => "==",
        Operator::Is => "is",
        Operator::In => "in",
        Operator::And => "&&",
        Operator::Or => "||",
        Operator::Not => "!",
        Operator::Question => "?",
        Operator::BitAnd => "&",
        Operator::BitOr => "|",
        Operator::PlusEqual => "+=",
        Operator::MinusEqual => "-=",
        Operator::StarEqual => "*=",
        Operator::SlashEqual => "/=",
        Operator::PercentEqual => "%=",
        Operator::PlusPlus => "++",
        Operator::MinusMinus => "--",
        Operator::Arrow => "->",
        Operator::FatArrow => "=>",
        Operator::ColonColon => "::",
        Operator::DotDot => "..",
        Operator::Colon => ":",
        Operator::LessMinus => "<-",
        Operator::At => "@",
        Operator::Pipe => "|",
        Operator::Tilde => "~",
        Operator::Caret => "^",
        Operator::ShiftLeft => "<<",
        Operator::ShiftRight => ">>",
        Operator::Backslash => "\\",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cls_core::config::types::TypesConfig;
    use cls_core::frontend::builtins::inject_builtins;
    use cls_core::frontend::{Lexer, Parser};
    use cls_core::middleware::TypeChecker;

    fn typecheck(source: &str) -> (AstModule, HashMap<Span, Type>) {
        let tokens = Lexer::new(source).tokenize().expect("lexer");
        let mut module = Parser::new(tokens).parse().expect("parser");
        inject_builtins(&mut module);
        let config = TypesConfig {
            check: true,
            strict: true,
            no_implicit_any: true,
            null_safety: true,
        };
        let mut checker = TypeChecker::new(config);
        checker.register_host_intrinsics(&[]);
        checker.check(&module).expect("typeck");
        (module, checker.type_map().clone())
    }

    fn lower(source: &str) -> Result<Module, LowerError> {
        let (module, types) = typecheck(source);
        lower_module(
            &module,
            &types,
            &Target::host(),
            &LowerOptions {
                require_main: true,
                module_name: "test".to_owned(),
            },
        )
    }

    fn lower_without_main(source: &str) -> Result<Module, LowerError> {
        let (module, types) = typecheck(source);
        lower_module(
            &module,
            &types,
            &Target::host(),
            &LowerOptions {
                require_main: false,
                module_name: "test".to_owned(),
            },
        )
    }

    #[test]
    fn lowers_arithmetic_and_locals() {
        let module = lower(
            "function main(args: String[]) -> int {
                var x: int = 2;
                var y = 3;
                var r = (x + y) * 4 - 2;
                return r;
            };",
        )
        .expect("lowering");
        let main = module.function("main").expect("main");
        assert_eq!(main.ret, Ty::Int);
        assert_eq!(main.params.len(), 1);
        assert!(main.locals[0].opaque);
        crate::ir::validate(&module).expect("CIR válido");
    }

    #[test]
    fn lowers_if_while_for_and_switch() {
        let module = lower(
            "function f(n: int) -> int {
                var acc = 0;
                for (var i = 0; i < n; i++) { acc += i; }
                while (acc > 10) { acc -= 10; }
                if (acc == 0) { acc = 1; }
                elif (acc == 1) { acc = 2; }
                else { acc = 3; }
                switch (acc) {
                    case (2) { acc = 20; }
                    case default { acc = 30; }
                }
                return acc;
            }
            function main(args: String[]) -> int { return f(3); };",
        )
        .expect("lowering");
        crate::ir::validate(&module).expect("CIR válido");
        let f = module.function("f").expect("f");
        assert!(f.blocks.len() >= 10, "bloques: {}", f.blocks.len());
    }

    #[test]
    fn lowers_print_to_runtime_externs() {
        let module = lower(
            "function main(args: String[]) -> int {
                print(1, 2.5, true);
                return 0;
            };",
        )
        .expect("lowering");
        let names: Vec<&str> = module.externs.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"cls_rt_print_i64"));
        assert!(names.contains(&"cls_rt_print_f64"));
        assert!(names.contains(&"cls_rt_print_bool"));
        assert!(names.contains(&"cls_rt_print_end"));
        crate::ir::validate(&module).expect("CIR válido");
    }

    #[test]
    fn computes_division_and_checks_zero() {
        let module = lower(
            "function safe(a: int, b: int) -> int { return a / b; }
             function main(args: String[]) -> int { return safe(8, 2); };",
        )
        .expect("lowering");
        assert!(module
            .externs
            .iter()
            .any(|e| e.name == "cls_rt_panic_div_zero"));
        crate::ir::validate(&module).expect("CIR válido");
    }

    #[test]
    fn masks_int_shift_count_like_wasm() {
        let module = lower_without_main("function shl(x: int, n: int) -> int { return x << n; }")
            .expect("lowering");
        let shl = module.function("shl").expect("shl");
        assert!(shl
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .any(|inst| {
                matches!(
                    inst.kind,
                    InstKind::Bin {
                        op: BinOp::And,
                        ty: Ty::Int,
                        ..
                    }
                )
            }));
    }

    #[test]
    fn guards_int_min_division_overflow() {
        let module = lower_without_main(
            "function div(a: int, b: int) -> int { return a / b; }
             function rem(a: int, b: int) -> int { return a % b; }",
        )
        .expect("lowering");
        assert!(module
            .externs
            .iter()
            .any(|external| external.name == "cls_rt_panic_div_overflow"));
        assert!(module
            .externs
            .iter()
            .any(|external| external.name == "cls_rt_panic_div_zero"));
        crate::ir::validate(&module).expect("CIR válido");
    }

    #[test]
    fn lowers_short_circuit_with_multiple_blocks() {
        let module = lower(
            "function f(a: bool, b: bool) -> bool { return a && b; }
             function main(args: String[]) -> int { return 0; };",
        )
        .expect("lowering");
        let f = module.function("f").expect("f");
        assert!(f.blocks.len() >= 4, "bloques: {}", f.blocks.len());
        crate::ir::validate(&module).expect("CIR válido");
    }

    #[test]
    fn lowers_ternary_and_if_expression() {
        let module = lower(
            "function choose(n: int) -> int {
                var a = if (n > 0) { * <- 1 } else { * <- -1 };
                return a > 0 ? a : 0;
            }
            function main(args: String[]) -> int { return choose(5); };",
        )
        .expect("lowering");
        crate::ir::validate(&module).expect("CIR válido");
    }

    #[test]
    fn inlines_top_level_scalar_const() {
        let module = lower(
            "const FACTOR = 7;
             function main(args: String[]) -> int { return FACTOR * 6; };",
        )
        .expect("lowering");
        let main = module.function("main").expect("main");
        assert!(main
            .blocks
            .iter()
            .flat_map(|block| &block.insts)
            .any(|inst| matches!(inst.kind, InstKind::Const(ConstValue::Int(7)))));
    }

    #[test]
    fn rejects_strings_with_span() {
        let error = lower("function main(args: String[]) -> int { var s = \"hola\"; return 0; };")
            .expect_err("debe fallar");
        assert!(error.message.contains("string") || error.message.contains("String"));
        assert!(error.span.is_some());
    }

    #[test]
    fn rejects_break_outside_loop() {
        let error = lower("function main(args: String[]) -> int { break; return 0; };")
            .expect_err("debe fallar");
        assert!(error.message.contains("break"));
    }

    #[test]
    fn rejects_reading_opaque_main_args() {
        let error = lower("function main(args: String[]) -> int { print(args); return 0; };")
            .expect_err("debe fallar");
        assert!(error.message.contains("opaco") || error.message.contains("String[]"));
    }

    #[test]
    fn requires_main_for_entry_modules() {
        let error = lower("function f() -> int { return 1; };").expect_err("debe fallar");
        assert!(error.message.contains("main"));
    }

    #[test]
    fn allows_library_modules_without_main() {
        let module = lower_without_main("function f() -> int { return 1; };").expect("lowering");
        assert!(module.function("f").is_some());
    }

    #[test]
    fn block_scopes_shadow_without_leaking() {
        let module = lower_without_main(
            "function f() -> int {
                var x = 1;
                if (true) { var x = 2; }
                return x;
            };",
        )
        .expect("lowering");
        let f = module.function("f").expect("f");
        assert_eq!(
            f.locals.len(),
            2,
            "dos x (una por scope): {}",
            f.locals.len()
        );
    }
}
