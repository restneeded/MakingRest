// Names the functions a program took from the C and C++ runtime, by Ghidra's function ID
// databases: hashes of the code in the libraries of Visual C++ and MinGW. `ExportFunctions.java`
// runs it before the other steps, which then know what the runtime is and leave it alone.
//
// Ghidra applies the databases itself while it analyzes a program. This does it once more, as
// a function can look more like it does in the library when the analysis is complete. That also
// makes up for it in a project from when there were fewer databases, or none. Then it takes
// back the names they do not prove.
// Whatever had a name from the program itself is never touched.
import ghidra.app.cmd.label.DemanglerCmd;
import ghidra.app.plugin.core.analysis.AutoAnalysisManager;
import ghidra.app.script.GhidraScript;
import ghidra.app.services.Analyzer;
import ghidra.app.util.demangler.Demangled;
import ghidra.app.util.demangler.DemangledObject;
import ghidra.app.util.demangler.DemanglerOptions;
import ghidra.feature.fid.cmd.ApplyFidEntriesCommand;
import ghidra.feature.fid.db.FidFile;
import ghidra.feature.fid.db.FidFileManager;
import ghidra.feature.fid.db.FidProgramID;
import ghidra.feature.fid.db.FidQueryService;
import ghidra.feature.fid.db.FunctionRecord;
import ghidra.feature.fid.db.LibraryRecord;
import ghidra.feature.fid.plugin.HashLookupListMode;
import ghidra.feature.fid.service.FidMatch;
import ghidra.feature.fid.service.FidSearchResult;
import ghidra.feature.fid.service.FidService;
import ghidra.feature.fid.service.NameVersions;
import ghidra.framework.options.Options;
import ghidra.program.model.address.Address;
import ghidra.program.model.address.AddressSet;
import ghidra.program.model.address.AddressSetView;
import ghidra.program.model.data.DataType;
import ghidra.program.model.listing.Bookmark;
import ghidra.program.model.listing.BookmarkManager;
import ghidra.program.model.listing.BookmarkType;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.Function.FunctionUpdateType;
import ghidra.program.model.listing.Program;
import ghidra.program.model.mem.Memory;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.symbol.Namespace;
import ghidra.program.model.symbol.SourceType;
import ghidra.program.model.symbol.Symbol;
import java.lang.reflect.Field;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;
import java.util.TreeSet;

class RuntimeFunctions {
    private static final String MATCHED = ApplyFidEntriesCommand.FID_BOOKMARK_CATEGORY;
    private static final String CONFLICT = ApplyFidEntriesCommand.FIDCONFLICT_BOOKMARK_CATEGORY;
    /** Where the project says which databases its names are from. */
    private static final String OPTIONS = "MakingRest";
    private static final String APPLIED = "Runtime signatures";
    /** What the names of the MinGW databases start with. */
    private static final String MINGW = "mingw";

    private final GhidraScript script;
    private final Program program;
    private final BookmarkManager bookmarks;

    RuntimeFunctions(GhidraScript script) {
        this.script = script;
        program = script.getCurrentProgram();
        bookmarks = program.getBookmarkManager();
    }

    /**
     * Whether a program has the runtime of MinGW, by a message in the startup code of each.
     * Its headers do not always tell, as those of Clang and of a stripped program are others.
     */
    private static boolean isMinGw(GhidraScript script) throws Exception {
        Memory memory = script.getCurrentProgram().getMemory();
        for (String message : new String[] {"Mingw-w64 runtime failure:", "Mingw runtime failure:"}) {
            byte[] bytes = message.getBytes(StandardCharsets.US_ASCII);
            for (MemoryBlock block : memory.getBlocks()) {
                if (!block.isInitialized() || block.isExecute() || block.isOverlay()) continue;
                if (memory.findBytes(block.getStart(), block.getEnd(), bytes, null, true, script.getMonitor()) != null) {
                    return true;
                }
            }
        }
        return false;
    }

    /**
     * Turns off the signatures of the runtime a program does not have. Short functions look
     * alike in both, so they would only contest each other's names. `SelectSignatures.java`
     * does this before Ghidra analyzes a new program. Returns whether it is a MinGW program.
     */
    static boolean select(GhidraScript script) throws Exception {
        boolean minGw = isMinGw(script);
        for (FidFile file : FidFileManager.getInstance().getFidFiles()) {
            if (!file.getName().startsWith(minGw ? "vs" : MINGW)) continue;
            // Set directly, as Ghidra would remember a database that its own method turns off.
            Field active = FidFile.class.getDeclaredField("isActive");
            active.setAccessible(true);
            active.setBoolean(file, false);
        }
        // Ghidra tells by this how C++ names are written.
        Program program = script.getCurrentProgram();
        String compiler = program.getCompiler();
        if (minGw && (compiler == null || !compiler.contains("gcc"))) program.setCompiler("gcc:unknown");
        return minGw;
    }

    /** With `again` it looks at the whole program once more, for the functions it has gained. */
    void recover(boolean again) throws Exception {
        boolean minGw = select(script);
        FidService service = new FidService();
        FidProgramID id = new FidProgramID(program, false);
        if (!service.canProcess(id)) {
            script.println("no runtime signatures for this kind of program");
            return;
        }
        Set<Function> reset = new HashSet<>();
        Set<Function> unproven = new HashSet<>();
        Options options = program.getOptions(OPTIONS);
        String databases = databases(id);
        String applied = options.getString(APPLIED, null);
        if (again || !databases.equals(applied)) {
            // What was the only match may be one of two now, so the names are found anew.
            List<Earlier> earlier = new ArrayList<>();
            for (Function f : matched()) {
                Bookmark b = bookmarks.getBookmark(f.getEntryPoint(), BookmarkType.ANALYSIS, MATCHED);
                if (f.getSymbol().getSource() == SourceType.ANALYSIS && !isConflict(f)) {
                    earlier.add(new Earlier(f, linkerName(f), f.getComment(), b.getComment()));
                }
                forget(f);
                f.setComment(null);
                reset.add(f);
            }
            // Such a name only says which slot of a class it is, and `CppClasses.java` gives it again.
            for (Function f : minGw ? program.getFunctionManager().getFunctions(true) : List.<Function>of()) {
                if (f.isThunk() || !f.getName().startsWith("vfunc_")) continue;
                forget(f);
                reset.add(f);
            }
            bookmarks.removeBookmarks(BookmarkType.ANALYSIS, MATCHED, script.getMonitor());
            bookmarks.removeBookmarks(BookmarkType.ANALYSIS, CONFLICT, script.getMonitor());
            analyze("Function ID", program.getMemory());
            if (minGw) unproven.addAll(joinTwins(service, id));
            describe(matched());
            Set<String> added = new HashSet<>(List.of(databases.split(" ")));
            boolean isNew = !program.getDomainFile().exists();
            // Before there were databases for it, a MinGW program got names of Visual C++.
            if (minGw && !isNew && (applied == null || !applied.startsWith(MINGW))) earlier.clear();
            // A program that is not in the project yet was analyzed just now, with all of them.
            if (isNew) added.clear();
            else if (applied != null) added.removeAll(List.of(applied.split(" ")));
            // It was not written down before there were databases for 2022.
            else added.removeIf(name -> !name.startsWith("vs2022"));
            keepUncontested(service, id, earlier, added);
        }
        options.setString(APPLIED, databases);
        List<Function> functions = matched();
        for (Function f : functions) {
            if (isConflict(f) || isStrayHandler(f)) unproven.add(f);
        }
        addWeakerTwins(service, id, functions, unproven);
        for (Function f : unproven) forget(f);
        reset.addAll(unproven);
        recoverPrototypes(reset);
        script.println("named " + (functions.size() - unproven.size()) + " runtime functions by signature, "
            + unproven.size() + " more left open");
    }

    private static String databases(FidProgramID id) {
        TreeSet<String> names = new TreeSet<>();
        for (FidFile file : FidFileManager.getInstance().getFidFiles()) {
            if (file.isActive() && file.canProcess(id)) names.add(file.getBaseName());
        }
        return String.join(" ", names);
    }

    /** Functions whose name is from a database. One with a name of its own gets no bookmark. */
    private List<Function> matched() {
        List<Function> found = new ArrayList<>();
        Iterator<Bookmark> all = bookmarks.getBookmarksIterator(BookmarkType.ANALYSIS);
        while (all.hasNext()) {
            Bookmark b = all.next();
            Function f = program.getFunctionManager().getFunctionAt(b.getAddress());
            if (b.getCategory().equals(MATCHED) && f != null) found.add(f);
        }
        return found;
    }

    private void analyze(String name, AddressSetView where) {
        AutoAnalysisManager manager = AutoAnalysisManager.getAnalysisManager(program);
        Analyzer analyzer = manager.getAnalyzer(name);
        if (where.isEmpty() || analyzer == null || !analyzer.canAnalyze(program)) return;
        manager.scheduleOneTimeAnalysis(analyzer, where);
        manager.startAnalysis(script.getMonitor(), false);
    }

    /**
     * Makes sense of C++ names and gives C functions the prototype in the headers. The `_` that
     * 32-bit C names start with is not C++, and taken for it, keeps the prototype away.
     */
    private void describe(List<Function> functions) {
        AddressSet all = new AddressSet();
        AddressSet mangled = new AddressSet();
        for (Function f : functions) {
            all.add(f.getEntryPoint());
            String name = linkerName(f);
            // It has several names, and with one of them it would no longer look like that.
            if (isConflict(f)) continue;
            if (name.startsWith("?")) mangled.add(f.getEntryPoint());
            else if (isGnu(name)) demangle(f, name);
        }
        analyze("Demangler Microsoft", mangled);
        analyze("Apply Data Archives", all);
    }

    /** A C++ name as GCC writes it. 32-bit programs have one more `_`. */
    private static boolean isGnu(String name) {
        return name.startsWith("_Z") || name.startsWith("__Z");
    }

    /**
     * Such a name does not say what a function returns, or whether a method is static, so the
     * parameters in it may be off by one. Those are left to be told from the code.
     */
    private void demangle(Function f, String name) {
        DemanglerOptions options = new DemanglerOptions();
        options.setApplySignature(false);
        options.setApplyCallingConvention(false);
        options.setDoDisassembly(false);
        new DemanglerCmd(f.getEntryPoint(), withoutPrefix(name), options).applyTo(program, script.getMonitor());
    }

    /** Ghidra does not make sense of a C++ name with the `_` of 32-bit programs before it. */
    private static String withoutPrefix(String name) {
        return name.startsWith("__Z") ? name.substring(1) : name;
    }

    /**
     * GCC makes a constructor and a destructor twice, for an object by itself and for one
     * inside another. To Ghidra these are two functions with the same code. In C++ they are
     * one, so when all that a function can be has the same C++ name, that is what it is.
     * When it is the same method of a template for other types, it gets the name without them.
     *
     * Returns those that can be one of several methods. Ghidra still names such a function when
     * the other names are taken, but another function with the same code may have the wrong one.
     */
    private Set<Function> joinTwins(FidService service, FidProgramID id) throws Exception {
        Set<Function> ambiguous = new HashSet<>();
        try (FidQueryService query = service.openFidQueryService(id, false)) {
            for (FidSearchResult result : service.processProgram(program, query,
                    service.getDefaultScoreThreshold(), script.getMonitor())) {
                Function f = result.function;
                Address at = f.getEntryPoint();
                TreeMap<String, String> names = new TreeMap<>();
                Set<List<String>> plain = new HashSet<>();
                for (FidMatch match : result.matches) {
                    String name = match.getFunctionRecord().getName();
                    DemangledObject cpp = isGnu(name) ? NameVersions.demangle(program, withoutPrefix(name)) : null;
                    names.merge(cpp == null ? name : cpp.getOriginalDemangled(), name, (a, b) -> a.compareTo(b) < 0 ? a : b);
                    // A `_ZT` name is not of the method, but of what adjusts `this` for a call to it.
                    boolean isMethod = cpp != null && !withoutPrefix(name).startsWith("_ZT");
                    plain.add(isMethod ? withoutTypes(cpp) : List.of(cpp == null ? name : cpp.getOriginalDemangled()));
                }
                if (result.matches.size() < 2 || f.getSymbol().getSource() != SourceType.ANALYSIS
                    || bookmarks.getBookmark(at, BookmarkType.ANALYSIS, MATCHED) == null) continue;
                if (plain.size() > 1) {
                    // The same method of several classes is called by its own name alone. Ghidra
                    // prefers those whose callees it knows, but for another method that is the
                    // same to the last constant, these can be unknown for any reason.
                    Set<String> methods = new HashSet<>();
                    for (List<String> path : plain) methods.add(path.get(path.size() - 1));
                    for (FunctionRecord other : query.findFunctionsByFullHash(result.hashQuad.getFullHash())) {
                        if (other.getSpecificHash() != result.hashQuad.getSpecificHash()) continue;
                        String name = other.getName();
                        DemangledObject cpp = isGnu(name) ? NameVersions.demangle(program, withoutPrefix(name)) : null;
                        methods.add(cpp == null ? name : withoutTypes(cpp).getLast());
                    }
                    if (methods.size() > 1) ambiguous.add(f);
                    continue;
                }
                for (Symbol s : program.getSymbolTable().getSymbols(at)) {
                    if (!s.equals(f.getSymbol()) && s.getSource() == SourceType.ANALYSIS) s.delete();
                }
                if (names.size() == 1) {
                    f.setName(names.firstEntry().getValue(), SourceType.ANALYSIS);
                } else {
                    List<String> path = new ArrayList<>(plain.iterator().next());
                    f.setName(path.remove(path.size() - 1), SourceType.ANALYSIS);
                    Namespace scope = program.getGlobalNamespace();
                    for (String part : path) {
                        scope = program.getSymbolTable().getOrCreateNameSpace(scope, part, SourceType.ANALYSIS);
                    }
                    f.setParentNamespace(scope);
                }
                Bookmark conflict = bookmarks.getBookmark(at, BookmarkType.ANALYSIS, CONFLICT);
                if (conflict != null) bookmarks.removeBookmark(conflict);
            }
        }
        return ambiguous;
    }

    /** The parts of a C++ name, with `basic_string` for `basic_string<char>` and for `wstring`. */
    private static List<String> withoutTypes(DemangledObject cpp) {
        List<String> parts = new ArrayList<>();
        parts.add(cpp.getName());
        for (Demangled scope = cpp.getNamespace(); scope != null; scope = scope.getNamespace()) {
            String name = scope.getName();
            int types = name.indexOf('<');
            parts.add(0, types > 0 ? name.substring(0, types) : name);
        }
        for (int i = 0; i < parts.size(); i++) {
            parts.set(i, parts.get(i).replaceFirst(
                "^(~?)w?(string|streambuf|filebuf|stringbuf|(io|[io]?f|[io]?string|[io])stream)$", "$1basic_$2"));
        }
        return parts;
    }

    /** What was found about a function when there were fewer databases. */
    private record Earlier(Function function, String name, String comment, String bookmark) {}

    /**
     * Some functions match only while a program is first analyzed: once it is known that a call
     * does not return, the code after it is no longer part of the function. So a name that is
     * not found again is still right, except when a database that is new has another one for
     * the same code.
     */
    private void keepUncontested(FidService service, FidProgramID id, List<Earlier> earlier, Set<String> added)
            throws Exception {
        earlier.removeIf(e -> bookmarks.getBookmark(e.function.getEntryPoint(), BookmarkType.ANALYSIS, MATCHED) != null
            || e.function.getSymbol().getSource() != SourceType.DEFAULT);
        if (earlier.isEmpty()) return;
        Map<Address, Set<String>> known = new HashMap<>();
        Map<Address, Set<String>> contesting = new HashMap<>();
        try (FidQueryService query = service.openFidQueryService(id, false)) {
            for (FidSearchResult result : service.processProgram(program, query, 0, script.getMonitor())) {
                for (FidMatch match : result.matches) {
                    LibraryRecord library = match.getLibraryRecord();
                    String family = library.getLibraryFamilyName().startsWith("MinGW") ? MINGW : "vs";
                    String version = family + library.getLibraryVersion() + "_";
                    boolean isNew = added.stream().anyMatch(name -> name.startsWith(version));
                    (isNew ? contesting : known).computeIfAbsent(result.function.getEntryPoint(), k -> new HashSet<>())
                        .add(match.getFunctionRecord().getName());
                }
            }
        }
        List<Function> kept = new ArrayList<>();
        for (Earlier e : earlier) {
            Address at = e.function.getEntryPoint();
            Set<String> others = new HashSet<>(contesting.getOrDefault(at, Set.of()));
            others.removeAll(known.getOrDefault(at, Set.of()));
            others.remove(e.name);
            if (!others.isEmpty()) continue;
            program.getSymbolTable().createLabel(at, e.name, null, SourceType.ANALYSIS);
            e.function.setComment(e.comment);
            bookmarks.setBookmark(at, BookmarkType.ANALYSIS, MATCHED, e.bookmark);
            kept.add(e.function);
        }
        describe(kept);
        script.println("kept " + kept.size() + " earlier names");
    }

    /** Several library functions have this code, and Ghidra named it after any one of them. */
    private static boolean isConflict(Function f) {
        return f.getName().startsWith(ApplyFidEntriesCommand.FID_CONFLICT);
    }

    /**
     * `f$filt$0` is an exception handler inside `f`. Handlers look alike, so it can only be
     * told from that of another function when `f` was found as well, and has it.
     */
    private boolean isStrayHandler(Function f) throws Exception {
        for (String kind : new String[] {"$filt$", "$fin$", "$catch$"}) {
            int at = f.getName().indexOf(kind);
            if (at <= 0) continue;
            for (Symbol s : program.getSymbolTable().getSymbols(f.getName().substring(0, at))) {
                Function parent = program.getFunctionManager().getFunctionAt(s.getAddress());
                if (parent != null && (kind.equals("$catch$") || hasHandler(parent, f))) return false;
            }
            return true;
        }
        return false;
    }

    /** What the exception data of a 64-bit program says. For another it says nothing. */
    private boolean hasHandler(Function f, Function handler) throws Exception {
        Memory memory = program.getMemory();
        MemoryBlock functions = memory.getBlock(".pdata");
        if (functions == null || program.getDefaultPointerSize() != 8) return true;
        Address base = program.getImageBase();
        long wanted = handler.getEntryPoint().subtract(base);
        // Each entry has the start, the end, and the unwind information of a piece of code.
        for (long at = 0; at + 12 <= functions.getSize(); at += 12) {
            Address entry = functions.getStart().add(at);
            int start = memory.getInt(entry);
            if (start == 0 || !f.getBody().contains(base.add(start))) continue;
            Address unwind = base.add(memory.getInt(entry.add(8)));
            boolean handled = (memory.getByte(unwind) >> 3 & 3) != 0;
            if (!handled) continue;
            int codes = (memory.getByte(unwind.add(2)) & 0xff) + 1 & ~1;
            // After the codes and the shared handler comes a table: start, end, handler, target.
            Address table = unwind.add(4 + 2 * codes + 4);
            int count = memory.getInt(table);
            for (int i = 0; i < count && i < 256; i++) {
                if (memory.getInt(table.add(4 + 16L * i + 8)) == wanted) return true;
            }
        }
        return false;
    }

    /** The name as the linker sees it, which tells overloads apart. */
    private static String linkerName(Function f) {
        for (Symbol s : f.getProgram().getSymbolTable().getSymbols(f.getEntryPoint())) {
            if (s.getName().startsWith("?") || isGnu(s.getName())) return s.getName();
        }
        return f.getName(true);
    }

    /**
     * Code that differs in its constants alone matches the same function. Where one matches
     * it with the constants too, that is the function, and the others are something else.
     */
    private void addWeakerTwins(FidService service, FidProgramID id, List<Function> functions,
            Set<Function> unproven) throws Exception {
        Map<String, List<Function>> byName = new TreeMap<>();
        for (Function f : functions) {
            if (!unproven.contains(f)) byName.computeIfAbsent(linkerName(f), k -> new ArrayList<>()).add(f);
        }
        byName.values().removeIf(twins -> twins.size() < 2);
        if (byName.isEmpty()) return;
        Set<Address> exact = new HashSet<>();
        try (FidQueryService query = service.openFidQueryService(id, false)) {
            for (FidSearchResult result : service.processProgram(program, query,
                    service.getDefaultScoreThreshold(), script.getMonitor())) {
                for (FidMatch match : result.matches) {
                    if (match.getPrimaryFunctionMatchMode() == HashLookupListMode.SPECIFIC) {
                        exact.add(result.function.getEntryPoint());
                    }
                }
            }
        }
        for (List<Function> twins : byName.values()) {
            List<Function> weaker = new ArrayList<>(twins);
            weaker.removeIf(f -> exact.contains(f.getEntryPoint()));
            if (weaker.size() < twins.size()) unproven.addAll(weaker);
        }
    }

    /** Takes back a name and the prototype that came with it. The comment lists the names. */
    private void forget(Function f) throws Exception {
        for (Symbol s : program.getSymbolTable().getSymbols(f.getEntryPoint())) {
            // Deleting the symbol of the function itself would delete the function.
            if (!s.equals(f.getSymbol()) && s.getSource() == SourceType.ANALYSIS) s.delete();
        }
        if (f.getSymbol().getSource() != SourceType.ANALYSIS) return;
        f.setName(null, SourceType.DEFAULT);
        f.setParentNamespace(program.getGlobalNamespace());
        String comment = f.getComment();
        int names = comment == null ? -1 : comment.indexOf('\n');
        if (names > 0) f.setComment("May be a library function, but which one is not proven" + comment.substring(names));
        Bookmark b = bookmarks.getBookmark(f.getEntryPoint(), BookmarkType.ANALYSIS, MATCHED);
        if (b != null) bookmarks.setBookmark(f.getEntryPoint(), BookmarkType.ANALYSIS, MATCHED, "Library Function - Not Proven");
        // Parameters left as they are would count as better than what comes next.
        f.setCallingConvention(null);
        f.setVarArgs(false);
        f.setReturnType(DataType.DEFAULT, SourceType.DEFAULT);
        f.replaceParameters(FunctionUpdateType.DYNAMIC_STORAGE_FORMAL_PARAMS, true, SourceType.DEFAULT);
        f.setSignatureSource(SourceType.DEFAULT);
    }

    private void recoverPrototypes(Set<Function> functions) {
        AddressSet entries = new AddressSet();
        for (Function f : functions) {
            if (f.getSignatureSource() == SourceType.DEFAULT) entries.add(f.getEntryPoint());
        }
        if (entries.isEmpty()) return;
        OneWorker.commitParameters("Runtime", entries, program, script.getMonitor());
    }
}
