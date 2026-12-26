// The same answer as `restdecomp report`, from Ghidra: exports, imports, strings and one function
// with its pseudocode. `bench.py` runs it. Args: <out.json> <function rva>
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.cmd.function.CreateFunctionCmd;
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.address.AddressIterator;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.Instruction;
import ghidra.program.model.listing.Library;
import ghidra.program.model.symbol.Namespace;
import ghidra.program.model.symbol.Symbol;
import ghidra.program.model.symbol.SymbolType;
import ghidra.program.util.string.FoundString;
import java.io.PrintWriter;
import java.util.ArrayList;
import java.util.List;

public class GhidraReport extends GhidraScript {
    private static String quote(String s) {
        StringBuilder b = new StringBuilder("\"");
        for (char c : (s == null ? "" : s).toCharArray()) {
            if (c == '"' || c == '\\') b.append('\\').append(c);
            else if (c < ' ') b.append(String.format("\\u%04x", (int) c));
            else b.append(c);
        }
        return b.append('"').toString();
    }

    private long rva(Address at) {
        return at.subtract(currentProgram.getImageBase());
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        Address entry = currentProgram.getImageBase().add(Long.decode(args[1]));

        List<String> exports = new ArrayList<>();
        AddressIterator points = currentProgram.getSymbolTable().getExternalEntryPointIterator();
        while (points.hasNext()) {
            Address at = points.next();
            exports.add("{\"name\":" + quote(getSymbolAt(at) == null ? "" : getSymbolAt(at).getName())
                + ",\"rva\":" + rva(at) + "}");
        }

        List<String> imports = new ArrayList<>();
        // Analysis moves C++ imports into their classes, so these are not all directly in a DLL.
        for (Symbol one : currentProgram.getSymbolTable().getExternalSymbols()) {
            if (one.getSymbolType() != SymbolType.FUNCTION && one.getSymbolType() != SymbolType.LABEL) continue;
            Namespace dll = one.getParentNamespace();
            while (!(dll instanceof Library) && !dll.isGlobal()) dll = dll.getParentNamespace();
            imports.add("{\"dll\":" + quote(dll.getName()) + ",\"name\":" + quote(one.getName()) + "}");
        }

        List<String> strings = new ArrayList<>();
        for (FoundString one : findStrings(null, 5, 1, true, true)) {
            strings.add("{\"rva\":" + rva(one.getAddress()) + ",\"text\":"
                + quote(one.getString(currentProgram.getMemory())) + "}");
        }

        // Without analysis the function has no code yet, or is missing, so this follows it first.
        Function f = getFunctionContaining(entry);
        if (getInstructionAt(entry) == null) {
            disassemble(entry);
            if (f != null) CreateFunctionCmd.fixupFunctionBody(currentProgram, f, monitor);
        }
        if (f == null) f = createFunction(entry, null);
        if (f == null) throw new IllegalStateException("no function at " + entry);
        List<String> listing = new ArrayList<>();
        for (Instruction i : currentProgram.getListing().getInstructions(f.getBody(), true)) {
            listing.add("{\"rva\":" + rva(i.getAddress()) + ",\"text\":" + quote(i.toString()) + "}");
        }
        List<String> callees = new ArrayList<>();
        for (Function c : f.getCalledFunctions(monitor)) callees.add(quote(c.getName()));
        DecompInterface decompiler = new DecompInterface();
        decompiler.openProgram(currentProgram);
        DecompileResults result = decompiler.decompileFunction(f, 120, monitor);
        String c = result.decompileCompleted() ? result.getDecompiledFunction().getC() : "";
        decompiler.dispose();

        try (PrintWriter out = new PrintWriter(args[0], "UTF-8")) {
            out.print("{\"exports\":[" + String.join(",", exports) + "],\"imports\":["
                + String.join(",", imports) + "],\"strings\":[" + String.join(",", strings)
                + "],\"functions\":[{\"name\":" + quote(f.getName()) + ",\"entry_rva\":" + rva(f.getEntryPoint())
                + ",\"end_rva\":" + (rva(f.getBody().getMaxAddress()) + 1) + ",\"callee_names\":["
                + String.join(",", callees) + "],\"pseudo_c\":" + quote(c) + ",\"disassembly\":["
                + String.join(",", listing) + "]}]}");
        }
    }
}
