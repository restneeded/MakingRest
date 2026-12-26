// Reads what programs built on the Source engine say about themselves: the names, types and
// offsets of class members in the tables for networking and prediction, the names of the
// interfaces kept in globals, whose methods `SourceInterfaces.java` knows, and the names of
// console variables and commands. `CppClasses.java` and `ExportFunctions.java` use it.
//
// The engine finds members by these tables while it runs, so their offsets are right. What has
// to be proven is whose they are: only a table that a virtual method of a class returns counts.
import ghidra.program.model.address.Address;
import ghidra.program.model.address.AddressSet;
import ghidra.program.model.data.*;
import ghidra.program.model.listing.*;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.pcode.*;
import ghidra.program.model.symbol.*;
import java.util.*;
import java.util.regex.Pattern;

class SourceEngine {
    /** Time for each step, apart from that of the class recovery. */
    private static final long BUDGET_NANOS = 60_000_000_000L;
    private static final int MAX_ITEMS = 2048;
    private static final int MAX_DEPTH = 8;
    /** The first entry of every table of networked members, by a macro of the engine. */
    private static final String FIRST_ENTRY = "should_never_see_this";
    private static final Pattern MEMBER = Pattern.compile("[A-Za-z_]\\w*(\\[\\d{1,4}\\])?");
    /** Interfaces carry their version: `VEngineClient015`. */
    private static final Pattern INTERFACE = Pattern.compile("[A-Za-z]\\w{3,60}\\d{3}");
    /** What the console calls a variable or command: `cl_drawhud`, `+attack`. */
    private static final Pattern CONSOLE_NAME = Pattern.compile("[+-]?[A-Za-z_][\\w.-]{0,79}");
    /** A result or parameter in the kinds of `SourceInterfaces.Method`. */
    private static final Pattern KIND = Pattern.compile("S\\d+|.");
    private static final CategoryPath CATEGORY = new CategoryPath("/SourceEngine");

    // Kinds of networked members, as the engine numbers them.
    private static final int FLOAT = 1;
    private static final int VECTOR = 2;
    private static final int STRING = 4;
    private static final int TABLE = 6;

    // Kinds and flags in the descriptions for prediction and saving.
    private static final int EMBEDDED = 10;
    private static final int IS_INPUT = 0x8;
    private static final int IS_FUNCTION_TABLE = 0x20;
    private static final int IS_POINTER = 0x40;

    /** A member as the program describes it. */
    static class Member {
        final String name;
        /** The type of each element, or null when only the size is known. */
        final DataType type;
        final int count;
        /** The size of all elements together. */
        int size;
        /** What is described of an object inside the object, by offset from its start. */
        final Map<Integer, Member> inner = new TreeMap<>();
        /** Whether the size is only that of the space there is until the next member. */
        boolean isOpen;
        Member(String name, DataType type, int size, int count) {
            this.name = name;
            this.type = type;
            this.size = size;
            this.count = count;
        }
        /** A member of which only the name and the space for it are known. */
        static Member upTo(String name, int size) {
            Member out = new Member(name, null, size, 1);
            out.isOpen = true;
            return out;
        }
    }

    /** Is told each value a function stores in a global. */
    private interface Stores {
        void at(long global, Varnode value);
    }

    /** One networked member, or a table of them inside the object. */
    private static class Entry {
        String name;
        int kind;
        long offset;
        long size;
        long count = 1;
        /** The kind of the elements of an array. */
        int element;
        /** The table of a `TABLE` whose members are in the object itself, or 0. */
        long table;
    }

    /** What a function stores in the object it gets first: a parameter, or a constant. */
    private static class Fill {
        final boolean parameter;
        final long value;
        Fill(boolean parameter, long value) {
            this.parameter = parameter;
            this.value = value;
        }
        boolean is(int index) {
            return parameter && value == index;
        }
    }

    /** A direct call, with the arguments that are constants. */
    private static class Call {
        Function callee;
        final List<Long> args = new ArrayList<>();
        Long arg(int index) {
            return index < args.size() ? args.get(index) : null;
        }
    }

    private final CppClasses classes;
    private final Program program;
    private final int pointerSize;

    SourceEngine(CppClasses classes) {
        this.classes = classes;
        program = classes.program;
        pointerSize = classes.pointerSize;
    }

    /** Finds the members of classes, and returns how many it found. */
    int findMembers() throws Exception {
        if (!classes.isWindows()) return 0;
        return readSchema() + findTables();
    }

    /** What Source 2 has instead of those tables. */
    private int readSchema() throws Exception {
        if (!SourceInterfaces.isSource2(versions())) return 0;
        int count = 0;
        for (Map.Entry<CppClasses.Model, Map<Integer, Member>> one : new SourceSchema(classes).read().entrySet()) {
            one.getValue().forEach((offset, member) -> add(one.getKey().members, offset, member));
            count += one.getKey().members.size();
        }
        return count;
    }

    private int findTables() throws Exception {
        Map<Long, CppClasses.Model> returned = classes.returnedGlobals();
        if (returned.isEmpty()) return 0;
        return classes.apart(BUDGET_NANOS, () -> {
            Map<Long, List<Entry>> tables = readTables();
            Map<Long, CppClasses.Model> described = new TreeMap<>();
            Map<Long, CppClasses.Model> networked = new TreeMap<>();
            returned.forEach((at, owner) -> {
                String name = text(pointer(at + 2L * pointerSize));
                if (name == null) return;
                // Both kinds have a name in third place. That of a networked class goes on
                // with its table.
                Long table = pointer(at + 3L * pointerSize);
                if (table != null && tables.containsKey(table)) networked.put(table, owner);
                else if (name.equals(owner.scope.getName())) described.put(at, owner);
            });
            // The descriptions know types too, so they go first.
            readDescriptions(described);
            networked.forEach((table, owner) -> addEntries(owner.members, tables, table, 0));
            int count = 0;
            Set<CppClasses.Model> owners = Collections.newSetFromMap(new IdentityHashMap<>());
            owners.addAll(described.values());
            owners.addAll(networked.values());
            for (CppClasses.Model owner : owners) {
                joinElements(owner.members);
                count += count(owner.members);
            }
            return count;
        });
    }

    private Long pointer(long at) {
        return classes.pointer(at);
    }

    private int integer(long at) {
        Integer value = classes.integer(at);
        return value == null ? 0 : value;
    }

    /** The text at an address, if it could be a name. */
    private String text(Long at) {
        if (at == null || at == 0) return null;
        StringBuilder out = new StringBuilder();
        try {
            for (long i = at; out.length() < 128; i++) {
                int c = program.getMemory().getByte(classes.address(i));
                if (c == 0) return out.length() == 0 ? null : out.toString();
                if (c < 0x20 || c > 0x7e) return null;
                out.append((char) c);
            }
        } catch (Exception e) {
            // It is no address.
        }
        return null;
    }

    private static int count(Map<Integer, Member> members) {
        int count = 0;
        for (Member member : members.values()) count += member.inner.isEmpty() ? 1 : count(member.inner);
        return count;
    }

    private static void add(Map<Integer, Member> to, long offset, Member member) {
        if (offset < 0 || offset + member.size > CppClasses.MAX_OBJECT || member.size <= 0
                || !MEMBER.matcher(member.name).matches()) return;
        Member known = to.putIfAbsent((int) offset, member);
        if (known == null || known.inner.isEmpty() || !known.name.equals(member.name)) return;
        // Both kinds of tables can describe an object, each a part of it.
        member.inner.forEach(known.inner::putIfAbsent);
        known.size = Math.max(known.size, member.size);
    }

    /** Adds an object inside the object, of the size known or that of what is described. */
    private static void addObject(Map<Integer, Member> to, long offset, String name, int size,
            Map<Integer, Member> inner) {
        int end = size;
        for (Map.Entry<Integer, Member> one : inner.entrySet()) {
            end = Math.max(end, one.getKey() + one.getValue().size);
        }
        Member member = new Member(name, null, end, 1);
        member.inner.putAll(inner);
        if (!inner.isEmpty()) add(to, offset, member);
    }

    /** Makes one array of the elements that are described one by one, as `m_vecVelocity[0]`. */
    private static void joinElements(Map<Integer, Member> members) {
        for (Map.Entry<Integer, Member> one : new ArrayList<>(members.entrySet())) {
            Member first = one.getValue();
            joinElements(first.inner);
            if (!first.name.endsWith("[0]") || first.count != 1) continue;
            String name = first.name.substring(0, first.name.length() - 3);
            int start = one.getKey();
            int count = 1;
            for (;; count++) {
                Member next = members.get(start + count * first.size);
                if (next == null || !next.name.equals(name + "[" + count + "]") || next.size != first.size
                        || next.count != 1 || !Objects.equals(next.type, first.type)) break;
            }
            for (int i = 1; i < count; i++) members.remove(start + i * first.size);
            members.put(start, new Member(name, first.type, first.size * count, count));
        }
    }

    private DataType structure(String name, String... fields) {
        StructureDataType out = new StructureDataType(CATEGORY, name, 0, classes.types);
        for (String field : fields) out.add(FloatDataType.dataType, field, null);
        return classes.types.addDataType(out, DataTypeConflictHandler.KEEP_HANDLER);
    }

    private DataType vector() {
        return structure("Vector", "x", "y", "z");
    }

    // ---- Descriptions for prediction and saving ----

    /** The items of a description and their number, by the address of the description. */
    private Map<Long, long[]> findItems(Set<Long> maps) throws Exception {
        Map<Long, long[]> out = new TreeMap<>();
        Set<Long> wanted = new HashSet<>();
        Set<Function> writers = new LinkedHashSet<>();
        for (long map : maps) {
            Long items = pointer(map);
            if (items != null && items != 0) {
                out.put(map, new long[] { items, integer(map + pointerSize) });
                continue;
            }
            // Start-up code fills these in.
            for (long at : new long[] { map, map + pointerSize }) {
                wanted.add(at);
                writers.addAll(writers(at));
            }
        }
        Map<Long, Set<Long>> stored = new HashMap<>();
        for (Map<Long, Set<Long>> some : classes.decompile(writers, (f, high) -> {
            Map<Long, Set<Long>> found = new HashMap<>();
            eachStore(high, (at, value) -> {
                if (wanted.contains(at)) found.computeIfAbsent(at, k -> new HashSet<>()).add(constant(value));
            });
            return found;
        })) {
            some.forEach((at, values) -> stored.computeIfAbsent(at, k -> new HashSet<>()).addAll(values));
        }
        for (long map : maps) {
            Set<Long> items = stored.getOrDefault(map, Set.of());
            Set<Long> counts = stored.getOrDefault(map + pointerSize, Set.of());
            if (items.size() != 1 || counts.size() != 1) continue;
            Long first = items.iterator().next();
            Long count = counts.iterator().next();
            if (first != null && count != null) out.put(map, new long[] { first, count & 0xffffffffL });
        }
        return out;
    }

    private void readDescriptions(Map<Long, CppClasses.Model> described) throws Exception {
        Map<Long, long[]> items = new HashMap<>();
        Set<Long> open = new TreeSet<>(described.keySet());
        Set<Long> seen = new HashSet<>();
        // Those of members that are objects have descriptions of their own.
        for (int depth = 0; depth < MAX_DEPTH && !open.isEmpty(); depth++) {
            seen.addAll(open);
            Map<Long, long[]> found = findItems(open);
            items.putAll(found);
            open = new TreeSet<>();
            for (long[] list : found.values()) {
                for (int i = 0; i < Math.min(list[1], MAX_ITEMS); i++) {
                    Long inner = pointer(item(list, i) + (pointerSize == 8 ? 0x38 : 0x20));
                    if (inner != null && inner != 0 && !seen.contains(inner)) open.add(inner);
                }
            }
        }
        described.forEach((map, owner) -> addItems(owner.members, items, map, 0));
    }

    private long item(long[] list, int index) {
        return list[0] + (long) index * (pointerSize == 8 ? 0x58 : 0x34);
    }

    private void addItems(Map<Integer, Member> to, Map<Long, long[]> items, long map, int depth) {
        long[] list = items.get(map);
        if (list == null || depth > MAX_DEPTH) return;
        for (int i = 0; i < Math.min(list[1], MAX_ITEMS); i++) {
            long at = item(list, i);
            int kind = integer(at);
            String name = text(pointer(at + pointerSize));
            int offset = integer(at + 2L * pointerSize);
            int packed = integer(at + 2L * pointerSize + 8);
            int count = packed & 0xffff;
            int flags = packed >>> 16;
            if (name == null || kind == 0 || (flags & (IS_INPUT | IS_FUNCTION_TABLE)) != 0) continue;
            Long inner = pointer(at + (pointerSize == 8 ? 0x38 : 0x20));
            int size = integer(at + (pointerSize == 8 ? 0x40 : 0x24));
            if ((flags & IS_POINTER) != 0) {
                add(to, offset, new Member(name, new PointerDataType(VoidDataType.dataType, classes.types),
                    pointerSize, 1));
            } else if (kind == EMBEDDED && inner != null && inner != 0) {
                Map<Integer, Member> members = new TreeMap<>();
                addItems(members, items, inner, depth + 1);
                if (count == 1) addObject(to, offset, name, size, members);
            } else if (count > 0 && size > 0 && size % count == 0) {
                DataType one = itemType(kind);
                // A kind this version of the engine numbers differently has another size.
                boolean fits = one != null && one.getLength() == size / count;
                add(to, offset, new Member(name, fits ? one : null, size, count));
            }
        }
    }

    private DataType itemType(int kind) {
        switch (kind) {
            case 1:
            case 16:
                return FloatDataType.dataType;
            case 2:
            case 18:
            case 19:
                return new PointerDataType(CharDataType.dataType, classes.types);
            case 3:
            case 15:
                return vector();
            case 4:
                return structure("Quaternion", "x", "y", "z", "w");
            case 5:
            case 17:
                return IntegerDataType.dataType;
            case 6:
                return BooleanDataType.dataType;
            case 7:
                return ShortDataType.dataType;
            case 8:
                return CharDataType.dataType;
            case 13:
                // A number for an entity, not a pointer to it.
                return classes.types.addDataType(new TypedefDataType(CATEGORY, "EHANDLE",
                    UnsignedIntegerDataType.dataType, classes.types), DataTypeConflictHandler.KEEP_HANDLER);
            default:
                return null;
        }
    }

    // ---- Tables of networked members ----

    /** The tables that start-up code fills in, one call for each member, by address. */
    private Map<Long, List<Entry>> readTables() throws Exception {
        Set<Function> builders = new LinkedHashSet<>();
        for (long at : findText(FIRST_ENTRY)) builders.addAll(users(at));
        if (builders.isEmpty()) return Map.of();
        Set<Function> called = new LinkedHashSet<>();
        for (Function f : builders) {
            for (Instruction i : program.getListing().getInstructions(f.getBody(), true)) {
                Function callee = i.getFlowType().isCall() ? classes.calledBy(i) : null;
                if (callee != null && !callee.isExternal()) called.add(callee);
            }
        }
        // Without prototypes the arguments on the stack are only a guess.
        classes.commitPrototypes(called);
        Map<Function, Map<Long, Fill>> fills = new HashMap<>();
        for (Object[] one : classes.decompile(called, (f, high) -> new Object[] { f, fills(f, high) })) {
            @SuppressWarnings("unchecked")
            Map<Long, Fill> found = (Map<Long, Fill>) one[1];
            fills.put((Function) one[0], found);
        }
        List<List<Call>> all = classes.decompile(builders, (f, high) -> calls(high));
        Set<Long> inside = findSameObject(all, fills);
        Map<Long, List<Entry>> out = new TreeMap<>();
        for (List<Call> calls : all) {
            Call table = null;
            int tables = 0;
            for (Call call : calls) {
                if (!isTable(fills.get(call.callee))) continue;
                table = call;
                tables++;
            }
            if (tables != 1 || table.arg(0) == null || table.arg(1) == null || table.arg(2) == null) continue;
            long first = table.arg(1);
            long end = first + Math.min(table.arg(2) & 0xffffffffL, MAX_ITEMS) * (pointerSize == 8 ? 0x60 : 0x3c);
            List<Entry> entries = new ArrayList<>();
            Entry before = null;
            for (Call call : calls) {
                Map<Long, Fill> fill = fills.get(call.callee);
                Entry entry = isEntry(fill) ? entry(call, fill, inside) : null;
                if (entry == null) continue;
                // The element of an array is described first, on the stack, and copied from there.
                if (entry.kind == TABLE && entry.table == 0 && before != null
                        && before.offset == entry.offset && before.size == entry.size) entry.element = before.kind;
                before = entry;
                if (call.arg(0) != null && call.arg(0) >= first && call.arg(0) < end) entries.add(entry);
            }
            out.put(table.arg(0), entries);
        }
        return out;
    }

    private long offsetAt() {
        return pointerSize == 8 ? 0x48 : 0x2c;
    }

    private long tableAt() {
        return pointerSize == 8 ? 0x40 : 0x28;
    }

    /** Whether a function makes the description of a member: name, kind, and offset. */
    private boolean isEntry(Map<Long, Fill> fill) {
        if (fill == null || !fill.containsKey(0L) || !fill.containsKey(offsetAt())) return false;
        Fill kind = fill.get((long) pointerSize);
        return fill.get(0L).is(1) && fill.get(offsetAt()).is(2) && kind != null && !kind.parameter;
    }

    /** Whether a function makes a table: its entries, their number, and its name. */
    private boolean isTable(Map<Long, Fill> fill) {
        if (fill == null) return false;
        for (int i = 0; i < 3; i++) {
            Fill one = fill.get((long) (i == 2 ? 3 : i) * pointerSize);
            if (one == null || !one.is(i + 1)) return false;
        }
        return true;
    }

    private Entry entry(Call call, Map<Long, Fill> fill, Set<Long> inside) {
        Entry out = new Entry();
        out.name = text(call.arg(1));
        out.kind = (int) fill.get((long) pointerSize).value;
        Long offset = call.arg(2);
        if (out.name == null || offset == null) return null;
        out.offset = (int) (long) offset;
        Fill table = fill.get(tableAt());
        if (out.kind == TABLE && table != null && table.parameter) {
            Long at = call.arg((int) table.value);
            Long proxy = call.arg((int) table.value + 1);
            // Others can lead to an object somewhere else.
            if (at == null || proxy == null || !inside.contains(proxy)) return null;
            out.table = at;
            return out;
        }
        Long size = call.arg(3);
        if (size == null) return null;
        out.size = (int) (long) size;
        if (out.kind == TABLE) {
            // An array: how many elements there are follows the size of one.
            if (call.arg(4) == null) return null;
            out.count = (int) (long) call.arg(4);
        }
        return out;
    }

    /** The functions handed over with tables that show their members are in the same object. */
    private Set<Long> findSameObject(List<List<Call>> all, Map<Function, Map<Long, Fill>> fills)
            throws Exception {
        Set<Function> proxies = new LinkedHashSet<>();
        for (List<Call> calls : all) {
            for (Call call : calls) {
                Map<Long, Fill> fill = fills.get(call.callee);
                Fill table = isEntry(fill) ? fill.get(tableAt()) : null;
                Long proxy = table == null || !table.parameter ? null : call.arg((int) table.value + 1);
                // Only the tables refer to them, so analysis leaves them without a function.
                Function f = proxy == null ? null : classes.functionAt(proxy);
                if (f != null) proxies.add(f);
            }
        }
        classes.commitPrototypes(proxies);
        Set<Long> out = new HashSet<>();
        // They get the entry, where to put the object, and the object.
        for (Long same : classes.decompile(proxies, (f, high) -> {
            int stores = 0;
            boolean same = true;
            for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
                PcodeOp op = ops.next();
                if (op.getOpcode() == PcodeOp.CALL || op.getOpcode() == PcodeOp.CALLIND) return null;
                if (op.getOpcode() != PcodeOp.STORE) continue;
                stores++;
                same &= Integer.valueOf(1).equals(parameter(f, classes.trace(op.getInput(1))))
                    && Integer.valueOf(2).equals(parameter(f, classes.trace(op.getInput(2))));
            }
            return stores == 1 && same ? CppClasses.value(f.getEntryPoint()) : null;
        })) out.add(same);
        return out;
    }

    private void addEntries(Map<Integer, Member> to, Map<Long, List<Entry>> tables, long table, int depth) {
        if (depth > MAX_DEPTH) return;
        for (Entry entry : tables.getOrDefault(table, List.of())) {
            if (entry.kind == TABLE && entry.table != 0) {
                // The class of a base says itself what it has.
                if (entry.name.equals("baseclass")) continue;
                // At offset zero it only groups members of the same class.
                Map<Integer, Member> members = entry.offset == 0 ? to : new TreeMap<>();
                addEntries(members, tables, entry.table, depth + 1);
                if (members != to) addObject(to, entry.offset, entry.name, 0, members);
                continue;
            }
            if (entry.size <= 0 || entry.size > 0x10000 || entry.count < 1 || entry.count > MAX_ITEMS) continue;
            int size = (int) entry.size;
            int count = (int) entry.count;
            int kind = entry.kind == TABLE ? entry.element : entry.kind;
            DataType type = kind == FLOAT && size == 4 ? FloatDataType.dataType
                : kind == VECTOR && size == 12 ? vector() : null;
            if (kind == STRING && count == 1) {
                type = CharDataType.dataType;
                count = size;
                size = 1;
            }
            add(to, entry.offset, new Member(entry.name, type, size * count, count));
        }
    }

    // ---- Reading code ----

    private Map<Long, Fill> fills(Function f, HighFunction high) {
        Map<Long, Fill> out = new HashMap<>();
        Set<Long> unclear = new HashSet<>();
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.STORE) continue;
            CppClasses.Place to = classes.trace(op.getInput(1));
            if (to == null || to.root == null
                    || !Integer.valueOf(0).equals(parameter(f, new CppClasses.Place(to.root, 0)))) continue;
            CppClasses.Place value = classes.trace(op.getInput(2));
            Integer index = parameter(f, value);
            Fill fill = value == null ? null : value.root == null ? new Fill(false, value.offset)
                : index == null ? null : new Fill(true, index);
            Fill other = fill == null ? null : out.putIfAbsent(to.offset, fill);
            if (fill == null || (other != null
                    && (other.parameter != fill.parameter || other.value != fill.value))) unclear.add(to.offset);
        }
        out.keySet().removeAll(unclear);
        return out;
    }

    /** Which parameter a value is, or null. */
    private static Integer parameter(Function f, CppClasses.Place value) {
        if (value == null || value.root == null || value.offset != 0) return null;
        Parameter[] all = f.getParameters();
        for (int i = 0; i < all.length; i++) {
            VariableStorage at = all[i].getVariableStorage();
            if (at.getVarnodeCount() == 1 && at.getMinAddress().equals(value.root.getAddress())) return i;
        }
        return null;
    }

    private Long constant(Varnode v) {
        CppClasses.Place value = v == null ? null : classes.trace(v);
        return value == null || value.root != null ? null : value.offset;
    }

    private List<Call> calls(HighFunction high) {
        List<Call> out = new ArrayList<>();
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.CALL) continue;
            Call call = new Call();
            call.callee = program.getFunctionManager().getFunctionAt(op.getInput(0).getAddress());
            if (call.callee != null && call.callee.isThunk()) call.callee = call.callee.getThunkedFunction(true);
            for (int i = 1; i < op.getNumInputs(); i++) call.args.add(constant(op.getInput(i)));
            out.add(call);
        }
        return out;
    }

    /**
     * Goes through what a function stores in globals. The decompiler can leave out the store
     * itself: the value then arrives where paths meet, or at a call that may change the global.
     */
    private void eachStore(HighFunction high, Stores visit) {
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            Varnode out = op.getOutput();
            if (op.getOpcode() == PcodeOp.STORE) {
                Long at = constant(op.getInput(1));
                if (at != null) visit.at(at, op.getInput(2));
            } else if (out != null && out.isAddress()) {
                long at = CppClasses.value(out.getAddress());
                int code = op.getOpcode();
                int values = code == PcodeOp.MULTIEQUAL ? op.getNumInputs()
                    : code == PcodeOp.INDIRECT || code == PcodeOp.COPY ? 1 : 0;
                if (values == 0) visit.at(at, out);
                for (int i = 0; i < values; i++) {
                    // From the global itself nothing new comes.
                    if (!op.getInput(i).getAddress().equals(out.getAddress())) visit.at(at, op.getInput(i));
                }
            }
        }
    }

    private Set<Function> users(long at) {
        Set<Function> out = new LinkedHashSet<>();
        for (Reference r : program.getReferenceManager().getReferencesTo(classes.address(at))) {
            Function f = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
            if (f != null && !f.isThunk()) out.add(f);
        }
        return out;
    }

    private Set<Function> writers(long at) {
        Set<Function> out = new LinkedHashSet<>();
        for (Reference r : program.getReferenceManager().getReferencesTo(classes.address(at))) {
            Function f = r.getReferenceType().isWrite()
                ? program.getFunctionManager().getFunctionContaining(r.getFromAddress()) : null;
            if (f != null) out.add(f);
        }
        return out;
    }

    private List<Long> findText(String text) throws Exception {
        List<Long> out = new ArrayList<>();
        byte[] bytes = (text + "\0").getBytes("US-ASCII");
        Address at = program.getMemory().getMinAddress();
        while (at != null) {
            at = program.getMemory().findBytes(at, bytes, null, true, classes.monitor());
            if (at == null) break;
            out.add(CppClasses.value(at));
            at = at.next();
        }
        return out;
    }

    /** Gives a global a type, unless what is there is more than a guess at a single value. */
    private boolean place(Address at, DataType type) {
        try {
            Address end = at.addNoWrap(type.getLength() - 1);
            if (!program.getMemory().contains(at, end)) return false;
            Listing listing = program.getListing();
            Data over = listing.getDefinedDataContaining(at);
            if (over != null && !over.getMinAddress().equals(at)) return false;
            for (Data data : listing.getDefinedData(new AddressSet(at, end), true)) {
                DataType old = data.getDataType();
                boolean guess = old instanceof Undefined || old instanceof Pointer
                    || old instanceof AbstractIntegerDataType || old instanceof AbstractFloatDataType;
                if (!guess || data.getMaxAddress().compareTo(end) > 0) return false;
            }
            for (Symbol name : program.getSymbolTable().getSymbolIterator(at.next(), true)) {
                if (name.getAddress().compareTo(end) > 0) break;
                if (name.getSource() != SourceType.DEFAULT) return false;
            }
            listing.clearCodeUnits(at, end, false);
            listing.createData(at, type);
            return true;
        } catch (Exception e) {
            // The name is worth having without it.
            return false;
        }
    }

    private boolean isUnnamed(Address at) {
        Symbol known = program.getSymbolTable().getPrimarySymbol(at);
        return known == null || known.getSource() == SourceType.DEFAULT;
    }

    // ---- Interfaces ----

    /** Names globals after the interface that is stored there, and returns how many it named. */
    int nameInterfaces() throws Exception {
        if (!classes.isWindows()) return 0;
        Map<Long, String> names = names();
        Set<Function> askers = new LinkedHashSet<>();
        for (long at : names.keySet()) askers.addAll(users(at));
        return classes.apart(BUDGET_NANOS, () -> {
            Map<Long, Set<String>> listed = listed(names);
            return askers.isEmpty() && listed.isEmpty() ? 0
                : nameInterfaces(askers, new HashSet<>(names.values()), listed);
        });
    }

    /** The text in the program that could be the name of an interface, by address. */
    private Map<Long, String> names() {
        Map<Long, String> out = new TreeMap<>();
        for (Data data : program.getListing().getDefinedData(true)) {
            if (!data.hasStringValue() || !(data.getValue() instanceof String)) continue;
            String text = (String) data.getValue();
            if (INTERFACE.matcher(text).matches()) out.put(CppClasses.value(data.getAddress()), text);
        }
        return out;
    }

    private Set<String> versions() {
        return new HashSet<>(names().values());
    }

    /**
     * The globals in a list of names, each with the place for the interface. Source 2 has one
     * that a loop goes through, asking for each name and storing what it gets.
     */
    private Map<Long, Set<String>> listed(Map<Long, String> names) throws Exception {
        Map<Long, long[]> pairs = new TreeMap<>();
        long[] before = new long[2];
        classes.eachWord((at, value) -> {
            // An interface can be new to analysis, but in a list it stands between others.
            if (before[0] == at - pointerSize && isData(value) && at % pointerSize == 0) {
                String name = names.containsKey(before[1]) ? names.get(before[1]) : text(before[1]);
                if (name != null && INTERFACE.matcher(name).matches()) pairs.put(before[0], new long[] { before[1], value });
            }
            before[0] = at;
            before[1] = value;
        });
        Map<Long, Set<String>> out = new TreeMap<>();
        long end = 0;
        for (long start : pairs.keySet()) {
            // Another list can end right where this one starts, so it starts where code reads it.
            if (start < end) continue;
            Set<Function> readers = new LinkedHashSet<>(users(start));
            readers.addAll(users(start + pointerSize));
            if (readers.isEmpty() || !pairs.containsKey(start + 2L * pointerSize)
                    || classes.decompile(readers, (f, high) -> asksForList(high) ? f : null).isEmpty()) continue;
            for (end = start; pairs.containsKey(end); end += 2L * pointerSize) {
                long[] pair = pairs.get(end);
                // Only what the program goes on to use needs a name.
                if (users(pair[1]).isEmpty()) continue;
                out.computeIfAbsent(pair[1], k -> new TreeSet<>()).add(text(pair[0]));
            }
        }
        return out;
    }

    /** Whether a function asks for a name it reads, and stores what it gets where it reads to. */
    private boolean asksForList(HighFunction high) {
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.STORE || loaded(op.getInput(1)) == null) continue;
            PcodeOp call = op.getInput(2).getDef();
            for (int i = 0; i < 16 && call != null && CppClasses.isCopy(call); i++) call = call.getInput(0).getDef();
            if (call != null && call.getOpcode() == PcodeOp.CALLIND && call.getNumInputs() > 1
                    && loaded(call.getInput(1)) != null) return true;
        }
        return false;
    }

    private int nameInterfaces(Set<Function> askers, Set<String> versions, Map<Long, Set<String>> listed)
            throws Exception {
        Map<Long, Set<String>> found = new TreeMap<>(listed);
        collect(classes.decompile(askers, (f, high) -> interfaces(high)), found);
        found.values().removeIf(names -> names.stream().allMatch(String::isEmpty));
        // Whoever else writes there may put something different.
        Set<Function> others = new LinkedHashSet<>();
        Set<Long> unseen = new HashSet<>();
        for (long at : found.keySet()) {
            for (Reference r : program.getReferenceManager().getReferencesTo(classes.address(at))) {
                if (!r.getReferenceType().isWrite()) continue;
                Function f = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
                if (f == null) unseen.add(at);
                else if (!askers.contains(f)) others.add(f);
            }
        }
        collect(classes.decompile(others, (f, high) -> interfaces(high)), found);
        if (classes.isLate()) return 0;
        Map<String, Integer> holders = new HashMap<>();
        found.entrySet().removeIf(one -> one.getValue().size() != 1 || one.getValue().contains("")
            || unseen.contains(one.getKey()));
        SourceInterfaces known = new SourceInterfaces(pointerSize);
        Set<String> branches = known.branchesWith(versions);
        Map<String, Structure> types = new HashMap<>();
        for (Set<String> names : found.values()) {
            String name = names.iterator().next();
            if (holders.merge(name, 1, Integer::sum) > 1) continue;
            SourceInterfaces.Interface methods = known.find(name, branches);
            if (methods != null) types.put(name, interfaceType(name, methods));
        }
        int count = 0;
        int typed = 0;
        for (Map.Entry<Long, Set<String>> one : found.entrySet()) {
            Address at = classes.address(one.getKey());
            String name = one.getValue().iterator().next();
            Structure type = types.get(name);
            if (type != null && place(at, new PointerDataType(type, classes.types))) typed++;
            if (!isUnnamed(at)) continue;
            // Several parts of a program can each keep their own.
            classes.label(at, "g_" + name + (holders.get(name) == 1 ? "" : "_" + at));
            count++;
        }
        classes.print("typed " + typed + " interface globals"
            + (branches.isEmpty() ? "" : " as in " + String.join(", ", branches)));
        return count;
    }

    private static void collect(List<Map<Long, Set<String>>> some, Map<Long, Set<String>> into) {
        for (Map<Long, Set<String>> one : some) {
            one.forEach((at, names) -> into.computeIfAbsent(at, k -> new TreeSet<>()).addAll(names));
        }
    }

    /**
     * What a function stores in globals: the name of an interface, or an empty one for anything
     * else. Null counts as nothing, as that is what a global holds before and after its use.
     */
    private Map<Long, Set<String>> interfaces(HighFunction high) {
        Map<Long, Set<String>> out = new HashMap<>();
        // Globals that got the same value, which is first read from one of them.
        Map<Long, Set<Long>> same = new HashMap<>();
        eachStore(high, (at, value) -> {
            if (!isData(at)) return;
            Set<String> names = out.computeIfAbsent(at, k -> new TreeSet<>());
            if (value.getSize() == pointerSize) {
                sources(value, names, same.computeIfAbsent(at, k -> new TreeSet<>()), new HashSet<>());
            } else {
                names.add("");
            }
        });
        // What was read from another global is what that one holds.
        for (boolean changed = true; changed;) {
            changed = false;
            for (Map.Entry<Long, Set<Long>> one : same.entrySet()) {
                for (long other : one.getValue()) {
                    if (other == one.getKey()) continue;
                    changed |= out.get(one.getKey()).addAll(out.getOrDefault(other, Set.of("")));
                }
            }
        }
        out.values().removeIf(Set::isEmpty);
        return out;
    }

    /**
     * Where a value can come from: the names of interfaces, or an empty one for anything else,
     * and the globals it was read from. Loops ask until they have an answer.
     */
    private void sources(Varnode v, Set<String> names, Set<Long> globals, Set<Varnode> seen) {
        if (!seen.add(v) || seen.size() > 64) {
            if (seen.size() > 64) names.add("");
            return;
        }
        PcodeOp op = v.getDef();
        if (Long.valueOf(0).equals(constant(v))) return;
        if (v.isAddress() && (op == null || op.getOpcode() == PcodeOp.INDIRECT)) {
            globals.add(CppClasses.value(v.getAddress()));
            return;
        }
        if (op != null && CppClasses.isCopy(op)) {
            sources(op.getInput(0), names, globals, seen);
        } else if (op != null && op.getOpcode() == PcodeOp.MULTIEQUAL) {
            for (Varnode in : op.getInputs()) sources(in, names, globals, seen);
        } else {
            String name = asked(v);
            names.add(name == null ? "" : name);
        }
    }

    private boolean isData(long at) {
        MemoryBlock block = classes.blockAt(at);
        return block != null && block.isWrite() && !block.isExecute();
    }

    /**
     * The interface a value was asked for by name, or null. The engine hands out a plain function
     * for that. What a virtual method makes of the name is unknown.
     */
    private String asked(Varnode v) {
        PcodeOp call = v.getDef();
        if (call == null || call.getOpcode() != PcodeOp.CALLIND || call.getNumInputs() < 2) return null;
        // On x86 the object of a virtual call is not among its arguments, but its table shows.
        PcodeOp target = loaded(call.getInput(0));
        if (target != null && loaded(target.getInput(1)) != null) return null;
        String name = text(constant(call.getInput(1)));
        return name != null && INTERFACE.matcher(name).matches() ? name : null;
    }

    /** The load a value comes from, whatever is added to it, or null. */
    private PcodeOp loaded(Varnode v) {
        PcodeOp op = v.getDef();
        for (int i = 0; i < 16 && op != null && (CppClasses.isCopy(op) || classes.step(op) != null); i++) {
            op = op.getInput(0).getDef();
        }
        return op != null && op.getOpcode() == PcodeOp.LOAD ? op : null;
    }

    /** An object with the tables of an interface, whose slots have the names of the methods. */
    private Structure interfaceType(String version, SourceInterfaces.Interface known) throws Exception {
        CategoryPath category = new CategoryPath(CATEGORY, version);
        Structure out = (Structure) classes.types.addDataType(new StructureDataType(category, known.name,
            known.tables.size() * pointerSize, classes.types), DataTypeConflictHandler.REPLACE_HANDLER);
        for (int t = 0; t < known.tables.size(); t++) {
            String suffix = "vftable" + (t == 0 ? "" : "_0x" + Integer.toHexString(t * pointerSize));
            StructureDataType table =
                new StructureDataType(category, known.name + "_" + suffix, 0, classes.types);
            Map<String, Integer> overloads = new HashMap<>();
            int slot = 0;
            for (SourceInterfaces.Method method : known.tables.get(t)) {
                String name = method == null ? "vfunc_" + slot : method.name;
                int same = overloads.merge(name, 1, Integer::sum);
                if (same > 1) name += "_" + same;
                table.add(method == null ? new PointerDataType(VoidDataType.dataType, classes.types)
                    : methodType(category, known.name + "_" + name, t == 0 ? out : null, method.kinds),
                    pointerSize, name, null);
                slot++;
            }
            out.replaceAtOffset(t * pointerSize, new PointerDataType(classes.types.addDataType(table,
                DataTypeConflictHandler.REPLACE_HANDLER), classes.types), pointerSize, suffix, null);
        }
        return out;
    }

    /** A pointer to a method, with its prototype if that is known. */
    private DataType methodType(CategoryPath category, String name, Structure self, String kinds)
            throws Exception {
        DataType pointer = new PointerDataType(VoidDataType.dataType, classes.types);
        if (kinds.isEmpty() || kinds.indexOf('V') >= 0) return pointer;
        boolean dots = kinds.endsWith(".");
        List<ParameterDefinition> params = new ArrayList<>();
        params.add(new ParameterDefinitionImpl("this",
            self == null ? pointer : new PointerDataType(self, classes.types), null));
        FunctionDefinitionDataType type = new FunctionDefinitionDataType(category, name, classes.types);
        boolean result = true;
        java.util.regex.Matcher all = KIND.matcher(dots ? kinds.substring(0, kinds.length() - 1) : kinds);
        while (all.find()) {
            String kind = all.group();
            int size = kind.startsWith("S") ? Integer.parseInt(kind.substring(1)) : 0;
            if (result) {
                // A method gets the address for a structure it returns after the object.
                if (size > 0) params.add(new ParameterDefinitionImpl("result", pointer, null));
                type.setReturnType(size > 0 ? pointer : kindType(kind));
                result = false;
            } else if (size == 0) {
                params.add(new ParameterDefinitionImpl(null, kindType(kind), null));
            } else if (pointerSize == 4) {
                for (int i = 0; i < size; i += 4) {
                    params.add(new ParameterDefinitionImpl(null, Undefined4DataType.dataType, null));
                }
            } else {
                boolean whole = size <= 8 && Integer.bitCount(size) == 1;
                params.add(new ParameterDefinitionImpl(null,
                    whole ? Undefined.getUndefinedDataType(size) : pointer, null));
            }
        }
        type.setArguments(params.toArray(new ParameterDefinition[0]));
        type.setVarArgs(dots);
        type.setCallingConvention(dots && pointerSize == 4 ? "__cdecl" : "__thiscall");
        return new PointerDataType(classes.types.addDataType(type, DataTypeConflictHandler.REPLACE_HANDLER),
            classes.types);
    }

    private DataType kindType(String kind) {
        switch (kind.charAt(0)) {
            case 'v': return VoidDataType.dataType;
            case 'b': return BooleanDataType.dataType;
            case 'c': return CharDataType.dataType;
            case 'h': return UnsignedCharDataType.dataType;
            case 's': return ShortDataType.dataType;
            case 't': return UnsignedShortDataType.dataType;
            case 'i': return IntegerDataType.dataType;
            case 'u': return UnsignedIntegerDataType.dataType;
            case 'l': return LongLongDataType.dataType;
            case 'm': return UnsignedLongLongDataType.dataType;
            case 'f': return FloatDataType.dataType;
            case 'd': return DoubleDataType.dataType;
            case 'z': return new PointerDataType(CharDataType.dataType, classes.types);
            case 'w': return new PointerDataType(WideCharDataType.dataType, classes.types);
            default: return new PointerDataType(VoidDataType.dataType, classes.types);
        }
    }

    // ---- Console variables and commands ----

    /**
     * Names the members of console variables as the SDK does. The layout is that of every branch
     * whose variables have a second base class, and what the methods use has to fit it.
     */
    void nameVariableMembers() {
        CppClasses.Model variable = classes.model("ConVar");
        CppClasses.Model base = classes.model("ConCommandBase");
        if (variable == null || base == null || !variable.members.isEmpty() || !base.members.isEmpty()) return;
        int size = pointerSize;
        if (!Integer.valueOf(0).equals(classes.baseOffset(variable, base))
                || !variable.tables.containsKey(6 * size)) return;
        int number = 10 * size;
        if (!isUsedAs(variable, number + 4, AbstractFloatDataType.class)
                || !isUsedAs(variable, number + 8, AbstractIntegerDataType.class)) return;
        DataType text = new PointerDataType(CharDataType.dataType, classes.types);
        DataType pointer = new PointerDataType(VoidDataType.dataType, classes.types);
        add(base.members, size, new Member("m_pNext", new PointerDataType(classes.struct(base), classes.types),
            size, 1));
        add(base.members, 2 * size, new Member("m_bRegistered", BooleanDataType.dataType, 1, 1));
        add(base.members, 3 * size, new Member("m_pszName", text, size, 1));
        add(base.members, 4 * size, new Member("m_pszHelpString", text, size, 1));
        add(base.members, 5 * size, new Member("m_nFlags", IntegerDataType.dataType, 4, 1));
        Map<Integer, Member> own = variable.members;
        // The value is kept in the variable that was registered first under a name.
        add(own, 7 * size, new Member("m_pParent",
            new PointerDataType(classes.struct(variable), classes.types), size, 1));
        add(own, 8 * size, new Member("m_pszDefaultValue", text, size, 1));
        add(own, 9 * size, new Member("m_pszString", text, size, 1));
        add(own, number, new Member("m_StringLength", IntegerDataType.dataType, 4, 1));
        add(own, number + 4, new Member("m_fValue", FloatDataType.dataType, 4, 1));
        add(own, number + 8, new Member("m_nValue", IntegerDataType.dataType, 4, 1));
        add(own, number + 12, new Member("m_bHasMin", BooleanDataType.dataType, 1, 1));
        add(own, number + 16, new Member("m_fMinVal", FloatDataType.dataType, 4, 1));
        add(own, number + 20, new Member("m_bHasMax", BooleanDataType.dataType, 1, 1));
        add(own, number + 24, new Member("m_fMaxVal", FloatDataType.dataType, 4, 1));
        add(own, number + 24 + size, new Member("m_fnChangeCallback", pointer, size, 1));
    }

    /** Whether methods use a member as this kind of number, and never as anything else. */
    private static boolean isUsedAs(CppClasses.Model model, int offset, Class<? extends DataType> kind) {
        boolean seen = false;
        for (DataType use : model.uses.getOrDefault(offset, List.of())) {
            if (use.getLength() != 4 || !(kind.isInstance(use) || use instanceof Undefined)) return false;
            seen |= kind.isInstance(use);
        }
        return seen;
    }

    /**
     * Names the objects of console variables and commands, and returns how many it named. What
     * they are called is what their constructors get, so those need to have their names.
     */
    int nameVariables() throws Exception {
        if (!classes.isWindows()) return 0;
        Map<Function, CppClasses.Model> builders = classes.constructorsOf("ConCommandBase");
        if (builders.isEmpty()) return 0;
        return classes.apart(BUDGET_NANOS, () -> nameVariables(builders));
    }

    private int nameVariables(Map<Function, CppClasses.Model> builders) throws Exception {
        Set<Function> callers = new LinkedHashSet<>();
        for (Function f : builders.keySet()) {
            callers.addAll(users(CppClasses.value(f.getEntryPoint())));
            Address[] jumps = f.getFunctionThunkAddresses(true);
            if (jumps == null) continue;
            for (Address jump : jumps) callers.addAll(users(CppClasses.value(jump)));
        }
        TreeMap<Long, Set<String>> found = new TreeMap<>();
        Map<Long, CppClasses.Model> owners = new HashMap<>();
        for (List<Call> calls : classes.decompile(callers, (f, high) -> calls(high))) {
            for (Call call : calls) {
                CppClasses.Model owner = builders.get(call.callee);
                Long at = owner == null ? null : call.arg(0);
                if (at == null || !isData(at)) continue;
                String name = text(call.arg(1));
                boolean valid = name != null && CONSOLE_NAME.matcher(name).matches();
                found.computeIfAbsent(at, k -> new TreeSet<>()).add(valid ? name : "");
                CppClasses.Model other = owners.putIfAbsent(at, owner);
                if (other != null && other != owner) found.get(at).add("");
            }
        }
        if (classes.isLate()) return 0;
        found.values().removeIf(names -> names.size() != 1 || names.contains(""));
        Map<String, Integer> holders = new HashMap<>();
        found.forEach((at, names) -> holders.merge(label(names, owners.get(at)), 1, Integer::sum));
        int count = 0;
        for (Map.Entry<Long, Set<String>> one : found.entrySet()) {
            Address at = classes.address(one.getKey());
            CppClasses.Model owner = owners.get(one.getKey());
            Structure type = classes.struct(owner);
            Long next = found.higherKey(one.getKey());
            if (type != null && !type.isZeroLength()
                    && (next == null || next - one.getKey() >= type.getLength())) place(at, type);
            if (!isUnnamed(at)) continue;
            String name = label(one.getValue(), owner);
            classes.label(at, name + (holders.get(name) == 1 ? "" : "_" + at));
            count++;
        }
        return count;
    }

    /** A variable has the name it has in the console. For a command that is the function's. */
    private String label(Set<String> names, CppClasses.Model owner) {
        String name = names.iterator().next();
        if (classes.isKindOf(owner, "ConVar")) return name.replaceAll("\\W", "_");
        String way = name.startsWith("+") ? "plus_" : name.startsWith("-") ? "minus_" : "";
        return way + name.substring(way.isEmpty() ? 0 : 1).replaceAll("\\W", "_") + "_command";
    }
}
