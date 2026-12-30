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
#include <string>
#include "llvm/Bitcode/BitcodeReader.h"
#include "llvm/Bitcode/BitcodeWriter.h"
#include "llvm/IR/LLVMContext.h"
#include "llvm/IR/LegacyPassManager.h"
#include "llvm/IR/Module.h"
#include "llvm/Support/FileSystem.h"
#include "llvm/Support/MemoryBuffer.h"
#include "llvm/Target/TargetMachine.h"
#include "llvm/Transforms/Utils/SplitModule.h"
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

// Machine code for an optimised module in `n` parts at once (one object file
// per part, in `paths`): the module is split (llvm::SplitModule), each part
// written as bitcode, then read into a context of its own and compiled on a
// thread of its own with a copy of the target machine. 0 on success.
extern "C" int mimic_split_codegen(LLVMModuleRef mod, LLVMTargetMachineRef tmref, int n, const char **paths, char *err, size_t errlen) {
    llvm::Module &M = *llvm::unwrap(mod);
    llvm::TargetMachine *TM = reinterpret_cast<llvm::TargetMachine *>(tmref);
    std::vector<llvm::SmallString<0>> parts;
    llvm::SplitModule(M, (unsigned)n, [&](std::unique_ptr<llvm::Module> P) {
        // a part declares every variable of the module; one it does not use
        // goes, or an unused thread-local one made hidden by the split (the
        // runtime's, linked in as bitcode) is written as a plain undefined
        // symbol, which GNU ld refuses beside the part defining it as TLS
        for (auto it = P->global_begin(); it != P->global_end();) {
            llvm::GlobalVariable &G = *it++;
            if (G.isDeclaration() && G.use_empty())
                G.eraseFromParent();
        }
        llvm::SmallString<0> bc;
        llvm::raw_svector_ostream os(bc);
        llvm::WriteBitcodeToFile(*P, os);
        parts.push_back(std::move(bc));
    }, /*PreserveLocals=*/false);
    if ((int)parts.size() > n) {
        std::snprintf(err, errlen, "split into %d parts, expected %d", (int)parts.size(), n);
        return 1;
    }
    std::vector<std::string> errors(parts.size());
    std::vector<std::thread> threads;
    for (size_t k = 0; k < parts.size(); k++) {
        threads.emplace_back([&, k]() {
            llvm::LLVMContext C;
            auto buf = llvm::MemoryBufferRef(llvm::StringRef(parts[k].data(), parts[k].size()), "part");
            auto MOrErr = llvm::parseBitcodeFile(buf, C);
            if (!MOrErr) {
                errors[k] = llvm::toString(MOrErr.takeError());
                return;
            }
            std::unique_ptr<llvm::TargetMachine> T(TM->getTarget().createTargetMachine(
                TM->getTargetTriple(), TM->getTargetCPU(), TM->getTargetFeatureString(), TM->Options,
                TM->getRelocationModel(), TM->getCodeModel(), TM->getOptLevel()));
            std::error_code EC;
            llvm::raw_fd_ostream out(paths[k], EC, llvm::sys::fs::OF_None);
            if (EC) {
                errors[k] = EC.message();
                return;
            }
            llvm::legacy::PassManager PM;
            if (T->addPassesToEmitFile(PM, out, nullptr, llvm::CodeGenFileType::ObjectFile)) {
                errors[k] = "the target cannot write object files";
                return;
            }
            PM.run(**MOrErr);
        });
    }
    for (auto &t : threads) t.join();
    for (auto &e : errors)
        if (!e.empty()) {
            std::snprintf(err, errlen, "%s", e.c_str());
            return 1;
        }
    // (fewer parts than asked: the rest are empty objects nobody links)
    return -(int)parts.size();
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
        return 1;
    }
    return 0;
}
