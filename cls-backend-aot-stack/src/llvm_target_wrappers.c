/*
 * Wrappers para las funciones `LLVMInitializeAll*`/`LLVMInitializeNative*`.
 *
 * En llvm-c/Target.h esas funciones son `static inline`, así que llvm-sys no
 * puede enlazarlas directamente. llvm-sys normalmente compila este mismo
 * archivo, pero su build script exige `llvm-config` y las libs estáticas del
 * SDK. Como nosotros enlazamos LLVM-C.dll dinámicamente, compilamos los
 * wrappers acá y dejamos que llvm-sys corra con `no-llvm-linking` +
 * `disable-alltargets-init`.
 */
#include <llvm-c/Target.h>

void LLVM_InitializeAllTargetInfos(void) {
    LLVMInitializeAllTargetInfos();
}

void LLVM_InitializeAllTargets(void) {
    LLVMInitializeAllTargets();
}

void LLVM_InitializeAllTargetMCs(void) {
    LLVMInitializeAllTargetMCs();
}

void LLVM_InitializeAllAsmPrinters(void) {
    LLVMInitializeAllAsmPrinters();
}

void LLVM_InitializeAllAsmParsers(void) {
    LLVMInitializeAllAsmParsers();
}

void LLVM_InitializeAllDisassemblers(void) {
    LLVMInitializeAllDisassemblers();
}

/* Estas funciones devuelven true (no cero) si fallan. */
LLVMBool LLVM_InitializeNativeTarget(void) {
    return LLVMInitializeNativeTarget();
}

LLVMBool LLVM_InitializeNativeAsmParser(void) {
    return LLVMInitializeNativeAsmParser();
}

LLVMBool LLVM_InitializeNativeAsmPrinter(void) {
    return LLVMInitializeNativeAsmPrinter();
}

LLVMBool LLVM_InitializeNativeDisassembler(void) {
    return LLVMInitializeNativeDisassembler();
}
