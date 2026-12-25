// Names the functions a program took from the C and C++ runtime, by Ghidra's function ID
// databases: hashes of the code in the Visual C++ libraries. `ExportFunctions.java` runs it
// before the other steps, which then know what the runtime is and leave it alone.
//
// Ghidra applies the databases itself while it analyzes a program. This does it once more, as
// a function can look more like it does in the library when the analysis is complete. That also
// makes up for it in a project from when there were fewer databases, or none. Then it takes
// back the names they do not prove.
// Whatever had a name from the program itself is never touched.
import ghidra.app.cmd.function.DecompilerParameterIdCmd;
import ghidra.app.plugin.core.analysis.AutoAnalysisManager;
import ghidra.app.script.GhidraScript;
import ghidra.app.services.Analyzer;
import ghidra.feature.fid.cmd.ApplyFidEntriesCommand;
import ghidra.feature.fid.db.FidFile;
import ghidra.feature.fid.db.FidFileManager;
import ghidra.feature.fid.db.FidProgramID;
import ghidra.feature.fid.db.FidQueryService;
import ghidra.feature.fid.plugin.HashLookupListMode;
import ghidra.feature.fid.service.FidMatch;
import ghidra.feature.fid.service.FidSearchResult;
import ghidra.feature.fid.service.FidService;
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
import ghidra.program.model.symbol.SourceType;
import ghidra.program.model.symbol.Symbol;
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

    private final GhidraScript script;
    private final Program program;
    private final BookmarkManager bookmarks;

    RuntimeFunctions(GhidraScript script) {
        this.script = script;
        program = script.getCurrentProgram();
        bookmarks = program.getBookmarkManager();
    }

    void recover() throws Exception {
        FidService service = new FidService();
        FidProgramID id = new FidProgramID(program, false);
        if (!service.canProcess(id)) {
            script.println("no runtime signatures for this kind of program");
            return;
        }
        Set<Function> reset = new HashSet<>();
        Options options = program.getOptions(OPTIONS);
        String databases = databases(id);
        String applied = options.getString(APPLIED, null);
        if (!databases.equals(applied)) {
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
            bookmarks.removeBookmarks(BookmarkType.ANALYSIS, MATCHED, script.getMonitor());
            bookmarks.removeBookmarks(BookmarkType.ANALYSIS, CONFLICT, script.getMonitor());
            analyze("Function ID", program.getMemory());
            describe(matched());
            Set<String> added = new HashSet<>(List.of(databases.split(" ")));
            // A program that is not in the project yet was analyzed just now, with all of them.
            if (!program.getDomainFile().exists()) added.clear();
            else if (applied != null) added.removeAll(List.of(applied.split(" ")));
            // It was not written down before there were databases for 2022.
            else added.removeIf(name -> !name.startsWith("vs2022"));
            keepUncontested(service, id, earlier, added);
        }
        options.setString(APPLIED, databases);
        List<Function> functions = matched();
        Set<Function> unproven = new HashSet<>();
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
            if (linkerName(f).startsWith("?")) mangled.add(f.getEntryPoint());
        }
        analyze("Demangler Microsoft", mangled);
        analyze("Apply Data Archives", all);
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
                    String version = "vs" + match.getLibraryRecord().getLibraryVersion() + "_";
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
            if (s.getName().startsWith("?")) return s.getName();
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
        new DecompilerParameterIdCmd("Runtime", entries, SourceType.ANALYSIS, true, false, 30)
            .applyTo(program, script.getMonitor());
    }
}
