//! Codegen CIR -> LLVM IR -> objeto nativo, con inkwell.
//!
//! Sólo se compila con `--features inkwell`. El build portable no toca LLVM.
//! La emisión usa la API C (`LLVM-C.dll`/`libLLVM`) y no requiere `llvm-config`
//! en runtime: el enlace lo resuelve `build.rs`.

use std::collections::{HashMap, HashSet};
use std::sync::Once;

use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::targets::{
    CodeModel as LlvmCodeModel, FileType, InitializationConfig, RelocMode as LlvmRelocMode, Target,
    TargetTriple,
};
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FunctionType};
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue, PointerValue};
use inkwell::{FloatPredicate, IntPredicate, OptimizationLevel};

use cls_backend_api::{
    AbiType, ArtifactMetadata, ArtifactPayload, BackendError, BackendErrorKind, BackendId,
    BackendRequest, BackendSpecific, CodegenTarget, CompileArtifact, ExportSig, NativeArtifact,
    NativeSymbol, ObjectFormat, OutputKind, SymbolKind, TypeDesc, BACKEND_API_VERSION,
};
use cls_cir::{
    BinOp, Block, CmpOp, ConstValue, Function, InstKind, Module as CirModule, TermKind, Ty, UnOp,
    ValueId,
};

use crate::link::{self, LinkRequest};
use crate::AotStackCompile;

static INIT_TARGETS: Once = Once::new();

pub(crate) fn compile_native(
    backend: &AotStackCompile,
    req: &BackendRequest<'_>,
) -> Result<CompileArtifact, BackendError> {
    if !matches!(req.options.specific, BackendSpecific::Aot(_)) {
        return Err(BackendError::codegen(
            BackendId::AotStack,
            "el backend aot-stack requiere BackendSpecific::Aot",
            Some(req.ast.span),
        ));
    }
    let (triple_text, cpu, features) = match req.codegen {
        CodegenTarget::Native {
            triple,
            cpu,
            features,
            ..
        } => (triple.clone(), cpu.clone(), features.clone()),
        CodegenTarget::Wasm32 => {
            return Err(BackendError::codegen(
                BackendId::AotStack,
                "el backend aot-stack no puede emitir WASM (usá wasm-portable)",
                Some(req.ast.span),
            ))
        }
    };

    let cir = cls_cir::lower_module(
        req.ast,
        req.types,
        req.target,
        &cls_cir::LowerOptions {
            require_main: req.options.common.require_main,
            module_name: if req.module_name.is_empty() {
                req.options.common.module_name.clone()
            } else {
                req.module_name.to_owned()
            },
        },
    )
    .map_err(lower_error_to_backend)?;

    emit_with_inkwell(backend, req, &cir, &triple_text, &cpu, &features)
}

fn lower_error_to_backend(error: cls_cir::LowerError) -> BackendError {
    let kind = if error.message.contains("no soporta") || error.message.contains("no es válido") {
        BackendErrorKind::Unsupported
    } else {
        BackendErrorKind::Codegen
    };
    let mut backend_error = BackendError {
        backend: BackendId::AotStack,
        kind,
        message: error.message,
        span: error.span,
        notes: Vec::new(),
    };
    if let Some(note) = error.note {
        backend_error.notes.push(note);
    }
    backend_error
}

fn emit_with_inkwell(
    backend: &AotStackCompile,
    req: &BackendRequest<'_>,
    cir: &CirModule,
    triple_text: &str,
    cpu: &str,
    features: &str,
) -> Result<CompileArtifact, BackendError> {
    init_targets();

    let output = req.options.common.output;
    let context = Context::create();
    let module = context.create_module(&cir.name);
    let builder = context.create_builder();

    let triple = TargetTriple::create(triple_text);
    module.set_triple(&triple);

    let target = Target::from_triple(&triple).map_err(|error| {
        BackendError::codegen(
            BackendId::AotStack,
            format!("LLVM no reconoce el triple '{triple_text}': {error}"),
            None,
        )
    })?;

    let (reloc, code_model) = aot_options(req);
    // Un ejecutable en Linux se enlaza como PIE por default; si el objeto no
    // es PIC, el linker falla por relocaciones absolutas. Forzamos PIC sólo
    // para Executable (los objetos F2 conservan el reloc pedido).
    let reloc = if output == OutputKind::Executable && !cfg!(windows) {
        LlvmRelocMode::PIC
    } else {
        reloc
    };
    let target_machine = target
        .create_target_machine(
            &triple,
            cpu,
            features,
            optimization_level(req.options.common.opt_level),
            reloc,
            code_model,
        )
        .ok_or_else(|| {
            BackendError::codegen(
                BackendId::AotStack,
                format!(
                    "no se pudo crear el TargetMachine para '{triple_text}' (cpu='{cpu}', \
                     features='{features}')"
                ),
                None,
            )
        })?;

    let target_data = target_machine.get_target_data();
    module.set_data_layout(&target_data.get_data_layout());

    let mut functions = HashMap::new();
    let mut declared = HashSet::new();
    for external in &cir.externs {
        let ty = function_type(&context, &external.params, external.ret);
        let value = module.add_function(&external.name, ty, None);
        declared.insert(external.name.clone());
        functions.insert(external.name.clone(), value);
    }
    for function in &cir.functions {
        let params: Vec<Ty> = function.params.iter().map(|param| param.ty).collect();
        let ty = function_type(&context, &params, function.ret);
        let symbol = function_symbol(&function.name, output);
        let value = module.add_function(&symbol, ty, None);
        if !declared.insert(symbol.clone()) {
            return Err(BackendError::codegen(
                BackendId::AotStack,
                format!("símbolo duplicado '{symbol}'"),
                Some(function.span),
            ));
        }
        // Las llamadas CIR usan el nombre lógico, no el símbolo renombrado.
        functions.insert(function.name.clone(), value);
    }

    for function in &cir.functions {
        let value = functions[&function.name];
        define_function(&context, &builder, function, value, &functions).map_err(|message| {
            BackendError::codegen(BackendId::AotStack, message, Some(function.span))
        })?;
    }

    if let Err(error) = module.verify() {
        return Err(BackendError::codegen(
            BackendId::AotStack,
            format!("LLVM rechazó el módulo: {error}"),
            Some(req.ast.span),
        ));
    }

    let ir = if req.options.common.emit_ir || output == OutputKind::LlvmIr {
        Some(module.print_to_string().to_string())
    } else {
        None
    };

    let object = target_machine
        .write_to_memory_buffer(&module, FileType::Object)
        .map_err(|error| {
            BackendError::codegen(
                BackendId::AotStack,
                format!("LLVM no pudo emitir el objeto: {error}"),
                None,
            )
        })?
        .as_slice()
        .to_vec();

    let bitcode = if output == OutputKind::Bitcode {
        Some(module.write_bitcode_to_memory().as_slice().to_vec())
    } else {
        None
    };

    let assembly = if output == OutputKind::Assembly {
        let buffer = target_machine
            .write_to_memory_buffer(&module, FileType::Assembly)
            .map_err(|error| {
                BackendError::codegen(
                    BackendId::AotStack,
                    format!("LLVM no pudo emitir el ensamblador: {error}"),
                    None,
                )
            })?;
        Some(String::from_utf8_lossy(buffer.as_slice()).to_string())
    } else {
        None
    };

    let executable = if output == OutputKind::Executable {
        let BackendSpecific::Aot(aot) = &req.options.specific else {
            unreachable!("BackendSpecific::Aot validado al inicio")
        };
        let linked = link::link_executable(&LinkRequest {
            object: &object,
            triple: triple_text,
            output_name: &cir.name,
            options: aot,
            toolchain: backend.toolchain.as_ref(),
        })
        .map_err(|message| {
            BackendError::codegen(
                BackendId::AotStack,
                format!("no se pudo enlazar el ejecutable AOT: {message}"),
                Some(req.ast.span),
            )
        })?;
        Some(linked)
    } else {
        None
    };

    let object_format = object_format(triple_text);
    let backend_hash = backend_hash(&object, triple_text, backend.llvm_version(), &cir.name);
    let symbols = native_symbols(cir, output);
    let exports = export_signatures(cir);
    let needs = cir
        .externs
        .iter()
        .map(|external| external.name.clone())
        .collect();

    Ok(CompileArtifact {
        backend: BackendId::AotStack,
        abi_version: BACKEND_API_VERSION,
        exports,
        metadata: ArtifactMetadata {
            target: req.target.clone(),
            codegen: req.codegen.clone(),
            source_hash: req.source_hash,
            backend_hash,
            llvm_version: backend.llvm_version().map(str::to_owned),
            needs,
        },
        payload: ArtifactPayload::Native(NativeArtifact {
            object,
            object_format,
            ir,
            bitcode,
            assembly,
            executable,
            symbols,
            // La información de debug (DWARF/CodeView) queda para F4/F5.
            has_debug_info: false,
        }),
    })
}

fn init_targets() {
    INIT_TARGETS.call_once(|| Target::initialize_all(&InitializationConfig::default()));
}

fn function_type<'ctx>(context: &'ctx Context, params: &[Ty], ret: Ty) -> FunctionType<'ctx> {
    let params: Vec<BasicMetadataTypeEnum<'ctx>> = params
        .iter()
        .map(|ty| {
            llvm_type(context, *ty)
                .expect("Void no es un tipo de parámetro válido")
                .into()
        })
        .collect();
    match llvm_type(context, ret) {
        Some(ret) => ret.fn_type(&params, false),
        None => context.void_type().fn_type(&params, false),
    }
}

fn llvm_type<'ctx>(context: &'ctx Context, ty: Ty) -> Option<BasicTypeEnum<'ctx>> {
    match ty {
        Ty::Int => Some(context.i64_type().into()),
        Ty::Float => Some(context.f64_type().into()),
        Ty::Bool | Ty::Char => Some(context.i32_type().into()),
        Ty::Void => None,
    }
}

fn define_function<'ctx>(
    context: &'ctx Context,
    builder: &Builder<'ctx>,
    function: &Function,
    fn_value: FunctionValue<'ctx>,
    functions: &HashMap<String, FunctionValue<'ctx>>,
) -> Result<(), String> {
    let blocks: Vec<BasicBlock<'ctx>> = function
        .blocks
        .iter()
        .map(|block| context.append_basic_block(fn_value, &block.label))
        .collect();

    let entry = blocks
        .first()
        .copied()
        .ok_or_else(|| format!("la función '{}' no tiene bloques", function.name))?;
    builder.position_at_end(entry);

    let mut local_ptrs: Vec<PointerValue<'ctx>> = Vec::with_capacity(function.locals.len());
    for (index, local) in function.locals.iter().enumerate() {
        let ty = llvm_type(context, local.ty).ok_or_else(|| {
            format!(
                "el local #{} de '{}' tiene tipo inválido {}",
                index, function.name, local.ty
            )
        })?;
        let name = format!("{}.{}", local.name.as_deref().unwrap_or("tmp"), index);
        let ptr = builder
            .build_alloca(ty, &name)
            .map_err(|error| format!("alloca de '{name}': {error}"))?;
        local_ptrs.push(ptr);
    }

    let value_count = function
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .filter_map(|inst| inst.dst)
        .max()
        .map(|max| (max + 1) as usize)
        .unwrap_or(0);
    let mut values: Vec<Option<BasicValueEnum<'ctx>>> = vec![None; value_count];

    for (block_index, block) in function.blocks.iter().enumerate() {
        if block_index != 0 {
            builder.position_at_end(blocks[block_index]);
        }
        emit_block(
            context,
            builder,
            function,
            block,
            fn_value,
            &blocks,
            &local_ptrs,
            functions,
            &mut values,
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_block<'ctx>(
    context: &'ctx Context,
    builder: &Builder<'ctx>,
    function: &Function,
    block: &Block,
    fn_value: FunctionValue<'ctx>,
    blocks: &[BasicBlock<'ctx>],
    local_ptrs: &[PointerValue<'ctx>],
    functions: &HashMap<String, FunctionValue<'ctx>>,
    values: &mut Vec<Option<BasicValueEnum<'ctx>>>,
) -> Result<(), String> {
    for inst in &block.insts {
        let value = emit_inst(
            context, builder, function, inst, fn_value, local_ptrs, functions, values,
        )?;
        if let (Some(dst), Some(value)) = (inst.dst, value) {
            let slot = values.get_mut(dst as usize).ok_or_else(|| {
                format!(
                    "dst %{dst} fuera del rango de valores de '{}'",
                    function.name
                )
            })?;
            *slot = Some(value);
        }
    }

    let terminator = block
        .terminator
        .as_ref()
        .ok_or_else(|| format!("el bloque '{}' no tiene terminador", block.label))?;
    match &terminator.kind {
        TermKind::Return(value) => match value {
            Some(value) => {
                let value = get_value(values, *value)?;
                builder
                    .build_return(Some(&value))
                    .map_err(|error| format!("return: {error}"))?;
            }
            None => {
                builder
                    .build_return(None)
                    .map_err(|error| format!("return void: {error}"))?;
            }
        },
        TermKind::Jump(target) => {
            let target = block_at(blocks, *target)?;
            builder
                .build_unconditional_branch(target)
                .map_err(|error| format!("jump: {error}"))?;
        }
        TermKind::Branch {
            cond,
            then_block,
            else_block,
        } => {
            let cond = get_value(values, *cond)?.into_int_value();
            let zero = context.i32_type().const_zero();
            let predicate = builder
                .build_int_compare(IntPredicate::NE, cond, zero, "cond")
                .map_err(|error| format!("branch cond: {error}"))?;
            let then_bb = block_at(blocks, *then_block)?;
            let else_bb = block_at(blocks, *else_block)?;
            builder
                .build_conditional_branch(predicate, then_bb, else_bb)
                .map_err(|error| format!("branch: {error}"))?;
        }
        TermKind::Unreachable => {
            builder
                .build_unreachable()
                .map_err(|error| format!("unreachable: {error}"))?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_inst<'ctx>(
    context: &'ctx Context,
    builder: &Builder<'ctx>,
    function: &Function,
    inst: &cls_cir::Inst,
    fn_value: FunctionValue<'ctx>,
    local_ptrs: &[PointerValue<'ctx>],
    functions: &HashMap<String, FunctionValue<'ctx>>,
    values: &mut [Option<BasicValueEnum<'ctx>>],
) -> Result<Option<BasicValueEnum<'ctx>>, String> {
    match &inst.kind {
        InstKind::Param(index) => {
            let value = fn_value.get_nth_param(*index as u32).ok_or_else(|| {
                format!(
                    "la función '{}' no tiene el parámetro #{}",
                    function.name, index
                )
            })?;
            Ok(Some(value))
        }
        InstKind::Const(value) => Ok(Some(constant(context, *value))),
        InstKind::LocalGet { local } => {
            let ptr = local_ptr(local_ptrs, *local)?;
            let local_ty = function
                .local(*local)
                .map(|local| local.ty)
                .ok_or_else(|| format!("local #{local} sin tipo"))?;
            let ty = llvm_type(context, local_ty)
                .ok_or_else(|| format!("local #{local} con tipo inválido {local_ty}"))?;
            let value = builder
                .build_load(ty, ptr, "load")
                .map_err(|error| format!("local.get: {error}"))?;
            Ok(Some(value))
        }
        InstKind::LocalSet { local, value } => {
            let ptr = local_ptr(local_ptrs, *local)?;
            let value = get_value(values, *value)?;
            builder
                .build_store(ptr, value)
                .map_err(|error| format!("local.set: {error}"))?;
            Ok(None)
        }
        InstKind::Bin { op, ty, lhs, rhs } => {
            let lhs = get_value(values, *lhs)?;
            let rhs = get_value(values, *rhs)?;
            Ok(Some(binary(builder, *op, *ty, lhs, rhs)?))
        }
        InstKind::Cmp { op, ty, lhs, rhs } => {
            let lhs = get_value(values, *lhs)?;
            let rhs = get_value(values, *rhs)?;
            Ok(Some(compare(builder, context, *op, *ty, lhs, rhs)?))
        }
        InstKind::Un { op, ty, value } => {
            let value = get_value(values, *value)?;
            Ok(Some(unary(builder, context, *op, *ty, value)?))
        }
        InstKind::Cast { from, to, value } => {
            let value = get_value(values, *value)?;
            let cast = cast_value(builder, context, *from, *to, value)?;
            Ok(Some(cast))
        }
        InstKind::Call { callee, args, ret } => {
            let function = functions
                .get(callee)
                .copied()
                .ok_or_else(|| format!("no existe la función/extern '{callee}'"))?;
            let args: Vec<BasicMetadataValueEnum<'ctx>> = args
                .iter()
                .map(|arg| get_value(values, *arg).map(Into::into))
                .collect::<Result<_, _>>()?;
            let call = builder
                .build_call(function, &args, "call")
                .map_err(|error| format!("call '{callee}': {error}"))?;
            if *ret == Ty::Void {
                Ok(None)
            } else {
                Ok(Some(call.try_as_basic_value().unwrap_basic()))
            }
        }
    }
}

fn constant<'ctx>(context: &'ctx Context, value: ConstValue) -> BasicValueEnum<'ctx> {
    match value {
        ConstValue::Int(value) => context.i64_type().const_int(value as u64, true).into(),
        ConstValue::Float(bits) => context.f64_type().const_float(f64::from_bits(bits)).into(),
        ConstValue::Bool(value) => context.i32_type().const_int(value as u64, false).into(),
        ConstValue::Char(value) => context.i32_type().const_int(value as u64, false).into(),
    }
}

fn binary<'ctx>(
    builder: &Builder<'ctx>,
    op: BinOp,
    ty: Ty,
    lhs: BasicValueEnum<'ctx>,
    rhs: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, String> {
    if ty == Ty::Float {
        let lhs = lhs.into_float_value();
        let rhs = rhs.into_float_value();
        let value = match op {
            BinOp::Add => builder.build_float_add(lhs, rhs, "fadd"),
            BinOp::Sub => builder.build_float_sub(lhs, rhs, "fsub"),
            BinOp::Mul => builder.build_float_mul(lhs, rhs, "fmul"),
            BinOp::Div => builder.build_float_div(lhs, rhs, "fdiv"),
            BinOp::Rem => builder.build_float_rem(lhs, rhs, "frem"),
            other => return Err(format!("operación {} no válida para Float", other.name())),
        }
        .map_err(|error| format!("float {}: {error}", op.name()))?;
        return Ok(value.into());
    }

    let lhs = lhs.into_int_value();
    let rhs = rhs.into_int_value();
    let value = match op {
        BinOp::Add => builder.build_int_add(lhs, rhs, "add"),
        BinOp::Sub => builder.build_int_sub(lhs, rhs, "sub"),
        BinOp::Mul => builder.build_int_mul(lhs, rhs, "mul"),
        BinOp::Div => builder.build_int_signed_div(lhs, rhs, "sdiv"),
        BinOp::Rem => builder.build_int_signed_rem(lhs, rhs, "srem"),
        BinOp::And => builder.build_and(lhs, rhs, "and"),
        BinOp::Or => builder.build_or(lhs, rhs, "or"),
        BinOp::Xor => builder.build_xor(lhs, rhs, "xor"),
        BinOp::Shl => builder.build_left_shift(lhs, rhs, "shl"),
        BinOp::Shr => builder.build_right_shift(lhs, rhs, true, "shr"),
        BinOp::Pow => {
            return Err("`**` debe bajar a una llamada runtime, no a BinOp::Pow".to_owned())
        }
    }
    .map_err(|error| format!("int {}: {error}", op.name()))?;
    Ok(value.into())
}

fn compare<'ctx>(
    builder: &Builder<'ctx>,
    context: &'ctx Context,
    op: CmpOp,
    ty: Ty,
    lhs: BasicValueEnum<'ctx>,
    rhs: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, String> {
    let predicate = if ty == Ty::Float {
        let predicate = match op {
            CmpOp::Eq => FloatPredicate::OEQ,
            CmpOp::Ne => FloatPredicate::UNE,
            CmpOp::Lt => FloatPredicate::OLT,
            CmpOp::Le => FloatPredicate::OLE,
            CmpOp::Gt => FloatPredicate::OGT,
            CmpOp::Ge => FloatPredicate::OGE,
        };
        builder
            .build_float_compare(
                predicate,
                lhs.into_float_value(),
                rhs.into_float_value(),
                "fcmp",
            )
            .map_err(|error| format!("fcmp: {error}"))?
    } else {
        let predicate = match op {
            CmpOp::Eq => IntPredicate::EQ,
            CmpOp::Ne => IntPredicate::NE,
            CmpOp::Lt => IntPredicate::SLT,
            CmpOp::Le => IntPredicate::SLE,
            CmpOp::Gt => IntPredicate::SGT,
            CmpOp::Ge => IntPredicate::SGE,
        };
        builder
            .build_int_compare(
                predicate,
                lhs.into_int_value(),
                rhs.into_int_value(),
                "icmp",
            )
            .map_err(|error| format!("icmp: {error}"))?
    };
    // La ABI interna representa Bool como i32 (0/1), igual que WASM.
    let value = builder
        .build_int_z_extend(predicate, context.i32_type(), "bool")
        .map_err(|error| format!("bool: {error}"))?;
    Ok(value.into())
}

fn unary<'ctx>(
    builder: &Builder<'ctx>,
    context: &'ctx Context,
    op: UnOp,
    ty: Ty,
    value: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, String> {
    match op {
        UnOp::Neg if ty == Ty::Float => {
            let value = builder
                .build_float_neg(value.into_float_value(), "fneg")
                .map_err(|error| format!("fneg: {error}"))?;
            Ok(value.into())
        }
        UnOp::Neg => {
            let value = builder
                .build_int_neg(value.into_int_value(), "neg")
                .map_err(|error| format!("neg: {error}"))?;
            Ok(value.into())
        }
        UnOp::BitNot => {
            let value = builder
                .build_not(value.into_int_value(), "not")
                .map_err(|error| format!("bitnot: {error}"))?;
            Ok(value.into())
        }
        UnOp::Not => {
            let value = value.into_int_value();
            let one = context.i32_type().const_int(1, false);
            let value = builder
                .build_xor(value, one, "lnot")
                .map_err(|error| format!("lnot: {error}"))?;
            Ok(value.into())
        }
    }
}

fn cast_value<'ctx>(
    builder: &Builder<'ctx>,
    context: &'ctx Context,
    from: Ty,
    to: Ty,
    value: BasicValueEnum<'ctx>,
) -> Result<BasicValueEnum<'ctx>, String> {
    let value = match (from, to) {
        (Ty::Int, Ty::Float) => {
            let value = builder
                .build_signed_int_to_float(value.into_int_value(), context.f64_type(), "itof")
                .map_err(|error| format!("itof: {error}"))?;
            value.into()
        }
        (Ty::Float, Ty::Int) => {
            let value = builder
                .build_float_to_signed_int(value.into_float_value(), context.i64_type(), "ftoi")
                .map_err(|error| format!("ftoi: {error}"))?;
            value.into()
        }
        (Ty::Int, Ty::Bool) | (Ty::Int, Ty::Char) => {
            let value = builder
                .build_int_truncate(value.into_int_value(), context.i32_type(), "trunc")
                .map_err(|error| format!("trunc: {error}"))?;
            value.into()
        }
        (Ty::Bool, Ty::Int) | (Ty::Char, Ty::Int) => {
            let value = builder
                .build_int_z_extend(value.into_int_value(), context.i64_type(), "zext")
                .map_err(|error| format!("zext: {error}"))?;
            value.into()
        }
        _ => return Err(format!("cast CIR no soportado en codegen: {from} -> {to}")),
    };
    Ok(value)
}

fn get_value<'ctx>(
    values: &[Option<BasicValueEnum<'ctx>>],
    id: ValueId,
) -> Result<BasicValueEnum<'ctx>, String> {
    values
        .get(id as usize)
        .copied()
        .flatten()
        .ok_or_else(|| format!("valor %{id} sin definir en codegen"))
}

fn local_ptr<'ctx>(
    local_ptrs: &[PointerValue<'ctx>],
    local: u32,
) -> Result<PointerValue<'ctx>, String> {
    local_ptrs
        .get(local as usize)
        .copied()
        .ok_or_else(|| format!("local #{local} fuera de rango"))
}

fn block_at<'ctx>(blocks: &[BasicBlock<'ctx>], target: u32) -> Result<BasicBlock<'ctx>, String> {
    blocks
        .get(target as usize)
        .copied()
        .ok_or_else(|| format!("bloque #{target} fuera de rango"))
}

fn aot_options(req: &BackendRequest<'_>) -> (LlvmRelocMode, LlvmCodeModel) {
    let BackendSpecific::Aot(options) = &req.options.specific else {
        return (LlvmRelocMode::Default, LlvmCodeModel::Default);
    };
    let reloc = match options.reloc {
        cls_backend_api::RelocModel::Default => LlvmRelocMode::Default,
        cls_backend_api::RelocModel::Static => LlvmRelocMode::Static,
        cls_backend_api::RelocModel::Pic => LlvmRelocMode::PIC,
        cls_backend_api::RelocModel::DynamicNoPic => LlvmRelocMode::DynamicNoPic,
    };
    let code_model = match options.code_model {
        cls_backend_api::CodeModel::Default => LlvmCodeModel::Default,
        cls_backend_api::CodeModel::Small => LlvmCodeModel::Small,
        cls_backend_api::CodeModel::Kernel => LlvmCodeModel::Kernel,
        cls_backend_api::CodeModel::Medium => LlvmCodeModel::Medium,
        cls_backend_api::CodeModel::Large => LlvmCodeModel::Large,
    };
    (reloc, code_model)
}

fn optimization_level(level: cls_backend_api::OptLevel) -> OptimizationLevel {
    match level {
        cls_backend_api::OptLevel::None => OptimizationLevel::None,
        cls_backend_api::OptLevel::Less => OptimizationLevel::Less,
        cls_backend_api::OptLevel::Default => OptimizationLevel::Default,
        cls_backend_api::OptLevel::Aggressive
        | cls_backend_api::OptLevel::Size
        | cls_backend_api::OptLevel::SizeMin => OptimizationLevel::Aggressive,
    }
}

fn object_format(triple: &str) -> ObjectFormat {
    let lower = triple.to_ascii_lowercase();
    if lower.contains("windows") || lower.contains("msvc") {
        ObjectFormat::Coff
    } else if lower.contains("apple") || lower.contains("darwin") || lower.contains("macos") {
        ObjectFormat::MachO
    } else {
        ObjectFormat::Elf
    }
}

/// Símbolo físico de una función CIR.
///
/// En un ejecutable, el `main` CLS no puede llamarse `main`: ese símbolo lo
/// define el runtime C (CRT). Se emite como `cls_entry` y el runtime lo llama
/// con la misma ABI `i64 (i64)`.
fn function_symbol(name: &str, output: OutputKind) -> String {
    if output == OutputKind::Executable && name == "main" {
        "cls_entry".to_owned()
    } else {
        name.to_owned()
    }
}

fn native_symbols(module: &CirModule, output: OutputKind) -> Vec<NativeSymbol> {
    module
        .functions
        .iter()
        .map(|function| NativeSymbol {
            export_name: function.name.clone(),
            symbol: function_symbol(&function.name, output),
            kind: if function.name == "main" {
                SymbolKind::Entry
            } else {
                SymbolKind::Function
            },
            params: function
                .params
                .iter()
                .filter_map(|param| abi_type(param.ty))
                .collect(),
            ret: abi_type(function.ret),
        })
        .collect()
}

fn export_signatures(module: &CirModule) -> Vec<ExportSig> {
    module
        .functions
        .iter()
        .map(|function| ExportSig {
            name: function.name.clone(),
            params: function
                .params
                .iter()
                .map(|param| kind_code(param.ty))
                .collect(),
            param_elems: function.params.iter().map(|_| -1).collect(),
            ret: kind_code(function.ret),
            ret_elem: -1,
            param_types: function
                .params
                .iter()
                .filter_map(|param| type_desc(param.ty))
                .collect(),
            ret_type: type_desc(function.ret),
        })
        .collect()
}

fn abi_type(ty: Ty) -> Option<AbiType> {
    match ty {
        Ty::Int => Some(AbiType::I64),
        Ty::Float => Some(AbiType::F64),
        Ty::Bool | Ty::Char => Some(AbiType::I32),
        Ty::Void => None,
    }
}

fn kind_code(ty: Ty) -> i64 {
    match ty {
        Ty::Int => 0,
        Ty::Float => 1,
        Ty::Bool => 2,
        Ty::Char => 3,
        Ty::Void => 9,
    }
}

fn type_desc(ty: Ty) -> Option<TypeDesc> {
    let kind = match ty {
        Ty::Void => return None,
        other => kind_code(other),
    };
    Some(TypeDesc {
        kind,
        elem: None,
        value: None,
        shape: Vec::new(),
    })
}

fn backend_hash(object: &[u8], triple: &str, llvm_version: Option<&str>, module: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in object
        .iter()
        .copied()
        .chain(triple.bytes())
        .chain(module.bytes())
        .chain(llvm_version.unwrap_or("").bytes())
    {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
