// Export references to an RVA as JSON for `makingrest-wb static xrefs`.
// Args: <rva> <out.json>
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.symbol.Reference;
import ghidra.program.model.symbol.ReferenceIterator;
import java.io.FileWriter;

public class ExportXrefs extends GhidraScript {
    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        long targetRva = Long.decode(args[0]);
        Address base = currentProgram.getImageBase();
        Address target = base.add(targetRva);
        StringBuilder sb = new StringBuilder("{\"xrefs\":[");
        ReferenceIterator refs = currentProgram.getReferenceManager().getReferencesTo(target);
        boolean first = true;
        while (refs.hasNext()) {
            Reference r = refs.next();
            if (!first) sb.append(',');
            first = false;
            sb.append("{\"from_rva\":").append(r.getFromAddress().subtract(base));
            sb.append(",\"to_rva\":").append(targetRva);
            sb.append(",\"kind\":\"").append(r.getReferenceType().isCall() ? "call" : "reference").append("\"}");
        }
        sb.append("]}");
        try (FileWriter w = new FileWriter(args[1])) {
            w.write(sb.toString());
        }
    }
}
