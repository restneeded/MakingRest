// Builds the function index for one analyzed program: every function with its entry/end
// RVA, signature, and called function RVAs. Args: <out.json> [name-methods [il2cpp.tsv]]
//
// With the metadata of an IL2CPP game, `Il2Cpp.java` first puts in what that says, and leaves
// a note of what came of it in `il2cpp.json` next to the index.
//
// With `name-methods` it first names the runtime library, which is the work of
// `RuntimeFunctions.java`, then adds what RTTI proves about C++ classes, which is that of
// `CppClasses.java`, names the interfaces and console variables of the Source engine, which is
// that of `SourceEngine.java`, adds what the tables of Unreal Engine say, which is that of
// `UnrealEngine.java`, and then names other functions by what they provably are, which is
// that of `NameFunctions.java`. Only a run that saves the project passes it, so the index
// and later decompilations agree.
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.FunctionIterator;
import ghidra.program.model.listing.Library;
import ghidra.program.model.symbol.Namespace;
import ghidra.program.model.symbol.SourceType;
import ghidra.util.exception.CancelledException;
import java.io.FileWriter;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;

public class ExportFunctions extends GhidraScript {
    private static final int CAP = 50000;
    /** Games built with IL2CPP have all of their libraries in one module. */
    private static final int IL2CPP_CAP = 250000;

    private static String esc(String s) {
        if (s == null) return "";
        StringBuilder b = new StringBuilder();
        for (char c : s.toCharArray()) {
            switch (c) {
                case '\\': b.append("\\\\"); break;
                case '"': b.append("\\\""); break;
                case '\n': b.append("\\n"); break;
                case '\r': b.append("\\r"); break;
                case '\t': b.append("\\t"); break;
                default: b.append(c);
            }
        }
        return b.toString();
    }

    /** The name as pseudocode prints it: with its classes, without the DLL of an import. */
    private static String qualified(Function f) {
        StringBuilder name = new StringBuilder(f.getName());
        // A jump to a method takes the method's name, which must keep meaning the method.
        // Imports have no body here, so their jumps stand for them.
        if (f.isThunk() && f.getSymbol().getSource() == SourceType.DEFAULT
                && !f.getThunkedFunction(true).isExternal() && name.indexOf("thunk_") != 0) {
            name.insert(0, "thunk_");
        }
        Namespace scope = f.getParentNamespace();
        while (scope != null && !scope.isGlobal() && !(scope instanceof Library)) {
            name.insert(0, scope.getName() + "::");
            scope = scope.getParentNamespace();
        }
        return name.toString();
    }
    private static long rva(Address base, Address at) {
        return at.subtract(base);
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        if (args.length > 1 && args[1].equals("name-methods")) {
            // What these change is analyzed again, also in a project from an earlier run.
            OneWorker.limitAnalysis(this);
            if (args.length > 2) {
                String result;
                try {
                    result = new Il2Cpp(this).apply(new java.io.File(args[2]));
                } catch (CancelledException e) {
                    throw e;
                } catch (Exception e) {
                    println("IL2CPP metadata was applied only in part: " + e);
                    result = "{\"status\":\"partial\",\"reason\":\"" + esc(e.toString()) + "\"}";
                }
                java.io.File note = new java.io.File(new java.io.File(args[0]).getParentFile(), "il2cpp.json");
                try (FileWriter w = new FileWriter(note)) {
                    w.write(result);
                }
            }
            try {
                new RuntimeFunctions(this).recover(false);
            } catch (CancelledException e) {
                throw e;
            } catch (Exception e) {
                println("runtime naming stopped early: " + e);
            }
            java.util.Set<Function> proven = null;
            CppClasses classes = null;
            SourceEngine engine = null;
            try {
                classes = new CppClasses(this);
                classes.recover();
                proven = classes.lifecycles();
            } catch (CancelledException e) {
                throw e;
            } catch (Exception e) {
                // Each step leaves a valid program, and the index is worth having regardless.
                println("class recovery stopped early: " + e);
            }
            try {
                if (classes != null) {
                    engine = new SourceEngine(classes);
                    println("named " + engine.nameInterfaces() + " interface globals");
                }
            } catch (CancelledException e) {
                throw e;
            } catch (Exception e) {
                println("interface naming stopped early: " + e);
            }
            try {
                if (classes != null) new UnrealEngine(classes).recover();
            } catch (CancelledException e) {
                throw e;
            } catch (Exception e) {
                println("reading Unreal Engine tables stopped early: " + e);
            }
            try {
                new NameFunctions(this, proven).recover();
            } catch (CancelledException e) {
                throw e;
            } catch (Exception e) {
                println("function naming stopped early: " + e);
            }
            try {
                // Only their constructors tell what they are called.
                if (engine != null) println("named " + engine.nameVariables() + " console variables and commands");
            } catch (CancelledException e) {
                throw e;
            } catch (Exception e) {
                println("naming of console variables stopped early: " + e);
            }
        }
        Address base = currentProgram.getImageBase();
        FunctionIterator it = currentProgram.getFunctionManager().getFunctions(true);
        List<Function> functions = new ArrayList<>();
        int cap = args.length > 2 ? IL2CPP_CAP : CAP;
        while (it.hasNext() && functions.size() < cap) {
            functions.add(it.next());
        }
        Collections.sort(functions, new Comparator<Function>() {
            @Override
            public int compare(Function a, Function b) {
                return a.getEntryPoint().compareTo(b.getEntryPoint());
            }
        });
        StringBuilder sb = new StringBuilder("{\"cache_version\":13,\"functions\":[");
        boolean firstFn = true;
        for (Function f : functions) {
            long entry = rva(base, f.getEntryPoint());
            long end = entry + 1;
            try {
                if (f.getBody() != null && !f.getBody().isEmpty()) {
                    end = rva(base, f.getBody().getMaxAddress()) + 1;
                }
            } catch (Exception e) {
                end = entry + 1;
            }
            List<Long> calls = new ArrayList<>();
            for (Function c : f.getCalledFunctions(monitor)) {
                Address entryPoint = c.getEntryPoint();
                if (!entryPoint.getAddressSpace().equals(base.getAddressSpace())) continue;
                long r = rva(base, entryPoint);
                if (r != entry && !calls.contains(r)) calls.add(r);
            }
            Collections.sort(calls);
            if (!firstFn) sb.append(',');
            firstFn = false;
            sb.append("{\"name\":\"").append(esc(qualified(f))).append("\"");
            sb.append(",\"entry_rva\":").append(entry);
            sb.append(",\"end_rva\":").append(end);
            sb.append(",\"signature\":\"").append(esc(f.getSignature().toString())).append("\"");
            sb.append(",\"calls\":[");
            boolean firstCall = true;
            for (Long r : calls) {
                if (!firstCall) sb.append(',');
                firstCall = false;
                sb.append(r);
            }
            sb.append("]}");
        }
        sb.append("]}");
        try (FileWriter w = new FileWriter(args[0])) {
            w.write(sb.toString());
        }
    }
}
