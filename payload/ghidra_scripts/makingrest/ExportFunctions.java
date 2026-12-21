// Builds the function index for one analyzed program: every function with its entry/end
// RVA, signature, and called function RVAs. Args: <out.json>
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.FunctionIterator;
import java.io.FileWriter;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;

public class ExportFunctions extends GhidraScript {
    private static final int CAP = 50000;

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

    private static long rva(Address base, Address at) {
        return at.subtract(base);
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        Address base = currentProgram.getImageBase();
        FunctionIterator it = currentProgram.getFunctionManager().getFunctions(true);
        List<Function> functions = new ArrayList<>();
        while (it.hasNext() && functions.size() < CAP) {
            functions.add(it.next());
        }
        Collections.sort(functions, new Comparator<Function>() {
            @Override
            public int compare(Function a, Function b) {
                return a.getEntryPoint().compareTo(b.getEntryPoint());
            }
        });
        StringBuilder sb = new StringBuilder("{\"cache_version\":2,\"functions\":[");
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
            sb.append("{\"name\":\"").append(esc(f.getName())).append("\"");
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
