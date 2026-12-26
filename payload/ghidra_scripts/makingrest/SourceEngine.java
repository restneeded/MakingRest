// Reads what programs built on the Source engine say about themselves: the names, types and
// offsets of class members in the tables for networking and prediction, and the names of the
// interfaces kept in globals. `CppClasses.java` and `ExportFunctions.java` use it.
//
// The engine finds members by these tables while it runs, so their offsets are right. What has
// to be proven is whose they are: only a table that a virtual method of a class returns counts.
import ghidra.program.model.address.Address;
import ghidra.program.model.data.*;
import ghidra.program.model.listing.*;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.pcode.*;
import ghidra.program.model.symbol.*;
import java.util.*;
import java.util.regex.Pattern;

class SourceEngine {
    /** Time for each of the two steps, apart from that of the class recovery. */
    private static final long BUDGET_NANOS = 60_000_000_000L;
    private static final int MAX_ITEMS = 2048;
    private static final int MAX_DEPTH = 8;
    /** The first entry of every table of networked members, by a macro of the engine. */
    private static final String FIRST_ENTRY = "should_never_see_this";
    private static final Pattern MEMBER = Pattern.compile("[A-Za-z_]\\w*(\\[\\d{1,4}\\])?");
    /** Interfaces carry their version: `VEngineClient015`. */
    private static final Pattern INTERFACE = Pattern.compile("[A-Za-z]\\w{3,60}\\d{3}");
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
        Member(String name, DataType type, int size, int count) {
            this.name = name;
            this.type = type;
            this.size = size;
            this.count = count;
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

    // ---- Interfaces ----

    /** Names globals after the interface that is stored there, and returns how many it named. */
    int nameInterfaces() throws Exception {
        if (!classes.isWindows()) return 0;
        Set<Function> askers = new LinkedHashSet<>();
        for (Data data : program.getListing().getDefinedData(true)) {
            if (!data.hasStringValue() || !(data.getValue() instanceof String)) continue;
            if (!INTERFACE.matcher((String) data.getValue()).matches()) continue;
            askers.addAll(users(CppClasses.value(data.getAddress())));
        }
        if (askers.isEmpty()) return 0;
        return classes.apart(BUDGET_NANOS, () -> nameInterfaces(askers));
    }

    private int nameInterfaces(Set<Function> askers) throws Exception {
        Map<Long, Set<String>> found = new TreeMap<>();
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
        for (Set<String> names : found.values()) holders.merge(names.iterator().next(), 1, Integer::sum);
        int count = 0;
        for (Map.Entry<Long, Set<String>> one : found.entrySet()) {
            Address at = classes.address(one.getKey());
            Symbol known = program.getSymbolTable().getPrimarySymbol(at);
            if (known != null && known.getSource() != SourceType.DEFAULT) continue;
            String name = one.getValue().iterator().next();
            // Several parts of a program can each keep their own.
            classes.label(at, "g_" + name + (holders.get(name) == 1 ? "" : "_" + at));
            count++;
        }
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
        eachStore(high, (at, value) -> {
            if (!isData(at) || (value.getSize() == pointerSize && Long.valueOf(0).equals(constant(value)))) return;
            String name = value.getSize() == pointerSize ? asked(value) : null;
            out.computeIfAbsent(at, k -> new TreeSet<>()).add(name == null ? "" : name);
        });
        return out;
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
        for (int i = 0; i < 16 && v.getDef() != null && CppClasses.isCopy(v.getDef()); i++) {
            v = v.getDef().getInput(0);
        }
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
}
