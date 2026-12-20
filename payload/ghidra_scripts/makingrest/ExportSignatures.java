// Export short function byte signatures as JSON for `makingrest-wb static sig`.
// Args: <out.json>
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.FunctionIterator;
import java.io.FileWriter;

public class ExportSignatures extends GhidraScript {
    private static String hex(byte[] bytes) {
        StringBuilder b = new StringBuilder();
        for (byte v : bytes) b.append(String.format("%02x", v & 0xff));
        return b.toString();
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        Address base = currentProgram.getImageBase();
        StringBuilder sb = new StringBuilder("{\"signatures\":[");
        FunctionIterator all = currentProgram.getFunctionManager().getFunctions(true);
        boolean first = true;
        int limit = 0;
        while (all.hasNext() && limit < 2048) {
            Function f = all.next();
            byte[] bytes = new byte[16];
            int got = currentProgram.getMemory().getBytes(f.getEntryPoint(), bytes);
            if (got <= 0) continue;
            if (!first) sb.append(',');
            first = false;
            sb.append("{\"name\":\"").append(f.getName().replace("\"", "\\\"")).append("\"");
            sb.append(",\"anchor_rva\":").append(f.getEntryPoint().subtract(base));
            sb.append(",\"bytes\":\"").append(hex(bytes)).append("\"}");
            limit++;
        }
        sb.append("]}");
        try (FileWriter w = new FileWriter(args[0])) {
            w.write(sb.toString());
        }
    }
}
