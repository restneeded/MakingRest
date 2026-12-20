// Export one function (or every containing the target RVA) as JSON for `makingrest-wb static decompile`.
// Args: <rva> <out.json>
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.FunctionIterator;
import ghidra.program.model.symbol.Reference;
import ghidra.program.model.symbol.ReferenceIterator;
import java.io.FileWriter;

public class ExportFunction extends GhidraScript {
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

    private void appendFunction(StringBuilder sb, Function f, DecompInterface ifc, Address base) throws Exception {
        long rva = f.getEntryPoint().subtract(base);
        String body = "";
        DecompileResults res = ifc.decompileFunction(f, 60, monitor);
        if (res != null && res.decompileCompleted() && res.getDecompiledFunction() != null) {
            body = res.getDecompiledFunction().getC();
        }
        sb.append("{\"name\":\"").append(esc(f.getName())).append("\",\"entry_rva\":").append(rva);
        sb.append(",\"pseudo_c\":\"").append(esc(body)).append("\"");
        sb.append(",\"callees\":[");
        boolean first = true;
        FunctionIterator callees = f.getCalledFunctions(monitor);
        while (callees.hasNext()) {
            Function c = callees.next();
            if (!first) sb.append(',');
            first = false;
            sb.append(c.getEntryPoint().subtract(base));
        }
        sb.append("],\"xrefs\":[");
        first = true;
        ReferenceIterator refs = currentProgram.getReferenceManager().getReferencesTo(f.getEntryPoint());
        while (refs.hasNext()) {
            Reference r = refs.next();
            if (!first) sb.append(',');
            first = false;
            sb.append(r.getFromAddress().subtract(base));
        }
        sb.append("]}");
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        long targetRva = Long.decode(args[0]);
        Address base = currentProgram.getImageBase();
        Address target = base.add(targetRva);
        StringBuilder sb = new StringBuilder("{\"functions\":[");
        boolean first = true;
        Function f = getFunctionAt(target);
        if (f == null) f = getFunctionContaining(target);
        DecompInterface ifc = new DecompInterface();
        ifc.openProgram(currentProgram);
        if (f != null) {
            appendFunction(sb, f, ifc, base);
            first = false;
        }
        FunctionIterator all = currentProgram.getFunctionManager().getFunctions(true);
        int limit = 0;
        while (all.hasNext() && limit < 512) {
            Function other = all.next();
            if (f != null && other.getEntryPoint().equals(f.getEntryPoint())) continue;
            if (!first) sb.append(',');
            appendFunction(sb, other, ifc, base);
            first = false;
            limit++;
        }
        sb.append("]}");
        try (FileWriter w = new FileWriter(args[1])) {
            w.write(sb.toString());
        }
        ifc.dispose();
    }
}
