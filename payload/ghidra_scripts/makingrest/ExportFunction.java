// Export one function (at or containing the target RVA) as JSON for `re_decompile`.
// Args: <rva> <out.json>
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.FunctionIterator;
import ghidra.program.model.listing.FunctionManager;
import ghidra.program.model.symbol.Reference;
import ghidra.program.model.symbol.ReferenceIterator;
import java.io.FileWriter;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;

public class ExportFunction extends GhidraScript {
    private static final int REF_CAP = 2048;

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

    private static class Named {
        long rva;
        String name;
        Named(long rva, String name) { this.rva = rva; this.name = name; }
    }

    private static void appendNamed(StringBuilder sb, String key, List<Named> items) {
        sb.append(",\"").append(key).append("\":[");
        boolean first = true;
        for (Named n : items) {
            if (!first) sb.append(',');
            first = false;
            sb.append(n.rva);
        }
        sb.append("],\"").append(key).append("_names\":[");
        first = true;
        for (Named n : items) {
            if (!first) sb.append(',');
            first = false;
            sb.append("\"").append(esc(n.name)).append("\"");
        }
        sb.append("]");
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        long targetRva = Long.decode(args[0]);
        Address base = currentProgram.getImageBase();
        Address target = base.add(targetRva);
        Function f = getFunctionAt(target);
        if (f == null) f = getFunctionContaining(target);
        StringBuilder sb = new StringBuilder("{\"functions\":[");
        if (f != null) {
            long entry = f.getEntryPoint().subtract(base);
            long end = entry + 1;
            try {
                if (f.getBody() != null && !f.getBody().isEmpty()) {
                    end = f.getBody().getMaxAddress().subtract(base) + 1;
                }
            } catch (Exception e) {
                end = entry + 1;
            }
            DecompInterface ifc = new DecompInterface();
            ifc.openProgram(currentProgram);
            String body = "";
            try {
                DecompileResults res = ifc.decompileFunction(f, 60, monitor);
                if (res != null && res.decompileCompleted() && res.getDecompiledFunction() != null) {
                    body = res.getDecompiledFunction().getC();
                }
            } finally {
                ifc.dispose();
            }
            FunctionManager fm = currentProgram.getFunctionManager();
            List<Named> callees = new ArrayList<>();
            for (Function c : f.getCalledFunctions(monitor)) {
                if (callees.size() >= REF_CAP) break;
                Address entryPoint = c.getEntryPoint();
                if (!entryPoint.getAddressSpace().equals(base.getAddressSpace())) continue;
                callees.add(new Named(entryPoint.subtract(base), c.getName()));
            }
            Collections.sort(callees, new Comparator<Named>() {
                @Override
                public int compare(Named a, Named b) { return Long.compare(a.rva, b.rva); }
            });
            List<Long> callers = new ArrayList<>();
            List<Named> callerNames = new ArrayList<>();
            ReferenceIterator refs = currentProgram.getReferenceManager().getReferencesTo(f.getEntryPoint());
            while (refs.hasNext() && callers.size() < REF_CAP) {
                Reference r = refs.next();
                Address fromAddress = r.getFromAddress();
                if (!fromAddress.getAddressSpace().equals(base.getAddressSpace())) continue;
                long from = fromAddress.subtract(base);
                if (!callers.contains(from)) {
                    callers.add(from);
                    Function caller = fm.getFunctionContaining(fromAddress);
                    callerNames.add(new Named(from, caller == null ? "" : caller.getName()));
                }
            }
            Collections.sort(callerNames, new Comparator<Named>() {
                @Override
                public int compare(Named a, Named b) { return Long.compare(a.rva, b.rva); }
            });
            callers.clear();
            for (Named n : callerNames) callers.add(n.rva);

            sb.append("{\"name\":\"").append(esc(f.getName())).append("\"");
            sb.append(",\"entry_rva\":").append(entry);
            sb.append(",\"end_rva\":").append(end);
            sb.append(",\"signature\":\"").append(esc(f.getSignature().toString())).append("\"");
            sb.append(",\"pseudo_c\":\"").append(esc(body)).append("\"");
            appendNamed(sb, "callees", callees);
            appendNamed(sb, "callers", callerNames);
            sb.append(",\"xrefs\":[");
            boolean first = true;
            for (Long r : callers) {
                if (!first) sb.append(',');
                first = false;
                sb.append(r);
            }
            sb.append("]}");
        }
        sb.append("]}");
        try (FileWriter w = new FileWriter(args[1])) {
            w.write(sb.toString());
        }
    }
}
