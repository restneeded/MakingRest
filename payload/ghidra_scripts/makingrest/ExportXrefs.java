// Export references to one or more RVAs as JSON for the call graph and trace features.
// Args: <rvas separated by colons> <out.json>
// Every argument before the last is read as RVAs, and commas separate too: Windows batch
// launchers split a comma-separated list into arguments of its own.
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.symbol.Reference;
import ghidra.program.model.symbol.ReferenceIterator;
import java.io.FileWriter;
import java.util.Arrays;

public class ExportXrefs extends GhidraScript {
    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        Address base = currentProgram.getImageBase();
        StringBuilder sb = new StringBuilder("{\"xrefs\":[");
        boolean first = true;
        String rvas = String.join(":", Arrays.copyOf(args, args.length - 1));
        for (String part : rvas.split("[:,]")) {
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
        try (FileWriter w = new FileWriter(args[args.length - 1])) {
            w.write(sb.toString());
        }
    }
}
