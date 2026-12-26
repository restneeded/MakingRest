// Reads what programs built on Unreal Engine 4 and 5 say about themselves: the classes, structs
// and enums in the tables that Unreal's header tool generates, with the names, types and offsets
// of their properties, and the functions scripts can call. `ExportFunctions.java` runs it.
//
// These programs come without RTTI, but they register every class from these tables when they
// start, so what is in them is right. The layout of the tables differs between versions of the
// engine. A program has only one version, so the layout that fits most of its tables is taken
// for all of them. What two tables disagree about, such as two structs with one name or one
// function that the linker made of several, keeps the name Ghidra gave it.
import ghidra.app.util.NamespaceUtils;
import ghidra.app.util.PseudoDisassembler;
import ghidra.program.model.address.Address;
import ghidra.program.model.data.*;
import ghidra.program.model.listing.*;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.pcode.*;
import ghidra.program.model.symbol.*;
import ghidra.util.exception.CancelledException;
import ghidra.util.exception.InvalidInputException;
import java.util.*;
import java.util.regex.Pattern;

class UnrealEngine {
    /** Time for reading the tables and making types, and for the virtual methods. */
    private static final long TABLES_NANOS = 240_000_000_000L;
    private static final long METHODS_NANOS = 240_000_000_000L;
    private static final int BATCH = 400;
    private static final int MAX_ITEMS = 4096;
    private static final int MAX_DEPTH = 64;
    private static final int MAX_SLOTS = 4096;
    /** Bodies this small are the ones linkers fold together (`return 0`, plain getters). */
    private static final int FOLDABLE_BYTES = 16;
    /** The flags of every object made from these tables: public, transient and native. */
    private static final int NATIVE_OBJECT = 0x45;
    private static final String OURS = "Read from the tables of Unreal Engine by MakingRest";
    private static final CategoryPath CATEGORY = new CategoryPath("/UnrealEngine");
    private static final Pattern NAME = Pattern.compile("[A-Za-z_][\\w ]*(::\\w+)*");

    private static final long CLASS_DEPRECATED = 0x2000000;
    private static final long CLASS_INTERFACE = 0x4000;
    private static final long FUNCTION_STATIC = 0x2000;
    private static final long PARAMETER = 0x80;
    private static final long OUT_PARAMETER = 0x100;
    private static final long RETURN_PARAMETER = 0x400;

    // Kinds of properties, as the engine numbers them.
    private static final int BYTE = 0x00;
    private static final int BOOL = 0x0c;
    private static final int SOFT_CLASS = 0x0d;
    private static final int WEAK_OBJECT = 0x0e;
    private static final int LAZY_OBJECT = 0x0f;
    private static final int SOFT_OBJECT = 0x10;
    private static final int CLASS = 0x11;
    private static final int OBJECT = 0x12;
    private static final int INTERFACE = 0x13;
    private static final int NAME_KIND = 0x14;
    private static final int STRING = 0x15;
    private static final int ARRAY = 0x16;
    private static final int MAP = 0x17;
    private static final int SET = 0x18;
    private static final int STRUCT = 0x19;
    private static final int DELEGATE = 0x1a;
    private static final int MULTICAST = 0x1b;
    private static final int SPARSE_MULTICAST = 0x1c;
    private static final int TEXT = 0x1d;
    private static final int ENUM = 0x1e;
    private static final int OPTIONAL = 0x21;
    /** A `bool` rather than a bit of a number, in version 4 and from version 5 on. */
    private static final int NATIVE_BOOL_4 = 0x2c;
    private static final int NATIVE_BOOL_5 = 0x40;

    /** Where a version of the engine keeps things in the table of a property. */
    private enum Layout {
        /** Up to 5.0. */
        FIRST(0x24, 4, 0x20, 0x28, 0x30),
        /** 5.1, with functions to set and get the property before the offset. */
        SECOND(0x38, 4, 0x20, 0x40, 0x48),
        /** From 5.2 on, with offsets of 16 bits. */
        THIRD(0x32, 2, 0x30, 0x38, 0x38);

        final int offset;
        final int width;
        final int count;
        /** The function for the class, struct or enum of the property. */
        final int link;
        /** The function that sets a bit, which is all that says where the bit is. */
        final int setter;
        Layout(int offset, int width, int count, int link, int setter) {
            this.offset = offset;
            this.width = width;
            this.count = count;
            this.link = link;
            this.setter = setter;
        }
    }

    private static class Property {
        long at;
        String name;
        long flags;
        int kind;
        boolean nativeBool;
        int count = 1;
        /** The offset in the object, or -1 when it is not known. */
        int offset = -1;
        /** The bit in the byte at the offset, for a `bool` that is one. */
        int bit = -1;
        long link;
        /** What an array, set or map holds, or the number behind an enum. */
        final List<Property> inner = new ArrayList<>();
    }

    /** A class or struct. */
    private static class Type {
        long at;
        boolean isClass;
        /** The name in the engine, which is without the letter that C++ has before it. */
        String name;
        String code;
        String scope;
        int size;
        long flags;
        long list;
        int count;
        long superLink;
        Type parent;
        boolean ambiguous;
        final List<Property> properties = new ArrayList<>();
        Structure struct;
        // Only classes have these.
        long getter;
        long natives;
        long constructor;
        final Set<String> functions = new HashSet<>();
        long table;
        List<Address> slots;
    }

    private static class Enumeration {
        String name;
        boolean ambiguous;
        final Map<String, Long> values = new LinkedHashMap<>();
        DataType type;
        int size;
    }

    /** A function that scripts can call. */
    private static class Callable {
        long at;
        String name;
        long outer;
        long flags;
        long list;
        int count;
        Type owner;
    }

    /** A script function in the class that registers it. */
    private static class Claim {
        final Type owner;
        final String name;
        Claim(Type owner, String name) {
            this.owner = owner;
            this.name = name;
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

    /** What a function that sets one bit has in a register. */
    private static class Value {
        /** 'o' an address in the object, 'c' a constant, 'l' what the object holds, 'm' that with bits set. */
        final char kind;
        final long offset;
        final long number;
        Value(char kind, long offset, long number) {
            this.kind = kind;
            this.offset = offset;
            this.number = number;
        }
    }

    private final CppClasses classes;
    private final Program program;
    private final SymbolTable symbols;
    private final DataTypeManager types;
    private final PseudoDisassembler disassembler;
    /** First and last address of each part of the program, those with code and those with data. */
    private final List<long[]> code = new ArrayList<>();
    private final List<long[]> data = new ArrayList<>();

    private Layout layout = Layout.FIRST;
    private final Map<Long, Type> classTables = new TreeMap<>();
    private final Map<Long, Type> structTables = new TreeMap<>();
    private final Map<Long, Enumeration> enumTables = new TreeMap<>();
    private final List<Callable> callables = new ArrayList<>();
    /** The class that each function for a class returns. */
    private final Map<Function, Type> getters = new HashMap<>();
    private final Map<Function, Long> used = new HashMap<>();
    private final Map<String, DataType> made = new HashMap<>();
    /** The constructors that were named, with their class first as `typeMethods` takes it. */
    private final Map<Function, Object[]> constructors = new LinkedHashMap<>();
    private Type object;

    UnrealEngine(CppClasses classes) {
        this.classes = classes;
        program = classes.program;
        types = classes.types;
        symbols = program.getSymbolTable();
        disassembler = new PseudoDisassembler(program);
        for (MemoryBlock block : program.getMemory().getBlocks()) {
            if (!block.isInitialized() || block.isOverlay() || !block.isLoaded()) continue;
            (block.isExecute() ? code : data).add(new long[] {
                CppClasses.value(block.getStart()), CppClasses.value(block.getEnd()) });
        }
    }

    /** Adds what the tables prove to the program, if it has any. */
    void recover() throws Exception {
        // Version 3 and 32-bit programs have other tables.
        if (classes.pointerSize != 8 || program.getMemory().isBigEndian() || !hasScripts()) return;
        List<Type> all = classes.apart(TABLES_NANOS, this::readTables);
        if (all.isEmpty()) return;
        classes.apart(TABLES_NANOS, () -> {
            int fields = makeTypes(all);
            classes.print("read " + classTables.size() + " Unreal classes, " + structTables.size() + " structs and "
                + enumTables.size() + " enums, with " + fields + " fields");
            classes.print("named " + nameNatives(all) + " Unreal script functions and " + nameGenerated(all)
                + " functions that register types");
            return null;
        });
        classes.apart(METHODS_NANOS, () -> {
            findTables(all);
            classes.print("named " + nameMethods(all) + " virtual methods of Unreal classes");
            return null;
        });
    }

    // ---- Reading memory ----

    private static boolean isIn(List<long[]> parts, long at) {
        for (long[] part : parts) {
            if (Long.compareUnsigned(at, part[0]) >= 0 && Long.compareUnsigned(at, part[1]) <= 0) return true;
        }
        return false;
    }

    private boolean isCode(long at) {
        return isIn(code, at);
    }

    private boolean isData(long at) {
        return isIn(data, at);
    }

    /** A pointer to a function, or none. */
    private boolean isLink(long at) {
        return at == 0 || isCode(at);
    }

    private long word(long at) {
        Long value = classes.pointer(at);
        return value == null ? 0 : value;
    }

    private int number(long at) {
        Integer value = classes.integer(at);
        return value == null ? 0 : value;
    }

    private String text(long at) {
        if (!isData(at)) return null;
        byte[] bytes = new byte[256];
        int got = read(at, bytes);
        for (int i = 0; i < got; i++) {
            if (bytes[i] != 0) continue;
            String out = new String(bytes, 0, i, java.nio.charset.StandardCharsets.ISO_8859_1);
            return NAME.matcher(out).matches() ? out : null;
        }
        return null;
    }

    /** Text in the two bytes a character that the engine uses. */
    private String wide(Long at) {
        if (at == null || !isData(at)) return null;
        byte[] bytes = new byte[512];
        int got = read(at, bytes);
        StringBuilder out = new StringBuilder();
        for (int i = 0; i + 1 < got; i += 2) {
            int c = (bytes[i] & 0xff) | (bytes[i + 1] & 0xff) << 8;
            if (c == 0) return out.length() == 0 ? null : out.toString();
            if (c < 0x20 || c > 0x7e) return null;
            out.append((char) c);
        }
        return null;
    }

    private int read(long at, byte[] into) {
        try {
            return program.getMemory().getBytes(classes.address(at), into);
        } catch (Exception e) {
            return 0;
        }
    }

    /** Every package of classes is named like this, so other programs are told apart quickly. */
    private boolean hasScripts() throws Exception {
        byte[] name = "/Script/".getBytes("UTF-16LE");
        return program.getMemory().findBytes(program.getMemory().getMinAddress(), name, null, true,
            classes.monitor()) != null;
    }

    // ---- Tables ----

    /** One kind of table, sorted by the layout each of them fits. */
    private static class Found<T> {
        final List<Map<Long, T>> byShape = new ArrayList<>();
        Found(int shapes) {
            for (int i = 0; i < shapes; i++) byShape.add(new TreeMap<>());
        }
        /** What fits the layout that most of them have. */
        Map<Long, T> best() {
            return Collections.max(byShape, Comparator.comparingInt(Map::size));
        }
    }

    private List<Type> readTables() throws Exception {
        Found<Type> foundClasses = new Found<>(2);
        Found<Type> foundStructs = new Found<>(2);
        Found<Enumeration> foundEnums = new Found<>(2);
        Found<Callable> foundFunctions = new Found<>(3);
        classes.eachWord((at, value) -> {
            // All of them start with a function.
            if (!isCode(value)) return;
            long second = word(at + 8);
            if (second == 0 || !isCode(second)) readClass(at, value, second, foundClasses);
            if (!isLink(second)) return;
            String third = text(word(at + 0x10));
            if (third != null) {
                readEnum(at, third, foundEnums);
                readFunction(at, value, third, foundFunctions);
            } else if (isLink(word(at + 0x10))) {
                readStruct(at, second, foundStructs);
            }
        });
        classTables.putAll(foundClasses.best());
        if (classTables.isEmpty()) return List.of();
        structTables.putAll(foundStructs.best());
        enumTables.putAll(foundEnums.best());
        // The tables of structs can look like those of functions, but no class lists them.
        Set<String> listed = new HashSet<>();
        for (Type type : classTables.values()) listed.addAll(type.functions);
        for (Map<Long, Callable> one : foundFunctions.byShape) one.values().removeIf(f -> !listed.contains(f.name));
        callables.addAll(foundFunctions.best().values());
        findLayout();
        readRegistrations();
        // Without its registration nothing says what a class is called.
        classTables.values().removeIf(type -> type.name == null);
        for (Type type : classTables.values()) type.parent = classTables.get(tableIn(type.superLink));
        for (Type type : structTables.values()) type.parent = structTables.get(tableIn(type.superLink));
        List<Type> all = new ArrayList<>(classTables.values());
        all.addAll(structTables.values());
        for (Type type : all) {
            type.code = codeName(type);
            type.properties.addAll(readProperties(type.list, type.count));
            if (type.name.equals("Object") && "/Script/CoreUObject".equals(type.scope)) object = type;
        }
        Map<String, Type> named = new HashMap<>();
        for (Type type : all) {
            Type other = named.putIfAbsent(type.code, type);
            if (other != null) type.ambiguous = other.ambiguous = true;
        }
        Map<String, Enumeration> enums = new HashMap<>();
        for (Enumeration one : enumTables.values()) {
            Enumeration other = enums.putIfAbsent(one.name, one);
            if (other != null) one.ambiguous = other.ambiguous = true;
        }
        return all;
    }

    /** Whether a list of properties is what it should be, going by all of its names. */
    private boolean areProperties(long list, int count) {
        if (count < 0 || count > MAX_ITEMS || (count == 0) != (list == 0)) return false;
        for (int i = 0; i < count; i++) {
            long at = word(list + 8L * i);
            if (!isData(at) || number(at + 0x1c) != NATIVE_OBJECT || text(word(at)) == null) return false;
        }
        return true;
    }

    private void readClass(long at, long getter, long config, Found<Type> found) {
        long info = word(at + 0x10);
        long needed = word(at + 0x18);
        if (!isData(info) || !isData(needed) || !isCode(word(needed))) return;
        if (config != 0 && text(config) == null) return;
        long functions = word(at + 0x20);
        long list = word(at + 0x28);
        long interfaces = word(at + 0x30);
        int packed = number(at + 0x38);
        // The numbers of the four lists, as numbers of their own or as bits of one.
        int[][] counts = {
            { packed, number(at + 0x3c), number(at + 0x40), number(at + 0x44) },
            { packed & 15, packed >>> 4 & 0x7ff, packed >>> 15 & 0x7ff, packed >>> 26 },
        };
        for (int shape = 0; shape < counts.length; shape++) {
            int[] count = counts[shape];
            if (count[0] < 1 || count[0] > 15 || (count[1] == 0) != (functions == 0) || count[1] < 0
                    || count[1] > MAX_ITEMS || (count[3] == 0) != (interfaces == 0)
                    || !areProperties(list, count[2])) continue;
            Type type = new Type();
            type.at = at;
            type.isClass = true;
            type.getter = getter;
            type.list = list;
            type.count = count[2];
            type.flags = number(at + (shape == 0 ? 0x48 : 0x3c)) & 0xffffffffL;
            // The class it derives from is needed first. One without needs only its package.
            type.superLink = word(needed);
            boolean valid = true;
            for (int i = 0; i < count[1] && valid; i++) {
                String name = text(word(functions + 16L * i + 8));
                valid = name != null && isCode(word(functions + 16L * i));
                type.functions.add(name);
            }
            if (valid) found.byShape.get(shape).put(at, type);
        }
    }

    private void readStruct(long at, long parent, Found<Type> found) {
        String name = text(word(at + 0x18));
        if (name == null) return;
        long packed = word(at + 0x28);
        long[][] shapes = {
            // The list, its length, the size, and the flags all of them have.
            { word(at + 0x30), number(at + 0x38), word(at + 0x20), number(at + 0x3c) },
            { word(at + 0x20), packed & 0xffff, packed >>> 16 & 0xffff, number(at + 0x30) },
        };
        for (int shape = 0; shape < shapes.length; shape++) {
            long[] one = shapes[shape];
            if (one[3] != NATIVE_OBJECT || one[2] < 1 || one[2] > CppClasses.MAX_OBJECT
                    || !areProperties(one[0], (int) one[1])) continue;
            Type type = new Type();
            type.at = at;
            type.name = name;
            type.superLink = parent;
            type.list = one[0];
            type.count = (int) one[1];
            type.size = (int) one[2];
            found.byShape.get(shape).put(at, type);
        }
    }

    private void readEnum(long at, String name, Found<Enumeration> found) {
        long list = word(at + 0x20);
        if (!isData(list) || !isData(word(at + 0x18))) return;
        int[][] shapes = {
            { number(at + 0x28), number(at + 0x2c) },
            { number(at + 0x2c) & 0xffff, number(at + 0x28) },
        };
        for (int shape = 0; shape < shapes.length; shape++) {
            int count = shapes[shape][0];
            if (shapes[shape][1] != NATIVE_OBJECT || count < 1 || count > MAX_ITEMS) continue;
            Enumeration one = new Enumeration();
            one.name = plain(name);
            for (int i = 0; i < count; i++) {
                String value = text(word(list + 16L * i));
                if (value == null) break;
                // Those of an `enum class` come with its name.
                one.values.put(plain(value.substring(value.lastIndexOf(':') + 1)), word(list + 16L * i + 8));
            }
            if (one.values.size() == count) found.byShape.get(shape).put(at, one);
        }
    }

    private void readFunction(long at, long outer, String name, Found<Callable> found) {
        int[] lists = { 0x30, 0x28, 0x18 };
        for (int shape = 0; shape < lists.length; shape++) {
            int place = lists[shape];
            int count = number(at + place + 8);
            if (shape > 0) count &= 0xffff;
            if (number(at + place + 12) != NATIVE_OBJECT || !areProperties(word(at + place), count)) continue;
            Callable one = new Callable();
            one.at = at;
            one.name = name;
            one.outer = outer;
            one.list = word(at + place);
            one.count = count;
            one.flags = number(at + place + 16) & 0xffffffffL;
            found.byShape.get(shape).put(at, one);
        }
    }

    /** Finds the layout of properties, from what is where their numbers would be. */
    private void findLayout() {
        int[] votes = new int[3];
        List<Type> all = new ArrayList<>(classTables.values());
        all.addAll(structTables.values());
        for (Type type : all) {
            for (int i = 0; i < type.count; i++) {
                long at = word(type.list + 8L * i);
                long first = word(at + 0x20);
                if (isLink(first)) {
                    // An array has at least one element, so this is no length.
                    votes[2]++;
                } else if (first >>> 32 != 0) {
                    votes[0]++;
                } else if (isLink(word(at + 0x28)) && isLink(word(at + 0x30)) && number(at + 0x38) != 0) {
                    votes[1]++;
                }
            }
        }
        int best = votes[2] >= votes[0] && votes[2] >= votes[1] ? 2 : votes[0] >= votes[1] ? 0 : 1;
        layout = Layout.values()[best];
    }

    private List<Property> readProperties(long list, int count) throws Exception {
        List<Property> out = new ArrayList<>();
        int[] left = { count };
        // What a property holds comes before it, so the engine starts at the end too.
        while (left[0] > 0) out.add(0, readProperty(list, left, 0));
        return out;
    }

    private Property readProperty(long list, int[] left, int depth) throws Exception {
        Property out = new Property();
        out.at = word(list + 8L * --left[0]);
        out.name = plain(text(word(out.at)));
        out.flags = word(out.at + 0x10);
        int kind = number(out.at + 0x18);
        out.nativeBool = kind == NATIVE_BOOL_4 || (kind & NATIVE_BOOL_5) != 0;
        out.kind = kind == NATIVE_BOOL_4 ? BOOL : kind & 0x3f;
        out.count = layout.width == 2 ? number(out.at + layout.count) & 0xffff : number(out.at + layout.count);
        if (out.count < 1 || out.count > CppClasses.MAX_OBJECT) out.count = 1;
        if (out.kind == BOOL) {
            findBit(out);
        } else {
            int offset = number(out.at + layout.offset);
            out.offset = layout.width == 2 ? offset & 0xffff : offset;
            out.link = word(out.at + layout.link);
        }
        int inner = out.kind == MAP ? 2
            : out.kind == ARRAY || out.kind == SET || out.kind == ENUM || out.kind == OPTIONAL ? 1 : 0;
        for (int i = 0; i < inner && left[0] > 0 && depth < MAX_DEPTH; i++) {
            out.inner.add(0, readProperty(list, left, depth + 1));
        }
        return out;
    }

    private static String plain(String name) {
        return name.replaceAll("\\W", "_");
    }

    /** The name in C++: actors start with an A, other classes with a U, and structs with an F. */
    private static String codeName(Type type) {
        if (!type.isClass) return "F" + plain(type.name);
        String letter = "U";
        int depth = 0;
        for (Type one = type; one != null && depth < MAX_DEPTH; one = one.parent, depth++) {
            if (one.name.equals("Actor") && "/Script/Engine".equals(one.scope)) letter = "A";
        }
        return letter + ((type.flags & CLASS_DEPRECATED) != 0 ? "DEPRECATED_" : "") + plain(type.name);
    }

    // ---- Where a bit is ----

    /**
     * Finds the place of a `bool`. The tables only have a function for it, which sets the bit in
     * an object it is given.
     */
    private void findBit(Property out) {
        long at = word(out.at + layout.setter);
        Map<String, Value> values = new HashMap<>();
        values.put(key(classes.thisStorage.getMinAddress(), 8), new Value('o', 0, 0));
        for (int steps = 0; steps < 12 && isCode(at); steps++) {
            Instruction one = instruction(at);
            if (one == null) return;
            if (one.getFlowType().isUnConditional() && one.getFlowType().isJump() && one.getFlows().length == 1) {
                at = CppClasses.value(one.getFlows()[0]);
                continue;
            }
            if (!one.getFlowType().isFallthrough()) return;
            for (PcodeOp op : one.getPcode()) {
                if (op.getOpcode() != PcodeOp.STORE) {
                    Value result = evaluate(op, values);
                    if (op.getOutput() == null) continue;
                    String place = key(op.getOutput().getAddress(), op.getOutput().getSize());
                    if (result == null) values.remove(place);
                    else values.put(place, result);
                    continue;
                }
                Value to = value(op.getInput(1), values);
                Value what = value(op.getInput(2), values);
                // The stack is not the object.
                if (to == null || to.kind != 'o' || what == null) continue;
                if (out.nativeBool && what.kind == 'c' && what.number == 1) {
                    out.offset = (int) to.offset;
                } else if (!out.nativeBool && what.kind == 'm' && what.offset == to.offset
                        && Long.bitCount(what.number) == 1) {
                    int bit = Long.numberOfTrailingZeros(what.number);
                    out.offset = (int) to.offset + bit / 8;
                    out.bit = bit % 8;
                }
                return;
            }
            at += one.getLength();
        }
    }

    /** The instruction at an address, also where the analysis found none. */
    private Instruction instruction(long at) {
        Instruction known = program.getListing().getInstructionAt(classes.address(at));
        if (known != null) return known;
        try {
            return disassembler.disassemble(classes.address(at));
        } catch (Exception e) {
            return null;
        }
    }

    private static String key(Address at, int size) {
        return at + ":" + size;
    }

    private static Value value(Varnode v, Map<String, Value> values) {
        return v.isConstant() ? new Value('c', 0, v.getOffset()) : values.get(key(v.getAddress(), v.getSize()));
    }

    private static Value evaluate(PcodeOp op, Map<String, Value> values) {
        if (op.getNumInputs() == 0) return null;
        Value first = value(op.getInput(0), values);
        Value second = op.getNumInputs() > 1 ? value(op.getInput(1), values) : null;
        switch (op.getOpcode()) {
            case PcodeOp.COPY:
            case PcodeOp.INT_ZEXT:
                return first;
            case PcodeOp.INT_ADD:
                if (first == null || second == null) return null;
                if (first.kind == 'c' && second.kind == 'o') return new Value('o', second.offset + first.number, 0);
                return first.kind == 'o' && second.kind == 'c'
                    ? new Value('o', first.offset + second.number, 0) : null;
            case PcodeOp.LOAD:
                return second != null && second.kind == 'o' ? new Value('l', second.offset, 0) : null;
            case PcodeOp.INT_OR:
                if (first == null || second == null) return null;
                if (first.kind == 'c') return second.kind == 'l' ? new Value('m', second.offset, first.number) : null;
                return first.kind == 'l' && second.kind == 'c' ? new Value('m', first.offset, second.number) : null;
            default:
                return null;
        }
    }

    // ---- Functions of the tables ----

    /** The function at an address, without the jumps before it. */
    private Function resolve(long at) throws Exception {
        Function f = isCode(at) ? classes.functionAt(at) : null;
        for (int i = 0; f != null && i < 4; i++) {
            if (f.isThunk()) {
                f = f.getThunkedFunction(true);
                return f == null || f.isExternal() ? null : f;
            }
            Instruction first = program.getListing().getInstructionAt(f.getEntryPoint());
            if (first == null || !first.getFlowType().isJump() || !first.getFlowType().isUnConditional()
                    || first.getFlows().length != 1) break;
            Function next = classes.functionAt(CppClasses.value(first.getFlows()[0]));
            if (next == null) break;
            f = next;
        }
        return f;
    }

    /** The one table of a type that a function hands to the engine, or 0. */
    private long tableIn(long function) throws Exception {
        Function f = resolve(function);
        if (f == null) return 0;
        Long known = used.get(f);
        if (known != null) return known;
        long found = 0;
        boolean several = false;
        for (long at : referred(f)) {
            if (!classTables.containsKey(at) && !structTables.containsKey(at) && !enumTables.containsKey(at)) continue;
            several |= found != 0 && found != at;
            found = at;
        }
        if (several) found = 0;
        used.put(f, found);
        return found;
    }

    /** The addresses of data that the instructions of a function name. */
    private Set<Long> referred(Function f) {
        Set<Long> out = new LinkedHashSet<>();
        for (Instruction i : program.getListing().getInstructions(f.getBody(), true)) {
            for (Reference r : i.getReferencesFrom()) {
                long to = CppClasses.value(r.getToAddress());
                if (r.getToAddress().isMemoryAddress() && isData(to)) out.add(to);
            }
        }
        return out;
    }

    private List<Call> calls(HighFunction high) {
        List<Call> out = new ArrayList<>();
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.CALL) continue;
            Call call = new Call();
            call.callee = program.getFunctionManager().getFunctionAt(op.getInput(0).getAddress());
            if (call.callee != null && call.callee.isThunk()) call.callee = call.callee.getThunkedFunction(true);
            for (int i = 1; i < op.getNumInputs(); i++) {
                CppClasses.Place value = classes.trace(op.getInput(i));
                call.args.add(value == null || value.root != null ? null : value.offset);
            }
            out.add(call);
        }
        return out;
    }

    private boolean isRegistration(Call call) {
        String scope = wide(call.arg(0));
        String name = wide(call.arg(1));
        return call.callee != null && !call.callee.isExternal() && scope != null && scope.startsWith("/Script/")
            && name != null && NAME.matcher(name).matches();
    }

    /**
     * Finds the name, size and functions of each class. They are arguments of one call, in the
     * function that returns the class.
     */
    private void readRegistrations() throws Exception {
        Map<Function, Type> open = new LinkedHashMap<>();
        Set<Function> shared = new HashSet<>();
        for (Type type : classTables.values()) {
            Function f = resolve(type.getter);
            if (f == null) continue;
            getters.put(f, type);
            if (open.put(f, type) != null) shared.add(f);
        }
        open.keySet().removeAll(shared);
        getters.keySet().removeAll(shared);
        // The call can be in the function itself, or in one that it calls.
        for (int round = 0; round < 2 && !open.isEmpty(); round++) {
            describeRegistration(open.keySet());
            Map<Function, Type> next = new LinkedHashMap<>();
            shared.clear();
            for (Object[] one : classes.decompile(open.keySet(), (f, high) -> new Object[] { f, calls(high) })) {
                Type type = open.get((Function) one[0]);
                @SuppressWarnings("unchecked")
                List<Call> calls = (List<Call>) one[1];
                for (Call call : calls) {
                    if (isRegistration(call)) {
                        register(type, call);
                    } else if (call.callee != null && !call.callee.isExternal()
                            && next.put(call.callee, type) != null) {
                        shared.add(call.callee);
                    }
                }
            }
            next.keySet().removeAll(shared);
            next.values().removeIf(type -> type.name != null);
            open = next;
        }
    }

    private void register(Type type, Call call) {
        Long size = call.arg(4);
        if (type.name != null || size == null || (int) (long) size < 1
                || (int) (long) size > CppClasses.MAX_OBJECT) return;
        type.scope = wide(call.arg(0));
        type.name = wide(call.arg(1));
        type.size = (int) (long) size;
        type.natives = call.arg(3) == null ? 0 : call.arg(3);
        type.constructor = call.arg(9) == null ? 0 : call.arg(9);
    }

    /**
     * Gives the function of the engine that registers a class its prototype, without which the
     * decompiler does not see the arguments on the stack.
     */
    private void describeRegistration(Set<Function> callers) throws Exception {
        List<Function> some = new ArrayList<>(callers);
        Map<Function, Integer> found = new LinkedHashMap<>();
        for (List<Call> calls : classes.decompile(some.subList(0, Math.min(some.size(), 64)),
                (f, high) -> calls(high))) {
            for (Call call : calls) {
                if (isRegistration(call)) found.merge(call.callee, 1, Integer::sum);
            }
        }
        for (Function f : found.keySet()) {
            if (!CppClasses.isGuess(f)) continue;
            DataType name = new PointerDataType(WideChar16DataType.dataType, types);
            DataType pointer = new PointerDataType(VoidDataType.dataType, types);
            Object[][] parameters = {
                { "PackageName", name }, { "Name", name }, { "ReturnClass", pointer },
                { "RegisterNatives", pointer }, { "Size", UnsignedIntegerDataType.dataType },
                { "Alignment", UnsignedIntegerDataType.dataType }, { "ClassFlags", UnsignedIntegerDataType.dataType },
                { "ClassCastFlags", UnsignedLongLongDataType.dataType }, { "ConfigName", name },
                { "Constructor", pointer }, { "VTableHelperConstructor", pointer }, { "Statics", pointer },
                { "SuperClass", pointer }, { "WithinClass", pointer },
            };
            List<Variable> all = new ArrayList<>();
            for (Object[] one : parameters) all.add(new ParameterImpl((String) one[0], (DataType) one[1], program));
            f.updateFunction(null, new ReturnParameterImpl(VoidDataType.dataType, program), all,
                Function.FunctionUpdateType.DYNAMIC_STORAGE_ALL_PARAMS, true, SourceType.IMPORTED);
            if (found.size() == 1) name(f, "GetPrivateStaticClassBody", program.getGlobalNamespace());
        }
    }

    // ---- Types ----

    private int makeTypes(List<Type> all) throws Exception {
        for (Type type : all) {
            classes.monitor().checkCancelled();
            if (!type.ambiguous) type.struct = makeStruct(type);
        }
        int count = 0;
        for (Type type : all) {
            classes.monitor().checkCancelled();
            if (type.struct == null || classes.isLate()) continue;
            fill(type);
            count += type.properties.size();
        }
        return count;
    }

    private static boolean isOurs(Structure struct) {
        return struct.isNotYetDefined() || struct.isZeroLength() || struct.getNumDefinedComponents() == 0
            || OURS.equals(struct.getDescription());
    }

    /** The structure of a type, for now without fields. Its size is final, as others contain it. */
    private Structure makeStruct(Type type) throws Exception {
        Structure out;
        if (type.isClass) {
            GhidraClass scope = scope(type);
            if (scope == null) return null;
            // The one Ghidra uses for `this` in the class.
            Structure known = VariableUtilities.findOrCreateClassStruct(scope, types);
            if (known == null) return null;
            out = (Structure) types.addDataType(known, DataTypeConflictHandler.KEEP_HANDLER);
        } else {
            DataType known = types.getDataType(CATEGORY, type.code);
            if (known != null && !(known instanceof Structure)) return null;
            out = known != null ? (Structure) known : (Structure) types.addDataType(
                new StructureDataType(CATEGORY, type.code, 0, types), DataTypeConflictHandler.KEEP_HANDLER);
        }
        if (isOurs(out)) {
            out.replaceWith(empty(out, type.size));
        } else if (out.getLength() < type.size) {
            out.growStructure(type.size - out.getLength());
        }
        return out;
    }

    private StructureDataType empty(Structure like, int size) {
        StructureDataType out = new StructureDataType(like.getCategoryPath(), like.getName(), size, types);
        out.setDescription(OURS);
        return out;
    }

    private GhidraClass scope(Type type) throws Exception {
        Namespace known = symbols.getNamespace(type.code, program.getGlobalNamespace());
        if (known == null) return symbols.createClass(null, type.code, SourceType.ANALYSIS);
        if (known instanceof GhidraClass) return (GhidraClass) known;
        return known.getSymbol().getSymbolType() == SymbolType.NAMESPACE
            ? NamespaceUtils.convertNamespaceToClass(known) : null;
    }

    /** The properties of a type and all it derives from, each at its offset. */
    private static TreeMap<Integer, List<Property>> allProperties(Type type) {
        List<Type> lineage = new ArrayList<>();
        for (Type one = type; one != null && lineage.size() < MAX_DEPTH; one = one.parent) lineage.add(0, one);
        TreeMap<Integer, List<Property>> out = new TreeMap<>();
        for (Type one : lineage) {
            for (Property property : one.properties) {
                if (property.offset < 0 || property.offset >= one.size) continue;
                List<Property> here = out.computeIfAbsent(property.offset, k -> new ArrayList<>());
                // Only bits share a place.
                boolean free = true;
                for (Property other : here) free &= property.bit >= 0 && other.bit >= 0 && other.bit != property.bit;
                if (free) here.add(property);
            }
        }
        return out;
    }

    private void fill(Type type) throws Exception {
        boolean ours = isOurs(type.struct);
        // One change of the stored structure is much faster than one for each field.
        Structure out = ours ? empty(type.struct, type.size) : type.struct;
        Set<String> names = new HashSet<>();
        if (isObject(type)) addObjectFields(out, names);
        TreeMap<Integer, List<Property>> all = allProperties(type);
        for (Map.Entry<Integer, List<Property>> one : all.entrySet()) {
            int offset = one.getKey();
            Integer next = all.higherKey(offset);
            int room = (next == null ? type.size : Math.min(next, type.size)) - offset;
            for (Property property : one.getValue()) {
                if (property.bit >= 0) {
                    putBit(out, offset, property, names);
                } else {
                    DataType is = fitting(property, room);
                    if (is != null) put(out, offset, is, property.name, names);
                }
            }
        }
        if (ours) type.struct.replaceWith(out);
    }

    /** Whether a class is a `UObject` as it is known here. */
    private boolean isObject(Type type) {
        int depth = 0;
        for (Type one = type; one != null && depth < MAX_DEPTH; one = one.parent, depth++) {
            if (one == object) return (object.size == 0x28 || object.size == 0x30) && object.struct != null;
        }
        return false;
    }

    /** What every object starts with. Properties do not describe it, but its size gives it away. */
    private void addObjectFields(Structure out, Set<String> names) throws Exception {
        put(out, 0, new PointerDataType(new PointerDataType(VoidDataType.dataType, types), types), "vftable", names);
        put(out, 8, UnsignedIntegerDataType.dataType, "ObjectFlags", names);
        put(out, 0xc, IntegerDataType.dataType, "InternalIndex", names);
        put(out, 0x10, classPointer(), "ClassPrivate", names);
        // The larger one has something for statistics at the end, or longer names in the middle.
        if (object.size != 0x28) return;
        put(out, 0x18, nameType(), "NamePrivate", names);
        put(out, 0x20, new PointerDataType(object.struct, types), "OuterPrivate", names);
    }

    /** Whether nothing with a name is there but what class recovery called by its offset. */
    private static boolean isFree(Structure struct, int offset, int size) {
        if (offset + size > struct.getLength()) return false;
        for (DataTypeComponent one : struct.getDefinedComponents()) {
            if (one.getOffset() + one.getLength() <= offset || one.getOffset() >= offset + size) continue;
            String name = one.getFieldName();
            if (name != null && !name.startsWith("field_0x")) return false;
        }
        return true;
    }

    private static String unique(String name, int offset, Set<String> names) {
        return names.add(name) ? name : name + "_0x" + Integer.toHexString(offset);
    }

    private void put(Structure out, int offset, DataType type, String name, Set<String> names) {
        if (type.getLength() < 1 || !isFree(out, offset, type.getLength())) return;
        out.replaceAtOffset(offset, type, type.getLength(), unique(name, offset, names), null);
    }

    private void putBit(Structure out, int offset, Property bit, Set<String> names) {
        for (DataTypeComponent one : out.getDefinedComponents()) {
            if (one.isBitFieldComponent() || one.getOffset() > offset
                    || one.getOffset() + one.getLength() <= offset) continue;
            String name = one.getFieldName();
            if (name != null && !name.startsWith("field_0x")) return;
            out.clearAtOffset(offset);
        }
        try {
            out.insertBitFieldAt(offset, 1, bit.bit, ByteDataType.dataType, 1,
                unique(bit.name, offset, names), null);
        } catch (InvalidDataTypeException | IndexOutOfBoundsException e) {
            // The byte stays without a name.
        }
    }

    /** The type of a property if that fits, or else just so many bytes, which still have its name. */
    private DataType fitting(Property property, int room) throws Exception {
        DataType one = type(property);
        if (one != null && (long) one.getLength() * property.count <= room) {
            return property.count == 1 ? one : new ArrayDataType(one, property.count, one.getLength());
        }
        // The size of what the tables do not describe is unknown, and what follows may be hidden.
        return room > 0 ? Undefined1DataType.dataType : null;
    }

    private DataType type(Property property) throws Exception {
        switch (property.kind) {
            case BYTE:
                DataType byName = enumType(property.link, 1);
                return byName == null ? ByteDataType.dataType : byName;
            case 0x01: return SignedByteDataType.dataType;
            case 0x02: return ShortDataType.dataType;
            case 0x03:
            case 0x08: return IntegerDataType.dataType;
            case 0x04: return LongLongDataType.dataType;
            case 0x05: return UnsignedShortDataType.dataType;
            case 0x06:
            case 0x09: return UnsignedIntegerDataType.dataType;
            case 0x07: return UnsignedLongLongDataType.dataType;
            case 0x0a: return FloatDataType.dataType;
            case 0x0b: return DoubleDataType.dataType;
            case BOOL: return BooleanDataType.dataType;
            case SOFT_CLASS:
            case LAZY_OBJECT:
            case SOFT_OBJECT:
                // More follows, of a size that depends on the version.
                return structure("FPersistentObjectPtr", weakPointer(), "WeakPtr");
            case WEAK_OBJECT: return weakPointer();
            case CLASS: return classPointer();
            case OBJECT:
                Function getter = resolve(property.link);
                Type target = getter == null ? null : getters.get(getter);
                return objectPointer(target);
            case INTERFACE:
                return structure("FScriptInterface", objectPointer(null), "ObjectPointer",
                    new PointerDataType(VoidDataType.dataType, types), "InterfacePointer");
            case NAME_KIND: return nameType();
            case STRING:
                return structure("FString", new PointerDataType(WideChar16DataType.dataType, types), "Data",
                    IntegerDataType.dataType, "ArrayNum", IntegerDataType.dataType, "ArrayMax");
            case ARRAY: return arrayType(property);
            case MAP: return containerType("TMap", property);
            case SET: return containerType("TSet", property);
            case STRUCT:
                Type struct = structTables.get(tableIn(property.link));
                return struct == null ? null : struct.struct;
            case DELEGATE:
                return structure("FScriptDelegate", weakPointer(), "Object", nameType(), "FunctionName");
            case MULTICAST:
                return structure("FMulticastScriptDelegate", new PointerDataType(VoidDataType.dataType, types),
                    "InvocationList", IntegerDataType.dataType, "ArrayNum", IntegerDataType.dataType, "ArrayMax");
            case SPARSE_MULTICAST:
                return structure("FSparseDelegate", BooleanDataType.dataType, "bIsBound");
            case TEXT:
                return structure("FText", new PointerDataType(VoidDataType.dataType, types), "TextData");
            case ENUM:
                DataType number = property.inner.isEmpty() ? null : type(property.inner.get(0));
                if (number == null) return null;
                DataType named = enumType(property.link, number.getLength());
                return named == null ? number : named;
            default:
                return null;
        }
    }

    /** A structure of the engine, made of pairs of a type and a name. */
    private DataType structure(String name, Object... fields) {
        DataType known = made.get(name);
        if (known != null) return known;
        StructureDataType out = new StructureDataType(CATEGORY, name, 0, types);
        out.setDescription(OURS);
        for (int i = 0; i < fields.length; i += 2) out.add((DataType) fields[i], (String) fields[i + 1], null);
        known = types.addDataType(out, DataTypeConflictHandler.REPLACE_HANDLER);
        made.put(name, known);
        return known;
    }

    private DataType nameType() {
        return structure("FName", UnsignedIntegerDataType.dataType, "ComparisonIndex",
            UnsignedIntegerDataType.dataType, "Number");
    }

    private DataType weakPointer() {
        return structure("FWeakObjectPtr", IntegerDataType.dataType, "ObjectIndex",
            IntegerDataType.dataType, "ObjectSerialNumber");
    }

    private DataType objectPointer(Type to) {
        Structure struct = to != null && to.struct != null ? to.struct : object == null ? null : object.struct;
        return new PointerDataType(struct == null ? VoidDataType.dataType : struct, types);
    }

    private DataType classPointer() {
        for (Type type : classTables.values()) {
            if (type.code.equals("UClass")) return objectPointer(type);
        }
        return objectPointer(null);
    }

    private DataType arrayType(Property property) throws Exception {
        DataType item = property.inner.isEmpty() ? null : type(property.inner.get(0));
        String name = "TArray<" + (item == null ? "void" : item.getName().replace(" ", "")) + ">";
        return structure(name, new PointerDataType(item == null ? VoidDataType.dataType : item, types), "Data",
            IntegerDataType.dataType, "ArrayNum", IntegerDataType.dataType, "ArrayMax");
    }

    /** A map or a set, which both start with the array of what is in them. */
    private DataType containerType(String kind, Property property) throws Exception {
        StringJoiner names = new StringJoiner(",", kind + "<", ">");
        for (Property inner : property.inner) {
            DataType item = type(inner);
            names.add(item == null ? "void" : item.getName().replace(" ", ""));
        }
        return structure(names.toString(), new PointerDataType(VoidDataType.dataType, types), "Data",
            IntegerDataType.dataType, "ArrayNum", IntegerDataType.dataType, "ArrayMax");
    }

    private DataType enumType(long link, int size) throws Exception {
        Enumeration one = link == 0 ? null : enumTables.get(tableIn(link));
        if (one == null || one.ambiguous) return null;
        // One enum has one size. A property that says otherwise is only a number.
        if (one.type != null) return one.size == size ? one.type : null;
        EnumDataType out = new EnumDataType(CATEGORY, one.name, size, types);
        out.setDescription(OURS);
        Set<Long> values = new HashSet<>();
        for (Map.Entry<String, Long> value : one.values.entrySet()) {
            // Added by the header tool, often as a second name for the last value.
            if (value.getKey().endsWith("_MAX") && values.contains(value.getValue())) continue;
            try {
                out.add(value.getKey(), value.getValue());
                values.add(value.getValue());
            } catch (IllegalArgumentException e) {
                // The added one can be too large for the type.
            }
        }
        if (values.isEmpty()) return null;
        one.size = size;
        one.type = types.addDataType(out, DataTypeConflictHandler.REPLACE_HANDLER);
        return one.type;
    }

    // ---- Script functions ----

    /** Names a function Ghidra knows only by address. Anything named already is kept. */
    private boolean name(Function f, String name, Namespace scope) throws Exception {
        if (f.isThunk() || f.isExternal() || f.getSymbol().getSource() != SourceType.DEFAULT) return false;
        if (!symbols.getSymbols(name, scope).isEmpty()) return false;
        f.getSymbol().setNameAndNamespace(name, scope, SourceType.ANALYSIS);
        return true;
    }

    /** The state of a running script, as far as all versions agree on it. */
    private DataType frameType() {
        DataType pointer = new PointerDataType(VoidDataType.dataType, types);
        DataType bytes = new PointerDataType(ByteDataType.dataType, types);
        return structure("FFrame", pointer, "vftable", BooleanDataType.dataType, "bSuppressEventTag",
            BooleanDataType.dataType, "bAutoEmitLineTerminator", new ArrayDataType(Undefined1DataType.dataType, 6, 1),
            "padding", pointer, "Node", objectPointer(null), "Object", bytes, "Code", bytes, "Locals",
            pointer, "MostRecentProperty", bytes, "MostRecentPropertyAddress");
    }

    /**
     * Names the functions the engine calls for scripts, by the names a class registers them with.
     * All of them get an object of the class, the state of the script, and a place for the result.
     */
    private int nameNatives(List<Type> all) throws Exception {
        Map<String, Callable> known = new HashMap<>();
        for (Callable one : callables) {
            one.owner = classTables.get(tableIn(one.outer));
            if (one.owner != null) known.put(one.owner.at + " " + one.name, one);
        }
        Map<Function, List<Claim>> claims = new LinkedHashMap<>();
        for (Type type : all) {
            Function natives = type.natives == 0 || type.functions.isEmpty() ? null : resolve(type.natives);
            if (natives == null) continue;
            for (long list : referred(natives)) {
                for (int i = 0; i < MAX_ITEMS; i++) {
                    String name = text(word(list + 16L * i));
                    long target = word(list + 16L * i + 8);
                    if (name == null || !type.functions.contains(name) || !isCode(target)) break;
                    Function f = resolve(target);
                    if (f != null) claims.computeIfAbsent(f, k -> new ArrayList<>()).add(new Claim(type, name));
                }
            }
        }
        int count = 0;
        for (Map.Entry<Function, List<Claim>> one : claims.entrySet()) {
            classes.monitor().checkCancelled();
            if (classes.isLate()) break;
            Function f = one.getKey();
            Claim first = one.getValue().get(0);
            boolean single = one.getValue().size() == 1 && !first.owner.ambiguous;
            // The linker makes one of functions with the same code, and then no name is right.
            GhidraClass scope = single ? scope(first.owner) : null;
            if (scope != null && name(f, "exec" + plain(first.name), scope)) count++;
            Callable about = known.get(first.owner.at + " " + first.name);
            typeNative(f, one.getValue(), known, single ? about : null);
            if (single && about != null && f.getComment() == null) f.setComment(signature(about));
        }
        return count;
    }

    private void typeNative(Function f, List<Claim> claims, Map<String, Callable> known, Callable about)
            throws Exception {
        if (!CppClasses.isGuess(f) || f.isThunk()) return;
        Type context = claims.get(0).owner;
        for (Claim claim : claims) {
            Callable one = known.get(claim.owner.at + " " + claim.name);
            // For a static function it can be any object, and one with an interface has any class.
            boolean any = one == null || (one.flags & FUNCTION_STATIC) != 0
                || (claim.owner.flags & CLASS_INTERFACE) != 0;
            context = any ? null : common(context, claim.owner);
        }
        DataType result = new PointerDataType(VoidDataType.dataType, types);
        if (about != null) {
            for (Property property : readProperties(about.list, about.count)) {
                DataType is = (property.flags & RETURN_PARAMETER) == 0 ? null : type(property);
                if (is != null) result = new PointerDataType(is, types);
            }
        }
        List<Variable> parameters = new ArrayList<>();
        parameters.add(new ParameterImpl("Context", objectPointer(context), program));
        parameters.add(new ParameterImpl("Stack", new PointerDataType(frameType(), types), program));
        parameters.add(new ParameterImpl("Result", result, program));
        // The engine declares it like this. As a guess it would not outlast the next analysis.
        f.updateFunction(program.getCompilerSpec().getDefaultCallingConvention().getName(),
            new ReturnParameterImpl(VoidDataType.dataType, program), parameters,
            Function.FunctionUpdateType.DYNAMIC_STORAGE_ALL_PARAMS, true, SourceType.IMPORTED);
    }

    private static boolean derives(Type type, Type base) {
        int depth = 0;
        for (Type one = type; one != null && depth < MAX_DEPTH; one = one.parent, depth++) {
            if (one == base) return true;
        }
        return false;
    }

    /** The most derived class that both have, or null. */
    private static Type common(Type a, Type b) {
        for (int depth = 0; a != null && depth < MAX_DEPTH; a = a.parent, depth++) {
            if (derives(b, a)) return a;
        }
        return null;
    }

    /** The function as scripts see it: `bool SetHealth(float Value, FHitResult& Hit)`. */
    private String signature(Callable one) throws Exception {
        String result = "void";
        StringJoiner parameters = new StringJoiner(", ", "(", ")");
        for (Property property : readProperties(one.list, one.count)) {
            if ((property.flags & (PARAMETER | RETURN_PARAMETER)) == 0) continue;
            DataType is = type(property);
            String name = is == null ? "unknown" : is.getName().replace(" ", "");
            if ((property.flags & RETURN_PARAMETER) != 0) {
                result = name;
                continue;
            }
            String length = property.count > 1 ? "[" + property.count + "]" : "";
            parameters.add(name + ((property.flags & OUT_PARAMETER) != 0 ? "& " : " ") + property.name + length);
        }
        String about = (one.flags & FUNCTION_STATIC) != 0 ? "static " : "";
        return about + result + " " + one.owner.code + "::" + plain(one.name) + parameters;
    }

    /** Names the generated functions that hand the tables to the engine. */
    private int nameGenerated(List<Type> all) throws Exception {
        int count = 0;
        Map<Function, String> names = new LinkedHashMap<>();
        Set<Function> shared = new HashSet<>();
        for (Type type : all) {
            if (type.ambiguous) continue;
            if (type.isClass) {
                Function getter = resolve(type.getter);
                GhidraClass scope = scope(type);
                if (getter != null && getters.get(getter) == type && scope != null
                        && name(getter, "StaticClass", scope)) count++;
            }
            add(names, shared, type.at, "Z_Construct_" + (type.isClass ? "UClass_" : "UScriptStruct_") + type.code);
        }
        for (Map.Entry<Long, Enumeration> one : enumTables.entrySet()) {
            if (!one.getValue().ambiguous) add(names, shared, one.getKey(), "Z_Construct_UEnum_" + one.getValue().name);
        }
        for (Callable one : callables) {
            if (one.owner == null || one.owner.ambiguous) continue;
            add(names, shared, one.at, "Z_Construct_UFunction_" + one.owner.code + "_" + plain(one.name));
        }
        names.keySet().removeAll(shared);
        for (Map.Entry<Function, String> one : names.entrySet()) {
            if (name(one.getKey(), one.getValue(), program.getGlobalNamespace())) count++;
        }
        return count;
    }

    private void add(Map<Function, String> names, Set<Function> shared, long table, String name) {
        for (Reference r : program.getReferenceManager().getReferencesTo(classes.address(table))) {
            Function f = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
            if (f == null) continue;
            String other = names.putIfAbsent(f, name);
            if (other != null && !other.equals(name)) shared.add(f);
        }
    }

    // ---- Virtual methods ----

    /**
     * Finds the table of virtual methods of each class. Its constructor stores the table in the
     * object, and the class is registered with a function that calls the constructor.
     */
    private void findTables(List<Type> all) throws Exception {
        Map<Function, Type> makers = claim(all, type -> type.constructor);
        Map<Type, Function> called = new LinkedHashMap<>();
        Map<Type, Set<Long>> stored = new HashMap<>();
        for (Object[] one : classes.decompile(makers.keySet(), (f, high) -> new Object[] { f, made(high) })) {
            Type type = makers.get((Function) one[0]);
            if (one[1] instanceof Function) called.put(type, (Function) one[1]);
            else if (one[1] != null) stored.put(type, longs(one[1]));
        }
        Map<Function, Type> owners = new LinkedHashMap<>();
        Set<Function> shared = new HashSet<>();
        called.forEach((type, f) -> {
            if (owners.put(f, type) != null) shared.add(f);
        });
        owners.keySet().removeAll(shared);
        for (Object[] one : classes.decompile(owners.keySet(), (f, high) -> new Object[] { f, stores(high, 0) })) {
            stored.put(owners.get((Function) one[0]), longs(one[1]));
        }
        Map<Long, Integer> uses = new HashMap<>();
        // From the top, since what a base stores first says which one is left.
        for (Type type : byDepth(all)) {
            Set<Long> tables = stored.get(type);
            if (tables == null) continue;
            for (Type base = type.parent; base != null; base = base.parent) tables.remove(base.table);
            if (tables.size() != 1) continue;
            type.table = tables.iterator().next();
            uses.merge(type.table, 1, Integer::sum);
        }
        for (Type type : all) {
            // One table for two classes is folded, and says nothing about either.
            if (type.table == 0 || uses.get(type.table) != 1) type.table = 0;
            else type.slots = slots(type.table);
        }
        for (Map.Entry<Function, Type> one : owners.entrySet()) {
            Type type = one.getValue();
            GhidraClass scope = type.table == 0 || type.ambiguous ? null : scope(type);
            if (scope == null) continue;
            Function f = one.getKey();
            name(f, type.code, scope);
            if (f.getParentNamespace().equals(scope) && CppClasses.isGuess(f)) {
                constructors.put(f, new Object[] { type });
            }
        }
    }

    @SuppressWarnings("unchecked")
    private static Set<Long> longs(Object set) {
        return new TreeSet<>((Set<Long>) set);
    }

    private interface Link {
        long of(Type type);
    }

    /** The functions that belong to one class only, with the class. */
    private Map<Function, Type> claim(List<Type> all, Link link) throws Exception {
        Map<Function, Type> out = new LinkedHashMap<>();
        Set<Function> shared = new HashSet<>();
        for (Type type : all) {
            Function f = link.of(type) == 0 ? null : resolve(link.of(type));
            if (f != null && out.put(f, type) != null) shared.add(f);
        }
        out.keySet().removeAll(shared);
        return out;
    }

    private static int depth(Type type) {
        int depth = 0;
        for (Type one = type.parent; one != null && depth < MAX_DEPTH; one = one.parent) depth++;
        return depth;
    }

    private static List<Type> byDepth(List<Type> all) {
        List<Type> out = new ArrayList<>(all);
        out.removeIf(type -> !type.isClass);
        out.sort(Comparator.comparingInt(UnrealEngine::depth));
        return out;
    }

    /**
     * What the function to make an object does: the constructor it calls with the object, or the
     * tables it stores there when the constructor is part of it. The object comes from the
     * initializer, which is what the function gets.
     */
    private Object made(HighFunction high) {
        Function called = null;
        int calls = 0;
        boolean stores = false;
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            stores |= op.getOpcode() == PcodeOp.STORE;
            if (op.getOpcode() == PcodeOp.CALLIND) calls++;
            if (op.getOpcode() != PcodeOp.CALL) continue;
            calls++;
            if (op.getNumInputs() > 1 && isLoadedObject(op.getInput(1))) {
                called = program.getFunctionManager().getFunctionAt(op.getInput(0).getAddress());
            }
        }
        if (calls == 1 && !stores && called != null) {
            if (called.isThunk()) called = called.getThunkedFunction(true);
            return called.isExternal() ? null : called;
        }
        return stores ? stores(high, 1) : null;
    }

    private boolean isLoadedObject(Varnode v) {
        for (int i = 0; i < 16 && v.getDef() != null && CppClasses.isCopy(v.getDef()); i++) v = v.getDef().getInput(0);
        PcodeOp op = v.getDef();
        CppClasses.Place from = op != null && op.getOpcode() == PcodeOp.LOAD ? classes.trace(op.getInput(1)) : null;
        return from != null && isGiven(from.root);
    }

    private boolean isGiven(Varnode v) {
        return v != null && v.isInput() && v.getAddress().equals(classes.thisStorage.getMinAddress());
    }

    /** The tables stored at the start of an object that is given, or read from what is given. */
    private Set<Long> stores(HighFunction high, int loads) {
        Set<Long> out = new TreeSet<>();
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.STORE || op.getInput(2).getSize() != 8) continue;
            CppClasses.Place to = classes.trace(op.getInput(1));
            boolean start = loads == 0 ? to != null && to.offset == 0 && isGiven(to.root)
                : isLoadedObject(op.getInput(1));
            CppClasses.Place what = start ? classes.trace(op.getInput(2)) : null;
            if (what != null && what.root == null && isData(what.offset) && isCode(word(what.offset))) {
                out.add(what.offset);
            }
        }
        return out;
    }

    /**
     * The methods in a table. It has no length, and the next one can follow without a gap. But
     * code refers to the start of every table, as else the linker would have left it out.
     */
    private List<Address> slots(long table) {
        List<Address> out = new ArrayList<>();
        for (int i = 0; i < MAX_SLOTS; i++) {
            long at = table + 8L * i;
            long target = word(at);
            if (!isCode(target)) break;
            if (i > 0 && program.getReferenceManager().hasReferencesTo(classes.address(at))) break;
            out.add(classes.address(target));
        }
        return out;
    }

    private int nameMethods(List<Type> all) throws Exception {
        Map<Function, Object[]> owned = new LinkedHashMap<>();
        Set<Function> unclear = new HashSet<>();
        for (Type type : byDepth(all)) {
            if (type.slots == null || type.ambiguous) continue;
            Type base = type.parent;
            // A base without a known table could be the one that has the method.
            boolean sure = base == null || (base.slots != null && base.slots.size() <= type.slots.size());
            for (int i = 0; i < type.slots.size(); i++) {
                Address target = type.slots.get(i);
                if (base != null && base.slots != null && i < base.slots.size()
                        && base.slots.get(i).equals(target)) continue;
                Function f = resolve(CppClasses.value(target));
                if (f == null) continue;
                if (!sure || owned.put(f, new Object[] { type, i }) != null) unclear.add(f);
            }
        }
        owned.keySet().removeAll(unclear);
        owned.keySet().removeIf(f -> f.getBody().getNumAddresses() < FOLDABLE_BYTES && isCalled(f));
        int count = 0;
        List<Function> open = new ArrayList<>();
        for (Map.Entry<Function, Object[]> one : owned.entrySet()) {
            Function f = one.getKey();
            GhidraClass scope = scope((Type) one.getValue()[0]);
            if (scope == null) continue;
            if (name(f, "vfunc_" + one.getValue()[1], scope)) count++;
            if (f.getParentNamespace().equals(scope) && CppClasses.isGuess(f)) open.add(f);
        }
        open.addAll(constructors.keySet());
        owned.putAll(constructors);
        for (int i = 0; i < open.size() && !classes.isLate(); i += BATCH) {
            typeMethods(open.subList(i, Math.min(open.size(), i + BATCH)), owned);
        }
        return count;
    }

    private boolean isCalled(Function f) {
        for (Reference r : program.getReferenceManager().getReferencesTo(f.getEntryPoint())) {
            if (r.getReferenceType().isCall() && !r.getReferenceType().isComputed()) return true;
        }
        return false;
    }

    /** Gives methods the object as their first parameter, and keeps the others they are seen to use. */
    private void typeMethods(List<Function> some, Map<Function, Object[]> owned) throws Exception {
        List<Function> unsigned = new ArrayList<>(some);
        unsigned.removeIf(f -> f.getSignatureSource() != SourceType.DEFAULT);
        for (HighFunction high : classes.decompile(unsigned, (f, high) -> high)) {
            try {
                HighFunctionDBUtil.commitParamsToDatabase(high, true,
                    HighFunctionDBUtil.ReturnCommitOption.COMMIT_NO_VOID, SourceType.ANALYSIS);
            } catch (InvalidInputException e) {
                // A parameter in no register or stack slot. The function keeps what it had.
            }
        }
        for (Function f : some) {
            classes.monitor().checkCancelled();
            Type owner = (Type) owned.get(f)[0];
            Parameter first = f.getParameterCount() == 0 ? null : f.getParameter(0);
            if (owner.struct == null || first == null || first.isAutoParameter() || first.getLength() != 8
                    || !first.getVariableStorage().intersects(classes.thisStorage)) continue;
            if (!classes.isWindows()) {
                first.setDataType(new PointerDataType(owner.struct, types), SourceType.ANALYSIS);
                continue;
            }
            List<Variable> rest = new ArrayList<>();
            for (int i = 1; i < f.getParameterCount(); i++) {
                // Default names count positions, and `this` does not take one.
                rest.add(new ParameterImpl(null, f.getParameter(i).getDataType(), program));
            }
            // On Windows a constructor returns its object.
            Variable result = !constructors.containsKey(f) ? f.getReturn()
                : new ReturnParameterImpl(new PointerDataType(owner.struct, types), program);
            f.updateFunction("__thiscall", result, rest,
                Function.FunctionUpdateType.DYNAMIC_STORAGE_FORMAL_PARAMS, true, f.getSignatureSource());
        }
    }
}
