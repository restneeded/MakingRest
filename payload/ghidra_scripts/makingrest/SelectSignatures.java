// Runs before Ghidra analyzes a new program, so that only the signatures of the runtime the
// program has take part. `RuntimeFunctions.java` says how that is told. It also keeps the
// analysis from waiting for itself forever, which `OneWorker.java` is about.
import ghidra.app.script.GhidraScript;

public class SelectSignatures extends GhidraScript {
    @Override
    public void run() throws Exception {
        OneWorker.limitAnalysis(this);
        if (RuntimeFunctions.select(this)) println("the program has the MinGW runtime");
    }
}
