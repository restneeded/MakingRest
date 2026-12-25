// Names the functions that are not virtual but whose identity the program still proves: by a
// class table they store, by an exported jump to them, by what only one runtime function
// does, or by the API they are handed to. `ExportFunctions.java` runs it.
//
// The names are written into the project, where a wrong one is worse than none. So anything
// with less evidence, or with evidence for two answers, keeps its `FUN_` name.
import ghidra.app.cmd.function.ApplyFunctionSignatureCmd;
import ghidra.app.cmd.function.DecompilerParameterIdCmd;
import ghidra.app.cmd.function.FunctionRenameOption;
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.decompiler.parallel.DecompilerCallback;
import ghidra.app.decompiler.parallel.ParallelDecompiler;
import ghidra.app.script.GhidraScript;
import ghidra.feature.fid.cmd.ApplyFidEntriesCommand;
import ghidra.program.model.address.Address;
import ghidra.program.model.address.AddressSet;
import ghidra.program.model.address.AddressSpace;
import ghidra.program.model.data.*;
import ghidra.program.model.lang.PrototypeModel;
import ghidra.program.model.lang.Register;
import ghidra.program.model.listing.*;
import ghidra.program.model.pcode.*;
import ghidra.program.model.scalar.Scalar;
import ghidra.program.model.symbol.*;
import ghidra.util.task.TaskMonitor;
import java.util.*;

class NameFunctions {
    /** Bodies this small are the ones linkers fold together (`return 0`, plain getters). */
    private static final int FOLDABLE_BYTES = 16;
    /** Limits on decompiling functions for evidence, so a huge program still finishes. */
    private static final int EVIDENCE_SECS = 10;
    private static final int EVIDENCE_BATCH = 256;
    private static final long EVIDENCE_NANOS = 120_000_000_000L;

    /** A function of the Microsoft runtime that is linked into programs, by what it does. */
    private static class Runtime {
        final String name;
        /** The imports it calls; `exactly` when it calls no others. */
        final Set<String> imports;
        final boolean exactly;
        /** Constants of which it has to use one; none are needed when empty. */
        final long[] constants;
        Runtime(String name, boolean exactly, long[] constants, String... imports) {
            this.name = name;
            this.exactly = exactly;
            this.constants = constants;
            this.imports = new HashSet<>(Arrays.asList(imports));
        }
    }

    private static final Runtime[] RUNTIME = {
        // The values a security cookie has before it is made random, on x64 and x86.
        new Runtime("__security_init_cookie", false, new long[] {0x2b992ddfa232L, 0xbb40e64eL},
            "GetSystemTimeAsFileTime", "GetCurrentThreadId", "GetCurrentProcessId",
            "QueryPerformanceCounter"),
        // STATUS_STACK_BUFFER_OVERRUN and STATUS_INVALID_CRUNTIME_PARAMETER.
        new Runtime("__raise_securityfailure", true, new long[] {0xc0000409L},
            "SetUnhandledExceptionFilter", "UnhandledExceptionFilter", "GetCurrentProcess",
            "TerminateProcess"),
        new Runtime("_invoke_watson", true, new long[] {0xc0000417L},
            "IsProcessorFeaturePresent", "GetCurrentProcess", "TerminateProcess"),
        // Only the runtime itself calls these internals of the runtime DLL.
        new Runtime("operator_new", true, new long[0], "malloc", "_callnewh"),
        new Runtime("_onexit", true, new long[0], "_crt_atexit", "_register_onexit_function"),
    };

    /** Program entry points, by the imports with which startup code collects their arguments. */
    private static final String[][] ENTRY_POINTS = {
        {"main", "__p___argc", "__p___argv"},
        {"wmain", "__p___argc", "__p___wargv"},
        {"WinMain", "_get_narrow_winmain_command_line"},
        {"wWinMain", "_get_wide_winmain_command_line"},
    };

    /** A function of the program handed to an API that says what it will call it as. */
    private static class Callback {
        final Address entry;
        final String role;
        final FunctionDefinition type;
        Callback(Address entry, String role, FunctionDefinition type) {
            this.entry = entry;
            this.role = role;
            this.type = type;
        }
    }

    /** A function that stores the table of `owner` in the object it is given. */
    private static class Construction {
        final Address entry;
        final Namespace owner;
        /** Whether it is seen to return the object, or not seen to return anything. */
        final boolean returnsObject;
        /** How many bytes of the object it is seen to use. */
        final long extent;
        Construction(Address entry, Namespace owner, boolean returnsObject, long extent) {
            this.entry = entry;
            this.owner = owner;
            this.returnsObject = returnsObject;
            this.extent = extent;
        }
    }

    /** What one decompiled function shows. */
    private interface Evidence<T> {
        T in(HighFunction high) throws Exception;
    }

    private final GhidraScript script;
    private final Program program;
    private final SymbolTable symbols;
    private final FunctionManager functions;
    private final ReferenceManager references;
    private final Namespace global;
    private final int pointerSize;
    private final long deadline = System.nanoTime() + EVIDENCE_NANOS;
    private final Map<String, Function> imports = new TreeMap<>();
    /** The table at the start of the objects of each class, by address. */
    private final Map<Address, Namespace> tables = new TreeMap<>();
    /** What `CppClasses.java` proved to be constructors and destructors, or null if unknown. */
    private final Set<Function> proven;

    NameFunctions(GhidraScript script, Set<Function> proven) {
        this.script = script;
        this.proven = proven;
        program = script.getCurrentProgram();
        symbols = program.getSymbolTable();
        functions = program.getFunctionManager();
        references = program.getReferenceManager();
        global = program.getGlobalNamespace();
        pointerSize = program.getDefaultPointerSize();
    }

    void recover() throws Exception {
        for (Function imported : functions.getExternalFunctions()) {
            imports.putIfAbsent(imported.getName(), imported);
        }
        script.println("named " + nameConstructors() + " constructors, " + nameJumpTargets()
            + " targets of exported jumps, " + nameRuntime() + " runtime functions, "
            + nameEntryPoint() + " entry points, " + nameCallbacks() + " callbacks");
    }

    /** Names a function Ghidra knows only by address. Anything named already is kept. */
    private boolean name(Function f, String name, Namespace scope) throws Exception {
        if (f.isThunk() || f.isExternal() || f.getSymbol().getSource() != SourceType.DEFAULT) return false;
        if (scope.isGlobal() && !symbols.getGlobalSymbols(name).isEmpty()) return false;
        f.getSymbol().setNameAndNamespace(name, scope, SourceType.ANALYSIS);
        return true;
    }

    /** Whether the prototype is only Ghidra's own guess, so evidence may replace it. */
    private static boolean isGuess(Function f) {
        SourceType source = f.getSignatureSource();
        return !f.hasCustomVariableStorage() && (source == SourceType.DEFAULT || source == SourceType.ANALYSIS);
    }

    private boolean isCalledDirectly(Address entry) {
        for (Reference r : references.getReferencesTo(entry)) {
            if (r.getReferenceType().isCall() && !r.getReferenceType().isComputed()) return true;
        }
        return false;
    }

    private <T> List<T> gather(Collection<Function> from, Evidence<T> evidence) throws Exception {
        DecompilerCallback<T> callback = new DecompilerCallback<T>(program, ifc -> {
            ifc.toggleCCode(false);
            ifc.openProgram(program);
        }) {
            @Override
            public T process(DecompileResults results, TaskMonitor m) throws Exception {
                HighFunction high = results == null ? null : results.getHighFunction();
                return high == null ? null : evidence.in(high);
            }
        };
        callback.setTimeout(EVIDENCE_SECS);
        List<Function> ordered = new ArrayList<>(from);
        List<T> found = new ArrayList<>();
        try {
            for (int at = 0; at < ordered.size(); at += EVIDENCE_BATCH) {
                if (System.nanoTime() > deadline) {
                    script.println("no time to look at " + (ordered.size() - at) + " more functions");
                    break;
                }
                List<Function> batch = ordered.subList(at, Math.min(ordered.size(), at + EVIDENCE_BATCH));
                for (T one : ParallelDecompiler.decompileFunctions(callback, batch, script.getMonitor())) {
                    if (one != null) found.add(one);
                }
            }
        } finally {
            callback.dispose();
        }
        return found;
    }

    // ---- Values ----

    /** `v` without the copies and casts between it and where it was made. */
    private static Varnode origin(Varnode v) {
        while (v.getDef() != null) {
            PcodeOp def = v.getDef();
            int op = def.getOpcode();
            boolean same = op == PcodeOp.COPY || op == PcodeOp.CAST
                || ((op == PcodeOp.PTRSUB || op == PcodeOp.INT_ADD)
                    && def.getInput(1).isConstant() && def.getInput(1).getOffset() == 0);
            if (!same) break;
            v = def.getInput(0);
        }
        return v;
    }

    /** The address `v` is a constant pointer to, or null. */
    private Address pointsTo(Varnode v) {
        v = origin(v);
        PcodeOp def = v.getDef();
        if (def != null && def.getOpcode() == PcodeOp.PTRSUB && def.getInput(0).isConstant()
                && def.getInput(0).getOffset() == 0) {
            v = def.getInput(1);
        }
        if (!v.isConstant()) return null;
        AddressSpace space = program.getAddressFactory().getDefaultAddressSpace();
        long offset = v.getOffset();
        return Long.compareUnsigned(offset, space.getMaxAddress().getOffset()) > 0 ? null
            : space.getAddress(offset);
    }

    private static boolean isInput(Varnode v, Register register) {
        v = origin(v);
        return v.isInput() && v.isRegister() && v.getAddress().equals(register.getAddress());
    }

    private static boolean isAlwaysInput(Varnode v, Register register, Set<Varnode> seen) {
        v = origin(v);
        if (!seen.add(v)) return true;
        PcodeOp def = v.getDef();
        if (def == null || def.getOpcode() != PcodeOp.MULTIEQUAL) return isInput(v, register);
        for (Varnode in : def.getInputs()) {
            if (!isAlwaysInput(in, register, seen)) return false;
        }
        return true;
    }

    /** How far behind the address in `register` the pointer `v` leads, or null if unknown. */
    private static Long offsetFrom(Varnode v, Register register) {
        long offset = 0;
        for (v = origin(v); !isInput(v, register); v = origin(v.getDef().getInput(0))) {
            PcodeOp def = v.getDef();
            int op = def == null ? PcodeOp.UNIMPLEMENTED : def.getOpcode();
            boolean scaled = op == PcodeOp.PTRADD && def.getInput(2).isConstant();
            if (!scaled && op != PcodeOp.PTRSUB && op != PcodeOp.INT_ADD) return null;
            if (!def.getInput(1).isConstant()) return null;
            int unused = 64 - 8 * Math.min(def.getInput(1).getSize(), 8);
            long step = def.getInput(1).getOffset() << unused >> unused;
            offset += scaled ? step * def.getInput(2).getOffset() : step;
        }
        return offset;
    }

    // ---- Constructors ----

    private Address pointerAt(Address at) {
        Data data = program.getListing().getDataAt(at);
        return data != null && data.getValue() instanceof Address ? (Address) data.getValue() : null;
    }

    /** Finds the tables Ghidra's RTTI analyzer labelled that serve the start of an object. */
    private void findTables() throws Exception {
        for (Symbol table : symbols.getSymbols("vftable")) {
            script.getMonitor().checkCancelled();
            Namespace owner = table.getParentNamespace();
            Address locator = pointerAt(table.getAddress().subtract(pointerSize));
            Symbol label = locator == null ? null : symbols.getPrimarySymbol(locator);
            if (!(owner instanceof GhidraClass) || label == null
                    || !label.getName().equals("RTTI_Complete_Object_Locator")) continue;
            if (program.getMemory().getInt(locator.add(4)) == 0) tables.put(table.getAddress(), owner);
        }
    }

    /** The class and every base, from the base class array of its RTTI. */
    private Set<Namespace> lineage(Namespace owner) {
        Set<Namespace> out = new HashSet<>();
        out.add(owner);
        for (Symbol array : symbols.getSymbols("RTTI_Base_Class_Array", owner)) {
            Data data = program.getListing().getDataAt(array.getAddress());
            for (int i = 0; data != null && i < data.getNumComponents(); i++) {
                Object value = data.getComponent(i).getValue();
                Symbol base = value instanceof Address ? symbols.getPrimarySymbol((Address) value) : null;
                if (base != null && base.getName().startsWith("RTTI_Base_Class_Descriptor")) {
                    out.add(base.getParentNamespace());
                }
            }
        }
        return out;
    }

    /**
     * The class a function constructs: it stores that class's table at the start of the object
     * it was given and returns the object, as the ABI has constructors do. A destructor stores
     * the table too, but returns nothing.
     *
     * A struct without a table whose first member has one looks the same once the constructor
     * of the member is inlined, so this alone names nothing. A class with a table of its own
     * has that at the start, and those of its members behind it.
     */
    private Construction constructed(HighFunction high, Register self) {
        Set<Namespace> stored = new HashSet<>();
        int returns = 0;
        int empty = 0;
        long extent = 0;
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            if (op.getOpcode() == PcodeOp.STORE) {
                Long at = offsetFrom(op.getInput(1), self);
                if (at != null) extent = Math.max(extent, at + op.getInput(2).getSize());
            } else if (isCall(op)) {
                // Another constructor or a function that fills part of the object.
                for (int i = 1; i < op.getNumInputs(); i++) {
                    Long at = offsetFrom(op.getInput(i), self);
                    if (at != null) extent = Math.max(extent, at + 1);
                }
            }
            if (op.getOpcode() == PcodeOp.RETURN) {
                returns++;
                if (op.getNumInputs() < 2) empty++;
                else if (!isAlwaysInput(op.getInput(1), self, new HashSet<>())) return null;
            } else if (op.getOpcode() == PcodeOp.STORE && isInput(op.getInput(1), self)) {
                Address value = pointsTo(op.getInput(2));
                if (value == null || value.getOffset() == 0) continue;
                // The table of a class nobody knows makes this a constructor of that class.
                if (!tables.containsKey(value)) return null;
                stored.add(tables.get(value));
            }
        }
        if (returns == 0 || (empty > 0 && empty < returns)) return null;
        // Inlined constructors of the bases store their tables as well.
        for (Namespace owner : stored) {
            if (lineage(owner).containsAll(stored)) {
                return new Construction(high.getFunction().getEntryPoint(), owner, empty == 0, extent);
            }
        }
        return null;
    }

    /** Whether a call is only made under some condition, going by its block. */
    private static boolean isConditional(PcodeOp op) {
        PcodeBlockBasic block = op.getParent();
        return block != null && block.getInSize() == 1 && block.getIn(0).getOutSize() == 2;
    }

    /**
     * The constant a call passes in second place, or null. The callee may ignore it, and then
     * only the instructions still show it.
     */
    private Long secondArgument(Address call, Register second) {
        Instruction i = program.getListing().getInstructionAt(call);
        int pushes = 0;
        for (int steps = 0; i != null && steps < 8; steps++) {
            // What jumps here may have set something else.
            for (Reference r : references.getReferencesTo(i.getAddress())) {
                if (r.getReferenceType().isFlow()) return null;
            }
            Address before = i.getFallFrom();
            i = before == null ? null : program.getListing().getInstructionAt(before);
            if (i == null || !i.getFlowType().isFallthrough()) return null;
            if (second == null) {
                if (!i.getMnemonicString().equals("PUSH")) continue;
                if (++pushes < 2) continue;
                Scalar pushed = i.getScalar(0);
                return pushed == null ? null : Long.valueOf(pushed.getUnsignedValue());
            }
            boolean sets = false;
            for (Object result : i.getResultObjects()) {
                sets |= result instanceof Register
                    && ((Register) result).getBaseRegister().equals(second.getBaseRegister());
            }
            if (!sets) continue;
            PcodeOp first = i.getPcode().length == 0 ? null : i.getPcode()[0];
            return first != null && first.getOpcode() == PcodeOp.COPY && first.getInput(0).isConstant()
                ? Long.valueOf(first.getInput(0).getOffset()) : null;
        }
        return null;
    }

    /**
     * The size of a class, from the function in its table that destroys an object and then
     * frees it if asked to: that passes the size on, and returns the object. Returns null for
     * any other function.
     */
    private Long freedSize(HighFunction high, Register self, Register second) {
        Long size = null;
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            if (op.getOpcode() == PcodeOp.RETURN) {
                if (op.getNumInputs() > 1 && !isAlwaysInput(op.getInput(1), self, new HashSet<>())) return null;
            } else if (op.getOpcode() == PcodeOp.CALL && op.getNumInputs() > 1 && isConditional(op)
                    && isInput(op.getInput(1), self)) {
                Long passed = secondArgument(op.getSeqnum().getTarget(), second);
                if (passed == null || (size != null && !size.equals(passed))) return null;
                size = passed;
            }
        }
        return size != null && size >= pointerSize ? size : null;
    }

    /** The size of the objects of each class, where its destructor proves it. */
    private Map<Namespace, Long> findSizes(Set<Namespace> owners, Register self) throws Exception {
        Map<Address, Set<Namespace>> users = new TreeMap<>();
        Map<Address, Function> methods = new TreeMap<>();
        for (Map.Entry<Address, Namespace> table : tables.entrySet()) {
            if (!owners.contains(table.getValue())) continue;
            Data data = program.getListing().getDataAt(table.getKey());
            int slots = data == null ? 0 : Math.max(1, data.getNumComponents());
            for (int i = 0; i < slots; i++) {
                Object target = (data.isPointer() ? data : data.getComponent(i)).getValue();
                Function f = target instanceof Address ? functions.getFunctionAt((Address) target) : null;
                if (f != null && f.isThunk()) f = f.getThunkedFunction(true);
                if (f == null || f.isExternal()) continue;
                methods.put(f.getEntryPoint(), f);
                users.computeIfAbsent(f.getEntryPoint(), k -> new HashSet<>()).add(table.getValue());
            }
        }
        PrototypeModel model = program.getCompilerSpec().getDefaultCallingConvention();
        VariableStorage storage = pointerSize == 4 ? null
            : model.getArgLocation(1, new Parameter[0], PointerDataType.dataType, program);
        Register second = storage == null ? null : storage.getRegister();
        Map<Namespace, Long> sizes = new HashMap<>();
        Set<Namespace> unclear = new HashSet<>();
        if (pointerSize != 4 && second == null) return sizes;
        for (Object[] one : gather(methods.values(), high -> {
            Long size = freedSize(high, self, second);
            return size == null ? null : new Object[] { high.getFunction().getEntryPoint(), size };
        })) {
            for (Namespace owner : users.get((Address) one[0])) {
                Long other = sizes.putIfAbsent(owner, (Long) one[1]);
                if (other != null && !other.equals(one[1])) unclear.add(owner);
            }
        }
        sizes.keySet().removeAll(unclear);
        return sizes;
    }

    /** The sizes callers allocate for the object they then give one of these functions. */
    private Map<Address, Set<Long>> findAllocations(Set<Address> constructors) throws Exception {
        Map<Address, Function> callers = new TreeMap<>();
        for (Address entry : constructors) {
            for (Reference r : references.getReferencesTo(entry)) {
                Function f = r.getReferenceType().isCall() ? functions.getFunctionContaining(r.getFromAddress()) : null;
                if (f != null && !f.isThunk()) callers.put(f.getEntryPoint(), f);
            }
        }
        Map<Address, Set<Long>> found = new TreeMap<>();
        for (List<Object[]> some : gather(callers.values(), high -> {
            List<Object[]> out = new ArrayList<>();
            Iterator<PcodeOpAST> ops = high.getPcodeOps();
            while (ops.hasNext()) {
                PcodeOp op = ops.next();
                if (op.getOpcode() != PcodeOp.CALL || op.getNumInputs() < 2
                        || !constructors.contains(op.getInput(0).getAddress())) continue;
                PcodeOp made = origin(op.getInput(1)).getDef();
                if (made == null || !isCall(made) || made.getNumInputs() < 2
                        || !made.getInput(1).isConstant()) continue;
                out.add(new Object[] { op.getInput(0).getAddress(), made.getInput(1).getOffset() });
            }
            return out;
        })) {
            for (Object[] one : some) {
                found.computeIfAbsent((Address) one[0], k -> new HashSet<>()).add((Long) one[1]);
            }
        }
        return found;
    }

    /**
     * Drops the functions that may construct a struct whose first member has the class: those
     * that use more than an object of the class has, or only ever get more, and those of a
     * class whose size nobody knows.
     */
    private void dropContainers(Map<Address, Construction> found, Register self) throws Exception {
        Set<Namespace> owners = new HashSet<>();
        for (Construction one : found.values()) owners.add(one.owner);
        Map<Namespace, Long> sizes = findSizes(owners, self);
        found.values().removeIf(one -> !sizes.containsKey(one.owner) || one.extent > sizes.get(one.owner));
        Map<Address, Set<Long>> allocations = findAllocations(new HashSet<>(found.keySet()));
        found.values().removeIf(one -> allocations.containsKey(one.entry)
            && !allocations.get(one.entry).contains(sizes.get(one.owner)));
    }

    /** Whether an earlier run of this script named a function as a constructor of its class. */
    private boolean isNamedHere(Function f) {
        if (proven == null || proven.contains(f) || f.getSymbol().getSource() != SourceType.ANALYSIS
                || !(f.getParentNamespace() instanceof GhidraClass)) return false;
        String name = f.getParentNamespace().getName();
        if (!f.getName().equals(name) && !f.getName().equals(name + "_" + f.getEntryPoint())) return false;
        // Names from the program or a signature database leave a second one, or a bookmark.
        return symbols.getSymbols(f.getEntryPoint()).length == 1
            && program.getBookmarkManager().getBookmark(f.getEntryPoint(), BookmarkType.ANALYSIS,
                ApplyFidEntriesCommand.FID_BOOKMARK_CATEGORY) == null;
    }

    /** Takes back names an earlier run gave with less proof than is asked for now. */
    private void forget(List<Function> wrong) throws Exception {
        AddressSet entries = new AddressSet();
        for (Function f : wrong) {
            f.setName(null, SourceType.DEFAULT);
            f.setParentNamespace(global);
            // On x86 the convention was seen in the code, and outside a class `this` has no type.
            if (!isGuess(f) || pointerSize == 4) continue;
            f.setCallingConvention(Function.UNKNOWN_CALLING_CONVENTION_STRING);
            f.setSignatureSource(SourceType.DEFAULT);
            entries.add(f.getEntryPoint());
        }
        if (entries.isEmpty()) return;
        new DecompilerParameterIdCmd("Constructors", entries, SourceType.ANALYSIS,
            true, false, 30).applyTo(program, script.getMonitor());
    }

    private void findConstructors(Collection<Function> in, Register self, Map<Address, Construction> found,
            List<Function> unsure) throws Exception {
        for (Construction one : gather(in, high -> constructed(high, self))) {
            if (one.returnsObject) found.put(one.entry, one);
            else unsure.add(functions.getFunctionAt(one.entry));
        }
    }

    /**
     * The decompiler takes a first argument left in the return register for a leftover. Told
     * that these functions return a pointer, it shows which one, and only the object counts.
     */
    private void findQuietConstructors(List<Function> unsure, Register self, Map<Address, Construction> found)
            throws Exception {
        Map<Function, DataType> before = new LinkedHashMap<>();
        for (Function f : unsure) {
            if (!isGuess(f) || f.getSignatureSource() == SourceType.DEFAULT) continue;
            before.put(f, f.getReturnType());
            f.setReturnType(PointerDataType.dataType, SourceType.ANALYSIS);
        }
        findConstructors(before.keySet(), self, found, new ArrayList<>());
        for (Map.Entry<Function, DataType> one : before.entrySet()) {
            if (!found.containsKey(one.getKey().getEntryPoint())) {
                one.getKey().setReturnType(one.getValue(), SourceType.ANALYSIS);
            }
        }
    }

    private int nameConstructors() throws Exception {
        PrototypeModel model = program.getCompilerSpec().getCallingConvention("__thiscall");
        findTables();
        if (model == null || tables.isEmpty()) return 0;
        VariableStorage storage = model.getArgLocation(0, null, PointerDataType.dataType, program);
        Register self = storage == null ? null : storage.getRegister();
        if (self == null) return 0;
        Map<Address, Function> candidates = new TreeMap<>();
        for (Address table : tables.keySet()) {
            for (Reference r : references.getReferencesTo(table)) {
                Function f = functions.getFunctionContaining(r.getFromAddress());
                if (f == null || f.isThunk()) continue;
                if (f.getSymbol().getSource() != SourceType.DEFAULT && !isNamedHere(f)) continue;
                // Tables hold deleting destructors, which return the object like constructors.
                if (!isPointedTo(f)) candidates.put(f.getEntryPoint(), f);
            }
        }
        Map<Address, Construction> found = new TreeMap<>();
        List<Function> unsure = new ArrayList<>();
        findConstructors(candidates.values(), self, found, unsure);
        findQuietConstructors(unsure, self, found);
        dropContainers(found, self);
        List<Function> wrong = new ArrayList<>(candidates.values());
        wrong.removeIf(f -> found.containsKey(f.getEntryPoint()) || !isNamedHere(f));
        // Out of time, a function may be missing for that reason alone.
        if (System.nanoTime() < deadline) forget(wrong);
        Map<Namespace, Integer> perClass = new HashMap<>();
        for (Construction one : found.values()) perClass.merge(one.owner, 1, Integer::sum);
        int count = 0;
        for (Construction one : found.values()) {
            Function f = functions.getFunctionAt(one.entry);
            Namespace owner = one.owner;
            // Overloads share a name in C++, but here a name has to mean one function.
            String name = perClass.get(owner) == 1 ? owner.getName()
                : owner.getName() + "_" + f.getEntryPoint();
            if (isNamedHere(f)) f.getSymbol().setNameAndNamespace(name, owner, SourceType.ANALYSIS);
            else if (!name(f, name, owner)) continue;
            typeConstructor(f, self);
            count++;
        }
        return count;
    }

    /** Whether the program holds the address of a function anywhere, as in a class table. */
    private boolean isPointedTo(Function f) {
        if (isPointedTo(f.getEntryPoint())) return true;
        // Incremental linking puts a jump in the table instead of the function.
        Address[] thunks = f.getFunctionThunkAddresses(true);
        for (Address thunk : thunks == null ? new Address[0] : thunks) {
            if (isPointedTo(thunk)) return true;
        }
        return false;
    }

    private boolean isPointedTo(Address entry) {
        for (Reference r : references.getReferencesTo(entry)) {
            if (r.getReferenceType().isFlow()) continue;
            Address from = r.getFromAddress();
            Data data = program.getListing().getDefinedDataContaining(from);
            Data item = data == null ? null : data.getPrimitiveAt((int) from.subtract(data.getMinAddress()));
            // Unwind tables list every function, by an offset too short to be a pointer.
            if (item == null || item.getLength() >= pointerSize) return true;
        }
        return false;
    }

    private void typeConstructor(Function f, Register self) throws Exception {
        Parameter[] known = f.getParameters();
        // Other storage means Ghidra saw the call differently from what the stores show.
        if (!isGuess(f) || known.length == 0 || !self.equals(known[0].getRegister())) return;
        // On x86 a second register argument is not __thiscall.
        if (pointerSize == 4 && known.length > 1 && known[1].isRegisterVariable()) return;
        List<Variable> rest = new ArrayList<>();
        for (int i = 1; i < known.length; i++) {
            // Default names count positions, and `this` does not take one.
            rest.add(new ParameterImpl(null, known[i].getDataType(), program));
        }
        f.updateFunction("__thiscall", f.getReturn(), rest,
            Function.FunctionUpdateType.DYNAMIC_STORAGE_FORMAL_PARAMS, true, f.getSignatureSource());
    }

    // ---- Exports ----

    /** An exported jump and its target are one function: `Foo_0` is what `Foo` jumps to. */
    private int nameJumpTargets() throws Exception {
        Map<Address, Set<String>> names = new TreeMap<>();
        for (Function stub : functions.getFunctions(true)) {
            if (!stub.isThunk() || stub.getSymbol().getSource() == SourceType.DEFAULT) continue;
            Function target = stub.getThunkedFunction(true);
            if (target.isExternal() || target.getSymbol().getSource() != SourceType.DEFAULT) continue;
            names.computeIfAbsent(target.getEntryPoint(), k -> new TreeSet<>()).add(stub.getName());
        }
        int count = 0;
        for (Map.Entry<Address, Set<String>> one : names.entrySet()) {
            Function target = functions.getFunctionAt(one.getKey());
            // Several names, or a tiny body others use too, is linker folding.
            if (one.getValue().size() != 1) continue;
            if (target.getBody().getNumAddresses() < FOLDABLE_BYTES && isCalledDirectly(one.getKey())) continue;
            if (name(target, one.getValue().iterator().next() + "_0", global)) count++;
        }
        return count;
    }

    // ---- Imports ----

    /** What an instruction calls outside the program, or null. */
    private Function importAt(Address from) {
        for (Reference r : references.getReferencesFrom(from)) {
            Function f = functions.getFunctionAt(r.getToAddress());
            if (f == null && r.getToAddress().isMemoryAddress()) {
                // Through a slot of the import table.
                for (Reference slot : references.getReferencesFrom(r.getToAddress())) {
                    if (slot.isExternalReference()) f = functions.getFunctionAt(slot.getToAddress());
                }
            }
            if (f != null && f.isThunk()) f = f.getThunkedFunction(true);
            if (f != null && f.isExternal()) return f;
        }
        return null;
    }

    private void addCallers(Address target, Set<Address> seen, Map<Address, Function> callers) {
        if (!seen.add(target)) return;
        for (Reference r : references.getReferencesTo(target)) {
            Address from = r.getFromAddress();
            Function f = functions.getFunctionContaining(from);
            if (f == null) {
                // A slot of the import table.
                if (program.getListing().getInstructionAt(from) == null) addCallers(from, seen, callers);
            } else if (f.isThunk()) {
                addCallers(f.getEntryPoint(), seen, callers);
            } else {
                callers.put(f.getEntryPoint(), f);
            }
        }
    }

    private Map<Address, Function> callersOf(Function imported) {
        Map<Address, Function> callers = new TreeMap<>();
        Set<Address> seen = new HashSet<>();
        addCallers(imported.getEntryPoint(), seen, callers);
        Address[] thunks = imported.getFunctionThunkAddresses(true);
        for (Address thunk : thunks == null ? new Address[0] : thunks) addCallers(thunk, seen, callers);
        return callers;
    }

    /** The functions that use every one of these imports. */
    private Map<Address, Function> callersOfAll(Collection<String> names) {
        Map<Address, Function> all = null;
        for (String name : names) {
            if (!imports.containsKey(name)) return new TreeMap<>();
            Map<Address, Function> callers = callersOf(imports.get(name));
            if (all == null) all = callers;
            else all.keySet().retainAll(callers.keySet());
        }
        return all;
    }

    private Set<String> importsUsed(Function f) {
        Set<String> names = new HashSet<>();
        for (Instruction i : program.getListing().getInstructions(f.getBody(), true)) {
            if (!i.getFlowType().isCall() && !i.getFlowType().isJump()) continue;
            Function imported = importAt(i.getAddress());
            if (imported != null) names.add(imported.getName());
        }
        return names;
    }

    private boolean usesConstant(Function f, long[] values) {
        for (Instruction i : program.getListing().getInstructions(f.getBody(), true)) {
            for (int operand = 0; operand < i.getNumOperands(); operand++) {
                for (Object o : i.getOpObjects(operand)) {
                    if (!(o instanceof Scalar)) continue;
                    for (long value : values) {
                        if (((Scalar) o).getUnsignedValue() == value) return true;
                    }
                }
            }
        }
        return false;
    }

    private int nameRuntime() throws Exception {
        int count = 0;
        for (Runtime known : RUNTIME) {
            List<Function> matches = new ArrayList<>();
            for (Function f : callersOfAll(known.imports).values()) {
                if (known.exactly && !importsUsed(f).equals(known.imports)) continue;
                if (known.constants.length == 0 || usesConstant(f, known.constants)) matches.add(f);
            }
            // A program has one of each, so two matches mean the pattern proves neither.
            if (matches.size() == 1 && name(matches.get(0), known.name, global)) count++;
        }
        return count;
    }

    // ---- Entry point ----

    /**
     * The startup code of the runtime hands the result of the program's own entry point to
     * `exit`, and the command line it asks for says which kind of entry point that is.
     */
    private int nameEntryPoint() throws Exception {
        int count = 0;
        for (String[] kind : ENTRY_POINTS) {
            List<String> used = new ArrayList<>(Arrays.asList(kind).subList(1, kind.length));
            used.add("exit");
            Map<Address, Function> startup = callersOfAll(used);
            if (startup.size() != 1) continue;
            Set<Address> found = new TreeSet<>();
            for (Set<Address> some : gather(startup.values(), this::exitCodes)) found.addAll(some);
            if (found.size() != 1) continue;
            Function f = functions.getFunctionAt(found.iterator().next());
            if (!name(f, kind[0], global)) continue;
            typeEntryPoint(f, kind[0]);
            count++;
        }
        return count;
    }

    /** The functions of the program whose result is passed to `exit`. */
    private Set<Address> exitCodes(HighFunction high) {
        Set<Address> found = new TreeSet<>();
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            if (!isCall(op) || op.getNumInputs() < 2) continue;
            Function called = importAt(op.getSeqnum().getTarget());
            if (called == null || !called.getName().equals("exit")) continue;
            addResults(op.getInput(1), found, new HashSet<>());
        }
        return found;
    }

    /** Adds the functions of the program that `v` can be the result of. */
    private void addResults(Varnode v, Set<Address> found, Set<Varnode> seen) {
        v = origin(v);
        PcodeOp def = v.getDef();
        if (def == null || !seen.add(v)) return;
        if (def.getOpcode() == PcodeOp.MULTIEQUAL) {
            for (Varnode in : def.getInputs()) addResults(in, found, seen);
        } else if (def.getOpcode() == PcodeOp.CALL) {
            Function f = functions.getFunctionAt(def.getInput(0).getAddress());
            if (f != null && f.isThunk()) f = f.getThunkedFunction(true);
            if (f != null && !f.isExternal()) found.add(f.getEntryPoint());
        }
    }

    private static boolean isCall(PcodeOp op) {
        return op.getOpcode() == PcodeOp.CALL || op.getOpcode() == PcodeOp.CALLIND;
    }

    /** Gives an entry point the prototype the runtime calls it with. */
    private void typeEntryPoint(Function f, String name) throws Exception {
        if (!isGuess(f)) return;
        DataType text = new PointerDataType(name.startsWith("w") ? WideCharDataType.dataType : CharDataType.dataType);
        DataType number = IntegerDataType.dataType;
        boolean console = name.endsWith("main");
        List<Variable> parameters = new ArrayList<>();
        if (console) {
            parameters.add(new ParameterImpl("argc", number, program));
            parameters.add(new ParameterImpl("argv", new PointerDataType(text), program));
            if (f.getParameterCount() > 2) {
                parameters.add(new ParameterImpl("envp", new PointerDataType(text), program));
            }
        } else {
            parameters.add(new ParameterImpl("hInstance", PointerDataType.dataType, program));
            parameters.add(new ParameterImpl("hPrevInstance", PointerDataType.dataType, program));
            parameters.add(new ParameterImpl("lpCmdLine", text, program));
            parameters.add(new ParameterImpl("nShowCmd", number, program));
        }
        String convention = pointerSize == 8 ? f.getCallingConventionName() : console ? "__cdecl" : "__stdcall";
        f.updateFunction(convention, new ReturnParameterImpl(number, program), parameters,
            Function.FunctionUpdateType.DYNAMIC_STORAGE_FORMAL_PARAMS, true, SourceType.IMPORTED);
    }

    // ---- Callbacks ----

    /** The prototype behind a function pointer type, or null for any other type. */
    private static FunctionDefinition calledType(DataType type) {
        boolean pointer = false;
        while (type instanceof TypeDef || type instanceof Pointer) {
            pointer |= type instanceof Pointer;
            type = type instanceof TypeDef ? ((TypeDef) type).getBaseDataType() : ((Pointer) type).getDataType();
        }
        return pointer && type instanceof FunctionDefinition ? (FunctionDefinition) type : null;
    }

    /** `StartAddress` for `lpStartAddress`, or null when the parameter has no telling name. */
    private static String role(Parameter p) {
        String name = p.getName();
        if (name == null) return null;
        String bare = name.replaceFirst("^(lpfn|pfn|lp|p)(?=[A-Z])", "");
        return bare.matches("[A-Z][A-Za-z0-9]{3,}") ? bare : null;
    }

    private List<Callback> callbacks(HighFunction high) {
        List<Callback> found = new ArrayList<>();
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            Function api = isCall(op) ? importAt(op.getSeqnum().getTarget()) : null;
            Parameter[] parameters = api == null ? new Parameter[0] : api.getParameters();
            for (int i = 0; i < parameters.length && i + 1 < op.getNumInputs(); i++) {
                FunctionDefinition type = calledType(parameters[i].getDataType());
                Address at = type == null ? null : pointsTo(op.getInput(i + 1));
                if (at == null || !program.getMemory().getExecuteSet().contains(at)) continue;
                Function f = functions.getFunctionAt(at);
                if (f != null && f.isThunk()) f = f.getThunkedFunction(true);
                if (f != null && f.isExternal()) continue;
                found.add(new Callback(f == null ? at : f.getEntryPoint(), role(parameters[i]), type));
            }
        }
        return found;
    }

    /** The function at an address the program is known to run, made now if need be. */
    private Function functionAt(Address entry) throws Exception {
        Function f = functions.getFunctionAt(entry);
        // Inside another function the address is a jump target or a misread constant.
        if (f != null || functions.getFunctionContaining(entry) != null) return f;
        if (program.getListing().getInstructionAt(entry) == null && !script.disassemble(entry)) return null;
        f = script.createFunction(entry, null);
        // The API declares __stdcall, which means something of its own only on x86.
        if (f != null && pointerSize == 8) {
            f.setCallingConvention(program.getCompilerSpec().getDefaultCallingConvention().getName());
        }
        return f;
    }

    private int nameCallbacks() throws Exception {
        Map<Address, Function> callers = new TreeMap<>();
        for (Function imported : imports.values()) {
            for (Parameter p : imported.getParameters()) {
                if (calledType(p.getDataType()) == null) continue;
                callers.putAll(callersOf(imported));
                break;
            }
        }
        Map<Address, List<Callback>> uses = new TreeMap<>();
        for (List<Callback> some : gather(callers.values(), this::callbacks)) {
            for (Callback one : some) uses.computeIfAbsent(one.entry, k -> new ArrayList<>()).add(one);
        }
        int count = 0;
        for (Map.Entry<Address, List<Callback>> use : uses.entrySet()) {
            Callback first = use.getValue().get(0);
            boolean agreed = true;
            for (Callback other : use.getValue()) {
                agreed &= other.type.isEquivalent(first.type) && Objects.equals(other.role, first.role);
            }
            // The program calling it as well may be linker folding, with no role in common.
            if (!agreed || isCalledDirectly(use.getKey())) continue;
            Function f = functionAt(use.getKey());
            if (f == null || !isGuess(f)) continue;
            // More parameters than the API passes means it is not called as declared.
            if (f.getParameterCount() > first.type.getArguments().length) continue;
            // One API may be given many functions, so the address tells them apart.
            if (first.role != null && name(f, first.role + "_" + f.getEntryPoint(), global)) count++;
            // Declared, not guessed: analysis runs again after this script and replaces guesses.
            new ApplyFunctionSignatureCmd(f.getEntryPoint(), first.type, SourceType.IMPORTED, true,
                false, DataTypeConflictHandler.DEFAULT_HANDLER, FunctionRenameOption.NO_CHANGE).applyTo(program);
        }
        return count;
    }
}
