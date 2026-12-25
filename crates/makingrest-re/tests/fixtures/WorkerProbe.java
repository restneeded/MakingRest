// For the live test of `OneWorker.java`: how many threads change functions at once, first in
// Ghidra's own analysis and then in that of the scripts, and how many functions there are.
import ghidra.app.plugin.core.analysis.AutoAnalysisManager;
import ghidra.app.script.GhidraScript;
import ghidra.app.util.importer.MessageLog;
import ghidra.program.model.address.AddressSet;
import ghidra.program.model.listing.Function;
import ghidra.util.task.TaskMonitorAdapter;
import java.util.concurrent.atomic.AtomicInteger;

public class WorkerProbe extends GhidraScript {
    /** A worker says so when it starts on a function, and then the others are looked at. */
    private static class Counter extends TaskMonitorAdapter {
        final AtomicInteger most = new AtomicInteger();
        final AtomicInteger functions = new AtomicInteger();

        @Override
        public void setMessage(String message) {
            if (!message.contains(" - decompile ")) return;
            functions.incrementAndGet();
            int busy = 0;
            for (StackTraceElement[] stack : Thread.getAllStackTraces().values()) {
                for (StackTraceElement frame : stack) {
                    if (!frame.getClassName().endsWith("ParallelDecompileRunnable")) continue;
                    busy++;
                    break;
                }
            }
            most.accumulateAndGet(busy, Math::max);
        }
    }
    @Override
    public void run() throws Exception {
        AddressSet entries = new AddressSet();
        for (Function f : currentProgram.getFunctionManager().getFunctions(true)) entries.add(f.getEntryPoint());
        Counter analyzer = new Counter();
        AutoAnalysisManager.getAnalysisManager(currentProgram).getAnalyzer("Decompiler Parameter ID")
            .added(currentProgram, entries, analyzer, new MessageLog());
        Counter command = new Counter();
        OneWorker.commitParameters("Probe", entries, currentProgram, command);
        println("WORKERS " + analyzer.most + " " + command.most + " " + analyzer.functions);
    }
}
