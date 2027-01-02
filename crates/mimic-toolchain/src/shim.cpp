// C entry points for the linker and C compiler embedded in `mimic`.
//
// LLD is linked from its static libraries; Clang's driver is compiled from
// clang/tools/driver of the same LLVM release (driver.cpp, cc1_main.cpp,
// cc1as_main.cpp), so `mimic cc` behaves exactly like `clang`.

#include "lld/Common/Driver.h"
#include "llvm/ADT/ArrayRef.h"
#include "llvm/Object/Archive.h"
#include "llvm/Object/ArchiveWriter.h"
#include "llvm/Support/Error.h"
#include "llvm/Support/Path.h"
#include <cstring>
#include "llvm/Support/LLVMDriver.h"
#include "llvm/Support/raw_ostream.h"

#include <vector>
#include <thread>
#include <atomic>
#include <algorithm>
#include <string>
#include <unordered_set>
#include "llvm/Bitcode/BitcodeReader.h"
#include "llvm/Bitcode/BitcodeWriter.h"
#include "llvm/IR/LLVMContext.h"
#include "llvm/IR/LegacyPassManager.h"
#include "llvm/IR/Module.h"
#include "llvm/Support/FileSystem.h"
#include "llvm/Support/MemoryBuffer.h"
#include "llvm/Target/TargetMachine.h"
#include "llvm/IR/Constants.h"
#include "llvm/IR/GlobalAlias.h"
#include "llvm/IR/GlobalIFunc.h"
#include "llvm/Transforms/Utils/Cloning.h"
#include "llvm/Transforms/Utils/ValueMapper.h"
#include <functional>
#include <map>
#include <set>
#include <unordered_map>
#include "llvm/IR/DiagnosticInfo.h"
#include "llvm/IR/DiagnosticPrinter.h"
#include "llvm/Passes/PassBuilder.h"
#include "llvm/Passes/StandardInstrumentations.h"
#include "llvm/ProfileData/InstrProfReader.h"
#include "llvm/ProfileData/InstrProfWriter.h"
#include "llvm/Support/PGOOptions.h"
#include "llvm/Support/VirtualFileSystem.h"
#include "llvm-c/Core.h"
#include "llvm-c/TargetMachine.h"

LLD_HAS_DRIVER(elf)
LLD_HAS_DRIVER(macho)
LLD_HAS_DRIVER(coff)
LLD_HAS_DRIVER(mingw)
LLD_HAS_DRIVER(wasm)

// argv[0] selects the flavour, as for the real tools:
// ld.lld (ELF), ld64.lld (Mach-O), lld-link (COFF), wasm-ld (WebAssembly).
extern "C" int mimic_lld_main(int argc, const char **argv) {
    std::vector<const char *> args(argv, argv + argc);
    lld::Result r = lld::lldMain(args, llvm::outs(), llvm::errs(), LLD_ALL_DRIVERS);
    llvm::outs().flush();
    llvm::errs().flush();
    return r.retCode;
}

// LLD for a build inside this process (no second process to start): what it
// prints is kept and handed back in *msg (malloc'd, or NULL), not printed.
extern "C" int mimic_lld_link(int argc, const char **argv, char **msg) {
    std::vector<const char *> args(argv, argv + argc);
    std::string out, err;
    llvm::raw_string_ostream o(out), e(err);
    lld::Result r = lld::lldMain(args, o, e, LLD_ALL_DRIVERS);
    o.flush();
    e.flush();
    std::string all = out + err;
    *msg = all.empty() ? nullptr : strdup(all.c_str());
    return r.retCode;
}

int clang_main(int argc, char **argv, const llvm::ToolContext &);

// `mimic cc …`: the clang driver. When it needs to re-execute itself (it
// rarely does: cc1 runs in-process), it runs `<mimic> cc -cc1 …`.
extern "C" int mimic_clang_main(int argc, char **argv, const char *self_path) {
    llvm::ToolContext ctx;
    ctx.Path = self_path;
    ctx.PrependArg = "cc";
    ctx.NeedsPrependArg = true;
    return clang_main(argc, argv, ctx);
}

// Write a static library with a symbol index (what `ar rcs` + `ranlib` do).
// kind: 0 = GNU (ELF, WASM), 1 = Darwin (Mach-O), 2 = COFF (Windows).
// On failure returns 1 and copies the message into err.
extern "C" int mimic_write_archive(const char *out, int kind, int n, const char **members, char *err, size_t errlen) {
    auto fail = [&](llvm::Error e) {
        std::string m = llvm::toString(std::move(e));
        std::strncpy(err, m.c_str(), errlen - 1);
        err[errlen - 1] = 0;
        return 1;
    };
    std::vector<llvm::NewArchiveMember> ms;
    for (int i = 0; i < n; i++) {
        auto m = llvm::NewArchiveMember::getFile(members[i], /*Deterministic=*/true);
        if (!m)
            return fail(m.takeError());
        m->MemberName = llvm::sys::path::filename(members[i]);
        ms.push_back(std::move(*m));
    }
    llvm::object::Archive::Kind k = kind == 1 ? llvm::object::Archive::K_DARWIN
                                    : kind == 2 ? llvm::object::Archive::K_COFF
                                                : llvm::object::Archive::K_GNU;
    if (llvm::Error e = llvm::writeArchive(out, ms, llvm::SymtabWritingMode::NormalSymtab, k,
                                           /*Deterministic=*/true, /*Thin=*/false))
        return fail(std::move(e));
    return 0;
}

#include "llvm/MC/MCSubtargetInfo.h"
#include "llvm/MC/TargetRegistry.h"
#include "llvm/Support/TargetSelect.h"
#include "llvm/TargetParser/Triple.h"
#include <mutex>
#include <functional>
#include <map>
#include <set>
#include "llvm/TextAPI/InterfaceFile.h"
#include "llvm/TextAPI/TextAPIReader.h"
#include "llvm/Support/SHA256.h"

// Register every target once. LLVM's registry is a plain linked list: two
// threads registering at once can link a target to itself, and every later
// lookup then loops forever (tests call these from several threads).
static void init_targets() {
    static std::once_flag once;
    std::call_once(once, [] {
        llvm::InitializeAllTargetInfos();
        llvm::InitializeAllTargets();
        llvm::InitializeAllTargetMCs();
    });
}

// List the CPU models (what = 0) or features (what = 1) LLVM knows for a triple.
extern "C" int mimic_list_cpus(const char *triple, int what, void (*cb)(const char *, const char *, void *), void *ud) {
    init_targets();
    std::string err;
    llvm::Triple tt(triple);
    const llvm::Target *t = llvm::TargetRegistry::lookupTarget(tt, err);
    if (!t)
        return 1;
    std::unique_ptr<llvm::MCSubtargetInfo> sti(t->createMCSubtargetInfo(tt, "", ""));
    if (!sti)
        return 1;
    if (what == 0) {
        for (const auto &d : sti->getAllProcessorDescriptions())
            cb(d.key(), "", ud);
    } else {
        for (const auto &f : sti->getAllProcessorFeatures())
            cb(f.key(), f.desc(), ud);
    }
    return 0;
}

// ---- target introspection: everything comes from the linked LLVM ----------

// kind: 0 = architectures, 1 = vendors, 2 = operating systems,
// 3 = environments (ABIs), 4 = code generators (name, description).
extern "C" void mimic_llvm_names(int kind, void (*cb)(const char *, const char *, void *), void *ud) {
    using llvm::Triple;
    std::string a, b;
    switch (kind) {
    case 0:
        for (int i = 1; i <= Triple::LastArchType; i++) {
            a = Triple::getArchTypeName((Triple::ArchType)i).str();
            cb(a.c_str(), "", ud);
        }
        break;
    case 1:
        for (int i = 1; i <= Triple::LastVendorType; i++) {
            a = Triple::getVendorTypeName((Triple::VendorType)i).str();
            cb(a.c_str(), "", ud);
        }
        break;
    case 2:
        for (int i = 1; i <= Triple::LastOSType; i++) {
            a = Triple::getOSTypeName((Triple::OSType)i).str();
            cb(a.c_str(), "", ud);
        }
        break;
    case 3:
        for (int i = 1; i <= Triple::LastEnvironmentType; i++) {
            a = Triple::getEnvironmentTypeName((Triple::EnvironmentType)i).str();
            cb(a.c_str(), "", ud);
        }
        break;
    default:
        init_targets();
        for (const auto &t : llvm::TargetRegistry::targets()) {
            a = t.getName();
            b = t.getShortDescription();
            cb(a.c_str(), b.c_str(), ud);
        }
    }
}

// Normalise a triple with LLVM's own parser and report what it understood.
// out gets "<normalized>\t<arch>\t<vendor>\t<os>\t<env>\t<backend>" where
// backend is the code generator's name, or empty when there is none.
extern "C" void mimic_llvm_triple(const char *in, char *out, size_t outlen) {
    using llvm::Triple;
    init_targets();
    Triple t(Triple::normalize(in));
    std::string err;
    const llvm::Target *tg = t.getArch() == Triple::UnknownArch ? nullptr : llvm::TargetRegistry::lookupTarget(t, err);
    std::string s = t.str() + "\t" + Triple::getArchTypeName(t.getArch()).str() + "\t" +
                    (t.getVendor() == Triple::UnknownVendor ? std::string() : Triple::getVendorTypeName(t.getVendor()).str()) + "\t" +
                    (t.getOS() == Triple::UnknownOS ? std::string() : Triple::getOSTypeName(t.getOS()).str()) + "\t" +
                    (t.getEnvironment() == Triple::UnknownEnvironment ? std::string() : Triple::getEnvironmentTypeName(t.getEnvironment()).str()) + "\t" +
                    (tg ? tg->getName() : "");
    std::strncpy(out, s.c_str(), outlen - 1);
    out[outlen - 1] = 0;
}

// Is `cpu` a CPU name (or alias) LLVM accepts for `triple`? -1 = no backend.
extern "C" int mimic_cpu_valid(const char *triple, const char *cpu) {
    init_targets();
    std::string err;
    llvm::Triple tt(triple);
    const llvm::Target *t = llvm::TargetRegistry::lookupTarget(tt, err);
    if (!t)
        return -1;
    std::unique_ptr<llvm::MCSubtargetInfo> sti(t->createMCSubtargetInfo(tt, "", ""));
    return sti && sti->isCPUStringValid(cpu) ? 1 : 0;
}

// Does LLVM's model of `cpu` with `features` (a target machine's CPU and
// feature list) have every feature `want` names ("+crc,+lse")? The host's
// features list can be empty (macOS on arm64), so a CPU's features come
// from its name. -1 = no backend. Registers only this machine's own
// target, as the code generator does (all of them cost every build time).
extern "C" int mimic_cpu_has(const char *triple, const char *cpu, const char *features, const char *want) {
    static std::once_flag once;
    std::call_once(once, [] {
        llvm::InitializeNativeTarget();
    });
    std::string err;
    llvm::Triple tt(triple);
    const llvm::Target *t = llvm::TargetRegistry::lookupTarget(tt, err);
    if (!t)
        return -1;
    std::unique_ptr<llvm::MCSubtargetInfo> sti(t->createMCSubtargetInfo(tt, cpu, features));
    if (!sti)
        return -1;
    return sti->checkFeatures(want) ? 1 : 0;
}

// How much machine code a module needs, in instructions: a function left
// unoptimised (`optnone`, debug builds) counts a quarter, as LLVM's fast
// instruction selection compiles it.
static uint64_t codegen_weight(const llvm::Module &M) {
    uint64_t w = 0;
    for (const llvm::Function &F : M) {
        if (F.isDeclaration())
            continue;
        uint64_t n = F.getInstructionCount();
        w += F.hasOptNone() ? n / 4 : n;
    }
    return w;
}

// Tables of relative pointers (LLVM's relative lookup tables, from switches:
// `sub (ptrtoint @.str.9, ptrtoint @table)` in a constant) must be in one
// object with what they point at: x86-64 Mach-O cannot write a difference
// whose symbol is undefined ("unsupported relocation with subtraction
// expression"), and a split that made every local global (PreserveLocals
// off) put a table and its strings in different parts. Each constant such a
// difference points at is given to the table as a private copy (its
// address is not significant: unnamed_addr), and the copies stay local, so
// the split keeps each with the table that uses it (and the table with the
// functions reading it). Returns the locals to keep local, or false when a
// difference points at something that cannot be copied or kept (then the
// module is not split).
static bool tie_relative_tables(llvm::Module &M, std::unordered_set<llvm::GlobalValue *> &keep) {
    // the globals under a `sub` of a constant
    std::function<void(const llvm::Constant *, bool, std::vector<llvm::GlobalValue *> &)> under =
        [&](const llvm::Constant *C, bool sub, std::vector<llvm::GlobalValue *> &out) {
            if (auto *GV = llvm::dyn_cast<llvm::GlobalValue>(C)) {
                if (sub)
                    out.push_back(const_cast<llvm::GlobalValue *>(GV));
                return;
            }
            if (auto *CE = llvm::dyn_cast<llvm::ConstantExpr>(C))
                sub = sub || CE->getOpcode() == llvm::Instruction::Sub;
            for (const llvm::Use &U : C->operands())
                under(llvm::cast<llvm::Constant>(U.get()), sub, out);
        };
    std::map<llvm::GlobalValue *, llvm::Constant *> copies;
    std::function<llvm::Constant *(llvm::Constant *)> remap = [&](llvm::Constant *C) -> llvm::Constant * {
        if (auto *GV = llvm::dyn_cast<llvm::GlobalValue>(C)) {
            auto it = copies.find(GV);
            return it == copies.end() ? C : it->second;
        }
        if (C->getNumOperands() == 0)
            return C;
        llvm::SmallVector<llvm::Constant *, 8> ops;
        bool changed = false;
        for (llvm::Use &U : C->operands()) {
            llvm::Constant *O = llvm::cast<llvm::Constant>(U.get());
            llvm::Constant *N = remap(O);
            changed |= N != O;
            ops.push_back(N);
        }
        if (!changed)
            return C;
        if (auto *CE = llvm::dyn_cast<llvm::ConstantExpr>(C))
            return CE->getWithOperands(ops);
        if (auto *CA = llvm::dyn_cast<llvm::ConstantArray>(C))
            return llvm::ConstantArray::get(CA->getType(), ops);
        if (auto *CS = llvm::dyn_cast<llvm::ConstantStruct>(C))
            return llvm::ConstantStruct::get(CS->getType(), ops);
        if (llvm::isa<llvm::ConstantVector>(C))
            return llvm::ConstantVector::get(ops);
        return C;
    };
    std::vector<llvm::GlobalVariable *> tables;
    for (llvm::GlobalVariable &T : M.globals()) {
        if (!T.hasInitializer())
            continue;
        std::vector<llvm::GlobalValue *> targets;
        under(T.getInitializer(), false, targets);
        bool any = false;
        for (llvm::GlobalValue *A : targets) {
            if (A == &T)
                continue;
            any = true;
            if (copies.count(A))
                continue;
            auto *V = llvm::dyn_cast<llvm::GlobalVariable>(A);
            if (V && V->hasInitializer() && V->isConstant() && !V->isThreadLocal() && V->hasAtLeastLocalUnnamedAddr()) {
                auto *Copy = new llvm::GlobalVariable(M, V->getValueType(), true, llvm::GlobalValue::PrivateLinkage,
                                                      V->getInitializer(), V->getName() + ".rel");
                Copy->copyAttributesFrom(V);
                Copy->setLinkage(llvm::GlobalValue::PrivateLinkage);
                Copy->setVisibility(llvm::GlobalValue::DefaultVisibility);
                Copy->setUnnamedAddr(llvm::GlobalValue::UnnamedAddr::Global);
                copies[A] = Copy;
                keep.insert(Copy);
            } else if (A->hasLocalLinkage()) {
                keep.insert(A); // (kept local: split with its users)
            } else {
                return false;
            }
        }
        if (any)
            tables.push_back(&T);
    }
    for (llvm::GlobalVariable *T : tables)
        T->setInitializer(remap(T->getInitializer()));
    return true;
}

// Instructions per part: below this a part's own costs (its bitcode written
// and read, a target machine made, the passes set up) outweigh what running
// it beside the others saves.
static const uint64_t PART_WEIGHT = 1500;

// Which part each defined global of a module goes to, by name (see
// mimic_split_codegen), in at most `count` parts: a function with those that
// must share its object (a comdat's members, an alias and what it names, a
// local in `keep` and everything using it, a function and whatever holds
// the address of one of its blocks), each such group whole, the
// heaviest first into the part with the least code so far (ties: the
// module's order); a variable tied to no function goes into part 0. The
// placement depends on the module's code alone, never on its names. Returns
// how many parts have anything.
static int place_parts(llvm::Module &M, int count, const std::unordered_set<llvm::GlobalValue *> &keep, std::unordered_map<llvm::GlobalValue *, int> &part) {
    std::vector<llvm::GlobalValue *> defs;
    std::unordered_map<llvm::GlobalValue *, size_t> index;
    for (llvm::GlobalValue &G : M.global_values()) {
        if (G.isDeclaration() || G.hasAppendingLinkage() || G.getName().starts_with("llvm."))
            continue;
        index[&G] = defs.size();
        defs.push_back(&G);
    }
    std::vector<size_t> up(defs.size());
    for (size_t i = 0; i < up.size(); i++) up[i] = i;
    std::function<size_t(size_t)> root = [&](size_t i) { return up[i] == i ? i : (up[i] = root(up[i])); };
    auto join = [&](llvm::GlobalValue *a, llvm::GlobalValue *b) {
        auto x = index.find(a), y = index.find(b);
        if (x == index.end() || y == index.end())
            return;
        size_t p = root(x->second), q = root(y->second);
        if (p != q)
            up[std::max(p, q)] = std::min(p, q);
    };
    // the globals a use sits in: an instruction's function, a variable's
    // initializer (through the constants between)
    std::function<void(llvm::User *, llvm::GlobalValue *)> users = [&](llvm::User *U, llvm::GlobalValue *G) {
        if (auto *I = llvm::dyn_cast<llvm::Instruction>(U))
            join(G, I->getFunction());
        else if (auto *V = llvm::dyn_cast<llvm::GlobalValue>(U))
            join(G, V);
        else
            for (llvm::User *W : U->users()) users(W, G);
    };
    std::map<const llvm::Comdat *, llvm::GlobalValue *> comdats;
    for (llvm::GlobalValue *G : defs) {
        if (const llvm::Comdat *C = G->getComdat()) {
            auto [it, fresh] = comdats.emplace(C, G);
            if (!fresh)
                join(it->second, G);
        }
        if (auto *A = llvm::dyn_cast<llvm::GlobalAlias>(G))
            join(A, A->getAliaseeObject());
        if (auto *F = llvm::dyn_cast<llvm::GlobalIFunc>(G))
            join(F, F->getResolverFunction());
        if (keep.count(G))
            for (llvm::User *U : G->users()) users(U, G);
        // (a block's address, in a table of an interpreter's dispatch, is
        // one only beside its function: elsewhere it is none)
        if (auto *F = llvm::dyn_cast<llvm::Function>(G))
            for (llvm::BasicBlock &B : *F)
                if (B.hasAddressTaken())
                    if (llvm::BlockAddress *A = llvm::BlockAddress::lookup(&B))
                        for (llvm::User *W : A->users()) users(W, F);
    }
    std::vector<uint64_t> weight(defs.size(), 0);
    std::vector<bool> code(defs.size(), false);
    for (size_t i = 0; i < defs.size(); i++)
        if (auto *F = llvm::dyn_cast<llvm::Function>(defs[i])) {
            uint64_t w = F->getInstructionCount();
            weight[root(i)] += F->hasOptNone() ? w / 4 : w;
            code[root(i)] = true;
        }
    std::vector<size_t> groups;
    for (size_t i = 0; i < defs.size(); i++)
        if (root(i) == i && code[i])
            groups.push_back(i);
    std::stable_sort(groups.begin(), groups.end(), [&](size_t a, size_t b) { return weight[a] > weight[b]; });
    std::vector<uint64_t> load((size_t)count, 0);
    std::vector<int> of(defs.size(), 0);
    for (size_t g : groups) {
        size_t k = (size_t)(std::min_element(load.begin(), load.end()) - load.begin());
        of[g] = (int)k;
        load[k] += weight[g] + 1;
    }
    // (parts numbered in order, the empty ones left out)
    std::vector<int> renumber((size_t)count, -1);
    int used = 0;
    renumber[0] = used++;
    for (size_t g : groups)
        if (renumber[(size_t)of[g]] < 0)
            renumber[(size_t)of[g]] = used++;
    for (size_t i = 0; i < defs.size(); i++)
        part[defs[i]] = renumber[(size_t)of[root(i)]];
    return used;
}

// The module's local variables that can stay local when it is split
// (mimic_split_codegen): each used from one part alone (by that part's
// functions, or from the initializer of a variable there), moved into that
// part (`part`); one used by nobody stays where it is. The rest are made
// global for the parts to reach them. A local variable left local is no
// symbol of the executable (a private one, such as a string constant) or a
// local one under its own name: of the symbols of a program split in parts
// about 40% were such variables made global, each a name in the symbol
// table. The functions stay where place_parts put them.
static std::unordered_set<llvm::GlobalValue *> one_part_locals(llvm::Module &M, const std::unordered_set<llvm::GlobalValue *> &keep, std::unordered_map<llvm::GlobalValue *, int> &part) {
    std::unordered_set<llvm::GlobalValue *> local;
    std::unordered_map<llvm::GlobalValue *, int> state; // 1: being looked at; 2: done
    std::function<int(llvm::GlobalVariable *)> place;
    // the parts the use `U` of a variable is in, into `in`; false when one
    // cannot be known
    std::function<bool(llvm::User *, std::set<int> &)> uses = [&](llvm::User *U, std::set<int> &in) -> bool {
        if (auto *I = llvm::dyn_cast<llvm::Instruction>(U)) {
            auto it = part.find(I->getFunction());
            if (it == part.end())
                return false;
            in.insert(it->second);
            return true;
        }
        if (auto *W = llvm::dyn_cast<llvm::GlobalVariable>(U)) {
            // (`llvm.used` keeps in each part what the part defines)
            if (W->getName() == "llvm.used" || W->getName() == "llvm.compiler.used")
                return true;
            if (W->hasAppendingLinkage()) {
                in.insert(0);
                return true;
            }
            int k = place(W);
            if (k < 0)
                return false;
            in.insert(k);
            return true;
        }
        if (llvm::isa<llvm::GlobalValue>(U) || !llvm::isa<llvm::Constant>(U))
            return false;
        for (llvm::User *X : U->users())
            if (!uses(X, in))
                return false;
        return true;
    };
    // the part of the variable `G` once placed; -1 while it is being placed
    // (a variable reached again through its own initializer)
    place = [&](llvm::GlobalVariable *G) -> int {
        auto at = part.find(G);
        if (at == part.end())
            return -1;
        int &s = state[G];
        if (s == 1)
            return -1;
        if (s == 2)
            return at->second;
        s = 1;
        bool candidate = G->hasLocalLinkage() && G->hasInitializer() && !keep.count(G) && !G->hasComdat();
        std::set<int> in;
        bool known = true;
        if (candidate)
            for (llvm::User *U : G->users())
                if (!uses(U, in)) {
                    known = false;
                    break;
                }
        if (candidate && known && in.size() <= 1) {
            if (in.size() == 1)
                at->second = *in.begin();
            local.insert(G);
        }
        state[G] = 2;
        return at->second;
    };
    for (llvm::GlobalVariable &G : M.globals())
        place(&G);
    return local;
}

// The module's local constants used from several parts that each part
// using one gets a copy of instead (clone_part), still local: a C string
// (the linker keeps one of equal strings) or one of at most 16 bytes (less
// than its symbol, name and entry). Each is used by code alone, names no
// other global, and its address is not significant (unnamed_addr).
static std::unordered_set<std::string> copied_constants(llvm::Module &M, const std::unordered_set<llvm::GlobalValue *> &keep, const std::unordered_set<llvm::GlobalValue *> &local) {
    std::unordered_set<std::string> out;
    std::function<bool(const llvm::User *)> by_code = [&](const llvm::User *U) {
        if (llvm::isa<llvm::Instruction>(U))
            return true;
        if (!llvm::isa<llvm::ConstantExpr>(U))
            return false;
        for (const llvm::User *W : U->users())
            if (!by_code(W))
                return false;
        return true;
    };
    // (and names no other global: a copy refers to nothing)
    std::function<bool(const llvm::Constant *)> plain = [&](const llvm::Constant *C) {
        if (llvm::isa<llvm::GlobalValue>(C) || llvm::isa<llvm::BlockAddress>(C) || llvm::isa<llvm::ConstantExpr>(C))
            return false;
        for (const llvm::Use &U : C->operands())
            if (!plain(llvm::cast<llvm::Constant>(U.get())))
                return false;
        return true;
    };
    for (llvm::GlobalVariable &G : M.globals()) {
        if (!G.hasLocalLinkage() || !G.isConstant() || !G.hasInitializer() || G.isThreadLocal() || G.hasComdat() || !G.hasGlobalUnnamedAddr() || keep.count(&G) || local.count(&G) || !plain(G.getInitializer()))
            continue;
        auto *S = llvm::dyn_cast<llvm::ConstantDataSequential>(G.getInitializer());
        bool small = (S && S->isCString()) || M.getDataLayout().getTypeAllocSize(G.getValueType()) <= 16;
        G.removeDeadConstantUsers();
        bool code = small;
        for (const llvm::User *U : G.users())
            code = code && by_code(U);
        if (code)
            out.insert(G.getName().str());
    }
    return out;
}

// Part `k` of a module (see mimic_split_codegen), cloned from it: what other
// parts define is a declaration in it, and the lists every part would
// otherwise repeat keep only what is defined here (constructors and the
// module's assembly: part 0; `llvm.used`: what the part defines).
static std::unique_ptr<llvm::Module> clone_part(const llvm::Module &M, int k, const std::unordered_map<std::string, int> &part, const std::unordered_set<std::string> &copied) {
    auto mine = [&](const llvm::GlobalValue &G) {
        if (copied.count(G.getName().str()))
            return true;
        auto it = part.find(G.getName().str());
        return it == part.end() ? k == 0 : it->second == k;
    };
    auto listed = [](const llvm::GlobalValue &G) { return G.getName() == "llvm.used" || G.getName() == "llvm.compiler.used"; };
    llvm::ValueToValueMapTy VMap;
    std::unique_ptr<llvm::Module> P = llvm::CloneModule(M, VMap, [&](const llvm::GlobalValue *G) {
        if (G->hasAppendingLinkage())
            return k == 0 || listed(*G);
        return mine(*G);
    });
    if (k != 0)
        P->removeModuleInlineAsm();
    for (auto it = P->global_begin(); it != P->global_end();) {
        llvm::GlobalVariable &G = *it++;
        if (G.isDeclaration() && (G.getName().starts_with("llvm.global_") || listed(G))) {
            G.eraseFromParent();
            continue;
        }
        if (!listed(G) || !G.hasInitializer())
            continue;
        auto *A = llvm::dyn_cast<llvm::ConstantArray>(G.getInitializer());
        if (!A)
            continue;
        std::vector<llvm::Constant *> kept;
        for (llvm::Use &U : A->operands()) {
            auto *V = llvm::dyn_cast<llvm::GlobalValue>(U.get()->stripPointerCasts());
            if (!V || !V->isDeclaration() || !part.count(V->getName().str()))
                kept.push_back(llvm::cast<llvm::Constant>(U.get()));
        }
        if (kept.empty()) {
            G.eraseFromParent();
        } else if (kept.size() != A->getNumOperands()) {
            auto *T = llvm::ArrayType::get(A->getType()->getElementType(), kept.size());
            auto *N = new llvm::GlobalVariable(*P, T, G.isConstant(), G.getLinkage(), llvm::ConstantArray::get(T, kept), "", nullptr, G.getThreadLocalMode(), G.getAddressSpace());
            N->copyAttributesFrom(&G);
            N->takeName(&G);
            G.eraseFromParent();
        }
    }
    // a part declares every variable of the module; one it does not use
    // goes, or an unused thread-local one made hidden (the runtime's, linked
    // in as bitcode) is written as a plain undefined symbol, which GNU ld
    // refuses beside the part defining it as TLS (and a constant copied
    // into every part, copied_constants, where it is not used)
    for (auto it = P->global_begin(); it != P->global_end();) {
        llvm::GlobalVariable &G = *it++;
        bool copy = copied.count(G.getName().str()) > 0;
        if (copy)
            G.removeDeadConstantUsers();
        if ((G.isDeclaration() || copy) && G.use_empty())
            G.eraseFromParent();
    }
    return P;
}

// Machine code for an optimised module in parts at once (one object file per
// part, in `paths`, at most `n`): each part (place_parts: by the code's
// size, never by names) is cloned from the module (clone_part), written as
// bitcode, then read into a context of its own and compiled with a copy of
// the target machine, on up to `threads` threads (0: one per core). How
// many parts there are depends on the module alone, never on the threads,
// and each part's object on its part alone, so the same module gives the
// same objects on any machine. A module too small to gain is written as one
// object, by the target machine given. Returns minus the number of objects
// written, or 1 with a message in `err`.
//
// A part read back has its values' uses in the reader's order, not the
// order they had in the module, and loop strength reduction (in code
// generation) follows that order: the same optimised IR can give other
// machine code split than whole (coins' hot loop, one instruction a step,
// +7.8% on x86-64). Keeping the module's order in the parts made each
// function's code identical to the whole module's, but moved ten programs
// already split by up to +1.6%: which order is better is chance, so the
// parts keep the reader's order (docs/gaps: loop strength reduction
// follows the order of uses).
// The pipeline `passes` (the compiler's loop strength reduction) on one
// module with its own target machine: each part's, on the part's thread.
static std::string run_part_passes(llvm::Module &P, llvm::TargetMachine &T, const char *passes) {
    if (!passes || !*passes)
        return "";
    llvm::PipelineTuningOptions PTO;
    llvm::PassBuilder PB(&T, PTO);
    llvm::LoopAnalysisManager LAM;
    llvm::FunctionAnalysisManager FAM;
    llvm::CGSCCAnalysisManager CGAM;
    llvm::ModuleAnalysisManager MAM;
    PB.registerModuleAnalyses(MAM);
    PB.registerCGSCCAnalyses(CGAM);
    PB.registerFunctionAnalyses(FAM);
    PB.registerLoopAnalyses(LAM);
    PB.crossRegisterProxies(LAM, FAM, CGAM, MAM);
    llvm::ModulePassManager MPM;
    if (auto E = PB.parsePassPipeline(MPM, passes))
        return llvm::toString(std::move(E));
    MPM.run(P, MAM);
    return "";
}

extern "C" int mimic_split_codegen(LLVMModuleRef mod, LLVMTargetMachineRef tmref, int n, int threads, const char **paths, const char *passes, char *err, size_t errlen) {
    llvm::Module &M = *llvm::unwrap(mod);
    llvm::TargetMachine *TM = reinterpret_cast<llvm::TargetMachine *>(tmref);
    auto emit = [](llvm::TargetMachine &T, llvm::Module &P, const char *path) -> std::string {
        std::error_code EC;
        llvm::raw_fd_ostream out(path, EC, llvm::sys::fs::OF_None);
        if (EC)
            return EC.message();
        llvm::legacy::PassManager PM;
        if (T.addPassesToEmitFile(PM, out, nullptr, llvm::CodeGenFileType::ObjectFile))
            return "the target cannot write object files";
        PM.run(P);
        return "";
    };
    uint64_t want = (codegen_weight(M) + PART_WEIGHT - 1) / PART_WEIGHT;
    int count = (int)std::min<uint64_t>(std::max<uint64_t>(want, 1), (uint64_t)std::max(n, 1));
    std::unordered_set<llvm::GlobalValue *> keep;
    if (count > 1 && !tie_relative_tables(M, keep))
        count = 1;
    if (count == 1) {
        std::string e = run_part_passes(M, *TM, passes);
        if (e.empty())
            e = emit(*TM, M, paths[0]);
        if (!e.empty()) {
            std::snprintf(err, errlen, "%s", e.c_str());
            return 1;
        }
        return -1;
    }
    // Every local symbol (the runtime's ~1000 static helpers, linked in as
    // bitcode, among them: `expand`, `fresh`, `geti`) but the variables one
    // part alone uses (one_part_locals) becomes a hidden global, for the
    // parts to reach each other's; a C source of the
    // project defining the same name then clashed with it, in release
    // builds only. Each gets a suffix of its own, as LLVM's own promotion
    // does (`.llvm.<hash>`): a name with a dot is none C can define, and
    // the hash, of the module's names alone, keeps the parts the same on any
    // number of threads. (Unnamed ones are named, to be found in each part.)
    // A named one's suffix is `.mim` alone: its name is already the only
    // one in the module, and the executable's symbol table holds each name
    // (16 hex digits on each of a few hundred runtime helpers and string
    // constants were about 10 KB of a corpus program's file).
    uint64_t h = 1469598103934665603ULL;
    for (llvm::GlobalValue &G : M.global_values()) {
        for (char ch : G.getName()) h = (h ^ (unsigned char)ch) * 1099511628211ULL;
        h = (h ^ 0xff) * 1099511628211ULL;
    }
    char suffix[32];
    std::snprintf(suffix, sizeof suffix, ".mim.%016llx", (unsigned long long)h);
    for (llvm::GlobalValue &G : M.global_values())
        if (!G.hasName() && !keep.count(&G))
            G.setName(llvm::Twine("__llvmsplit_unnamed") + suffix);
    std::unordered_map<llvm::GlobalValue *, int> at;
    int parts = place_parts(M, count, keep, at);
    // (but those tie_relative_tables keeps local, each in the part of what
    // uses it, and the variables one part alone uses: one_part_locals)
    std::unordered_set<llvm::GlobalValue *> local = one_part_locals(M, keep, at);
    std::unordered_set<std::string> copied = copied_constants(M, keep, local);
    for (llvm::GlobalValue &G : M.global_values()) {
        if (G.getName().starts_with("llvm.") || keep.count(&G) || local.count(&G) || copied.count(G.getName().str()) || !G.hasLocalLinkage())
            continue;
        if (!G.getName().starts_with("__llvmsplit_unnamed"))
            G.setName(G.getName() + ".mim");
        G.setLinkage(llvm::GlobalValue::ExternalLinkage);
        G.setVisibility(llvm::GlobalValue::HiddenVisibility);
    }
    std::unordered_map<std::string, int> part;
    for (auto &[G, k] : at)
        part[G->getName().str()] = k;
    // (each part written without the order of its values' uses: read
    // back, each comes in the order the reader makes, as it always has;
    // see the doc comment)
    std::vector<llvm::SmallString<0>> bitcode((size_t)parts);
    for (int k = 0; k < parts; k++) {
        std::unique_ptr<llvm::Module> P = clone_part(M, k, part, copied);
        llvm::raw_svector_ostream os(bitcode[(size_t)k]);
        llvm::WriteBitcodeToFile(*P, os);
    }
    std::vector<std::string> errors((size_t)parts);
    std::atomic<int> next{0};
    auto work = [&]() {
        for (int k; (k = next.fetch_add(1)) < parts;) {
            llvm::LLVMContext C;
            auto buf = llvm::MemoryBufferRef(llvm::StringRef(bitcode[(size_t)k].data(), bitcode[(size_t)k].size()), "part");
            auto MOrErr = llvm::parseBitcodeFile(buf, C);
            if (!MOrErr) {
                errors[(size_t)k] = llvm::toString(MOrErr.takeError());
                continue;
            }
            std::unique_ptr<llvm::TargetMachine> T(TM->getTarget().createTargetMachine(
                TM->getTargetTriple(), TM->getTargetCPU(), TM->getTargetFeatureString(), TM->Options,
                TM->getRelocationModel(), TM->getCodeModel(), TM->getOptLevel()));
            errors[(size_t)k] = run_part_passes(**MOrErr, *T, passes);
            if (errors[(size_t)k].empty())
                errors[(size_t)k] = emit(*T, **MOrErr, paths[k]);
        }
    };
    unsigned cores = std::max(1u, std::thread::hardware_concurrency());
    size_t nthreads = std::min<size_t>((size_t)parts, threads > 0 ? (size_t)threads : cores);
    std::vector<std::thread> pool;
    for (size_t t = 1; t < nthreads; t++)
        pool.emplace_back(work);
    work();
    for (auto &t : pool) t.join();
    for (auto &e : errors)
        if (!e.empty()) {
            std::snprintf(err, errlen, "%s", e.c_str());
            return 1;
        }
    // (fewer parts than asked: the rest are empty objects nobody links)
    return -parts;
}

#include "llvm/Config/llvm-config.h"
#include "llvm/IR/Constants.h"
#include "llvm/IR/DebugProgramInstruction.h"
#include "llvm/IR/Instructions.h"
#include "llvm/IR/Verifier.h"
#include "llvm/Support/BLAKE3.h"
#include "llvm/Support/xxhash.h"
#include <cstdlib>
#include <condition_variable>
#include <deque>
#ifdef _WIN32
#include <io.h>
#else
#include <unistd.h>
#endif
#include "llvm/Support/Process.h"
#include <map>
#include <set>
#include <functional>
#include <chrono>

// Machine code cached per function (debug builds, `mimic run`): the module
// is cut into parts, a few of its functions each (see the groups below), and
// one holding its variables; a part's machine code is kept in
// `cache` under a hash of its bitcode (and of the target machine and the
// compiler's `salt`), so a build after a change to one function compiles
// that function alone, and takes every other part's object from the cache.
//
// For the parts to stay the same while other functions change, every name
// a part refers to must too: the module's local functions become hidden
// globals under their own names (with the suffix the parallel split uses,
// so `mimic profile` names them as written), and its local variables
// (texts, descriptors, tables: `text.12`) hidden globals named by what
// they are (`text`) and which functions use them, never by the order the
// whole program made them in.
//
// The module is taken apart: its functions are moved into their parts.
// Returns 0 with the objects' paths in *objs (one per line, the variables'
// part first; malloc'd) and the names of the parts compiled in *names (one
// per line; first `!` and why, when the cache could not be written and
// objects went into `fallback`, the build's folder), 1 with a message in
// `err`, or 2 when the module has something this does not handle (aliases,
// comdats, addresses of blocks, its own assembly: nothing the code
// generator makes for a debug build), and is left as it was, to be
// compiled the usual way.
namespace {

std::string hex16(const uint8_t *h) {
    static const char *d = "0123456789abcdef";
    std::string s;
    for (int i = 0; i < 8; i++) {
        s += d[h[i] >> 4];
        s += d[h[i] & 15];
    }
    return s;
}

std::string hashHex(llvm::StringRef bytes, size_t len = 16) {
    llvm::BLAKE3 b;
    b.update(bytes);
    auto r = b.final();
    std::string s = hex16(r.data()) + hex16(r.data() + 8);
    return s.substr(0, len);
}

// `text.12` → `text`: the name without the number LLVM added to keep it unique
llvm::StringRef stem(llvm::StringRef n) {
    while (true) {
        size_t dot = n.rfind('.');
        if (dot == llvm::StringRef::npos || dot + 1 == n.size())
            return n;
        llvm::StringRef tail = n.substr(dot + 1);
        if (!llvm::all_of(tail, [](char c) { return c >= '0' && c <= '9'; }))
            return n;
        n = n.substr(0, dot);
    }
}

// Whether the module holds something the parts cannot.
bool unsupported(llvm::Module &M) {
    if (!M.alias_empty() || !M.ifunc_empty())
        return true;
    // (assembly of the module's own: in one part only, what it defines and
    // what the others refer to would be apart)
    if (!M.getModuleInlineAsm().empty())
        return true;
    for (llvm::NamedMDNode &N : M.named_metadata()) {
        llvm::StringRef n = N.getName();
        if (n != "llvm.module.flags" && n != "llvm.dbg.cu" && n != "llvm.ident")
            return true;
    }
    for (llvm::GlobalObject &G : M.global_objects())
        if (G.hasComdat() || G.hasPartition())
            return true;
    return false;
}

struct Part {
    std::string name; // the function's, or "data"
    std::string hash;
    std::string path; // its object
    llvm::SmallString<0> bc;
    bool hit = false;
};

// One part under construction: a new module with the old one's target and
// module-level metadata, declarations made as its code refers to them.
struct Builder {
    llvm::Module &M;
    std::unique_ptr<llvm::Module> P;
    llvm::DenseMap<const llvm::Value *, llvm::Value *> map;
    bool bad = false;

    Builder(llvm::Module &M) : M(M), P(std::make_unique<llvm::Module>("part", M.getContext())) {
        P->setSourceFileName("part");
        P->setTargetTriple(M.getTargetTriple());
        P->setDataLayout(M.getDataLayout());
        for (const char *n : {"llvm.module.flags", "llvm.dbg.cu", "llvm.ident"})
            if (llvm::NamedMDNode *N = M.getNamedMetadata(n)) {
                llvm::NamedMDNode *D = P->getOrInsertNamedMetadata(n);
                for (llvm::MDNode *op : N->operands())
                    D->addOperand(op);
            }
    }

    // (the constants made for this part, which refer to its globals, taken
    // away with it: left in the context, they would point at freed
    // globals when it goes)
    ~Builder() {
        if (!P)
            return;
        P->dropAllReferences();
        for (llvm::GlobalValue &G : P->global_values())
            G.removeDeadConstantUsers();
    }

    llvm::GlobalValue *declare(llvm::GlobalValue *G) {
        if (auto it = map.find(G); it != map.end())
            return llvm::cast<llvm::GlobalValue>(it->second);
        llvm::GlobalValue *D = nullptr;
        if (auto *F = llvm::dyn_cast<llvm::Function>(G)) {
            auto *NF = llvm::Function::Create(F->getFunctionType(), llvm::GlobalValue::ExternalLinkage, F->getAddressSpace(), F->getName(), P.get());
            NF->setCallingConv(F->getCallingConv());
            NF->setAttributes(F->getAttributes());
            D = NF;
        } else if (auto *V = llvm::dyn_cast<llvm::GlobalVariable>(G)) {
            auto *NV = new llvm::GlobalVariable(*P, V->getValueType(), V->isConstant(), llvm::GlobalValue::ExternalLinkage, nullptr, V->getName(), nullptr, V->getThreadLocalMode(), V->getAddressSpace(), V->isExternallyInitialized());
            NV->setAlignment(V->getAlign());
            D = NV;
        } else {
            bad = true;
            return G;
        }
        if (G->getName() != D->getName())
            bad = true; // (a name taken twice: never in a well-formed module)
        D->setVisibility(G->getVisibility());
        D->setDLLStorageClass(G->getDLLStorageClass());
        D->setDSOLocal(G->isDSOLocal());
        D->setUnnamedAddr(G->getUnnamedAddr());
        map[G] = D;
        return D;
    }

    llvm::Constant *constant(llvm::Constant *C) {
        if (auto it = map.find(C); it != map.end())
            return llvm::cast<llvm::Constant>(it->second);
        llvm::Constant *R = C;
        if (auto *G = llvm::dyn_cast<llvm::GlobalValue>(C)) {
            R = declare(G);
        } else if (llvm::isa<llvm::BlockAddress>(C) || llvm::isa<llvm::DSOLocalEquivalent>(C) || llvm::isa<llvm::NoCFIValue>(C) || llvm::isa<llvm::ConstantPtrAuth>(C)) {
            bad = true;
        } else if (C->getNumOperands() > 0) {
            llvm::SmallVector<llvm::Constant *, 8> ops;
            bool changed = false;
            for (llvm::Value *op : C->operands()) {
                auto *oc = llvm::cast<llvm::Constant>(op);
                llvm::Constant *m = constant(oc);
                changed |= m != oc;
                ops.push_back(m);
            }
            if (changed) {
                if (auto *CE = llvm::dyn_cast<llvm::ConstantExpr>(C))
                    R = CE->getWithOperands(ops);
                else if (auto *CA = llvm::dyn_cast<llvm::ConstantArray>(C))
                    R = llvm::ConstantArray::get(CA->getType(), ops);
                else if (auto *CS = llvm::dyn_cast<llvm::ConstantStruct>(C))
                    R = llvm::ConstantStruct::get(CS->getType(), ops);
                else if (llvm::isa<llvm::ConstantVector>(C))
                    R = llvm::ConstantVector::get(ops);
                else
                    bad = true;
            }
        }
        map[C] = R;
        return R;
    }

    // a value in code moved here: its constants' globals this part's own
    llvm::Value *value(llvm::Value *V) {
        if (auto *C = llvm::dyn_cast<llvm::Constant>(V))
            return constant(C);
        return V;
    }

    void code(llvm::Function &F) {
        // (the names of its values, blocks and arguments left out: they
        // change nothing in the machine code, and counters of the whole
        // program make some of them)
        for (llvm::Argument &A : F.args())
            A.setName("");
        for (llvm::BasicBlock &B : F) {
            B.setName("");
            for (llvm::Instruction &I : B)
                if (!I.getType()->isVoidTy())
                    I.setName("");
        }
        for (llvm::BasicBlock &B : F)
            for (llvm::Instruction &I : B) {
                for (llvm::Use &U : I.operands())
                    if (auto *C = llvm::dyn_cast<llvm::Constant>(U.get())) {
                        llvm::Constant *m = constant(C);
                        if (m != C)
                            U.set(m);
                    } else if (auto *MV = llvm::dyn_cast<llvm::MetadataAsValue>(U.get())) {
                        if (auto *VM = llvm::dyn_cast<llvm::ValueAsMetadata>(MV->getMetadata()); VM && llvm::isa<llvm::Constant>(VM->getValue()))
                            bad = true;
                    }
                for (llvm::DbgVariableRecord &R : llvm::filterDbgVars(I.getDbgRecordRange())) {
                    for (llvm::Value *op : R.location_ops())
                        if (auto *C = llvm::dyn_cast<llvm::Constant>(op)) {
                            llvm::Constant *m = constant(C);
                            if (m != C)
                                R.replaceVariableLocationOp(op, m);
                        }
                    if (R.isDbgAssign())
                        bad = true;
                }
            }
    }
};

} // namespace

// ELF: constructors (llvm.global_ctors) in `.init_array`, as Clang puts
// them, not `.ctors`, which LLD does not run (`mimic test --coverage`
// registers its counters from one).
extern "C" void mimic_use_init_array(LLVMTargetMachineRef tmref) {
    reinterpret_cast<llvm::TargetMachine *>(tmref)->Options.UseInitArray = 1;
}

// Write an object file whole: beside it first, flushed to the disk, its
// size checked, then put in place. `keep_first`: an object already there
// (another build's, the same bytes) stays, never replaced, as a macOS
// executable's debug map records each object's time and the debugger
// checks it. Returns what went wrong, or "".
static std::string write_object(const std::string &path, llvm::StringRef obj, bool keep_first) {
    std::string tmp = path + ".tmp" + std::to_string(llvm::sys::Process::getProcessId()) + "." + std::to_string(std::hash<std::thread::id>()(std::this_thread::get_id()));
    int fd;
    if (std::error_code EC = llvm::sys::fs::openFileForWrite(tmp, fd, llvm::sys::fs::CD_CreateAlways, llvm::sys::fs::OF_None))
        return tmp + ": " + EC.message();
    std::string bad;
    {
        llvm::raw_fd_ostream f(fd, /*shouldClose=*/false);
        f.write(obj.data(), obj.size());
        f.flush();
        if (f.has_error()) {
            bad = tmp + ": " + f.error().message();
            f.clear_error();
        }
    }
#ifdef _WIN32
    if (bad.empty() && _commit(fd) != 0)
        bad = tmp + ": cannot write it to the disk";
#else
    if (bad.empty() && fsync(fd) != 0)
        bad = tmp + ": cannot write it to the disk";
#endif
    llvm::sys::Process::SafelyCloseFileDescriptor(fd);
    uint64_t size = 0;
    if (bad.empty() && (llvm::sys::fs::file_size(tmp, size) || size != obj.size()))
        bad = tmp + ": the object was not written whole";
    if (!bad.empty()) {
        llvm::sys::fs::remove(tmp);
        return bad;
    }
    auto there = [&] { return !llvm::sys::fs::file_size(path, size) && size == obj.size(); };
    if (keep_first) {
        // (a link, which never replaces a file; on a file system without
        // links, renamed, unless another build's is there by then)
        if (!there() && llvm::sys::fs::create_hard_link(tmp, path) && !there()) {
            if (std::error_code EC = llvm::sys::fs::rename(tmp, path); EC && !there()) {
                llvm::sys::fs::remove(tmp);
                return path + ": " + EC.message();
            }
        }
        llvm::sys::fs::remove(tmp);
        return "";
    }
    if (std::error_code EC = llvm::sys::fs::rename(tmp, path)) {
        llvm::sys::fs::remove(tmp);
        return path + ": " + EC.message();
    }
    return "";
}

extern "C" int mimic_cached_codegen(LLVMModuleRef mod, LLVMTargetMachineRef tmref, const char *cache, const char *fallback, const char *salt, int threads, char **objs, char **names, char *err, size_t errlen) {
    llvm::Module &M = *llvm::unwrap(mod);
    llvm::TargetMachine *TM = reinterpret_cast<llvm::TargetMachine *>(tmref);
    *objs = nullptr;
    *names = nullptr;
    if (unsupported(M))
        return 2;
    // (a small module, as a one-line program's, is quicker to compile as one
    // object than to cut, hash and look up: MIN instructions at least,
    // MIMIC_OBJECT_MIN)
    {
        const char *me = std::getenv("MIMIC_OBJECT_MIN");
        uint64_t min = me ? std::strtoull(me, nullptr, 10) : 8000, n = 0;
        for (llvm::Function &F : M)
            n += F.getInstructionCount();
        if (n < min)
            return 2;
    }
    auto fail = [&](const std::string &m) {
        std::snprintf(err, errlen, "%s", m.c_str());
        return 1;
    };
    // what the objects depend on besides the parts: the target machine,
    // this LLVM, and the compiler's salt (its options to LLVM among them)
    std::string key;
    {
        llvm::raw_string_ostream k(key);
        k << "mimic-object-v1\0" << LLVM_VERSION_STRING << '\0' << TM->getTargetTriple().str() << '\0' << TM->getTargetCPU() << '\0' << TM->getTargetFeatureString() << '\0'
          << (int)TM->getOptLevel() << '\0' << (int)TM->getRelocationModel() << '\0' << (int)TM->getCodeModel() << '\0' << salt << '\0';
    }

    // (checked before anything changes: nothing it cannot move, else the
    // module is left as it was)
    {
        Builder probe(M);
        for (llvm::GlobalVariable &G : M.globals())
            if (G.hasInitializer())
                probe.constant(G.getInitializer());
        for (llvm::Function &F : M) {
            if (F.isDeclaration())
                continue;
            if (F.hasPersonalityFn())
                probe.constant(F.getPersonalityFn());
            if (F.hasPrefixData() || F.hasPrologueData())
                probe.bad = true;
            for (llvm::BasicBlock &B : F)
                for (llvm::Instruction &I : B) {
                    for (llvm::Value *op : I.operands())
                        if (auto *C = llvm::dyn_cast<llvm::Constant>(op))
                            probe.constant(C);
                        else if (auto *MV = llvm::dyn_cast<llvm::MetadataAsValue>(op)) {
                            if (auto *VM = llvm::dyn_cast<llvm::ValueAsMetadata>(MV->getMetadata()); VM && llvm::isa<llvm::Constant>(VM->getValue()))
                                probe.bad = true;
                        }
                    for (llvm::DbgVariableRecord &R : llvm::filterDbgVars(I.getDbgRecordRange()))
                        if (R.isDbgAssign())
                            probe.bad = true;
                }
        }
        if (probe.bad)
            return 2; // (nothing changed: the module compiles as usual)
    }
    // the local functions and variables made hidden globals, named to last
    for (llvm::Function &F : M)
        if (F.hasLocalLinkage()) {
            F.setName((F.hasName() ? F.getName().str() : std::string("mim.fn")) + ".mim");
            F.setLinkage(llvm::GlobalValue::ExternalLinkage);
            F.setVisibility(llvm::GlobalValue::HiddenVisibility);
            F.setDSOLocal(true);
        }
    {
        // a variable's key: what it is and who uses it (the functions by
        // name, the variables by their own keys)
        llvm::DenseMap<const llvm::GlobalVariable *, std::string> keys;
        llvm::DenseSet<const llvm::GlobalVariable *> busy;
        std::function<std::string(const llvm::GlobalVariable *)> keyOf;
        std::function<void(const llvm::Value *, std::set<std::string> &)> users = [&](const llvm::Value *V, std::set<std::string> &out) {
            for (const llvm::User *U : V->users()) {
                if (auto *I = llvm::dyn_cast<llvm::Instruction>(U))
                    out.insert(I->getFunction()->getName().str());
                else if (auto *G = llvm::dyn_cast<llvm::GlobalVariable>(U))
                    out.insert(keyOf(G));
                else if (auto *F = llvm::dyn_cast<llvm::Function>(U))
                    out.insert(F->getName().str());
                else if (llvm::isa<llvm::Constant>(U))
                    users(U, out);
            }
        };
        keyOf = [&](const llvm::GlobalVariable *G) -> std::string {
            if (auto it = keys.find(G); it != keys.end())
                return it->second;
            llvm::StringRef s = stem(G->getName());
            if (!G->hasLocalLinkage() || busy.count(G))
                return G->getName().str();
            busy.insert(G);
            std::set<std::string> us;
            users(G, us);
            std::string k = s.str();
            for (auto &u : us)
                k += '\0' + u;
            busy.erase(G);
            return keys[G] = hashHex(k);
        };
        std::vector<llvm::GlobalVariable *> locals;
        for (llvm::GlobalVariable &G : M.globals())
            if (G.hasLocalLinkage())
                locals.push_back(&G);
        for (auto *G : locals)
            keyOf(G);
        std::map<std::string, int> seen;
        for (auto *G : locals) {
            std::string s = stem(G->getName()).str();
            if (s.empty())
                s = "mim.var";
            std::string k = keys[G];
            int n = seen[s + '\0' + k]++;
            G->setName(s + ".mim." + (n == 0 ? k : hashHex(k + '\0' + std::to_string(n))));
            G->setLinkage(llvm::GlobalValue::ExternalLinkage);
            G->setVisibility(llvm::GlobalValue::HiddenVisibility);
            G->setDSOLocal(true);
        }
    }

    // the parts, each written as bitcode and hashed
    // Each part, as it is made, is looked for in the cache; those not
    // there are compiled on the other threads meanwhile (each part read
    // into a context of its own, compiled with a target machine of the
    // thread's), and this one joins them when every part is made.
    std::vector<std::unique_ptr<Part>> parts;
    std::mutex mu;
    std::condition_variable cv;
    std::deque<Part *> queue;
    bool made = false;
    std::string failed;
    std::string warned;
    auto compile = [&](Part &p, std::unique_ptr<llvm::TargetMachine> &T) -> std::string {
        llvm::LLVMContext C;
        auto buf = llvm::MemoryBufferRef(llvm::StringRef(p.bc.data(), p.bc.size()), "part");
        auto MOrErr = llvm::parseBitcodeFile(buf, C);
        if (!MOrErr)
            return llvm::toString(MOrErr.takeError());
        if (!T)
            T.reset(TM->getTarget().createTargetMachine(TM->getTargetTriple(), TM->getTargetCPU(), TM->getTargetFeatureString(), TM->Options, TM->getRelocationModel(), TM->getCodeModel(), TM->getOptLevel()));
        llvm::SmallString<0> obj;
        {
            llvm::raw_svector_ostream out(obj);
            llvm::legacy::PassManager PM;
            if (T->addPassesToEmitFile(PM, out, nullptr, llvm::CodeGenFileType::ObjectFile))
                return "the target cannot write object files";
            PM.run(**MOrErr);
        }
        llvm::sys::fs::create_directories(llvm::sys::path::parent_path(p.path));
        std::string e = write_object(p.path, obj, true);
        if (e.empty())
            return "";
        // (the cache cannot be written, as when it is full or read-only:
        // the object goes into the build's own folder, and that is said once)
        p.path = std::string(fallback) + "/" + p.hash + ".o";
        std::string e2 = write_object(p.path, obj, false);
        if (!e2.empty())
            return e2;
        std::lock_guard<std::mutex> l(mu);
        if (warned.empty())
            warned = e;
        return "";
    };
    auto work = [&]() {
        std::unique_ptr<llvm::TargetMachine> T;
        while (true) {
            Part *job;
            {
                std::unique_lock<std::mutex> l(mu);
                cv.wait(l, [&] { return !queue.empty() || made; });
                if (queue.empty())
                    return;
                job = std::move(queue.front());
                queue.pop_front();
            }
            std::string e = compile(*job, T);
            job->bc.clear();
            if (!e.empty()) {
                std::lock_guard<std::mutex> l(mu);
                failed = e;
            }
        }
    };
    unsigned cores = std::max(1u, std::thread::hardware_concurrency());
    size_t nthreads = threads > 0 ? (size_t)threads : cores;
    std::vector<std::thread> pool;
    auto join = [&]() {
        {
            std::lock_guard<std::mutex> l(mu);
            made = true;
        }
        cv.notify_all();
        work();
        for (auto &t : pool)
            t.join();
        pool.clear();
    };
    // (on every way out, the threads done first)
    struct Joiner {
        std::function<void()> f;
        ~Joiner() { f(); }
    } joiner{join};
    const bool verify = std::getenv("MIMIC_IR_VERIFY") != nullptr;
    auto finish = [&](Builder &b, std::string name) -> bool {
        if (b.bad)
            return false;
        if (verify) {
            std::string verr;
            llvm::raw_string_ostream vs(verr);
            if (llvm::verifyModule(*b.P, &vs)) {
                fail("a part of the module is not valid: " + vs.str());
                return false;
            }
        }
        auto p = std::make_unique<Part>();
        p->name = std::move(name);
        llvm::raw_svector_ostream os(p->bc);
        llvm::WriteBitcodeToFile(*b.P, os);
        p->hash = hashHex(key + std::string(p->bc.data(), p->bc.size()), 32);
        std::string sub = std::string(cache) + "/" + p->hash.substr(0, 2);
        p->path = sub + "/" + p->hash + ".o";
        // (an object of no bytes, left by a machine that stopped before
        // writing it out, is made again. Objects are never touched once
        // written: on macOS the executable's debug map records each one's
        // time, and the debugger checks it)
        llvm::sys::fs::file_status st;
        if (!llvm::sys::fs::status(p->path, st) && llvm::sys::fs::is_regular_file(st) && st.getSize() > 0) {
            p->hit = true;
            p->bc.clear();
        } else {
            std::lock_guard<std::mutex> l(mu);
            queue.push_back(p.get());
            if (pool.size() + 1 < nthreads)
                pool.emplace_back(work);
        }
        cv.notify_one();
        parts.push_back(std::move(p));
        return true;
    };
    {
        Builder b(M);
        std::vector<std::pair<llvm::GlobalVariable *, llvm::GlobalVariable *>> vars;
        for (llvm::GlobalVariable &G : M.globals()) {
            if (G.isDeclaration())
                continue;
            auto *NV = new llvm::GlobalVariable(*b.P, G.getValueType(), G.isConstant(), G.getLinkage(), nullptr, G.getName(), nullptr, G.getThreadLocalMode(), G.getAddressSpace(), G.isExternallyInitialized());
            NV->copyAttributesFrom(&G);
            b.map[&G] = NV;
            vars.push_back({&G, NV});
        }
        for (auto [G, NV] : vars)
            NV->setInitializer(b.constant(G->getInitializer()));
        if (!finish(b, "data"))
            return b.bad ? fail("the module's variables could not be moved into a part of their own") : 1;
    }
    std::vector<llvm::Function *> defined;
    for (llvm::Function &F : M)
        if (!F.isDeclaration())
            defined.push_back(&F);
    // functions in groups, so a part's own costs (its module, bitcode,
    // target machine, object file, a link input) are not paid for each
    // small one: a group ends after a function whose name's hash says so
    // (one in GROUP on average), or when it holds BIG instructions; a
    // function of BIG instructions or more is a group of its own. The ends
    // depend on the names and on the functions' sizes: a change to one
    // function's code changes its group alone, unless its new size moves an
    // end made by size (BIG), which changes the groups up to the next end
    // its names make
    const char *ge = std::getenv("MIMIC_OBJECT_GROUP");
    const uint64_t GROUP = ge ? std::max(1, std::atoi(ge)) : 16, BIG = 1000;
    // (in the order of their names: the order the module made them in
    // may change from one build to the next)
    std::sort(defined.begin(), defined.end(), [](llvm::Function *a, llvm::Function *b) { return a->getName() < b->getName(); });
    std::vector<std::vector<llvm::Function *>> groups;
    {
        std::vector<llvm::Function *> cur;
        uint64_t size = 0;
        for (llvm::Function *F : defined) {
            uint64_t n = F->getInstructionCount();
            if (n >= BIG && !cur.empty()) {
                groups.push_back(std::move(cur));
                cur.clear();
                size = 0;
            }
            cur.push_back(F);
            size += n;
            if (size >= BIG || llvm::xxh3_64bits(F->getName()) % GROUP == 0) {
                groups.push_back(std::move(cur));
                cur.clear();
                size = 0;
            }
        }
        if (!cur.empty())
            groups.push_back(std::move(cur));
    }
    for (auto &group : groups) {
        Builder b(M);
        for (llvm::Function *F : group) {
            // (declared already when a function before it in the group calls it)
            llvm::Function *NF = b.P->getFunction(F->getName());
            if (!NF)
                NF = llvm::Function::Create(F->getFunctionType(), F->getLinkage(), F->getAddressSpace(), F->getName(), b.P.get());
            b.map[F] = NF;
            NF->setLinkage(F->getLinkage());
            NF->setCallingConv(F->getCallingConv());
            NF->setAttributes(F->getAttributes());
            NF->setAlignment(F->getAlign());
            if (F->hasSection())
                NF->setSection(F->getSection());
            NF->setVisibility(F->getVisibility());
            NF->setDLLStorageClass(F->getDLLStorageClass());
            NF->setDSOLocal(F->isDSOLocal());
            NF->setUnnamedAddr(F->getUnnamedAddr());
            if (F->hasGC())
                NF->setGC(F->getGC());
            llvm::SmallVector<std::pair<unsigned, llvm::MDNode *>, 4> mds;
            F->getAllMetadata(mds);
            for (auto &[k, md] : mds)
                NF->addMetadata(k, *md);
            if (F->hasPersonalityFn())
                NF->setPersonalityFn(b.constant(F->getPersonalityFn()));
            NF->splice(NF->begin(), F);
            for (unsigned i = 0; i < F->arg_size(); i++) {
                NF->getArg(i)->takeName(F->getArg(i));
                F->getArg(i)->replaceAllUsesWith(NF->getArg(i));
            }
            b.code(*NF);
        }
        std::string name = group[0]->getName().str();
        if (group.size() > 1)
            name += " and " + std::to_string(group.size() - 1) + " more";
        if (!finish(b, name))
            return b.bad ? fail("a function could not be moved into a part of its own: " + name) : 1;
    }

    join();
    if (!failed.empty())
        return fail(failed);
    std::string o, n = warned.empty() ? "" : "!" + warned + "\n";
    for (size_t k = 0; k < parts.size(); k++) {
        o += parts[k]->path + "\n";
        if (!parts[k]->hit)
            n += parts[k]->name + "\n";
    }
    *objs = strdup(o.c_str());
    *names = strdup(n.c_str());
    return 0;
}

// The optimisation pipeline `passes` (as LLVMRunPasses runs it, with the
// default tuning) with profile-guided optimisation (`mimic build
// --profile`): `use` 0 instruments the module to count its branches,
// calls and loops (the counts written by compiler-rt's profile runtime when
// the program ends), 1 optimises it with the counts in `profile` (an indexed
// .profdata). Returns -1 on an error (in `err`), else how many functions
// the profile had counts for that no longer match the code (changed since
// it was made: LLVM ignores their counts).
extern "C" int mimic_run_passes_pgo(LLVMModuleRef mod, LLVMTargetMachineRef tmref, const char *passes, int use, const char *profile, char *err, size_t errlen) {
    llvm::Module &M = *llvm::unwrap(mod);
    llvm::TargetMachine *TM = reinterpret_cast<llvm::TargetMachine *>(tmref);
    auto FS = llvm::vfs::getRealFileSystem();
    llvm::PGOOptions pgo(use ? profile : "", "", "", "", use ? llvm::PGOOptions::IRUse : llvm::PGOOptions::IRInstr);
    // (the profile's warnings counted, not printed: the caller says once
    // that the profile is out of date)
    struct Count : llvm::DiagnosticHandler {
        int stale = 0;
        std::string error;
        bool handleDiagnostics(const llvm::DiagnosticInfo &DI) override {
            if (DI.getKind() != llvm::DK_PGOProfile)
                return false;
            std::string s;
            llvm::raw_string_ostream os(s);
            llvm::DiagnosticPrinterRawOStream dp(os);
            DI.print(dp);
            if (DI.getSeverity() == llvm::DS_Error)
                error = s;
            else if (s.find("mismatch") != std::string::npos || s.find("Inconsistent") != std::string::npos)
                stale++;
            return true;
        }
    };
    llvm::LLVMContext &C = M.getContext();
    auto old = C.getDiagnosticHandler();
    auto counter = std::make_unique<Count>();
    Count *cnt = counter.get();
    C.setDiagnosticHandler(std::move(counter));
    llvm::PassInstrumentationCallbacks PIC;
    llvm::PipelineTuningOptions PTO;
    llvm::PassBuilder PB(TM, PTO, pgo, &PIC, FS);
    llvm::LoopAnalysisManager LAM;
    llvm::FunctionAnalysisManager FAM;
    llvm::CGSCCAnalysisManager CGAM;
    llvm::ModuleAnalysisManager MAM;
    PB.registerLoopAnalyses(LAM);
    PB.registerFunctionAnalyses(FAM);
    PB.registerCGSCCAnalyses(CGAM);
    PB.registerModuleAnalyses(MAM);
    PB.crossRegisterProxies(LAM, FAM, CGAM, MAM);
    llvm::StandardInstrumentations SI(C, false, false);
    SI.registerCallbacks(PIC, &MAM);
    llvm::ModulePassManager MPM;
    int rc = 0;
    if (auto E = PB.parsePassPipeline(MPM, passes)) {
        std::snprintf(err, errlen, "%s", llvm::toString(std::move(E)).c_str());
        rc = -1;
    } else {
        MPM.run(M, MAM);
        if (!cnt->error.empty()) {
            std::snprintf(err, errlen, "%s", cnt->error.c_str());
            rc = -1;
        } else {
            rc = cnt->stale;
        }
    }
    C.setDiagnosticHandler(std::move(old));
    return rc;
}

// Merge the raw profiles a profiled run wrote (`inputs`, .profraw) into one
// indexed profile (`out`, .profdata), as `llvm-profdata merge` does
// (uncompressed: this needs no zlib). 0 on success.
extern "C" int mimic_profdata_merge(int n, const char **inputs, const char *out, char *err, size_t errlen) {
    auto FS = llvm::vfs::getRealFileSystem();
    llvm::InstrProfWriter W;
    std::string warn;
    for (int i = 0; i < n; i++) {
        auto R = llvm::InstrProfReader::create(inputs[i], *FS);
        if (!R) {
            std::snprintf(err, errlen, "%s: %s", inputs[i], llvm::toString(R.takeError()).c_str());
            return 1;
        }
        auto &reader = *R;
        if (auto E = W.mergeProfileKind(reader->getProfileKind())) {
            std::snprintf(err, errlen, "%s: %s", inputs[i], llvm::toString(std::move(E)).c_str());
            return 1;
        }
        for (auto &rec : *reader) {
            // (counts with no name match no function: a profile of them
            // would only mark every function cold)
            if (rec.Name.empty()) {
                std::snprintf(err, errlen, "%s: counts without the names of their functions", inputs[i]);
                return 1;
            }
            W.addRecord(std::move(rec), 1, [&](llvm::Error E) { warn = llvm::toString(std::move(E)); });
        }
        if (reader->hasError()) {
            llvm::Error E = reader->getError();
            if (E) {
                std::snprintf(err, errlen, "%s: %s", inputs[i], llvm::toString(std::move(E)).c_str());
                return 1;
            }
        }
    }
    std::error_code EC;
    llvm::raw_fd_ostream os(out, EC, llvm::sys::fs::OF_None);
    if (EC) {
        std::snprintf(err, errlen, "%s: %s", out, EC.message().c_str());
        return 1;
    }
    if (auto E = W.write(os)) {
        std::snprintf(err, errlen, "%s", llvm::toString(std::move(E)).c_str());
        os.close();
        os.clear_error();
        return 1;
    }
    // (a write that failed, the disk full, said here: left to the stream's
    // destructor it would stop the whole process)
    os.close();
    if (os.has_error()) {
        std::snprintf(err, errlen, "%s: %s", out, os.error().message().c_str());
        os.clear_error();
        return 1;
    }
    return 0;
}

// What a dylib's text stub (`.tbd`, as Apple's SDKs ship) exports for one
// architecture (`arm64` takes `arm64e`'s symbols, `x86_64` `x86_64h`'s):
// its own symbols and those of the libraries it re-exports, from the
// documents inlined in the file or else from `<sdk><install name>.tbd`.
// `cb` gets each symbol's name and kind (0 plain, 1 weak, 2 thread-local);
// `info` gets "install name\tcurrent version\tcompatibility version" of
// the stub itself. 0 on success, else 1 with a message in `err`.
extern "C" int mimic_tbd_exports(const char *path, const char *sdk, const char *arch, void (*cb)(const char *, int, void *), void *ud, char *info, size_t infolen, char *err, size_t errlen) {
    using namespace llvm::MachO;
    Architecture want = getArchitectureFromName(arch);
    auto fits = [&](const Symbol *s) {
        for (const Target &t : s->targets())
            if (t.Arch == want || (want == AK_arm64 && t.Arch == AK_arm64e) || (want == AK_x86_64 && t.Arch == AK_x86_64h))
                return true;
        return false;
    };
    auto read = [&](const std::string &file) -> std::unique_ptr<InterfaceFile> {
        auto buf = llvm::MemoryBuffer::getFile(file);
        if (!buf) {
            std::snprintf(err, errlen, "cannot read %s: %s", file.c_str(), buf.getError().message().c_str());
            return nullptr;
        }
        auto f = TextAPIReader::get((*buf)->getMemBufferRef());
        if (!f) {
            std::snprintf(err, errlen, "%s: %s", file.c_str(), llvm::toString(f.takeError()).c_str());
            return nullptr;
        }
        return std::move(*f);
    };
    std::unique_ptr<InterfaceFile> top = read(path);
    if (!top)
        return 1;
    std::map<std::string, const InterfaceFile *> inlined;
    for (const auto &d : top->documents())
        inlined[std::string(d->getInstallName())] = d.get();
    std::set<std::string> seen;
    std::vector<std::unique_ptr<InterfaceFile>> loaded;
    bool ok = true;
    std::function<void(const InterfaceFile &)> visit = [&](const InterfaceFile &f) {
        if (!ok || !seen.insert(std::string(f.getInstallName())).second)
            return;
        // (its own symbols, and those it re-exports by name: libSystem_c's
        // `memcpy`, which libsystem_platform defines)
        for (auto range : {f.exports(), f.reexports()})
            for (const Symbol *s : range) {
                if (s->getKind() != EncodeKind::GlobalSymbol || !fits(s))
                    continue;
                std::string name(s->getName());
                cb(name.c_str(), s->isThreadLocalValue() ? 2 : s->isWeakDefined() ? 1 : 0, ud);
            }
        for (const InterfaceFileRef &r : f.reexportedLibraries()) {
            std::string lib(r.getInstallName());
            if (seen.count(lib))
                continue;
            auto in = inlined.find(lib);
            if (in != inlined.end()) {
                visit(*in->second);
                continue;
            }
            std::string file = std::string(sdk) + lib;
            if (file.size() > 6 && file.compare(file.size() - 6, 6, ".dylib") == 0)
                file = file.substr(0, file.size() - 6) + ".tbd";
            auto g = read(file);
            if (!g) {
                ok = false;
                return;
            }
            loaded.push_back(std::move(g));
            visit(*loaded.back());
        }
    };
    visit(*top);
    if (!ok)
        return 1;
    std::string cur, compat;
    llvm::raw_string_ostream c1(cur), c2(compat);
    c1 << top->getCurrentVersion();
    c2 << top->getCompatibilityVersion();
    c1.flush();
    c2.flush();
    std::snprintf(info, infolen, "%s\t%s\t%s", std::string(top->getInstallName()).c_str(), cur.c_str(), compat.c_str());
    return 0;
}

// SHA-256 of `n` bytes into `out` (32 bytes). 0 on success.
extern "C" int mimic_sha256(const uint8_t *data, size_t n, uint8_t *out) {
    auto h = llvm::SHA256::hash(llvm::ArrayRef<uint8_t>(data, n));
    std::memcpy(out, h.data(), h.size());
    return 0;
}
