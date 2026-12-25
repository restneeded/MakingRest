// Keeps the steps of Ghidra that change functions from several threads at once to one thread.
//
// In Ghidra 12.2 they can wait for each other forever. `FunctionDB.endUpdate` has the monitor of
// a function while it asks for the read lock of the program. That is not given while another
// thread waits to write, and that one waits for a thread that has the read lock and in
// `DbObject.refreshIfNeeded` asks for the monitor. It takes three threads, so with one at a time
// it cannot happen. The analysis would not end by itself, only at the timeout, with nothing to
// show for it. Steps that only read, such as the decompiling in these scripts, may go on in
// parallel. The results are the same: functions are looked at after what they call either way.
import ghidra.app.cmd.function.DecompilerParameterIdCmd;
import ghidra.app.plugin.core.analysis.AnalysisScheduler;
import ghidra.app.plugin.core.analysis.AnalysisTaskList;
import ghidra.app.plugin.core.analysis.AutoAnalysisManager;
import ghidra.app.script.GhidraScript;
import ghidra.app.services.Analyzer;
import ghidra.program.model.address.AddressSetView;
import ghidra.program.model.listing.Program;
import ghidra.program.model.symbol.SourceType;
import ghidra.util.task.TaskMonitor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Proxy;
import java.util.Iterator;
import java.util.Set;
import java.util.concurrent.Callable;

class OneWorker {
    private static final Set<String> ANALYZERS = Set.of("Decompiler Parameter ID", "Call Convention ID");

    private OneWorker() {}

    /** Has Ghidra's own analysis of a program do so. Without effect when it already does. */
    static void limitAnalysis(GhidraScript script) {
        try {
            limitAnalysis(script.getCurrentProgram());
        } catch (ReflectiveOperationException | RuntimeException e) {
            // It is another version of Ghidra then, and may still work.
            script.println("parameter analysis keeps its threads: " + e);
        }
    }

    private static void limitAnalysis(Program program) throws ReflectiveOperationException {
        Field lists = AutoAnalysisManager.class.getDeclaredField("taskArray");
        Field analyzer = AnalysisScheduler.class.getDeclaredField("analyzer");
        lists.setAccessible(true);
        analyzer.setAccessible(true);
        for (AnalysisTaskList list : (AnalysisTaskList[]) lists.get(AutoAnalysisManager.getAnalysisManager(program))) {
            for (Iterator<AnalysisScheduler> all = list.iterator(); all.hasNext();) {
                AnalysisScheduler scheduler = all.next();
                Analyzer original = (Analyzer) analyzer.get(scheduler);
                if (!ANALYZERS.contains(original.getName()) || Proxy.isProxyClass(original.getClass())) continue;
                analyzer.set(scheduler, limited(original));
            }
        }
    }

    private static Analyzer limited(Analyzer original) {
        return (Analyzer) Proxy.newProxyInstance(OneWorker.class.getClassLoader(), new Class<?>[] {Analyzer.class},
            (self, method, args) -> {
                Callable<Object> call = () -> {
                    try {
                        return method.invoke(original, args);
                    } catch (InvocationTargetException e) {
                        if (e.getCause() instanceof Exception cause) throw cause;
                        throw (Error) e.getCause();
                    }
                };
                return method.getName().equals("added") ? run(call) : call.call();
            });
    }

    /** Commits what the decompiler makes of the parameters of these functions. */
    static void commitParameters(String name, AddressSetView entries, Program program, TaskMonitor monitor) {
        try {
            run(() -> new DecompilerParameterIdCmd(name, entries, SourceType.ANALYSIS, true, false, 30)
                .applyTo(program, monitor));
        } catch (Exception e) {
            throw new IllegalStateException(e);
        }
    }

    /** Ghidra makes a new pool of threads for each step, by a size that only a tool can set. */
    private static <T> T run(Callable<T> step) throws Exception {
        Field size;
        int before;
        try {
            size = AutoAnalysisManager.class.getDeclaredField("analysisSharedThreadPoolSize");
            size.setAccessible(true);
            before = size.getInt(null);
            size.setInt(null, 1);
        } catch (ReflectiveOperationException | RuntimeException e) {
            return step.call();
        }
        try {
            return step.call();
        } finally {
            size.setInt(null, before);
        }
    }
}
