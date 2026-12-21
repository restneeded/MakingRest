// Export references to one or more RVAs as JSON for the call graph and trace features.
// Args: <comma-separated rvas> <out.json>
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.symbol.Reference;
import ghidra.program.model.symbol.ReferenceIterator;
import java.io.FileWriter;

public class ExportXrefs extends GhidraScript {
    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        Address base = currentProgram.getImageBase();
        StringBuilder sb = new StringBuilder("{\"xrefs\":[");
        boolean first = true;
        for (String part : args[0].split(",")) {
            String trimmed = part.trim();
            if (trimmed.isEmpty()) continue;
            long targetRva = Long.decode(trimmed);
            Address target = base.add(targetRva);
            ReferenceIterator refs = currentProgram.getReferenceManager().getReferencesTo(target);
            while (refs.hasNext()) {
                Reference r = refs.next();
                Address fromAddress = r.getFromAddress();
                if (!fromAddress.getAddressSpace().equals(base.getAddressSpace())) continue;
                String kind = r.getReferenceType().isCall() ? "call"
                    : (r.getReferenceType().isJump() ? "jump" : "reference");
                if (!first) sb.append(',');
                first = false;
                sb.append("{\"from_rva\":").append(fromAddress.subtract(base));
                sb.append(",\"to_rva\":").append(targetRva);
                sb.append(",\"kind\":\"").append(kind).append("\"}");
            }
        }
        sb.append("]}");
        try (FileWriter w = new FileWriter(args[1])) {
            w.write(sb.toString());
        }
    }
}
