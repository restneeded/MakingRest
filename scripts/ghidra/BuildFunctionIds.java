// Makes a function ID database for the payload out of static libraries of Visual C++.
// Args: <function ID data folder of Ghidra> <name> <x64 or x86> <list>
// The list is a file with the path of a library on each line. The database goes next to it, as
// Ghidra does not write to one in its own folder.
// `build-payload.ps1` runs it for the Visual Studio that the sysroot is from, which is newer
// than any database of Ghidra. `TrimFunctionIds.java` then treats the result like those.
//
// It does what Ghidra's own scripts and dialogs for this do, with two differences. Objects are
// analyzed in memory rather than saved to a project first. And the corrections that were made
// to Ghidra's databases by hand, such as which code is too common to go by, are taken over for
// the functions that are still the same.
import ghidra.app.cmd.label.SetLabelPrimaryCmd;
import ghidra.app.plugin.core.analysis.AutoAnalysisManager;
import ghidra.app.script.GhidraScript;
import ghidra.app.util.bin.ByteArrayProvider;
import ghidra.app.util.bin.ByteProvider;
import ghidra.app.util.bin.FileByteProvider;
import ghidra.app.util.bin.format.coff.archive.CoffArchiveHeader;
import ghidra.app.util.bin.format.coff.archive.CoffArchiveMemberHeader;
import ghidra.app.util.importer.MessageLog;
import ghidra.app.util.importer.ProgramLoader;
import ghidra.app.util.opinion.LoadResults;
import ghidra.app.util.opinion.LoadSpec;
import ghidra.app.util.opinion.MSCoffLoader;
import ghidra.feature.fid.db.FidDB;
import ghidra.feature.fid.db.FidFile;
import ghidra.feature.fid.db.FidFileManager;
import ghidra.feature.fid.db.FidFilter;
import ghidra.feature.fid.db.FidProgramID;
import ghidra.feature.fid.db.FidQueryService;
import ghidra.feature.fid.db.FunctionRecord;
import ghidra.feature.fid.hash.FidHashQuad;
import ghidra.feature.fid.hash.FidHasher;
import ghidra.feature.fid.service.FidPopulateResult;
import ghidra.feature.fid.service.FidService;
import ghidra.framework.data.DomainObjectAdapter;
import ghidra.framework.model.DomainFile;
import ghidra.framework.options.Options;
import ghidra.program.model.lang.CompilerSpecID;
import ghidra.program.model.lang.LanguageID;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.Program;
import ghidra.program.model.symbol.SourceType;
import ghidra.program.model.symbol.Symbol;
import ghidra.util.task.TaskMonitor;
import generic.stl.Pair;
import java.io.File;
import java.io.IOException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.file.AccessMode;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

public class BuildFunctionIds extends GhidraScript {
    /**
     * These would give functions a name that is not the linker's, or find what no hash is made
     * of. The rest is needed for a function to end where it does in a whole program.
     */
    private static final String[] SKIPPED = {"Function ID", "Library Identification", "Demangler Microsoft",
        "Demangler GNU", "Demangler Rust", "Demangler Swift", "Apply Data Archives", "ASCII Strings",
        "Decompiler Parameter ID", "Call Convention ID", "Embedded Media", "Variadic Function Signature Override"};

    private final FidService service = new FidService();
    private FidQueryService shipped;
    private String language;
    private int objects;
    private int skipped;

    /** An object file of a library, which is only imported when the program in it is asked for. */
    private DomainFile object(String library, CoffArchiveMemberHeader member, byte[] bytes) {
        String path = "/" + library + "/" + member.getName().replace('\\', '/') + "@" + member.getPayloadOffset();
        return (DomainFile) Proxy.newProxyInstance(getClass().getClassLoader(), new Class<?>[] {DomainFile.class},
            (self, method, args) -> switch (method.getName()) {
                case "getDomainObject" -> analyzed((DomainFile) self, bytes, args[0]);
                case "getPathname", "getName", "getFileID", "toString" -> path;
                case "hashCode" -> path.hashCode();
                case "equals" -> self == args[0];
                default -> method.getReturnType() == boolean.class ? (Object) false : null;
            });
    }

    private Program analyzed(DomainFile file, byte[] bytes, Object consumer) throws Exception {
        try (LoadResults<Program> loaded = ProgramLoader.builder().source(bytes).name("object").language(language)
                .compiler("windows").loaders(MSCoffLoader.class).log(new MessageLog()).monitor(monitor).load()) {
            Program p = loaded.getPrimaryDomainObject(consumer);
            // What was left out is told by file, and a program that is not saved has none.
            Method setFile = DomainObjectAdapter.class.getDeclaredMethod("setDomainFile", DomainFile.class);
            setFile.setAccessible(true);
            setFile.invoke(p, file);
            int transaction = p.startTransaction("analysis");
            try {
                AutoAnalysisManager manager = AutoAnalysisManager.getAnalysisManager(p);
                Options options = p.getOptions(Program.ANALYSIS_PROPERTIES);
                for (String name : SKIPPED) {
                    if (options.contains(name)) options.setBoolean(name, false);
                }
                if (options.contains("Scalar Operand References")) options.setBoolean("Scalar Operand References", true);
                manager.initializeOptions();
                manager.reAnalyzeAll(null);
                manager.startAnalysis(monitor, false);
                keepNames(p);
            } finally {
                p.endTransaction(transaction, true);
            }
            if (++objects % 250 == 0) println("analyzed " + objects + " objects");
            return p;
        }
    }

    /** Not an import, not managed code, and from Visual C++, as all but a few objects are. */
    private boolean isNative(ByteProvider object) throws IOException {
        for (LoadSpec spec : new MSCoffLoader().findSupportedLoadSpecs(object)) {
            if (spec.getLanguageCompilerSpec() != null
                && spec.getLanguageCompilerSpec().languageID.getIdAsString().equals(language)) return true;
        }
        return false;
    }

    /**
     * `__chkstk` is also `_alloca_probe`. Of several names a function keeps the one it has in
     * the older databases, as two for the same code would make it look ambiguous.
     */
    private void keepNames(Program p) throws Exception {
        FidHasher hasher = null;
        for (Function f : p.getFunctionManager().getFunctions(true)) {
            Symbol[] names = p.getSymbolTable().getSymbols(f.getEntryPoint());
            if (names.length < 2 || f.isThunk()) continue;
            if (hasher == null) hasher = service.getHasher(p);
            FidHashQuad hash = hasher.hash(f);
            if (hash == null) continue;
            Set<String> known = new HashSet<>();
            for (FunctionRecord old : shipped.findFunctionsByFullHash(hash.getFullHash())) known.add(old.getName());
            if (known.contains(f.getName())) continue;
            for (Symbol name : names) {
                if (name.getSource() != SourceType.IMPORTED || !known.contains(name.getName())) continue;
                println("kept the name " + name.getName() + " of " + f.getName());
                new SetLabelPrimaryCmd(f.getEntryPoint(), name.getName(), name.getParentNamespace()).applyTo(p);
                break;
            }
        }
    }

    private List<DomainFile> objects(File library) throws Exception {
        List<DomainFile> found = new ArrayList<>();
        try (ByteProvider provider = new FileByteProvider(library, null, AccessMode.READ)) {
            if (!CoffArchiveHeader.isMatch(provider)) throw new IOException(library + " is not a library");
            Set<Long> seen = new HashSet<>();
            for (CoffArchiveMemberHeader member : CoffArchiveHeader.read(provider, monitor).getArchiveMemberHeaders()) {
                if (!member.isCOFF() || !seen.add(member.getPayloadOffset())) continue;
                byte[] bytes = provider.readBytes(member.getPayloadOffset(), member.getSize());
                try (ByteProvider content = new ByteArrayProvider(bytes)) {
                    if (!isNative(content)) {
                        skipped++;
                        continue;
                    }
                }
                found.add(object(library.getName(), member, bytes));
            }
        }
        if (found.isEmpty()) throw new IOException(library + " has no objects");
        return found;
    }

    /** Whether the library itself gives the function its name, and not Ghidra. */
    private static boolean isNamed(Pair<Function, FidHashQuad> f) {
        return f.first.getSymbol().getSource() == SourceType.IMPORTED && !f.first.getName().startsWith("$L");
    }

    private void takeOverCorrections(FidDB made) throws Exception {
        int corrected = 0;
        int known = 0;
        List<FunctionRecord> all = made.findFunctionsByNameSubstring("");
        for (FunctionRecord f : all) {
            monitor.checkCancelled();
            boolean fail = false, specific = false, relation = false, pass = false, same = false;
            for (FunctionRecord old : shipped.findFunctionsByFullHash(f.getFullHash())) {
                fail |= old.autoFail();
                specific |= old.isForceSpecific();
                relation |= old.isForceRelation();
                boolean sameName = old.getName().equals(f.getName());
                pass |= old.autoPass() && sameName;
                same |= sameName && old.getSpecificHash() == f.getSpecificHash();
            }
            if (fail) f = made.setAutoFailOnFunction(f, true);
            if (specific) f = made.setForceSpecificOnFunction(f, true);
            if (relation) f = made.setForceRelationOnFunction(f, true);
            if (pass) f = made.setAutoPassOnFunction(f, true);
            if (fail || specific || relation || pass) corrected++;
            if (same) known++;
        }
        println("BUILT " + all.size() + " functions, " + known + " as in an older version, " + corrected + " with corrections");
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        File list = new File(args[3]).getAbsoluteFile();
        File folder = list.getParentFile();
        boolean x64 = args[2].equals("x64");
        language = x64 ? "x86:LE:64:default" : "x86:LE:32:default";
        File out = new File(folder, args[1] + "_" + args[2] + ".fidbf");
        List<DomainFile> files = new ArrayList<>();
        for (String library : Files.readAllLines(list.toPath())) {
            if (!library.isBlank()) files.addAll(objects(new File(library.strip())));
        }
        println("importing " + files.size() + " objects, not " + skipped + " others");
        List<String> common = Files.readAllLines(new File(args[0], "common_symbols_win" + (x64 ? "64" : "32") + ".txt").toPath());
        common.removeIf(String::isBlank);

        // Opened before there is a new one, so these are those of Ghidra.
        shipped = service.openFidQueryService(
            new FidProgramID(new LanguageID(language), new CompilerSpecID("windows"), null), false);

        // Only a packed database can be written to, and Ghidra remembers it as one of the user's.
        File packed = new File(folder, args[1] + "_" + args[2] + ".new.fidb");
        Files.deleteIfExists(packed.toPath());
        FidFileManager manager = FidFileManager.getInstance();
        manager.createNewFidDatabase(packed);
        FidFile entry = null;
        for (FidFile file : manager.getUserAddedFiles()) {
            if (new File(file.getPath()).equals(packed)) entry = file;
        }
        try (FidDB made = entry.getFidDB(true)) {
            FidPopulateResult result = service.createNewLibraryFromPrograms(made, "Visual Studio",
                args[1].replaceAll("\\D", ""), "Release", files, BuildFunctionIds::isNamed,
                new FidFilter(language, "windows", null), null, common, monitor);
            if (result == null) throw new IOException("no functions in " + files.size() + " objects");
            println("left out: " + result.getFailures());
            takeOverCorrections(made);
            made.saveDatabase("", monitor);
        } catch (Exception e) {
            manager.removeUserFile(entry);
            Files.deleteIfExists(packed.toPath());
            throw e;
        }
        Files.deleteIfExists(out.toPath());
        try (FidDB made = entry.getFidDB(false)) {
            made.saveRawDatabaseFile(out, TaskMonitor.DUMMY);
        } finally {
            shipped.close();
            manager.removeUserFile(entry);
            Files.deleteIfExists(packed.toPath());
        }
        println("BUILT ALL " + out.getName() + " " + out.length() / 1024 + " KB from " + objects + " objects");
    }
}
