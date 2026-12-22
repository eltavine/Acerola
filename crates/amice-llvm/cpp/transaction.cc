// LLVM owns the destination module. Only the contents of a fully validated
// candidate may replace it. Keep the destination address and context stable.
#include "amice_ffi.h"
#include <llvm/ADT/DenseMap.h>
#include <llvm/Config/llvm-config.h>
#include <llvm/IR/GlobalAlias.h>
#include <llvm/IR/GlobalIFunc.h>
#include <llvm/IR/LLVMContext.h>
#include <llvm/IR/Metadata.h>
#include <map>
#include <memory>
#include <tuple>

namespace {
char *diagnostic(const std::string &text) {
    auto *buf = static_cast<char *>(std::malloc(text.size() + 1));
    if (!buf) std::abort();
    std::memcpy(buf, text.c_str(), text.size() + 1);
    return buf;
}

bool sameInlineAsm(const llvm::Module &a, const llvm::Module &b) {
#if LLVM_VERSION_MAJOR >= 23
    // GlobalAsmFragment has no equality operator. Both text and per-fragment
    // CPU / feature properties must survive a transaction in their original order.
    const auto lhs = a.getModuleInlineAsm();
    const auto rhs = b.getModuleInlineAsm();
    if (lhs.size() != rhs.size()) return false;
    for (size_t i = 0; i < lhs.size(); ++i) {
        if (lhs[i].Asm != rhs[i].Asm || !lhs[i].hasSameProperties(rhs[i])) return false;
    }
    return true;
#else
    return a.getModuleInlineAsm() == b.getModuleInlineAsm();
#endif
}

bool sameABI(const llvm::Function &a, const llvm::Function &b) {
    if (a.getCallingConv() != b.getCallingConv()) return false;
    // Compare ABI attributes only. Memory effects and optimization hints may
    // legitimately change when a pass adds memory accesses or synchronization.
    for (unsigned index = 0; index <= a.arg_size(); ++index) {
        for (auto kind :
             {llvm::Attribute::SExt, llvm::Attribute::ZExt, llvm::Attribute::InReg, llvm::Attribute::StructRet,
              llvm::Attribute::ByVal, llvm::Attribute::InAlloca, llvm::Attribute::Preallocated,
              llvm::Attribute::Nest, llvm::Attribute::SwiftSelf, llvm::Attribute::SwiftError,
#if LLVM_VERSION_MAJOR >= 13
              llvm::Attribute::SwiftAsync, llvm::Attribute::ByRef,
#endif
              llvm::Attribute::Alignment}) {
            if (a.getAttributes().getAttributeAtIndex(index, kind) !=
                b.getAttributes().getAttributeAtIndex(index, kind))
                return false;
        }
    }
    return true;
}

// Frontends can emit mismatched declarations for ABI-specific runtime calls
// (e.g. _CxxThrowException on i686). Reject new mismatches, including extra
// occurrences of the same edge, without rejecting a pre-existing difference.
using Edge = std::tuple<llvm::StringRef, llvm::StringRef, unsigned, unsigned>;
using Mismatches = std::map<Edge, unsigned>;
Mismatches mismatches(const llvm::Module &module) {
    Mismatches result;
    for (const auto &fn : module) {
        for (const auto &bb : fn) {
            for (const auto &inst : bb) {
                const auto *call = llvm::dyn_cast<llvm::CallBase>(&inst);
                if (!call) continue;
                const auto *callee =
                    llvm::dyn_cast<llvm::Function>(call->getCalledOperand()->stripPointerCastsAndAliases());
                if (!callee || callee->isIntrinsic() || call->getCallingConv() == callee->getCallingConv())
                    continue;
                ++result[{fn.getName(), callee->getName(), call->getCallingConv(), callee->getCallingConv()}];
            }
        }
    }
    return result;
}
} // namespace

extern "C" {
llvm::Module *amice_module_clone_candidate(llvm::Module &source) {
    std::unique_ptr<llvm::Module> copy(llvm::unwrap(LLVMCloneModule(llvm::wrap(&source))));
    if (!copy) return nullptr;
#if LLVM_VERSION_MAJOR < 21
    // LLVM 18-20 clone global initializers before the function bodies. A
    // blockaddress can consequently pair a cloned function with a source
    // block. Deleting the source would replace that constant with address 1.
    // CloneModule preserves function and block order. Fix the constants
    // before a pass can reorder blocks or inspect the cloned globals.
    auto original = source.begin();
    for (auto &fn : *copy) {
        if (original == source.end() || original->getName() != fn.getName()) return nullptr;
        std::vector<llvm::BlockAddress *> stale;
        for (auto *user : fn.users()) {
            auto *address = llvm::dyn_cast<llvm::BlockAddress>(user);
            if (address && address->getBasicBlock()->getParent() == &*original)
                stale.push_back(address);
        }
        if (!stale.empty()) {
            if (original->size() != fn.size()) return nullptr;
            llvm::DenseMap<const llvm::BasicBlock *, llvm::BasicBlock *> blocks;
            auto old = original->begin();
            for (auto &block : fn) blocks[&*old++] = &block;
            for (auto *address : stale) {
                auto *block = blocks.lookup(address->getBasicBlock());
                address->replaceAllUsesWith(llvm::BlockAddress::get(&fn, block));
                address->destroyConstant();
            }
        }
        ++original;
    }
#endif
    return copy.release();
}

void amice_module_emit_error(const llvm::Module &m, const char *message, size_t size) {
    m.getContext().emitError(llvm::StringRef(message, size));
}

bool amice_module_is_materialized(const llvm::Module &m) { return m.isMaterialized(); }

char *amice_module_check_candidate(const llvm::Module &original, const llvm::Module &candidate) {
    if (&original.getContext() != &candidate.getContext() || !candidate.isMaterialized() ||
        original.getTargetTriple() != candidate.getTargetTriple() ||
        original.getDataLayoutStr() != candidate.getDataLayoutStr() ||
        !sameInlineAsm(original, candidate) ||
        original.getModuleIdentifier() != candidate.getModuleIdentifier() ||
        original.getSourceFileName() != candidate.getSourceFileName())
        return diagnostic("module identity, target or inline assembly changed");
    for (const auto &gv : original.global_values()) {
        if (gv.hasLocalLinkage() || !gv.hasName()) continue;
        const auto *next = candidate.getNamedValue(gv.getName());
        if (!next || next->getValueID() != gv.getValueID() || next->getAddressSpace() != gv.getAddressSpace() ||
            next->getThreadLocalMode() != gv.getThreadLocalMode() || next->isDeclaration() != gv.isDeclaration())
            return diagnostic("external symbol changed: " + gv.getName().str());
        // Appending lists (e.g. llvm.used and constructors) may grow.
        if (gv.hasAppendingLinkage() && next->hasAppendingLinkage()) {
            auto *oldList = llvm::dyn_cast<llvm::ArrayType>(gv.getValueType());
            auto *newList = llvm::dyn_cast<llvm::ArrayType>(next->getValueType());
            if (oldList && newList && oldList->getElementType() == newList->getElementType() &&
                oldList->getNumElements() <= newList->getNumElements())
                continue;
            return diagnostic("appending list changed: " + gv.getName().str());
        }
        if (next->getValueType() != gv.getValueType() || next->getDLLStorageClass() != gv.getDLLStorageClass())
            return diagnostic("external symbol type or storage changed: " + gv.getName().str());
        if (auto *var = llvm::dyn_cast<llvm::GlobalVariable>(&gv)) {
            auto *replacement = llvm::cast<llvm::GlobalVariable>(next);
            // String encryption can localize a discardable unnamed literal.
            if (var->hasLinkOnceODRLinkage() && var->hasGlobalUnnamedAddr() && var->isConstant() &&
                replacement->hasInternalLinkage())
                continue;
            if (var->isConstant() != replacement->isConstant() || var->getAlign() != replacement->getAlign())
                return diagnostic("external global storage changed: " + gv.getName().str());
        }
        if (next->getLinkage() != gv.getLinkage() || next->getVisibility() != gv.getVisibility())
            return diagnostic("external symbol linkage changed: " + gv.getName().str());
        if (auto *fn = llvm::dyn_cast<llvm::Function>(&gv)) {
            if (!sameABI(*fn, *llvm::cast<llvm::Function>(next)))
                return diagnostic("external function ABI changed: " + fn->getName().str());
        }
    }
    auto after = mismatches(candidate);
    if (!after.empty()) {
        auto before = mismatches(original);
        for (const auto &entry : after) {
            const auto &edge = entry.first;
            if (entry.second > before[edge])
                return diagnostic("direct call ABI mismatch: " + std::get<0>(edge).str() + " -> " +
                                  std::get<1>(edge).str());
        }
    }
    return nullptr;
}

void amice_module_commit_candidate(llvm::Module &dst, llvm::Module &src) {
    // Do not use Module::operator= here. LLVM 18/19 lack it, and moving
    // NamedMDList alone would not rebuild the module's metadata name lookups.
    while (!dst.named_metadata_empty())
        dst.eraseNamedMetadata(&*dst.named_metadata_begin());
    // Break cycles in the old values only. Module::dropAllReferences would
    // put the host-owned module itself into a destruction-only state.
    for (auto &fn : dst)
        fn.dropAllReferences();
    for (auto &gv : dst.globals())
        gv.dropAllReferences();
    for (auto &alias : dst.aliases())
        alias.dropAllReferences();
    for (auto &ifunc : dst.ifuncs())
        ifunc.dropAllReferences();
    while (!dst.global_empty())
        dst.global_begin()->eraseFromParent();
    // Windows LLVM 18/19 do not export the list removal hook used by clear().
    while (!dst.empty())
        dst.begin()->eraseFromParent();
    while (!dst.alias_empty())
        dst.alias_begin()->eraseFromParent();
    while (!dst.ifunc_empty())
        dst.ifunc_begin()->eraseFromParent();
    dst.getComdatSymbolTable().swap(src.getComdatSymbolTable());
    dst.getFunctionList().splice(dst.end(), src.getFunctionList());
#if LLVM_VERSION_MAJOR >= 17
    while (!src.global_empty()) {
        auto *gv = &*src.global_begin();
        src.removeGlobalVariable(gv);
        dst.insertGlobalVariable(gv);
    }
    while (!src.alias_empty()) {
        auto *alias = &*src.alias_begin();
        src.removeAlias(alias);
        dst.insertAlias(alias);
    }
    while (!src.ifunc_empty()) {
        auto *ifunc = &*src.ifunc_begin();
        src.removeIFunc(ifunc);
        dst.insertIFunc(ifunc);
    }
#else
    dst.getGlobalList().splice(dst.global_end(), src.getGlobalList());
    dst.getAliasList().splice(dst.alias_end(), src.getAliasList());
    dst.getIFuncList().splice(dst.ifunc_end(), src.getIFuncList());
#endif
    for (auto &md : src.named_metadata()) {
        auto *copy = dst.getOrInsertNamedMetadata(md.getName());
        for (auto *node : md.operands())
            copy->addOperand(node);
    }
}
}
