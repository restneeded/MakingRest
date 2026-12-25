// Runs before Ghidra analyzes a new program, so that only the signatures of the runtime the
// program has take part. `RuntimeFunctions.java` says how that is told.
import ghidra.app.script.GhidraScript;

public class SelectSignatures extends GhidraScript {
    @Override
    public void run() throws Exception {
        if (RuntimeFunctions.select(this)) println("the program has the MinGW runtime");
    }
}
