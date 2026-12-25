// Names the functions a program took from the C and C++ runtime, by Ghidra's function ID
// databases: hashes of the code in the Visual C++ libraries. `ExportFunctions.java` runs it
// before the other steps, which then know what the runtime is and leave it alone.
//
// Ghidra applies the databases itself while it analyzes a program. This makes up for that in
// a project from before they were shipped, and then takes back the names they do not prove.
// Whatever had a name from the program itself is never touched.
import ghidra.app.cmd.function.DecompilerParameterIdCmd;
import ghidra.app.plugin.core.analysis.AutoAnalysisManager;
import ghidra.app.script.GhidraScript;
import ghidra.app.services.Analyzer;
import ghidra.feature.fid.cmd.ApplyFidEntriesCommand;
import ghidra.feature.fid.db.FidProgramID;
import ghidra.feature.fid.db.FidQueryService;
import ghidra.feature.fid.plugin.HashLookupListMode;
import ghidra.feature.fid.service.FidMatch;
import ghidra.feature.fid.service.FidSearchResult;
import ghidra.feature.fid.service.FidService;
import ghidra.program.model.address.Address;
import ghidra.program.model.address.AddressSet;
import ghidra.program.model.address.AddressSetView;
import ghidra.program.model.listing.Bookmark;
import ghidra.program.model.listing.BookmarkManager;
import ghidra.program.model.listing.BookmarkType;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.Program;
import ghidra.program.model.symbol.SourceType;
import ghidra.program.model.symbol.Symbol;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;

class RuntimeFunctions {
    private static final String MATCHED = ApplyFidEntriesCommand.FID_BOOKMARK_CATEGORY;
    /** What names runtime functions, makes sense of C++ names, and gives C ones a prototype. */
    private static final String[] ANALYZERS = {"Function ID", "Demangler Microsoft", "Apply Data Archives"};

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
        if (matched().isEmpty()) analyze();
        List<Function> functions = matched();
        Set<Function> unproven = new HashSet<>();
        for (Function f : functions) {
            if (isConflict(f) || isStrayHandler(f)) unproven.add(f);
        }
        addWeakerTwins(service, id, functions, unproven);
        for (Function f : unproven) forget(f);
        recoverPrototypes(unproven);
        script.println("named " + (functions.size() - unproven.size()) + " runtime functions by signature, "
            + unproven.size() + " more left open");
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

    private void analyze() {
        AutoAnalysisManager manager = AutoAnalysisManager.getAnalysisManager(program);
        AddressSetView all = program.getMemory();
        for (String name : ANALYZERS) {
            Analyzer analyzer = manager.getAnalyzer(name);
            if (analyzer != null && analyzer.canAnalyze(program)) manager.scheduleOneTimeAnalysis(analyzer, all);
        }
        manager.startAnalysis(script.getMonitor(), false);
    }

    /** Several library functions have this code, and Ghidra named it after any one of them. */
    private static boolean isConflict(Function f) {
        return f.getName().startsWith(ApplyFidEntriesCommand.FID_CONFLICT);
    }

    /**
     * `f$filt$0` is an exception handler inside `f`. Handlers look alike, so it can only be
     * told from that of another function when `f` was found as well.
     */
    private boolean isStrayHandler(Function f) {
        for (String kind : new String[] {"$filt$", "$fin$", "$catch$"}) {
            int at = f.getName().indexOf(kind);
            if (at > 0) return program.getSymbolTable().getSymbols(f.getName().substring(0, at)).hasNext() == false;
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
