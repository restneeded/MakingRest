// Recovers what the RTTI and vtables of a program prove about its C++ classes, for both the
// Microsoft ABI and the Itanium ABI (GCC and Clang): names of virtual methods, their `this`,
// the fields methods use, and the targets of virtual calls. `ExportFunctions.java` runs it.
//
// Everything here is written into the project, where a wrong claim is worse than none. So a
// class, owner, field, or target that the binary leaves open keeps Ghidra's own name.
import ghidra.app.cmd.disassemble.DisassembleCommand;
import ghidra.app.cmd.function.DecompilerParameterIdCmd;
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.decompiler.component.DecompilerUtils;
import ghidra.app.decompiler.parallel.DecompilerCallback;
import ghidra.app.decompiler.parallel.ParallelDecompiler;
import ghidra.app.script.GhidraScript;
import ghidra.app.util.NamespaceUtils;
import ghidra.app.util.demangler.DemangledObject;
import ghidra.app.util.demangler.gnu.GnuDemangler;
import ghidra.program.model.address.Address;
import ghidra.program.model.address.AddressSpace;
import ghidra.program.model.data.*;
import ghidra.program.model.lang.PrototypeModel;
import ghidra.program.model.lang.Register;
import ghidra.program.model.listing.*;
import ghidra.program.model.mem.Memory;
import ghidra.program.model.mem.MemoryAccessException;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.pcode.*;
import ghidra.program.model.reloc.Relocation;
import ghidra.program.model.symbol.*;
import ghidra.util.task.TaskMonitor;
import java.util.*;

class CppClasses {
    /** Bodies this small are the ones linkers fold together (`return 0`, plain getters). */
    private static final int FOLDABLE_BYTES = 16;
    /** Larger offsets into an object are taken for a misread pointer. */
    private static final int MAX_OBJECT = 0x100000;
    private static final int MAX_SLOTS = 4096;
    private static final int CHUNK = 400;
    /** Decompiling every method of a huge program would not end; what is done by then stays. */
    private static final long BUDGET_NANOS = 300_000_000_000L;
    private static final String OURS = "Recovered from RTTI by MakingRest";
    /** Names of the Itanium runtime classes whose vtables mark a typeinfo, by kind. */
    private static final String[] RUNTIME = {
        "N10__cxxabiv117__class_type_infoE",
        "N10__cxxabiv120__si_class_type_infoE",
        "N10__cxxabiv121__vmi_class_type_infoE",
    };

    /** One class, identified by its type descriptor (MSVC) or typeinfo (Itanium). */
    private static class Model {
        Namespace scope;
        boolean itanium;
        /** Another class has the same name, so nothing can be said about either. */
        boolean ambiguous;
        /** Direct and indirect bases, or just direct ones; `lineage` closes over them. */
        final List<Base> bases = new ArrayList<>();
        final Map<Integer, Table> tables = new TreeMap<>();
        /** Accesses its own methods make, by offset. */
        final Map<Integer, List<DataType>> uses = new TreeMap<>();
        TreeMap<Integer, Field> layout;
        Structure struct;
    }

    /** A base class; the offset is only fixed when the base is not virtual. */
    private static class Base {
        final Model model;
        final int offset;
        final boolean virtual;
        Base(Model model, int offset, boolean virtual) {
            this.model = model;
            this.offset = offset;
            this.virtual = virtual;
        }
    }

    /** The vtable an object of exactly class `owner` has at `offset`. */
    private static class Table {
        final Model owner;
        final int offset;
        final List<Address> targets;
        Table(Model owner, int offset, List<Address> targets) {
            this.owner = owner;
            this.offset = offset;
            this.targets = targets;
        }
    }

    /** One place a function appears: slot `index` of the table at `offset` in `owner`. */
    private static class Slot {
        final Model owner;
        final int offset;
        final int index;
        Slot(Model owner, int offset, int index) {
            this.owner = owner;
            this.offset = offset;
            this.index = index;
        }
        String name() {
            return "vfunc_" + index + (offset == 0 ? "" : "_at_" + hex(offset));
        }
        @Override
        public boolean equals(Object o) {
            return o instanceof Slot && ((Slot) o).owner == owner && ((Slot) o).offset == offset
                && ((Slot) o).index == index;
        }
        @Override
        public int hashCode() {
            return Objects.hash(System.identityHashCode(owner), offset, index);
        }
    }

    private static class Field {
        final DataType type;
        final String name;
        Field(DataType type, String name) {
            this.type = type;
            this.name = name;
        }
        int end(int offset) {
            return offset + type.getLength();
        }
    }

    /** A value as `root + offset`; without a root it is an absolute address. */
    private static class Place {
        final Varnode root;
        final long offset;
        /** Calls it came back from, so it only holds if each returns its first argument. */
        final List<Function> through;
        Place(Varnode root, long offset, List<Function> through) {
            this.root = root;
            this.offset = offset;
            this.through = through;
        }
    }

    /** What one function does with vtable pointers. */
    private static class Writes {
        Function function;
        /** Tables stored through the first parameter, by offset: a constructor or destructor. */
        final Map<Integer, Set<Table>> throughParameter = new TreeMap<>();
        final Map<Long, Set<Table>> global = new TreeMap<>();
        /** Calls that hand on the first parameter plus an offset, or a global address. */
        final List<Object[]> passed = new ArrayList<>();
        /** Each table stored, with where. */
        final List<Object[]> stored = new ArrayList<>();
        /** Constructors return the object on ARM and in the Microsoft ABI. */
        boolean returnsFirst;
    }

    private interface Words {
        void at(long address, long value) throws Exception;
    }

    private interface Reader<R> {
        R read(Function function, HighFunction high) throws Exception;
    }

    private final GhidraScript script;
    private final Program program;
    private final Memory memory;
    private final SymbolTable symbols;
    private final DataTypeManager types;
    private final TaskMonitor monitor;
    private final AddressSpace space;
    private final int pointerSize;
    private final long deadline = System.nanoTime() + BUDGET_NANOS;
    /** Whether methods follow the `__thiscall` of Windows compilers. */
    private final boolean thiscall;
    /** Where a method receives `this`. */
    private final VariableStorage thisStorage;
    private final boolean x86_32;

    private final Map<Long, Model> models = new TreeMap<>();
    private final Map<Long, Table> tables = new TreeMap<>();
    private final Map<Model, Set<Model>> lineages = new HashMap<>();
    /** Objects at fixed addresses whose class is certain, as the table each one points to. */
    private final Map<Long, Table> objects = new TreeMap<>();
    private final Map<Function, Slot> methods = new LinkedHashMap<>();
    private final Set<Function> typed = new LinkedHashSet<>();
    /** Slots shown to take `this` as the ABI says, by the class that declared them. */
    private final Set<Slot> called = new HashSet<>();
    private final Map<Function, Writes> writes = new LinkedHashMap<>();
    private final Map<Table, Long> starts = new HashMap<>();
    private final Map<Slot, Function> implementations = new HashMap<>();
    private final Map<Slot, DataType> returns = new HashMap<>();

    CppClasses(GhidraScript script) throws Exception {
        this.script = script;
        this.program = script.getCurrentProgram();
        this.monitor = script.getMonitor();
        memory = program.getMemory();
        symbols = program.getSymbolTable();
        types = program.getDataTypeManager();
        space = program.getAddressFactory().getDefaultAddressSpace();
        pointerSize = program.getDefaultPointerSize();
        PrototypeModel convention = program.getCompilerSpec().getCallingConvention("__thiscall");
        String format = program.getExecutableFormat();
        thiscall = convention != null && format != null && format.contains("PE");
        if (!thiscall) convention = program.getCompilerSpec().getDefaultCallingConvention();
        thisStorage = convention.getArgLocation(0, null, new PointerDataType(types), program);
        x86_32 = pointerSize == 4
            && program.getLanguage().getProcessor().toString().equals("x86");
    }

    void recover() throws Exception {
        findMicrosoftClasses();
        findItaniumClasses();
        if (tables.isEmpty()) {
            script.println("named 0 virtual methods from RTTI");
            return;
        }
        // Ghidra can hold one namespace as several objects, so the name is what counts.
        Map<String, Model> named = new HashMap<>();
        for (Model m : models.values()) {
            Model other = named.putIfAbsent(m.scope.getName(true), m);
            if (other != null) m.ambiguous = other.ambiguous = true;
        }
        createMissingMethods();
        labelObjects();
        int count = nameMethods();
        script.println("named " + count + " virtual methods from RTTI");
        typeMethods();
        collectFields();
        int fields = createTypes();
        script.println("typed this in " + typed.size() + " methods, with " + fields + " class fields");
        findBuiltObjects();
        script.println("resolved " + resolveCalls() + " virtual calls");
    }

    private static String hex(long value) {
        return "0x" + Long.toHexString(value);
    }

    private Address address(long offset) {
        return space.getAddress(offset);
    }

    /** The address as pointers in memory spell it. */
    private static long value(Address a) {
        return a.getUnsignedOffset();
    }

    private Long pointer(long at) {
        try {
            return pointerSize == 8 ? memory.getLong(address(at))
                : memory.getInt(address(at)) & 0xffffffffL;
        } catch (Exception e) {
            return null;
        }
    }

    private long signed(long value) {
        return pointerSize == 8 ? value : (int) value;
    }

    private Integer integer(long at) {
        try {
            return memory.getInt(address(at));
        } catch (Exception e) {
            return null;
        }
    }

    private boolean isCode(long at) {
        try {
            MemoryBlock block = memory.getBlock(address(at));
            return block != null && block.isExecute() && block.isInitialized();
        } catch (Exception e) {
            return false;
        }
    }

    /** Every aligned pointer-sized word of the data in the image. */
    private void eachWord(Words visit) throws Exception {
        byte[] buffer = new byte[1 << 20];
        for (MemoryBlock block : memory.getBlocks()) {
            if (!block.isInitialized() || block.isExecute() || block.isOverlay() || !block.isLoaded()
                    || !block.getStart().getAddressSpace().equals(space)) continue;
            long start = value(block.getStart());
            long at = (start + pointerSize - 1) / pointerSize * pointerSize;
            long end = start + block.getSize();
            while (at + pointerSize <= end) {
                monitor.checkCancelled();
                int got = block.getBytes(address(at), buffer, 0, (int) Math.min(buffer.length, end - at));
                java.nio.ByteBuffer words = java.nio.ByteBuffer.wrap(buffer, 0, Math.max(got, 0));
                if (!memory.isBigEndian()) words.order(java.nio.ByteOrder.LITTLE_ENDIAN);
                int whole = got / pointerSize;
                if (whole <= 0) break;
                for (int i = 0; i < whole; i++) {
                    visit.at(at + (long) i * pointerSize,
                        pointerSize == 8 ? words.getLong() : words.getInt() & 0xffffffffL);
                }
                at += (long) whole * pointerSize;
            }
        }
    }

    // ---- Classes and vtables ----

    private long microsoftPointer(long at) {
        Integer raw = integer(at);
        if (raw == null) return 0;
        return pointerSize == 8 ? value(program.getImageBase()) + raw : raw & 0xffffffffL;
    }

    /** Uses the tables Ghidra's RTTI analyzer labelled, and reads their descriptors. */
    private void findMicrosoftClasses() throws Exception {
        Map<Model, Long> hierarchies = new LinkedHashMap<>();
        for (Symbol label : symbols.getSymbols("vftable")) {
            monitor.checkCancelled();
            Namespace scope = label.getParentNamespace();
            if (!(scope instanceof GhidraClass)
                    || !label.getAddress().getAddressSpace().equals(space)) continue;
            long at = value(label.getAddress());
            // The pointer before a table leads to its locator, which holds the offset of the
            // base sub-object the table serves.
            Long locator = pointer(at - pointerSize);
            if (locator == null) continue;
            Symbol locatorLabel = symbols.getPrimarySymbol(address(locator));
            if (locatorLabel == null
                    || !locatorLabel.getName().equals("RTTI_Complete_Object_Locator")) continue;
            Integer offset = integer(locator + 4);
            long descriptor = microsoftPointer(locator + 12);
            Data data = program.getListing().getDataAt(label.getAddress());
            if (offset == null || descriptor == 0 || data == null) continue;
            Model model = models.computeIfAbsent(descriptor, k -> new Model());
            model.scope = scope;
            hierarchies.put(model, microsoftPointer(locator + 16));
            int slots = data.isPointer() ? 1 : data.getNumComponents();
            List<Address> targets = new ArrayList<>();
            for (int i = 0; i < slots; i++) {
                Long target = pointer(at + (long) i * pointerSize);
                // Slot numbers are positions, so an unreadable slot keeps its place.
                targets.add(target != null && isCode(target) ? address(target) : null);
            }
            addTable(at, model, offset, targets);
        }
        for (Map.Entry<Model, Long> entry : hierarchies.entrySet()) {
            Integer count = integer(entry.getValue() + 8);
            long array = microsoftPointer(entry.getValue() + 12);
            if (count == null || count < 1 || count > MAX_SLOTS) continue;
            // The first is the class itself; the rest are all its bases, not just direct ones.
            for (int i = 1; i < count; i++) {
                long base = microsoftPointer(array + 4L * i);
                Model model = models.get(microsoftPointer(base));
                Integer offset = integer(base + 8);
                Integer virtual = integer(base + 12);
                if (model == null || offset == null || virtual == null) continue;
                entry.getKey().bases.add(new Base(model, offset, virtual != -1));
            }
        }
    }

    private void addTable(long at, Model model, int offset, List<Address> targets) {
        Table table = new Table(model, offset, targets);
        tables.put(at, table);
        Table known = model.tables.putIfAbsent(offset, table);
        if (known == null) return;
        // Itanium construction tables repeat a class; only what all agree on is its own.
        for (int i = 0; i < known.targets.size(); i++) {
            if (i >= targets.size() || !Objects.equals(known.targets.get(i), targets.get(i))) {
                known.targets.set(i, null);
            }
        }
    }

    /** Finds typeinfo objects by the runtime class each one is an instance of. */
    private void findItaniumClasses() throws Exception {
        Map<Long, Integer> kinds = new HashMap<>();
        Map<Long, Integer> infos = new TreeMap<>();
        findRuntimeTables(kinds, infos);
        if (kinds.isEmpty() && infos.isEmpty()) return;
        if (!kinds.isEmpty()) {
            eachWord((at, value) -> {
                Integer kind = kinds.get(value);
                if (kind != null) infos.put(at, kind);
            });
        }
        Map<Long, Model> found = new TreeMap<>();
        for (long info : infos.keySet()) {
            monitor.checkCancelled();
            Namespace scope = classOf(info);
            if (scope == null) continue;
            Model model = new Model();
            model.scope = scope;
            model.itanium = true;
            found.put(info, model);
        }
        for (Map.Entry<Long, Model> entry : found.entrySet()) {
            long info = entry.getKey();
            List<Base> bases = entry.getValue().bases;
            int kind = infos.get(info);
            if (kind == 1) {
                Model base = found.get(pointer(info + 2L * pointerSize));
                if (base != null) bases.add(new Base(base, 0, false));
            } else if (kind == 2) {
                Integer count = integer(info + 2L * pointerSize + 4);
                for (int i = 0; count != null && i < count && count <= MAX_SLOTS; i++) {
                    long at = info + 2L * pointerSize + 8 + 2L * i * pointerSize;
                    Model base = found.get(pointer(at));
                    Long flags = pointer(at + pointerSize);
                    if (base == null || flags == null) continue;
                    // For a virtual base this is where its offset is kept, not the offset.
                    bases.add(new Base(base, (int) (signed(flags) >> 8), (flags & 1) != 0));
                }
            }
        }
        eachWord((at, value) -> {
            Model model = found.get(value);
            Long top = model == null ? null : pointer(at - pointerSize);
            if (top == null) return;
            long offset = -signed(top);
            if (offset < 0 || offset > MAX_OBJECT || offset % 4 != 0) return;
            List<Address> targets = slots(at + pointerSize, found);
            if (!targets.isEmpty()) addTable(at + pointerSize, model, (int) offset, targets);
        });
        for (Map.Entry<Long, Model> entry : found.entrySet()) {
            if (!entry.getValue().tables.isEmpty()) models.put(entry.getKey(), entry.getValue());
        }
        for (Map.Entry<Long, Table> entry : tables.entrySet()) {
            Table table = entry.getValue();
            if (!table.owner.itanium) continue;
            for (int i = 0; i < table.targets.size(); i++) {
                definePointer(address(entry.getKey() + (long) i * pointerSize));
            }
            script.createLabel(address(entry.getKey()), "vftable", table.owner.scope, true,
                SourceType.ANALYSIS);
        }
    }

    /**
     * The address points of the runtime's own vtables, which are the first word of every
     * typeinfo. They come from symbols and relocations when the runtime is a library, and
     * from the runtime's typeinfo for itself when it is linked in and stripped.
     */
    private void findRuntimeTables(Map<Long, Integer> kinds, Map<Long, Integer> infos) throws Exception {
        Map<String, Integer> tableNames = new HashMap<>();
        for (int kind = 0; kind < RUNTIME.length; kind++) {
            String name = "_ZTV" + RUNTIME[kind];
            tableNames.put(name, kind);
            for (Symbol s : symbols.getSymbols(name)) {
                if (s.isExternal()) {
                    // A Windows import: static data refers to the import address table.
                    for (Reference r : s.getReferences()) {
                        if (r.getFromAddress().getAddressSpace().equals(space)) {
                            kinds.put(value(r.getFromAddress()) + 2L * pointerSize, kind);
                        }
                    }
                    continue;
                }
                MemoryBlock block = memory.getBlock(s.getAddress());
                if (block == null || block.getName().equals(MemoryBlock.EXTERNAL_BLOCK_NAME)) continue;
                kinds.put(value(s.getAddress()) + 2L * pointerSize, kind);
            }
        }
        Iterator<Relocation> relocations = program.getRelocationTable().getRelocations();
        while (relocations.hasNext()) {
            Relocation r = relocations.next();
            Integer kind = r.getSymbolName() == null ? null : tableNames.get(r.getSymbolName());
            if (kind != null && r.getAddress().getAddressSpace().equals(space)) {
                infos.put(value(r.getAddress()), kind);
            }
        }
        Map<Long, Integer> names = new HashMap<>();
        for (int kind = 0; kind < RUNTIME.length; kind++) {
            byte[] text = (RUNTIME[kind] + "\0").getBytes("US-ASCII");
            Address at = memory.findBytes(memory.getMinAddress(), text, null, true, monitor);
            while (at != null) {
                names.put(value(at), kind);
                at = memory.findBytes(at.add(1), text, null, true, monitor);
            }
        }
        if (names.isEmpty()) return;
        Map<Long, Integer> own = new HashMap<>();
        eachWord((at, value) -> {
            Integer kind = names.get(value);
            if (kind != null) own.put(at - pointerSize, kind);
        });
        eachWord((at, value) -> {
            Integer kind = own.get(value);
            Long top = kind == null ? null : pointer(at - pointerSize);
            Long first = kind == null ? null : pointer(at + pointerSize);
            if (top != null && top == 0 && first != null && isCode(first)) {
                kinds.put(at + pointerSize, kind);
            }
        });
    }

    /** The class a typeinfo names, or null if the name does not demangle to one. */
    private Namespace classOf(long info) throws Exception {
        Long at = pointer(info + pointerSize);
        if (at == null) return null;
        StringBuilder name = new StringBuilder();
        try {
            for (long i = at; name.length() < 4096; i++) {
                int c = memory.getByte(address(i));
                if (c == 0) break;
                boolean allowed = c > 0 && (Character.isLetterOrDigit(c) || "_.$*".indexOf(c) >= 0);
                if (!allowed) return null;
                name.append((char) c);
            }
        } catch (MemoryAccessException | ghidra.program.model.address.AddressOutOfBoundsException e) {
            return null;
        }
        // GCC marks names that are only unique within one file.
        if (name.length() > 0 && name.charAt(0) == '*') name.deleteCharAt(0);
        if (name.length() < 2) return null;
        DemangledObject demangled = demangle("_ZTI" + name);
        if (demangled == null || demangled.getNamespace() == null) return null;
        Namespace scope = DemangledObject.createNamespace(program, demangled.getNamespace(), null, false);
        if (scope == null || scope.isGlobal() || scope instanceof Library
                || scope instanceof Function) return null;
        if (scope instanceof GhidraClass) return scope;
        return NamespaceUtils.convertNamespaceToClass(scope);
    }

    /** Asks for the GNU demangler by name, since Ghidra has none for GCC names in a PE file. */
    private DemangledObject demangle(String mangled) {
        try {
            return new GnuDemangler().demangle(mangled);
        } catch (Exception e) {
            return null;
        }
    }

    /** The functions of an Itanium vtable, which has no length of its own. */
    private List<Address> slots(long table, Map<Long, Model> infos) {
        List<Address> out = new ArrayList<>();
        for (int i = 0; i < MAX_SLOTS; i++) {
            long at = table + (long) i * pointerSize;
            Long target = pointer(at);
            Long next = pointer(at + pointerSize);
            // The next table starts with an offset, which can be zero, and a typeinfo.
            if (target == null || (next != null && infos.containsKey(next))) break;
            if (isCode(target)) {
                out.add(address(target));
            } else if (isExternal(target) || (target == 0 && next != null && isCode(next))) {
                out.add(null);
            } else {
                break;
            }
        }
        return out;
    }

    private boolean isExternal(long at) {
        try {
            MemoryBlock block = memory.getBlock(address(at));
            return block != null && block.getName().equals(MemoryBlock.EXTERNAL_BLOCK_NAME);
        } catch (Exception e) {
            return false;
        }
    }

    private void definePointer(Address at) {
        Data data = program.getListing().getDataAt(at);
        if (data != null && data.isDefined()) {
            if (!Undefined.isUndefined(data.getDataType())) return;
            program.getListing().clearCodeUnits(at, data.getMaxAddress(), false);
        }
        try {
            script.createData(at, new PointerDataType(types));
        } catch (Exception e) {
            // Something else is defined over it, which says as much as a pointer would.
        }
    }

    /** The class and every base known by name. */
    private Set<Model> lineage(Model model) {
        Set<Model> known = lineages.get(model);
        if (known != null) return known;
        Set<Model> out = new HashSet<>();
        Deque<Model> todo = new ArrayDeque<>(List.of(model));
        while (!todo.isEmpty()) {
            Model next = todo.pop();
            if (!out.add(next)) continue;
            for (Base base : next.bases) todo.push(base.model);
        }
        lineages.put(model, out);
        return out;
    }

    /**
     * Whether every object that contains a `model` has this sub-object at this offset. A
     * virtual base moves with the class of the whole object.
     */
    private boolean isFixed(Model model, int offset) {
        if (offset == 0) return true;
        for (Base base : model.bases) {
            if (!base.virtual && offset >= base.offset && base.model.tables.containsKey(offset - base.offset)
                    && isFixed(base.model, offset - base.offset)) return true;
        }
        return false;
    }

    // ---- Names ----

    /** ELF and MinGW code that only a vtable refers to has not been disassembled yet. */
    private void createMissingMethods() throws Exception {
        int created = 0;
        FunctionManager functions = program.getFunctionManager();
        for (Table table : tables.values()) {
            for (Address target : table.targets) {
                if (target == null || functions.getFunctionContaining(target) != null) continue;
                if (program.getListing().getInstructionAt(target) == null) {
                    new DisassembleCommand(target, null, true).applyTo(program, monitor);
                }
                if (program.getListing().getInstructionAt(target) != null
                        && script.createFunction(target, null) != null) created++;
            }
        }
        // Settles their signatures before this script builds on them.
        if (created > 0) script.analyzeChanges(program);
    }

    /** Statically built objects start with a pointer to their table. */
    private void labelObjects() throws Exception {
        Map<Long, Table> found = new TreeMap<>();
        eachWord((at, value) -> {
            Table table = tables.get(value);
            if (table != null) found.put(at, table);
        });
        for (Map.Entry<Long, Table> entry : found.entrySet()) {
            Address at = address(entry.getKey());
            definePointer(at);
            objects.put(entry.getKey(), entry.getValue());
            Data holder = program.getListing().getDataAt(at);
            Symbol label = symbols.getPrimarySymbol(at);
            if (holder == null || !holder.isPointer()
                    || (label != null && label.getSource() != SourceType.DEFAULT)) continue;
            script.createLabel(at, "PTR_" + entry.getValue().owner.scope.getName() + "_vftable_" + at,
                true, SourceType.ANALYSIS);
        }
    }

    /** The slot of the one class that introduced or overrode the method, or null. */
    private Slot owningSlot(Set<Slot> slots) {
        Slot found = null;
        for (Slot candidate : slots) {
            boolean owns = !candidate.owner.ambiguous;
            for (Slot other : slots) {
                // Unrelated classes sharing one function are linker folding, not inheritance.
                owns &= other.index == candidate.index && lineage(other.owner).contains(candidate.owner);
            }
            if (!owns) continue;
            if (found != null) return null;
            found = candidate;
        }
        return found;
    }

    private boolean calledDirectly(Address entry) {
        for (Reference r : program.getReferenceManager().getReferencesTo(entry)) {
            RefType type = r.getReferenceType();
            // Analysis guesses the targets of computed calls, so those prove nothing.
            if (type.isCall() && !type.isComputed() && !type.isOverride()) return true;
        }
        return false;
    }

    private int nameMethods() throws Exception {
        Map<Address, Set<Slot>> uses = new TreeMap<>();
        for (Table table : tables.values()) {
            for (int i = 0; i < table.targets.size(); i++) {
                if (table.targets.get(i) == null) continue;
                uses.computeIfAbsent(table.targets.get(i), k -> new LinkedHashSet<>())
                    .add(new Slot(table.owner, table.offset, i));
            }
        }
        Map<Function, Slot> owned = new LinkedHashMap<>();
        Map<Slot, Integer> claims = new HashMap<>();
        for (Map.Entry<Address, Set<Slot>> use : uses.entrySet()) {
            Function f = program.getFunctionManager().getFunctionAt(use.getKey());
            if (f == null || f.isThunk()) continue;
            Slot slot = owningSlot(use.getValue());
            if (slot == null) continue;
            if (f.getBody().getNumAddresses() < FOLDABLE_BYTES && calledDirectly(use.getKey())) continue;
            owned.put(f, slot);
            claims.merge(slot, 1, Integer::sum);
        }
        int count = 0;
        for (Map.Entry<Function, Slot> entry : owned.entrySet()) {
            Function f = entry.getKey();
            Slot slot = entry.getValue();
            if (claims.get(slot) != 1) continue;
            if (f.getSymbol().getSource() == SourceType.DEFAULT) {
                f.getSymbol().setNameAndNamespace(slot.name(), slot.owner.scope, SourceType.ANALYSIS);
                count++;
            } else if (!f.getParentNamespace().getName(true).equals(slot.owner.scope.getName(true))
                    && !demangleInto(f, slot.owner)) {
                continue;
            }
            methods.put(f, slot);
        }
        return count;
    }

    /** Ghidra leaves GCC names in Windows programs mangled. The table proves the class. */
    private boolean demangleInto(Function f, Model owner) throws Exception {
        String mangled = f.getName();
        if (!owner.itanium || !mangled.startsWith("_Z") || !f.getParentNamespace().isGlobal()) return false;
        DemangledObject d = demangle(mangled);
        if (d == null || d.getNamespace() == null
                || !d.getNamespace().getNamespaceString().equals(owner.scope.getName(true))) return false;
        f.getSymbol().setNameAndNamespace(d.getName(), owner.scope, f.getSymbol().getSource());
        script.createLabel(f.getEntryPoint(), mangled, false, SourceType.IMPORTED);
        return true;
    }

    // ---- `this` ----

    private <R> List<R> decompile(Collection<Function> functions, Reader<R> reader) throws Exception {
        List<R> out = new ArrayList<>();
        List<Function> all = new ArrayList<>(functions);
        DecompilerCallback<R> callback = new DecompilerCallback<R>(program, this::configure) {
            @Override
            public R process(DecompileResults results, TaskMonitor m) throws Exception {
                HighFunction high = results == null ? null : results.getHighFunction();
                return high == null ? null : reader.read(results.getFunction(), high);
            }
        };
        callback.setTimeout(30);
        try {
            for (int i = 0; i < all.size(); i += CHUNK) {
                monitor.checkCancelled();
                if (System.nanoTime() > deadline) {
                    script.println("class recovery ran out of time; " + (all.size() - i)
                        + " functions keep what they have");
                    break;
                }
                for (R result : ParallelDecompiler.decompileFunctions(callback,
                        all.subList(i, Math.min(all.size(), i + CHUNK)), monitor)) {
                    if (result != null) out.add(result);
                }
            }
        } finally {
            callback.dispose();
        }
        return out;
    }

    private void configure(DecompInterface decompiler) {
        DecompileOptions options = new DecompileOptions();
        options.grabFromProgram(program);
        decompiler.setOptions(options);
        decompiler.toggleCCode(false);
        decompiler.toggleSyntaxTree(true);
        decompiler.setSimplificationStyle("decompile");
    }

    /** The values a function starts with in this storage and goes on to use. */
    private static List<Varnode> inputs(HighFunction high, Address start, int size) {
        List<Varnode> out = new ArrayList<>();
        for (int i = 0; i < size; i++) {
            Iterator<VarnodeAST> all = high.getVarnodes(start.add(i));
            while (all.hasNext()) {
                Varnode v = all.next();
                if (v.isInput() && v.getDescendants().hasNext()) out.add(v);
            }
        }
        return out;
    }

    private List<Varnode> thisInputs(HighFunction high) {
        return inputs(high, thisStorage.getMinAddress(), pointerSize);
    }

    private static boolean isCopy(PcodeOp op) {
        return op.getOpcode() == PcodeOp.COPY || op.getOpcode() == PcodeOp.CAST;
    }

    /**
     * Whether a function may return the address of an object the caller made room for. The
     * Itanium ABI passes that address before `this`, and the function must hand it back.
     */
    private boolean returnsObject(Function f, HighFunction high) {
        VariableStorage result = resultStorage(f);
        if (!thisStorage.isRegisterStorage() || result == null || !result.isRegisterStorage()) return false;
        if (result.getMinAddress().equals(thisStorage.getMinAddress())) {
            // A method that returns nothing leaves `this` there. AArch64 has a register of its
            // own for returned objects; elsewhere only reading the object shows it is one.
            return !program.getLanguage().getProcessor().toString().equals("AARCH64") && !readsThis(high);
        }
        return returnsFirst(f, high, false);
    }

    private VariableStorage resultStorage(Function f) {
        PrototypeModel model = f.getCallingConvention();
        if (model == null) model = program.getCompilerSpec().getDefaultCallingConvention();
        return model.getReturnLocation(new PointerDataType(types), program);
    }

    /**
     * Whether one, or every, return gives back what the function got where `this` belongs. The
     * decompiler often drops that value, so this also follows the register through the
     * instructions, in address order.
     */
    private boolean returnsFirst(Function f, HighFunction high, boolean always) {
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        int returns = 0;
        int same = 0;
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.RETURN) continue;
            returns++;
            Place value = op.getNumInputs() < 2 ? null : trace(op.getInput(1));
            if (value != null && value.offset == 0 && isFirstArgument(value.root)) same++;
        }
        if (same > 0 && (!always || same == returns)) return true;
        VariableStorage result = resultStorage(f);
        if (!thisStorage.isRegisterStorage() || result == null || !result.isRegisterStorage()) return false;
        int kept = 0;
        int lost = 0;        Set<Object> holders = new HashSet<>();
        holders.add(thisStorage.getMinAddress());
        for (Instruction i : program.getListing().getInstructions(f.getBody(), true)) {
            if (i.getFlowType().isTerminal()) {
                if (holders.contains(result.getMinAddress())) kept++;
                else lost++;
            }
            if (i.getFlowType().isCall()) holders.remove(result.getMinAddress());
            Set<Object> written = new HashSet<>();
            Set<Object> copied = new HashSet<>();
            Map<Address, Boolean> moved = new HashMap<>();
            for (PcodeOp op : i.getPcode()) {
                Varnode out = op.getOutput();
                Varnode from = op.getNumInputs() > 0 ? op.getInput(op.getNumInputs() - 1) : null;
                boolean carries = from != null && from.getSize() == pointerSize
                    && (moved.getOrDefault(from.getAddress(), false)
                        || (from.isRegister() && holders.contains(from.getAddress())));
                if (op.getOpcode() == PcodeOp.STORE && i.getNumOperands() > 0) {
                    // A spill: the operand text is the same where it is read back.
                    (carries ? copied : written).add(i.getDefaultOperandRepresentation(0));
                } else if (out != null) {
                    boolean copy = op.getOpcode() == PcodeOp.COPY && carries;
                    if (op.getOpcode() == PcodeOp.LOAD && i.getNumOperands() > 1) {
                        copy = holders.contains(i.getDefaultOperandRepresentation(1));
                    }
                    moved.put(out.getAddress(), copy);
                    if (out.isRegister()) (copy ? copied : written).add(out.getAddress());
                }
            }
            holders.removeAll(written);
            holders.addAll(copied);
        }
        return kept > 0 && (!always || lost == 0);
    }

    private boolean readsThis(HighFunction high) {
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            Place from = op.getOpcode() == PcodeOp.LOAD ? trace(op.getInput(1)) : null;
            if (from != null && isFirstArgument(from.root)) return true;
        }
        return false;
    }

    /** Whether a function overwrites the start of its first argument with anything but a table. */
    private boolean overwritesTable(HighFunction high, int offset) {
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.STORE) continue;
            Place to = trace(op.getInput(1));
            if (to == null || to.offset != 0 || !isFirstArgument(to.root)) continue;
            Place stored = trace(op.getInput(2));
            if (stored == null || stored.root != null || !tables.containsKey(stored.offset)) return true;
        }
        return false;
    }

    private boolean isFirstArgument(Varnode v) {
        return v != null && v.isInput() && v.getSize() == pointerSize
            && v.getAddress().equals(thisStorage.getMinAddress());
    }

    private Place trace(Varnode v) {
        Place place = traceThroughCalls(v);
        return place == null || place.through.isEmpty() ? place : null;
    }

    /** Follows copies and constant steps back to where a value comes from. */
    private Place traceThroughCalls(Varnode v) {
        long offset = 0;
        List<Function> through = new ArrayList<>();
        for (int i = 0; i < 64; i++) {
            if (v.isConstant()) return new Place(null, mask(v.getOffset() + offset), through);
            PcodeOp def = v.getDef();
            if (def == null) return v.isInput() ? new Place(v, signed(offset), through) : null;
            if (def.getOpcode() == PcodeOp.CALL && def.getNumInputs() > 1) {
                through.add(program.getFunctionManager().getFunctionAt(def.getInput(0).getAddress()));
                v = def.getInput(1);
                continue;
            }
            if (!isCopy(def)) {
                Long step = step(def);
                if (step == null) return null;
                offset += step;
            }
            v = def.getInput(0);
        }
        return null;
    }

    private long mask(long value) {
        return pointerSize == 8 ? value : value & 0xffffffffL;
    }

    /** The first class to declare the slot. Every override of it is called the same way. */
    private Slot root(Slot slot) {
        for (Base base : slot.owner.bases) {
            Table table = base.virtual ? null : base.model.tables.get(slot.offset - base.offset);
            if (table != null && slot.index < table.targets.size()) {
                return root(new Slot(base.model, slot.offset - base.offset, slot.index));
            }
        }
        return slot;
    }

    private void typeMethods() throws Exception {
        List<Function> undecided = new ArrayList<>();
        ghidra.program.model.address.AddressSet unsigned = new ghidra.program.model.address.AddressSet();
        for (Function f : new ArrayList<>(methods.keySet())) {
            Slot slot = methods.get(f);
            SourceType source = f.getSignatureSource();
            if (source != SourceType.DEFAULT && source != SourceType.ANALYSIS) continue;
            if (!isFixed(slot.owner, slot.offset)) continue;
            if (source == SourceType.DEFAULT) unsigned.add(f.getEntryPoint());
            // On 64-bit Windows the ABI alone places `this`.
            if (thiscall && !x86_32 && !slot.owner.itanium && source == SourceType.ANALYSIS) {
                typeThis(f, slot);
            } else {
                undecided.add(f);
            }
        }
        // What Ghidra does by itself only for small Windows programs. It goes from callees to
        // callers, so a method that passes its arguments on is known to take them.
        if (!unsigned.isEmpty()) {
            new DecompilerParameterIdCmd("Methods", unsigned, SourceType.ANALYSIS, true, false, 30)
                .applyTo(program, monitor);
        }
        List<Object[]> all = decompile(undecided, this::callingFacts);
        for (Object[] facts : all) {
            if (facts[1] == Boolean.TRUE) called.add(root(methods.get((Function) facts[0])));
        }
        for (Object[] facts : all) {
            Function f = (Function) facts[0];
            Slot slot = methods.get(f);
            // Overriding a method does not change how it is called, so one proof does for all.
            boolean proven = facts[1] == Boolean.TRUE || (facts[1] == null && called.contains(root(slot)));
            if (!proven) {
                forgetThis(f, slot);
                continue;
            }
            if (f.getSignatureSource() == SourceType.DEFAULT) {
                HighFunctionDBUtil.commitParamsToDatabase((HighFunction) facts[2], true,
                    HighFunctionDBUtil.ReturnCommitOption.COMMIT_NO_VOID, SourceType.ANALYSIS);
            }
            typeThis(f, slot);
        }
    }

    /** Whether a method takes `this` where the ABI says: yes, no, or null for no evidence. */
    private Object[] callingFacts(Function f, HighFunction high) {
        Slot slot = methods.get(f);
        Boolean proven = true;
        if (x86_32 && thiscall) {
            // A virtual method can still be __stdcall (COM) or __cdecl (variadic). Reading ECX,
            // and not EDX, before writing it is what sets __thiscall apart.
            Register edx = program.getRegister("EDX");
            if (!inputs(high, edx.getAddress(), 4).isEmpty()) proven = false;
            else if (thisInputs(high).isEmpty()) proven = null;
        } else if (x86_32) {
            int purge = f.getStackPurgeSize();
            proven = purge == 0 || purge == Function.UNKNOWN_STACK_DEPTH_CHANGE;
        }
        // The Itanium ABI passes the address of a returned object before `this`, and such a
        // function returns that address. So can a method that returns `*this`.
        if (slot.owner.itanium && returnsObject(f, high)) proven = false;
        // An object starts with the pointer to its table, which only (de)construction sets.
        if (overwritesTable(high, slot.offset)) proven = false;
        return new Object[] { f, proven, high };
    }
    /** Analysis can guess __thiscall, and in a class that alone would type `this` as the class. */
    private void forgetThis(Function f, Slot slot) throws Exception {
        if (f.getParameterCount() == 0 || !f.getParameter(0).isAutoParameter()) return;
        if (slot.offset == 0 && !slot.owner.itanium) return;
        List<Parameter> rest = known(f);
        if (rest != null) update(f, Undefined.getUndefinedDataType(pointerSize), "param_1", rest);
    }

    /** The parameters after `this`, or null if Ghidra does not know where one of them is. */
    private List<Parameter> known(Function f) {
        List<Parameter> out = new ArrayList<>();
        for (Parameter p : f.getParameters()) {
            if (p.isAutoParameter() || p.getVariableStorage().intersects(thisStorage)) continue;
            if (p.getVariableStorage().getVarnodeCount() == 0) return null;
            out.add(p);
        }
        return out;
    }

    private void typeThis(Function f, Slot slot) throws Exception {
        List<Parameter> rest = known(f);
        if (rest == null) return;
        Parameter[] all = f.getParameters();
        // Windows x64 gives parameters registers by position, so another first parameter
        // where `this` belongs contradicts it.
        if (thiscall && !x86_32 && all.length > 0
                && (rest.size() == all.length || all[0].getLength() != pointerSize)) return;
        if (!thiscall || slot.offset != 0) {
            Structure struct = struct(slot.owner);
            if (struct == null) return;
            DataType type = slot.offset == 0 ? new PointerDataType(struct, types)
                // A table at an offset passes a pointer into the object, not to its start.
                : new PointerTypedef(slot.owner.scope.getName() + "_ptr_" + hex(slot.offset), struct,
                    -1, types, slot.offset);
            update(f, type, slot.offset == 0 ? "this" : "base_" + hex(slot.offset), rest);
        } else {
            List<Variable> formal = new ArrayList<>();
            int stack = 4;
            for (Parameter p : rest) {
                if (x86_32) {
                    if (!p.isStackVariable()) return;
                    // An argument nothing reads still moves the ones after it.
                    for (; stack < p.getStackOffset(); stack += 4) {
                        formal.add(new ParameterImpl(null, Undefined4DataType.dataType, program));
                    }
                    stack += (p.getLength() + 3) / 4 * 4;
                }
                // Default names count positions, and `this` does not take one.
                formal.add(new ParameterImpl(null, p.getDataType(), program));
            }
            f.updateFunction("__thiscall", f.getReturn(), formal,
                Function.FunctionUpdateType.DYNAMIC_STORAGE_FORMAL_PARAMS, true, f.getSignatureSource());
        }
        typed.add(f);
    }

    /** Sets the first parameter explicitly, leaving every other one where it is. */
    private void update(Function f, DataType first, String name, List<Parameter> rest) throws Exception {
        List<Variable> params = new ArrayList<>();
        VariableStorage storage = new VariableStorage(program, thisStorage.getVarnodes());
        params.add(new ParameterImpl(name, first, storage, program));
        for (Parameter p : rest) {
            VariableStorage where = new VariableStorage(program, p.getVariableStorage().getVarnodes());
            params.add(new ParameterImpl(null, p.getDataType(), where, program));
        }
        f.updateFunction(f.getCallingConventionName(), f.getReturn(), params,
            Function.FunctionUpdateType.CUSTOM_STORAGE, true, SourceType.ANALYSIS);
    }

    // ---- Fields ----

    /** The structure Ghidra uses for `this` in a class, unless someone else described it. */
    private Structure struct(Model model) {
        if (model.struct == null && !model.ambiguous) {
            Structure s = VariableUtilities.findOrCreateClassStruct((GhidraClass) model.scope, types);
            if (s != null) model.struct = (Structure) types.addDataType(s, DataTypeConflictHandler.KEEP_HANDLER);
        }
        return model.struct;
    }

    private static boolean isOurs(Structure s) {
        return s.isNotYetDefined() || s.isZeroLength() || s.getNumDefinedComponents() == 0
            || OURS.equals(s.getDescription());
    }

    private void collectFields() throws Exception {
        for (Object[] found : decompile(typed, this::accesses)) {
            Slot slot = methods.get((Function) found[0]);
            @SuppressWarnings("unchecked")
            Map<Integer, List<DataType>> uses = (Map<Integer, List<DataType>>) found[1];
            for (Map.Entry<Integer, List<DataType>> use : uses.entrySet()) {
                int offset = use.getKey() + slot.offset;
                if (offset < 0 || offset > MAX_OBJECT) continue;
                slot.owner.uses.computeIfAbsent(offset, k -> new ArrayList<>()).addAll(use.getValue());
            }
        }
    }

    /** Loads and stores at constant offsets from `this`. */
    private Object[] accesses(Function f, HighFunction high) {
        Map<Integer, List<DataType>> out = new TreeMap<>();
        Map<Varnode, Long> offsets = new HashMap<>();
        Deque<Varnode> todo = new ArrayDeque<>();
        for (Varnode v : thisInputs(high)) {
            if (v.getSize() != pointerSize) continue;
            offsets.put(v, 0L);
            todo.add(v);
        }
        while (!todo.isEmpty()) {
            Varnode v = todo.pop();
            long offset = offsets.get(v);
            Iterator<PcodeOp> uses = v.getDescendants();
            while (uses.hasNext()) {
                PcodeOp op = uses.next();
                Long next = null;
                switch (op.getOpcode()) {
                    case PcodeOp.LOAD:
                        note(out, offset, DecompilerUtils.getDataTypeTraceForward(op.getOutput()),
                            op.getOutput().getSize());
                        break;
                    case PcodeOp.STORE:
                        if (op.getInput(1) == v) {
                            note(out, offset, DecompilerUtils.getDataTypeTraceBackward(op.getInput(2)),
                                op.getInput(2).getSize());
                        }
                        break;
                    case PcodeOp.COPY:
                    case PcodeOp.CAST:
                        next = offset;
                        break;
                    case PcodeOp.MULTIEQUAL:
                        // Only when every path brings the same pointer.
                        next = offset;
                        for (Varnode in : op.getInputs()) {
                            if (in != op.getOutput() && !Objects.equals(offsets.get(in), offset)) next = null;
                        }
                        break;
                    default:
                        Long step = op.getInput(0) == v ? step(op) : null;
                        if (step != null) next = offset + step;
                }
                if (next != null && op.getOutput() != null && offsets.putIfAbsent(op.getOutput(), next) == null) {
                    todo.add(op.getOutput());
                }
            }
        }
        return new Object[] { f, out };
    }

    /** What an operation adds to its first input, if that is a constant. */
    private static Long step(PcodeOp op) {
        switch (op.getOpcode()) {
            case PcodeOp.INT_ADD:
            case PcodeOp.PTRSUB:
                return op.getInput(1).isConstant() ? extended(op.getInput(1)) : null;
            case PcodeOp.PTRADD:
                return op.getInput(1).isConstant() && op.getInput(2).isConstant()
                    ? Long.valueOf(extended(op.getInput(1)) * op.getInput(2).getOffset()) : null;
            default:
                return null;
        }
    }

    private static long extended(Varnode constant) {
        int unused = 64 - 8 * Math.min(constant.getSize(), 8);
        return constant.getOffset() << unused >> unused;
    }

    private static void note(Map<Integer, List<DataType>> out, long offset, DataType type, int size) {
        if (offset < -MAX_OBJECT || offset > MAX_OBJECT || size < 1 || size > 8) return;
        DataType plain = type != null && type.getLength() == size && isPlain(type) ? type
            : Undefined.getUndefinedDataType(size);
        out.computeIfAbsent((int) offset, k -> new ArrayList<>()).add(plain);
    }

    /** Types worth giving a field: scalars, and pointers to them or to a named type. */
    private static boolean isPlain(DataType type) {
        if (type instanceof Pointer) {
            DataType to = ((Pointer) type).getDataType();
            return to == null || to instanceof Structure || to instanceof VoidDataType
                || to == DataType.DEFAULT || isPlain(to);
        }
        return type instanceof AbstractIntegerDataType || type instanceof AbstractFloatDataType
            || type instanceof BooleanDataType || type instanceof Undefined;
    }

    /** One type for all accesses of one size, or an undefined type if they disagree. */
    private DataType merge(List<DataType> all, int size) {
        DataType best = null;
        for (DataType next : all) {
            if (next.getLength() != size || next instanceof Undefined) continue;
            if (best == null || best.isEquivalent(next)) {
                best = next;
            } else if (best instanceof Pointer && next instanceof Pointer) {
                best = new PointerDataType(VoidDataType.dataType, types);
            } else if (best instanceof AbstractIntegerDataType && next instanceof AbstractIntegerDataType) {
                // They differ in sign, or in how a character is spelled.
                best = AbstractIntegerDataType.getSignedDataType(size, types);
            } else {
                return Undefined.getUndefinedDataType(size);
            }
        }
        return best == null ? Undefined.getUndefinedDataType(size) : best;
    }

    /** The offset of every field known in a class, its non-virtual bases included. */
    private Map<Integer, List<DataType>> allUses(Model model, Set<Model> path) {
        Map<Integer, List<DataType>> out = new TreeMap<>();
        if (!path.add(model)) return out;
        model.uses.forEach((offset, list) -> out.computeIfAbsent(offset, k -> new ArrayList<>()).addAll(list));
        for (Base base : model.bases) {
            if (base.virtual || base.offset < 0) continue;
            allUses(base.model, path).forEach((offset, list) ->
                out.computeIfAbsent(offset + base.offset, k -> new ArrayList<>()).addAll(list));
        }
        path.remove(model);
        return out;
    }

    private TreeMap<Integer, Field> layout(Model model) throws Exception {
        TreeMap<Integer, Field> out = new TreeMap<>();
        for (Table table : model.tables.values()) {
            if (!isFixed(model, table.offset)) continue;
            String name = "vftable" + (table.offset == 0 ? "" : "_" + hex(table.offset));
            out.put(table.offset, new Field(new PointerDataType(tableType(table), types), name));
        }
        TreeMap<Integer, Integer> sizes = new TreeMap<>();
        Map<Integer, List<DataType>> uses = allUses(model, new HashSet<>());
        uses.forEach((offset, list) -> {
            for (DataType t : list) sizes.merge(offset, t.getLength(), Math::max);
        });
        for (Map.Entry<Integer, Integer> use : sizes.entrySet()) {
            int offset = use.getKey();
            int size = use.getValue();
            // A wide access over separate fields is a merged copy of them; where narrow
            // ones start inside it, they are the fields.
            boolean covers = !sizes.subMap(offset + 1, offset + size).isEmpty();
            if (covers) {
                int inner = sizes.higherKey(offset);
                int narrow = 0;
                for (DataType t : uses.get(offset)) {
                    if (offset + t.getLength() <= inner) narrow = Math.max(narrow, t.getLength());
                }
                size = narrow;
            }
            if (size == 0) continue;
            Map.Entry<Integer, Field> before = out.floorEntry(offset);
            if (before != null && before.getValue().end(before.getKey()) > offset) continue;
            Integer after = out.higherKey(offset);
            if (after != null && offset + size > after) continue;
            out.put(offset, new Field(merge(uses.get(offset), size), "field_" + hex(offset)));
        }
        return out;
    }

    private CategoryPath category(Model model) {
        return new CategoryPath(struct(model).getCategoryPath(), model.scope.getName());
    }

    /** The table as a structure of function pointers, one for each slot. */
    private Structure tableType(Table table) throws Exception {
        String name = table.owner.scope.getName() + "_vftable"
            + (table.offset == 0 ? "" : "_" + hex(table.offset));
        StructureDataType out = new StructureDataType(category(table.owner), name, 0, types);
        out.setDescription(OURS);
        Set<String> used = new HashSet<>();
        for (int i = 0; i < table.targets.size(); i++) {
            Address target = table.targets.get(i);
            Function f = target == null ? null : program.getFunctionManager().getFunctionAt(target);
            String slot = "vfunc_" + i;
            if (f != null && f.getSymbol().getSource() != SourceType.DEFAULT
                    && f.getSymbol().getSource() != SourceType.ANALYSIS && used.add(f.getName())) {
                slot = f.getName();
            }
            out.add(slotType(table, i), pointerSize, slot, null);
        }
        return (Structure) types.addDataType(out, DataTypeConflictHandler.REPLACE_HANDLER);
    }

    /**
     * 32-bit Windows code passes `this` in ECX, which the decompiler overlooks in an indirect
     * call unless the pointer has a prototype. Elsewhere it finds the arguments by itself, and
     * better than from the one implementation that happens to be in the slot.
     */
    private DataType slotType(Table table, int index) throws Exception {
        Slot root = root(new Slot(table.owner, table.offset, index));
        Function known = implementations.get(root);
        Structure self = struct(table.owner);
        if (!x86_32 || !thiscall || known == null || self == null) {
            return new PointerDataType(VoidDataType.dataType, types);
        }
        FunctionDefinitionDataType type = new FunctionDefinitionDataType(category(table.owner),
            table.owner.scope.getName() + "_vfunc_" + index
                + (table.offset == 0 ? "" : "_at_" + hex(table.offset)), types);
        List<ParameterDefinition> params = new ArrayList<>();
        params.add(new ParameterDefinitionImpl("this", table.offset == 0
            ? new PointerDataType(self, types) : new PointerDataType(VoidDataType.dataType, types), null));
        for (Parameter p : known(known)) {
            params.add(new ParameterDefinitionImpl(null, p.getDataType(), null));
        }
        type.setArguments(params.toArray(new ParameterDefinition[0]));
        type.setCallingConvention("__thiscall");
        type.setReturnType(returns.getOrDefault(root, Undefined4DataType.dataType));
        return new PointerDataType(types.addDataType(type, DataTypeConflictHandler.REPLACE_HANDLER), types);
    }

    /** For each slot, a method that shows its arguments and what the overrides return. */
    private void collectImplementations() {
        for (Function f : typed) {
            Slot root = root(methods.get(f));
            implementations.putIfAbsent(root, f);
            DataType type = f.getReturnType();
            // Unsettled returns stay EAX: reading it is harmless, and `void` would hide a result.
            if (type instanceof VoidDataType || type instanceof Undefined || type == DataType.DEFAULT) continue;
            DataType other = returns.putIfAbsent(root, type);
            if (other != null && !other.isEquivalent(type)) returns.put(root, Undefined4DataType.dataType);
        }
    }
    private int createTypes() throws Exception {
        collectImplementations();
        int count = 0;
        for (Model model : models.values()) {
            monitor.checkCancelled();
            if (model.ambiguous) continue;
            Structure struct = struct(model);
            if (struct == null || !isOurs(struct)) continue;
            TreeMap<Integer, Field> layout = layout(model);
            if (layout.isEmpty()) continue;
            int size = layout.lastEntry().getValue().end(layout.lastKey());
            struct.deleteAll();
            struct.setPackingEnabled(false);
            struct.growStructure(size);
            struct.setDescription(OURS);
            for (Map.Entry<Integer, Field> field : layout.entrySet()) {
                struct.replaceAtOffset(field.getKey(), field.getValue().type,
                    field.getValue().type.getLength(), field.getValue().name, null);
                if (field.getValue().name.startsWith("field_")) count++;
            }
        }
        return count;
    }

    // ---- Virtual calls ----

    /** Functions with an instruction that refers to the address. */
    private void addUsers(Address to, Set<Function> out) {
        for (Reference r : program.getReferenceManager().getReferencesTo(to)) {
            Function f = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
            if (f != null && !f.isThunk()) out.add(f);
        }
    }

    /**
     * Objects that start-up code builds hold no pointer in the image. Their constructors store
     * one, directly or in a call that passes the address of the object.
     */
    private void findBuiltObjects() throws Exception {
        Set<Function> next = new LinkedHashSet<>();
        for (long table : tables.keySet()) addUsers(address(table), next);
        for (int round = 0; round < 3 && !next.isEmpty(); round++) {
            for (Writes w : decompile(next, this::writes)) writes.put(w.function, w);
            boolean changed = true;
            while (changed) {
                changed = false;
                for (Writes w : writes.values()) changed |= follow(w);
            }
            next = new LinkedHashSet<>();
            for (Writes w : writes.values()) {
                if (!w.throughParameter.isEmpty()) addUsers(w.function.getEntryPoint(), next);
            }
            next.removeAll(writes.keySet());
        }
        objects.keySet().removeIf(this::hasOtherWriter);
        Map<Long, Set<Table>> built = new TreeMap<>();
        for (Writes w : writes.values()) {
            w.global.forEach((at, set) -> built.computeIfAbsent(at, k -> new LinkedHashSet<>()).addAll(set));
        }
        Set<Long> unclear = unclearObjects();
        for (Map.Entry<Long, Set<Table>> entry : built.entrySet()) {
            Set<Table> all = entry.getValue();
            Table initial = objects.remove(entry.getKey());
            if (initial != null) all.add(initial);
            Table last = mostDerived(all);
            if (last != null && !unclear.contains(entry.getKey()) && !hasOtherWriter(entry.getKey())) {
                objects.put(entry.getKey(), last);
            }
        }
    }

    private Writes writes(Function f, HighFunction high) {
        Writes out = new Writes();
        out.function = f;
        out.returnsFirst = returnsFirst(f, high, true);
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            Varnode to = op.getOutput();
            if (op.getOpcode() == PcodeOp.STORE) {
                Table table = tableAt(op.getInput(2));
                if (table != null) out.stored.add(new Object[] { table, traceThroughCalls(op.getInput(1)) });
            } else if (op.getOpcode() == PcodeOp.COPY && to.isAddress()) {
                Table table = tableAt(op.getInput(0));
                if (table != null) add(out.global, value(to.getAddress()), table);
            } else if (op.getOpcode() == PcodeOp.CALL && op.getNumInputs() > 1) {
                Function callee = program.getFunctionManager().getFunctionAt(op.getInput(0).getAddress());
                Place place = callee == null ? null : traceThroughCalls(op.getInput(1));
                if (place != null) out.passed.add(new Object[] { callee, place });
            }
        }
        return out;
    }

    private Table tableAt(Varnode v) {
        Place value = trace(v);
        return value == null || value.root != null ? null : tables.get(value.offset);
    }

    private static <K> boolean add(Map<K, Set<Table>> to, K at, Table table) {
        return to.computeIfAbsent(at, k -> new LinkedHashSet<>()).add(table);
    }

    /** Whether every call a place came through is known to return its first argument. */
    private boolean holds(Place place) {
        for (Function f : place.through) {
            Writes callee = writes.get(f);
            if (callee == null || !callee.returnsFirst) return false;
        }
        return true;
    }

    private boolean store(Writes w, Place place, long offset, Table table) {
        if (place == null || !holds(place)) return false;
        long at = place.offset + offset;
        if (place.root == null) return add(w.global, mask(at), table);
        return isFirstArgument(place.root) && Math.abs(at) <= MAX_OBJECT
            && add(w.throughParameter, (int) at, table);
    }

    /** Adds the tables a function stores, and those the constructors it calls store for it. */
    private boolean follow(Writes w) {
        boolean changed = false;
        for (Object[] store : w.stored) changed |= store(w, (Place) store[1], 0, (Table) store[0]);
        for (Object[] call : w.passed) {
            Writes callee = writes.get((Function) call[0]);
            if (callee == null || callee == w) continue;
            for (Map.Entry<Integer, Set<Table>> entry : callee.throughParameter.entrySet()) {
                for (Table table : entry.getValue()) {
                    changed |= store(w, (Place) call[1], entry.getKey(), table);
                }
            }
        }
        return changed;
    }

    /** Whether the function, or one it hands an object to, stores a table who knows where. */
    private boolean isUnclear(Writes w, Set<Writes> path) {
        if (w == null || !path.add(w)) return false;
        for (Object[] store : w.stored) {
            Place place = (Place) store[1];
            if (place == null || !holds(place)) return true;
        }
        for (Object[] call : w.passed) {
            Place place = (Place) call[1];
            if (isFirstArgument(place.root) && isUnclear(writes.get((Function) call[0]), path)) return true;
        }
        return false;
    }

    /** The fixed objects that a function with an unplaced store may have changed. */
    private Set<Long> unclearObjects() {
        Set<Long> out = new HashSet<>();
        for (Writes w : writes.values()) {
            if (isUnclear(w, new HashSet<>())) out.addAll(w.global.keySet());
            for (Object[] call : w.passed) {
                Place place = (Place) call[1];
                Writes callee = writes.get((Function) call[0]);
                if (place.root != null || callee == null || !isUnclear(callee, new HashSet<>())) continue;
                for (int offset : callee.throughParameter.keySet()) out.add(mask(place.offset + offset));
            }
        }
        return out;
    }
    /** A constructor stores the tables of the bases first, so the most derived one stays. */
    private Table mostDerived(Set<Table> all) {
        Table found = null;
        for (Table candidate : all) {
            boolean derived = true;
            for (Table other : all) derived &= lineage(candidate.owner).contains(other.owner);
            if (!derived) continue;
            if (found != null) return null;
            found = candidate;
        }
        return found;
    }

    private boolean hasOtherWriter(long object) {
        for (Reference r : program.getReferenceManager().getReferencesTo(address(object))) {
            if (!r.getReferenceType().isWrite()) continue;
            Function f = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
            Writes known = f == null ? null : writes.get(f);
            if (known == null || !known.global.containsKey(object)) return true;
        }
        return false;
    }

    /** Points each virtual call at its method where the object can only have one class. */
    private int resolveCalls() throws Exception {
        for (Map.Entry<Long, Table> entry : tables.entrySet()) {
            starts.putIfAbsent(entry.getValue(), entry.getKey());
        }
        Set<Function> users = new LinkedHashSet<>();
        for (long object : objects.keySet()) addUsers(address(object), users);
        int count = 0;
        for (Map<Address, Function> calls : decompile(users, this::provenCalls)) {
            for (Map.Entry<Address, Function> call : calls.entrySet()) {
                Instruction from = program.getListing().getInstructionAt(call.getKey());
                if (from == null) continue;
                if (from.getFlowType().isJump()) from.setFlowOverride(FlowOverride.CALL_RETURN);
                ReferenceManager references = program.getReferenceManager();
                Reference r = references.addMemoryReference(call.getKey(), call.getValue().getEntryPoint(),
                    RefType.CALL_OVERRIDE_UNCONDITIONAL, SourceType.ANALYSIS, Reference.MNEMONIC);
                references.setPrimary(r, true);
                count++;
            }
        }
        return count;
    }

    private Map<Address, Function> provenCalls(Function f, HighFunction high) {
        Map<Address, Function> out = new TreeMap<>();
        // While a function builds an object, the object changes class.
        Writes own = writes.get(f);
        Set<Long> changing = own == null ? Set.of() : own.global.keySet();
        Iterator<PcodeOpAST> ops = high.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.CALLIND) continue;
            Set<Long> targets = values(op.getInput(0), changing, new HashSet<>());
            if (targets == null || targets.size() != 1) continue;
            long target = targets.iterator().next();
            Function method = isCode(target) ? program.getFunctionManager().getFunctionAt(address(target)) : null;
            if (method != null) out.put(op.getSeqnum().getTarget(), method);
        }
        return out;
    }

    /** Every value a varnode can have, or null when that is not known. */
    private Set<Long> values(Varnode v, Set<Long> changing, Set<Varnode> path) {
        if (v.isConstant()) return Set.of(mask(v.getOffset()));
        PcodeOp def = v.getDef();
        boolean copied = def != null && isCopy(def);
        if (v.isAddress() && !copied) return contents(Set.of(value(v.getAddress())), changing);
        if (def == null) return null;
        // Around a loop a value adds nothing to itself.
        if (!path.add(v)) return Set.of();
        try {
            if (copied) return values(def.getInput(0), changing, path);
            if (def.getOpcode() == PcodeOp.LOAD) {
                return contents(values(def.getInput(1), changing, path), changing);
            }
            Set<Long> out = new HashSet<>();
            if (def.getOpcode() == PcodeOp.MULTIEQUAL) {
                for (Varnode in : def.getInputs()) {
                    Set<Long> some = values(in, changing, path);
                    if (some == null) return null;
                    out.addAll(some);
                }
                return out.size() > 64 ? null : out;
            }
            Long step = step(def);
            Set<Long> from = step == null ? null : values(def.getInput(0), changing, path);
            if (from == null) return null;
            for (long value : from) out.add(mask(value + step));
            return out;
        } finally {
            path.remove(v);
        }
    }

    /** What a pointer-sized load from any of these addresses gives. */
    private Set<Long> contents(Set<Long> addresses, Set<Long> changing) {
        if (addresses == null) return null;
        Set<Long> out = new HashSet<>();
        for (long at : addresses) {
            Table object = changing.contains(at) ? null : objects.get(at);
            if (object != null) {
                out.add(starts.get(object));
                continue;
            }
            MemoryBlock block = null;
            try {
                block = memory.getBlock(address(at));
            } catch (Exception e) {
                // Not an address.
            }
            // Relocated tables are only written while the program is loaded.
            Map.Entry<Long, Table> table = ((TreeMap<Long, Table>) tables).floorEntry(at);
            boolean inTable = table != null
                && at < table.getKey() + (long) table.getValue().targets.size() * pointerSize;
            Long value = block != null && (inTable || !block.isWrite()) ? pointer(at) : null;
            if (value == null) return null;
            out.add(value);
        }
        return out;
    }
}