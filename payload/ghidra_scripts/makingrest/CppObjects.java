// Follows C++ objects through a program: from the constructor that stores their vtable, over
// the heap, the stack, globals, arguments and returned pointers, to the virtual calls made
// on them. `CppClasses.java` finds the classes and applies what is proven here.
//
// The rule of the language it builds on: only construction and destruction change the class
// of a live object, and both store a vtable. So code that never touches a vtable leaves the
// class of an object alone, whatever else it does with it.
import ghidra.program.model.address.Address;
import ghidra.program.model.lang.Register;
import ghidra.program.model.listing.*;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.pcode.*;
import ghidra.program.model.symbol.*;
import java.util.*;

class CppObjects {
    /** How many calls away from a constructor, or down from a caller, objects are followed. */
    private static final int ROUNDS = 3;
    private static final int MAX_CALLERS = 200;
    /** Rounds of the fixpoint; real programs settle in a few. */
    private static final int MAX_STEPS = 60;
    private static final int MAX_VALUES = 64;
    private static final int MAX_WORK = 4000;
    private static final int MAX_DEPTH = 300;
    private static final int MAX_NESTED = 30;
    /** Sections that list every function, whether or not its address is used. */
    private static final Set<String> UNWIND = Set.of(".pdata", ".eh_frame", ".eh_frame_hdr",
        ".ARM.exidx", ".ARM.extab", ".gcc_except_table");

    private enum Kind { CONSTANT, PARAMETER, STACK, RESULT, SUM, CHOICE, LOAD, AFTER, UNKNOWN }

    /** One value a function computes, kept without the decompilation it comes from. */
    private static class Node {
        final Kind kind;
        long number;
        Node[] in = {};
        /** Where a parameter arrives. */
        Address storage;
        /** The call of a `RESULT`, or the one a stack variable is read `AFTER`. */
        Event event;
        int block;
        int order;
        Node(Kind kind) {
            this.kind = kind;
        }
        Node(Kind kind, long number, Node... in) {
            this(kind);
            this.number = number;
            this.in = in;
        }
    }

    private enum What { STORE, CALL, RETURN }

    /** Something a function does that can matter to an object, in order within its block. */
    static class Event {
        final What what;
        final Address address;
        int block;
        int order;
        /** The function a direct call goes to. */
        Function callee;
        /** The pointer an indirect call goes through. */
        private Node target;
        private Node[] args = {};
        private Node result;
        private Node where;
        /** What a store writes, or a return gives back. */
        private Node value;
        /** What pointer-sized stack variables held before a call. */
        private final Map<Long, Node> slots = new HashMap<>();
        /** Bytes of the integer result the code goes on to use, not just hand on. */
        int read;
        Event(What what, Address address) {
            this.what = what;
            this.address = address;
        }
    }

    /** What one function does. */
    static class Facts {
        final Function function;
        /** Constructors return the object on ARM and in the Microsoft ABI. */
        boolean returnsFirst;
        private int[][] next;
        private final List<List<Event>> blocks = new ArrayList<>();
        final List<Event> events = new ArrayList<>();
        private final Map<Address, Node> parameters = new HashMap<>();
        /** Offsets from the first parameter at which this, or a function it calls, stores tables. */
        private final Set<Integer> offsets = new TreeSet<>();
        /** Whether it stores a table nobody knows where, or through another parameter. */
        private boolean unplaced;
        private boolean storesElsewhere;
        Facts(Function function) {
            this.function = function;
        }
    }

    /** An address as `root + offset`; without a root it is a number. */
    private static class Value {
        final Node root;
        final long offset;
        Value(Node root, long offset) {
            this.root = root;
            this.offset = offset;
        }
        @Override
        public boolean equals(Object o) {
            return o instanceof Value && ((Value) o).root == root && ((Value) o).offset == offset;
        }
        @Override
        public int hashCode() {
            return System.identityHashCode(root) * 31 + Long.hashCode(offset);
        }
    }

    private static final Value NULL = new Value(null, 0);

    private enum Ask { EFFECT, RETURNED, ARGUMENT }

    /** A question about a whole function, answered by the fixpoint. */
    private static class Key {
        final Ask ask;
        final Function function;
        final int parameter;
        final long offset;
        Key(Ask ask, Function function, int parameter, long offset) {
            this.ask = ask;
            this.function = function;
            this.parameter = parameter;
            this.offset = offset;
        }
        @Override
        public boolean equals(Object o) {
            if (!(o instanceof Key)) return false;
            Key k = (Key) o;
            return k.ask == ask && k.function.equals(function) && k.parameter == parameter
                && k.offset == offset;
        }
        @Override
        public int hashCode() {
            return Objects.hash(ask, function, parameter, offset);
        }
    }

    /** In a set of tables: what the caller had there, and something nobody knows. */
    private static final Object INCOMING = "incoming";
    private static final Object UNKNOWN = "unknown";

    /** A constructor or destructor and the class it belongs to. */
    static class Lifecycle {
        final Function function;
        final CppClasses.Model owner;
        final boolean constructs;
        final boolean returnsFirst;
        /** The function in the vtable that calls this destructor and frees the object. */
        Function deleting;
        Lifecycle(Function function, CppClasses.Model owner, boolean constructs, boolean returnsFirst) {
            this.returnsFirst = returnsFirst;
            this.function = function;
            this.owner = owner;
            this.constructs = constructs;
        }
    }

    private final CppClasses classes;
    private final Program program;
    private final int pointerSize;
    private final Address firstArgument;
    private final Register stackPointer;

    private final Map<Function, Facts> facts = new LinkedHashMap<>();
    /** Functions whose prototype was looked for already. */
    private final Set<Function> asked = new HashSet<>();
    /** Functions the time did not suffice for, so what they do to objects is not known. */
    private final Set<Function> missing = new HashSet<>();
    /** Objects at fixed addresses whose class is certain, as the table each one points to. */
    private final Map<Long, CppClasses.Table> objects = new TreeMap<>();
    private final Map<CppClasses.Table, Long> starts = new HashMap<>();
    /** Functions whose address is stored somewhere, or that code Ghidra did not find may call. */
    private Set<Long> pointed;
    private final Map<Function, Map<Event, Facts>> callers = new HashMap<>();
    private final Map<Function, Boolean> direct = new HashMap<>();

    private final Map<Key, Set<Object>> answers = new LinkedHashMap<>();
    private boolean pending;
    private final Map<Node, Map<Long, List<Set<Object>>>> flows = new IdentityHashMap<>();
    private final Map<Node, Optional<Set<Value>>> pointers = new IdentityHashMap<>();
    /** Nodes looked at for one value; merged paths can multiply without end. */
    private int work;
    /** Questions being answered at once, each one because of the one before. */
    private int nested;

    CppObjects(CppClasses classes, Map<Long, CppClasses.Table> built) {
        this.classes = classes;
        program = classes.program;
        pointerSize = classes.pointerSize;
        firstArgument = classes.thisStorage.getMinAddress();
        stackPointer = program.getCompilerSpec().getStackPointer();
        objects.putAll(built);
        for (Map.Entry<Long, CppClasses.Table> entry : classes.tables.entrySet()) {
            starts.putIfAbsent(entry.getValue(), entry.getKey());
        }
    }

    Set<Function> functions() {
        return facts.keySet();
    }

    // ---- Reading functions ----

    /** Turns the parts of a decompilation that concern objects into nodes and events. */
    private class Reading {
        final Facts out;
        private final Map<Varnode, Node> nodes = new IdentityHashMap<>();
        private final Map<PcodeOp, Event> events = new IdentityHashMap<>();
        private final Map<PcodeOp, int[]> places = new IdentityHashMap<>();
        private final Map<Address, Event> calls = new HashMap<>();

        Reading(Function f, HighFunction high) {
            out = new Facts(f);
            out.returnsFirst = classes.returnsFirst(f, high, true, Set.of());
            List<PcodeBlockBasic> blocks = high.getBasicBlocks();
            Map<PcodeBlock, Integer> index = new IdentityHashMap<>();
            for (PcodeBlockBasic block : blocks) index.put(block, index.size());
            out.next = new int[blocks.size()][];
            for (PcodeBlockBasic block : blocks) {
                int at = index.get(block);
                out.next[at] = new int[block.getOutSize()];
                for (int i = 0; i < block.getOutSize(); i++) {
                    out.next[at][i] = index.getOrDefault(block.getOut(i), 0);
                }
                List<Event> here = new ArrayList<>();
                out.blocks.add(here);
                int order = 0;
                for (Iterator<PcodeOp> ops = block.getIterator(); ops.hasNext(); order++) {
                    PcodeOp op = ops.next();
                    places.put(op, new int[] { at, order });
                    What what = kind(op);
                    if (what == null) continue;
                    Event event = new Event(what, op.getSeqnum().getTarget());
                    event.block = at;
                    event.order = order;
                    here.add(event);
                    out.events.add(event);
                    events.put(op, event);
                    if (what == What.CALL) calls.put(event.address, event);
                }
            }
            for (Map.Entry<PcodeOp, Event> entry : events.entrySet()) fill(entry.getKey(), entry.getValue());
            for (PcodeOp op : places.keySet()) {
                if (op.getOpcode() != PcodeOp.INDIRECT || !isSlot(op.getOutput())) continue;
                Event call = calls.get(op.getSeqnum().getTarget());
                if (call != null) call.slots.put(op.getOutput().getOffset(), node(op.getInput(0), 0));
            }
        }

        private What kind(PcodeOp op) {
            switch (op.getOpcode()) {
                case PcodeOp.CALL:
                case PcodeOp.CALLIND:
                    return What.CALL;
                case PcodeOp.RETURN:
                    return What.RETURN;
                case PcodeOp.STORE:
                    return op.getInput(2).getSize() == pointerSize ? What.STORE : null;
                case PcodeOp.COPY:
                    // A global the decompiler shows as a variable.
                    return op.getOutput().isAddress() && isTable(op.getInput(0)) ? What.STORE : null;
                default:
                    return null;
            }
        }

        private boolean isTable(Varnode v) {
            Node node = node(v, 0);
            return node.kind == Kind.CONSTANT && classes.tables.containsKey(node.number);
        }

        private void fill(PcodeOp op, Event event) {
            switch (op.getOpcode()) {
                case PcodeOp.STORE:
                    event.where = node(op.getInput(1), 0);
                    event.value = node(op.getInput(2), 0);
                    break;
                case PcodeOp.COPY:
                    event.where = new Node(Kind.CONSTANT, CppClasses.value(op.getOutput().getAddress()));
                    event.value = node(op.getInput(0), 0);
                    break;
                case PcodeOp.RETURN:
                    event.value = op.getNumInputs() < 2 ? null : node(op.getInput(1), 0);
                    break;
                default:
                    event.args = new Node[op.getNumInputs() - 1];
                    for (int i = 0; i < event.args.length; i++) event.args[i] = node(op.getInput(i + 1), 0);
                    if (op.getOpcode() == PcodeOp.CALLIND) {
                        event.target = node(op.getInput(0), 0);
                    } else {
                        Function callee = program.getFunctionManager().getFunctionAt(op.getInput(0).getAddress());
                        event.callee = callee != null && callee.isThunk() ? callee.getThunkedFunction(true) : callee;
                    }
                    Varnode result = op.getOutput();
                    if (result != null && classes.isIntegerResult(result)
                            && CppClasses.isRead(result, new HashSet<>())) event.read = result.getSize();
            }
        }

        private boolean isSlot(Varnode v) {
            return v != null && v.getAddress().isStackAddress() && v.getSize() == pointerSize;
        }

        private Node node(Varnode v, int depth) {
            if (v.isConstant()) return new Node(Kind.CONSTANT, classes.mask(v.getOffset()));
            Node known = nodes.get(v);
            if (known != null) return known;
            PcodeOp def = v.getDef();
            boolean copied = def != null && CppClasses.isCopy(def);
            Node made;
            if (depth > MAX_DEPTH || (v.getSize() != pointerSize && !copied)) {
                made = new Node(Kind.UNKNOWN);
            } else if (v.isAddress() && !copied) {
                made = new Node(Kind.LOAD, 0, new Node(Kind.CONSTANT, CppClasses.value(v.getAddress())));
            } else if (def == null) {
                made = input(v);
            } else if (copied) {
                made = node(def.getInput(0), depth + 1);
            } else if (def.getOpcode() == PcodeOp.CALL || def.getOpcode() == PcodeOp.CALLIND) {
                Event call = events.get(def);
                if (call.result == null) call.result = new Node(Kind.RESULT);
                made = call.result;
                made.event = call;
            } else if (def.getOpcode() == PcodeOp.LOAD) {
                made = new Node(Kind.LOAD);
                nodes.put(v, made);
                made.in = new Node[] { node(def.getInput(1), depth + 1) };
            } else if (def.getOpcode() == PcodeOp.MULTIEQUAL) {
                made = new Node(Kind.CHOICE);
                // Loops lead back here.
                nodes.put(v, made);
                Node[] in = new Node[def.getNumInputs()];
                for (int i = 0; i < in.length; i++) in[i] = node(def.getInput(i), depth + 1);
                made.in = in;
            } else if (def.getOpcode() == PcodeOp.INDIRECT && isSlot(v)) {
                Event call = calls.get(def.getSeqnum().getTarget());
                made = new Node(call == null ? Kind.CHOICE : Kind.AFTER, v.getOffset());
                made.event = call;
                nodes.put(v, made);
                made.in = new Node[] { node(def.getInput(0), depth + 1) };
            } else {
                Long step = CppClasses.step(def);
                Node from = step == null ? null : node(def.getInput(0), depth + 1);
                made = from == null ? new Node(Kind.UNKNOWN)
                    : from.kind == Kind.CONSTANT ? new Node(Kind.CONSTANT, classes.mask(from.number + step))
                    : new Node(Kind.SUM, step, from);
            }
            int[] place = def == null ? null : places.get(def);
            if (place != null && made.kind == Kind.LOAD) {
                made.block = place[0];
                made.order = place[1];
            }
            nodes.put(v, made);
            return made;
        }

        private Node input(Varnode v) {
            if (!v.isInput()) return new Node(Kind.UNKNOWN);
            if (stackPointer != null && v.isRegister() && v.getAddress().equals(stackPointer.getAddress())) {
                return out.parameters.computeIfAbsent(v.getAddress(), k -> new Node(Kind.STACK));
            }
            return out.parameters.computeIfAbsent(v.getAddress(), k -> {
                Node made = new Node(Kind.PARAMETER);
                made.storage = k;
                return made;
            });
        }
    }

    private void scan(Collection<Function> functions) throws Exception {
        List<Function> todo = new ArrayList<>();
        for (Function f : functions) {
            if (!f.isThunk() && !f.isExternal() && !facts.containsKey(f)) todo.add(f);
        }
        if (todo.isEmpty()) return;
        for (Facts read : classes.decompile(todo, (f, high) -> new Reading(f, high).out)) {
            facts.put(read.function, read);
        }
        for (Function f : todo) {
            if (!facts.containsKey(f)) missing.add(f);
        }
        callers.clear();
        direct.clear();
        findReturning();
        forget();
    }

    /** A constructor also returns the object when one it calls last does. */
    private void findReturning() {
        Set<Function> known = new HashSet<>();
        for (Facts f : facts.values()) if (f.returnsFirst) known.add(f.function);
        for (boolean changed = !known.isEmpty(); changed;) {
            changed = false;
            for (Facts f : facts.values()) {
                if (f.returnsFirst || !classes.returnsFirst(f.function, null, true, known)) continue;
                f.returnsFirst = changed = true;
                known.add(f.function);
            }
        }
    }

    private void addUsers(long to, Set<Function> out) {
        for (Reference r : program.getReferenceManager().getReferencesTo(classes.address(to))) {
            Function f = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
            if (f != null && !f.isThunk()) out.add(f);
        }
    }

    /** Reads every function that can have an object in its hands whose class is provable. */
    void follow(Collection<Function> methods) throws Exception {
        Set<Function> next = new LinkedHashSet<>(methods);
        for (long table : classes.tables.keySet()) addUsers(table, next);
        for (long object : objects.keySet()) addUsers(object, next);
        scan(next);
        // Up to those who call a constructor, or a function that returns an object.
        for (int round = 0; round < ROUNDS; round++) {
            next = new LinkedHashSet<>();
            Set<Function> makers = settled(this::makers, Set.<Function>of());
            for (Function f : makers) addUsers(CppClasses.value(f.getEntryPoint()), next);
            next.removeAll(facts.keySet());
            next.addAll(declare(makers));
            if (next.isEmpty()) break;
            scan(next);
        }
        findBuiltObjects();
        next = new LinkedHashSet<>();
        for (long object : objects.keySet()) addUsers(object, next);
        scan(next);
        // Down to those who are handed one, and so to all their other callers.
        for (int round = 0; round < ROUNDS; round++) {
            Set<Function> handed = settled(this::handedObjects, Set.<Function>of());
            if (handed.isEmpty()) break;
            classes.commitPrototypes(handed);
            asked.addAll(handed);
            next = new LinkedHashSet<>(handed);
            for (Function f : handed) addUsers(CppClasses.value(f.getEntryPoint()), next);
            // Their callers were read when the arguments were still a guess.
            facts.keySet().removeAll(next);
            scan(next);
        }
        // Objects the last functions read turned out to change as well.
        findBuiltObjects();
    }

    /**
     * Without a prototype, the decompiler leaves out arguments that a caller only hands on.
     * Gives these functions one, and returns who has to be read again because of it.
     */
    private Set<Function> declare(Set<Function> functions) {
        Set<Function> open = new LinkedHashSet<>();
        for (Function f : functions) {
            if (f.getSignatureSource() == SourceType.DEFAULT && asked.add(f)) open.add(f);
        }
        classes.commitPrototypes(open);
        Set<Function> out = new LinkedHashSet<>(open);
        for (Function f : open) addUsers(CppClasses.value(f.getEntryPoint()), out);
        facts.keySet().removeAll(out);
        return out;
    }

    /** Functions that give their caller an object: constructors, and those that return one. */
    private Set<Function> makers() {
        Set<Function> out = new LinkedHashSet<>();
        for (Facts f : facts.values()) {
            Set<Object> returned = answer(new Key(Ask.RETURNED, f.function, 0, 0));
            if (!f.offsets.isEmpty() || (!returned.isEmpty() && !returned.contains(UNKNOWN))) out.add(f.function);
        }
        return out;
    }

    /** Functions given an object of a known class whose other callers can all be read. */
    private Set<Function> handedObjects() {
        Set<Function> out = new LinkedHashSet<>();
        for (Facts f : facts.values()) {
            for (Event event : f.events) {
                Function callee = event.callee;
                if (callee == null || facts.containsKey(callee) || out.contains(callee)
                        || missing.contains(callee)) continue;
                // A constructor or destructor that hands on its object shows no argument.
                if (event.args.length == 0 && !f.offsets.isEmpty() && !asked.contains(callee)
                        && callee.getSignatureSource() == SourceType.DEFAULT
                        && hasOnlyDirectCallers(callee)) out.add(callee);
                for (Node arg : event.args) {
                    Set<Object> tables = tablesAt(f, arg, 0, event);
                    if (tables == null || tables.isEmpty()) continue;
                    if (hasOnlyDirectCallers(callee)) out.add(callee);
                    break;
                }
            }
        }
        return out;
    }

    // ---- Values ----

    private void forget() {
        answers.clear();
        clearCaches();
        for (Facts f : facts.values()) {
            f.offsets.clear();
            f.unplaced = f.storesElsewhere = false;
        }
        for (boolean changed = true; changed;) {
            changed = false;
            clearCaches();
            for (Facts f : facts.values()) changed |= findOffsets(f);
        }
    }

    private void clearCaches() {
        flows.clear();
        pointers.clear();
    }

    private boolean findOffsets(Facts f) {
        boolean changed = false;
        Node self = f.parameters.get(firstArgument);
        for (Event event : f.events) {
            boolean stores = event.what == What.STORE && tableOf(event.value) != null;
            Facts callee = calleeOf(event);
            if (!stores && (callee == null || callee.offsets.isEmpty())) continue;
            Set<Value> to = places(f, stores ? event.where : event.args[0]);
            if (to == null) {
                f.unplaced |= stores;
                continue;
            }
            for (Value v : to) {
                if (v.root != null && v.root.kind == Kind.RESULT) f.unplaced |= stores && comesFrom(f, v.root, null);
                if (v.root == null || v.root.kind != Kind.PARAMETER) continue;
                if (v.root != self) {
                    f.storesElsewhere = true;
                } else if (Math.abs(v.offset) <= CppClasses.MAX_OBJECT) {
                    if (stores) changed |= f.offsets.add((int) v.offset);
                    else for (int inner : new ArrayList<>(callee.offsets)) {
                        // Recursion would add its own step for ever.
                        long at = v.offset + inner;
                        if (Math.abs(at) <= CppClasses.MAX_OBJECT && f.offsets.size() < MAX_VALUES) {
                            changed |= f.offsets.add((int) at);
                        }
                    }
                }
            }
        }
        return changed;
    }

    /**
     * Whether what a call returned may be the object it was given: one that starts at `root`,
     * or at any parameter if that is null.
     */
    private boolean comesFrom(Facts f, Node result, Node root) {
        for (Node arg : result.event.args) {
            Set<Value> given = places(f, arg);
            if (given == null) continue;
            for (Value v : given) {
                if (v.root == null || v.root == result) continue;
                if (root == null ? v.root.kind == Kind.PARAMETER : v.root == root) return true;
                if (v.root.kind == Kind.RESULT && v.root.event.order != result.event.order
                        && work++ < MAX_WORK && comesFrom(f, v.root, root)) return true;
            }
        }
        return false;
    }

    /** The function an event calls with an argument, if it was read. */
    private Facts calleeOf(Event event) {
        return event.what != What.CALL || event.callee == null || event.args.length == 0 ? null
            : facts.get(event.callee);
    }

    private interface Question<T> {
        T ask();
    }

    /** Asks until no new question about another function comes up. */
    private <T> T settled(Question<T> question, T otherwise) {
        for (int i = 0; i < MAX_STEPS; i++) {
            pending = false;
            T result = question.ask();
            if (!pending) return result;
            if (!solve()) return otherwise;
        }
        return otherwise;
    }

    /** Every answer starts empty and only grows, until all of them agree with each other. */
    private boolean solve() {
        for (int i = 0; i < MAX_STEPS; i++) {
            if (classes.isLate()) return false;
            pending = false;
            clearCaches();
            boolean changed = false;
            for (Key key : new ArrayList<>(answers.keySet())) {
                Set<Object> now = compute(key);
                if (now.equals(answers.get(key))) continue;
                answers.put(key, now);
                changed = true;
            }
            if (!changed && !pending) return true;
        }
        // Nothing half finished may be believed.
        for (Key key : answers.keySet()) answers.put(key, Set.of(UNKNOWN));
        clearCaches();
        return false;
    }

    private Set<Object> answer(Key key) {
        Set<Object> known = answers.get(key);
        if (known != null) return known;
        pending = true;
        answers.put(key, Set.of());
        return Set.of();
    }

    private Set<Object> compute(Key key) {
        Facts f = facts.get(key.function);
        Set<Object> out = new HashSet<>();
        switch (key.ask) {
            case EFFECT: {
                Node self = f == null ? null : f.parameters.get(firstArgument);
                if (self == null) return Set.of(missing.contains(key.function) ? UNKNOWN : INCOMING);
                for (Event event : f.events) {
                    if (event.what == What.RETURN) out.addAll(state(f, self, key.offset, event.block, event.order));
                }
                return out;
            }
            case RETURNED:
                if (f == null) return Set.of(UNKNOWN);
                for (Event event : f.events) {
                    if (event.what != What.RETURN) continue;
                    Set<Object> tables = event.value == null ? null : tablesAt(f, event.value, key.offset, event);
                    if (tables == null) return Set.of(UNKNOWN);
                    out.addAll(tables);
                }
                return out;
            default:
                Map<Event, Facts> calls = callersOf(key.function);
                if (calls == null || calls.isEmpty()) return Set.of(UNKNOWN);
                for (Map.Entry<Event, Facts> call : calls.entrySet()) {
                    Node[] args = call.getKey().args;
                    Set<Object> tables = key.parameter >= args.length ? null
                        : tablesAt(call.getValue(), args[key.parameter], key.offset, call.getKey());
                    if (tables == null) return Set.of(UNKNOWN);
                    out.addAll(tables);
                }
                return out;
        }
    }

    /**
     * Every value a node can have, or null when that is not known. Without `loads`, a pointer
     * read from memory stands for itself: it is some object, but not one followed here.
     */
    private Set<Value> values(Facts f, Node node, boolean loads, Set<Node> path) {
        if (++work > MAX_WORK) return null;
        switch (node.kind) {
            case CONSTANT:
                return Set.of(new Value(null, node.number));
            case PARAMETER:
            case STACK:
                return Set.of(new Value(node, 0));
            case RESULT: {
                Facts callee = node.event.callee == null ? null : facts.get(node.event.callee);
                if (callee != null && callee.returnsFirst && node.event.args.length > 0) {
                    return values(f, node.event.args[0], loads, path);
                }
                return Set.of(new Value(node, 0));
            }
            case UNKNOWN:
                return null;
            default:
                break;
        }
        // Around a loop a value adds nothing to itself.
        if (!path.add(node)) return Set.of();
        try {
            if (node.kind == Kind.LOAD) {
                return loads ? contents(f, values(f, node.in[0], true, path), node)
                    : Set.of(new Value(node, 0));
            }
            if (node.kind == Kind.AFTER) {
                Set<Object> stored = afterCall(f, node);
                if (stored == null) return null;
                Set<Value> out = new HashSet<>();
                for (Object table : stored) {
                    if (table == UNKNOWN) return null;
                    if (table != INCOMING) {
                        out.add(new Value(null, starts.get(table)));
                        continue;
                    }
                    Set<Value> before = values(f, node.in[0], loads, path);
                    if (before == null) return null;
                    // A callee may change any variable it gets the address of, but not the
                    // class of a live object.
                    for (Value v : before) {
                        if (v.root != null || !classes.tables.containsKey(v.offset)) return null;
                    }
                    out.addAll(before);
                }
                return out;
            }
            Set<Value> out = new HashSet<>();
            for (Node in : node.in) {
                Set<Value> some = values(f, in, loads, path);
                if (some == null) return null;
                for (Value v : some) {
                    out.add(node.kind != Kind.SUM ? v : new Value(v.root,
                        v.root == null ? classes.mask(v.offset + node.number) : v.offset + node.number));
                }
            }
            return out.size() > MAX_VALUES ? null : out;
        } finally {
            path.remove(node);
        }
    }

    /** Starts a new question; one that comes up while answering another shares its limit. */
    private Set<Value> fresh(Facts f, Node node, boolean loads) {
        if (nested == 0) work = 0;
        if (nested >= MAX_NESTED) return null;
        nested++;
        Set<Value> out;
        try {
            out = values(f, node, loads, newPath());
        } finally {
            nested--;
        }
        // A null pointer is never followed, so it is no other possibility for an object.
        if (out == null || out.size() < 2 || !out.contains(NULL)) return out;
        out = new HashSet<>(out);
        out.remove(NULL);
        return out;
    }

    /** Where a pointer can lead, or null when that is not known. */
    private Set<Value> places(Facts f, Node node) {
        Optional<Set<Value>> known = pointers.get(node);
        if (known != null) return known.orElse(null);
        // Around a loop, a pointer kept on the stack can depend on itself.
        pointers.put(node, Optional.empty());
        Set<Value> out = fresh(f, node, false);
        if (out != null) pointers.put(node, Optional.of(out));
        // Something larger being looked at can be why this found nothing.
        else if (nested > 0) pointers.remove(node);
        return out;
    }

    private static Set<Node> newPath() {
        return Collections.newSetFromMap(new IdentityHashMap<>());
    }

    /** What a call leaves in a pointer-sized stack variable, for objects on the stack. */
    private Set<Object> afterCall(Facts f, Node node) {
        Event call = node.event;
        Set<Object> out = Set.of(INCOMING);
        for (int i = 0; i < call.args.length; i++) {
            Set<Value> given = places(f, call.args[i]);
            if (given == null) {
                if (changesTables(call, i)) return null;
                continue;
            }
            for (Value v : given) {
                if (v.root == null || v.root.kind != Kind.STACK) continue;
                Set<Object> effect = effect(call, i, node.number - v.offset);
                if (effect.equals(out)) continue;
                if (given.size() > 1) return null;
                out = effect;
            }
        }
        return out;
    }

    /** Whether a call may store a table through its argument `index`. */
    private boolean changesTables(Event call, int index) {
        Facts callee = calleeOf(call);
        if (callee == null) return call.callee != null && missing.contains(call.callee);
        return callee.unplaced || (index == 0 ? !callee.offsets.isEmpty() : callee.storesElsewhere);
    }

    /** What a call does to the table at `offset` from its argument `index`. */
    private Set<Object> effect(Event call, int index, long offset) {
        if (call.callee == null) return Set.of(INCOMING);
        Facts callee = facts.get(call.callee);
        if (callee == null) return Set.of(missing.contains(call.callee) ? UNKNOWN : INCOMING);
        if (callee.unplaced) return Set.of(UNKNOWN);
        if (index > 0) return Set.of(callee.storesElsewhere ? UNKNOWN : INCOMING);
        if (offset != (int) offset || !callee.offsets.contains((int) offset)) return Set.of(INCOMING);
        return answer(new Key(Ask.EFFECT, call.callee, 0, offset));
    }

    private CppClasses.Table tableOf(Node node) {
        return node.kind == Kind.CONSTANT ? classes.tables.get(node.number) : null;
    }

    /** The tables at `root + offset` when control reaches a place in the function. */
    private Set<Object> state(Facts f, Node root, long offset, int block, int order) {
        List<Set<Object>> entry = flows.computeIfAbsent(root, k -> new HashMap<>()).get(offset);
        if (entry == null) {
            entry = flow(f, root, offset);
            flows.get(root).put(offset, entry);
        }
        Set<Object> now = entry.get(block);
        for (Event event : f.blocks.get(block)) {
            if (event.order >= order) break;
            now = apply(f, event, root, offset, now);
        }
        return now;
    }

    /** The state on entry to each block. */
    private List<Set<Object>> flow(Facts f, Node root, long offset) {
        List<Set<Object>> entry = new ArrayList<>();
        for (int i = 0; i < f.blocks.size(); i++) entry.add(Set.of());
        if (entry.isEmpty()) return entry;
        // Before the call that returns it an object does not exist.
        if (root.kind == Kind.PARAMETER) entry.set(0, Set.of(INCOMING));
        Deque<Integer> todo = new ArrayDeque<>();
        boolean[] seen = new boolean[entry.size()];
        todo.add(0);
        seen[0] = true;
        while (!todo.isEmpty()) {
            int block = todo.poll();
            Set<Object> now = entry.get(block);
            for (Event event : f.blocks.get(block)) now = apply(f, event, root, offset, now);
            for (int next : f.next[block]) {
                Set<Object> merged = new HashSet<>(entry.get(next));
                if (!merged.addAll(now) && seen[next]) continue;
                entry.set(next, merged);
                seen[next] = true;
                todo.add(next);
            }
        }
        return entry;
    }

    private static Set<Object> with(Set<Object> known, Collection<Object> more) {
        Set<Object> out = new HashSet<>(known);
        out.addAll(more);
        return out;
    }

    private Set<Object> apply(Facts f, Event event, Node root, long offset, Set<Object> before) {
        if (event.what == What.STORE) {
            CppClasses.Table table = tableOf(event.value);
            Object stored = table == null ? UNKNOWN : table;
            Set<Value> to = places(f, event.where);
            // A table stored who knows where may be this one.
            if (to == null) return table == null ? before : with(before, Set.of(UNKNOWN));
            for (Value v : to) {
                if (table != null && v.root != null && v.root != root && v.root.kind == Kind.RESULT
                        && comesFrom(f, v.root, root)) return with(before, Set.of(UNKNOWN));
            }
            if (!to.contains(new Value(root, offset))) return before;
            return to.size() == 1 ? Set.of(stored) : with(before, Set.of(stored));
        }
        if (event.what != What.CALL) return before;
        if (event.result == root) {
            // The object comes into being here, with what the function it comes from stored.
            Facts callee = event.callee == null ? null : facts.get(event.callee);
            return callee == null ? Set.of(UNKNOWN)
                : answer(new Key(Ask.RETURNED, event.callee, 0, offset));
        }
        Set<Object> now = before;
        for (int i = 0; i < event.args.length; i++) {
            Set<Value> given = places(f, event.args[i]);
            if (given == null) {
                if (changesTables(event, i)) now = with(now, Set.of(UNKNOWN));
                continue;
            }
            for (Value v : given) {
                if (v.root != root) {
                    if (v.root != null && v.root.kind == Kind.RESULT && calleeOf(event) != null
                            && !calleeOf(event).offsets.isEmpty() && comesFrom(f, v.root, root)) {
                        now = with(now, Set.of(UNKNOWN));
                    }
                    continue;
                }
                Set<Object> effect = effect(event, i, offset - v.offset);
                if (effect.size() == 1 && effect.contains(INCOMING)) continue;
                Set<Object> after = new HashSet<>(effect);
                if (after.remove(INCOMING) || given.size() > 1) after.addAll(now);
                now = after;
            }
        }
        return now;
    }

    /** The tables at `offset` from where a pointer leads, just before an event; or null. */
    private Set<Object> tablesAt(Facts f, Node pointer, long offset, Event at) {
        Set<Value> places = places(f, pointer);
        if (places == null) return null;
        Set<Object> out = new HashSet<>();
        for (Value v : places) {
            if (v.equals(NULL)) continue;
            Set<Object> some = tablesAt(f, v, offset, at);
            if (some == null || some.contains(UNKNOWN)) return null;
            out.addAll(some);
        }
        return out;
    }

    private Set<Object> tablesAt(Facts f, Value v, long offset, Event at) {
        if (v.root == null) {
            CppClasses.Table table = writes(f, v.offset + offset) ? null : objects.get(v.offset + offset);
            return table == null ? null : Set.of(table);
        }
        if (v.root.kind == Kind.STACK) {
            Node slot = at.slots.get(v.offset + offset);
            Set<Value> held = slot == null ? null : fresh(f, slot, true);
            if (held == null) return null;
            Set<Object> out = new HashSet<>();
            for (Value value : held) {
                CppClasses.Table table = value.root == null ? classes.tables.get(value.offset) : null;
                if (table == null) return null;
                out.add(table);
            }
            return out;
        }
        return tablesAt(f, v, offset, at.block, at.order);
    }

    private Set<Object> tablesAt(Facts f, Value v, long offset, int block, int order) {
        if (v.root.kind != Kind.PARAMETER && v.root.kind != Kind.RESULT) return null;
        Set<Object> now = state(f, v.root, v.offset + offset, block, order);
        if (now.contains(UNKNOWN)) return null;
        if (!now.contains(INCOMING)) return now;
        int index = indexOf(f.function, v.root.storage);
        if (index < 0 || callersOf(f.function) == null) return null;
        Set<Object> given = answer(new Key(Ask.ARGUMENT, f.function, index, v.offset + offset));
        if (given.contains(UNKNOWN)) return null;
        Set<Object> out = with(now, given);
        out.remove(INCOMING);
        return out;
    }

    private static int indexOf(Function f, Address storage) {
        Parameter[] all = f.getParameters();
        for (int i = 0; i < all.length; i++) {
            VariableStorage at = all[i].getVariableStorage();
            if (at.getVarnodeCount() == 1 && at.getMinAddress().equals(storage)) return i;
        }
        return -1;
    }

    /** While a function builds an object at a fixed address, the object changes class. */
    private boolean writes(Facts f, long object) {
        for (Event event : f.events) {
            boolean stores = event.what == What.STORE && tableOf(event.value) != null;
            Facts callee = calleeOf(event);
            if (!stores && (callee == null || callee.offsets.isEmpty())) continue;
            Set<Value> to = places(f, stores ? event.where : event.args[0]);
            if (to == null) continue;
            for (Value v : to) {
                if (v.root != null) continue;
                if (stores ? v.offset == object : callee.offsets.contains((int) (object - v.offset))) return true;
            }
        }
        return false;
    }

    /** What a pointer-sized load from any of these addresses gives. */
    private Set<Value> contents(Facts f, Set<Value> from, Node load) {
        if (from == null) return null;
        Set<Value> out = new HashSet<>();
        for (Value v : from) {
            if (v.equals(NULL) && from.size() > 1) continue;
            if (v.root != null) {
                Set<Object> tables = tablesAt(f, v, 0, load.block, load.order);
                if (tables == null) return null;
                for (Object table : tables) out.add(new Value(null, starts.get(table)));
                continue;
            }
            long at = v.offset;
            CppClasses.Table object = objects.get(at);
            if (object != null) {
                if (writes(f, at)) return null;
                out.add(new Value(null, starts.get(object)));
                continue;
            }
            // Relocated tables are only written while the program is loaded.
            MemoryBlock block = classes.blockAt(at);
            Long value = block != null && (classes.isInTable(at) || !block.isWrite())
                ? classes.pointer(at) : null;
            if (value == null) return null;
            out.add(new Value(null, value));
        }
        return out;
    }

    // ---- Callers ----

    /** Every call of a function, or null if it can be called from elsewhere. */
    private Map<Event, Facts> callersOf(Function f) {
        if (callers.containsKey(f)) return callers.get(f);
        Map<Event, Facts> found = new LinkedHashMap<>();
        if (!hasOnlyDirectCallers(f)) {
            found = null;
        } else {
            for (Reference r : program.getReferenceManager().getReferencesTo(f.getEntryPoint())) {
                if (isUnwind(r)) continue;
                Function from = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
                Facts caller = from == null ? null : facts.get(from);
                Event call = null;
                if (caller != null) {
                    for (Event event : caller.events) {
                        if (event.address.equals(r.getFromAddress()) && f.equals(event.callee)) call = event;
                    }
                }
                // Unread, or dead code to the decompiler.
                if (call == null) {
                    found = null;
                    break;
                }
                found.put(call, caller);
            }
        }
        callers.put(f, found);
        return found;
    }

    private boolean isUnwind(Reference r) {
        MemoryBlock block = program.getMemory().getBlock(r.getFromAddress());
        return block != null && UNWIND.contains(block.getName());
    }

    private boolean hasOnlyDirectCallers(Function f) {
        return direct.computeIfAbsent(f, this::findOnlyDirectCallers);
    }

    private boolean findOnlyDirectCallers(Function f) {
        if (f.isThunk() || f.isExternal() || program.getSymbolTable().isExternalEntryPoint(f.getEntryPoint())) {
            return false;
        }
        int count = 0;
        for (Reference r : program.getReferenceManager().getReferencesTo(f.getEntryPoint())) {
            if (isUnwind(r)) continue;
            RefType type = r.getReferenceType();
            Function from = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
            if (!type.isFlow() || type.isComputed() || type.isOverride() || from == null || from.isThunk()
                    || ++count > MAX_CALLERS) return false;
        }
        return count > 0 && !pointed().contains(CppClasses.value(f.getEntryPoint()));
    }

    private Set<Long> pointed() {
        if (pointed != null) return pointed;
        pointed = new HashSet<>();
        try {
            classes.eachWord((at, value) -> {
                if (!classes.isCode(value)) return;
                pointed.add(value);
                // The low bit of an ARM pointer selects the instruction set.
                pointed.add(value & ~1L);
            });
            addUnseenCalls();
        } catch (Exception e) {
            // Without the whole picture every function may be called from elsewhere.
            pointed = new AbstractSet<Long>() {
                @Override
                public boolean contains(Object o) {
                    return true;
                }
                @Override
                public Iterator<Long> iterator() {
                    return Collections.emptyIterator();
                }
                @Override
                public int size() {
                    return 0;
                }
            };
        }
        return pointed;
    }

    /** Code Ghidra has not found can call a function too, and looks like this in the bytes. */
    private void addUnseenCalls() throws Exception {
        String processor = program.getLanguage().getProcessor().toString();
        boolean x86 = processor.equals("x86");
        boolean arm = processor.equals("ARM");
        if (!x86 && !arm && !processor.equals("AARCH64")) throw new IllegalStateException(processor);
        if (program.getMemory().isBigEndian()) throw new IllegalStateException("big endian");
        for (MemoryBlock block : program.getMemory().getBlocks()) {
            if (!block.isExecute() || !block.isInitialized() || block.isOverlay()) continue;
            byte[] bytes = new byte[(int) Math.min(block.getSize(), 1 << 29)];
            int size = block.getBytes(block.getStart(), bytes);
            java.nio.ByteBuffer code = java.nio.ByteBuffer.wrap(bytes, 0, Math.max(size, 0))
                .order(java.nio.ByteOrder.LITTLE_ENDIAN);
            long start = CppClasses.value(block.getStart());
            for (int i = 0; i + (x86 ? 5 : 4) <= size; i += x86 ? 1 : 4) {
                long target;
                if (x86) {
                    if ((bytes[i] & 0xfe) != 0xe8) continue;
                    target = classes.mask(start + i + 5 + code.getInt(i + 1));
                } else if (arm) {
                    if ((code.getInt(i) & 0x0e000000) != 0x0a000000) continue;
                    target = classes.mask(start + i + 8 + ((code.getInt(i) << 8) >> 6));
                } else {
                    if ((code.getInt(i) & 0x7c000000) != 0x14000000) continue;
                    target = start + i + ((code.getInt(i) << 6) >> 4);
                }
                if (!classes.isCode(target) || pointed.contains(target)) continue;
                if (program.getFunctionManager().getFunctionAt(classes.address(target)) == null) continue;
                if (program.getListing().getInstructionContaining(classes.address(start + i)) == null) {
                    pointed.add(target);
                }
            }
        }
    }

    // ---- Objects at fixed addresses ----

    /**
     * Objects that start-up code builds hold no pointer in the image. Their constructors store
     * one, directly or in a call that passes the address of the object.
     */
    private void findBuiltObjects() {
        objects.keySet().removeIf(this::hasOtherWriter);
        Set<Long> unclear = new HashSet<>();
        Map<Long, Set<CppClasses.Table>> built = settled(() -> builtObjects(unclear), null);
        if (built == null) objects.clear();
        for (Map.Entry<Long, Set<CppClasses.Table>> entry
                : (built == null ? Map.<Long, Set<CppClasses.Table>>of() : built).entrySet()) {
            CppClasses.Table initial = objects.remove(entry.getKey());
            if (initial != null) entry.getValue().add(initial);
            CppClasses.Table last = classes.mostDerived(entry.getValue());
            if (last != null && !hasOtherWriter(entry.getKey())) objects.put(entry.getKey(), last);
        }
        objects.keySet().removeAll(unclear);
        forget();
    }

    private Map<Long, Set<CppClasses.Table>> builtObjects(Set<Long> unclear) {
        Map<Long, Set<CppClasses.Table>> built = new TreeMap<>();
        unclear.clear();
        for (Facts f : facts.values()) {
            for (Event event : f.events) {
                CppClasses.Table table = event.what == What.STORE ? tableOf(event.value) : null;
                Facts callee = calleeOf(event);
                if (table == null && callee == null) continue;
                Set<Value> to = places(f, table != null ? event.where : event.args[0]);
                if (to == null) continue;
                for (Value v : to) {
                    if (v.root != null || v.equals(NULL)) continue;
                    if (table != null) {
                        built.computeIfAbsent(v.offset, k -> new LinkedHashSet<>()).add(table);
                        continue;
                    }
                    for (int offset : callee.offsets) {
                        long at = classes.mask(v.offset + offset);
                        for (Object one : effect(event, 0, offset)) {
                            if (one == UNKNOWN) unclear.add(at);
                            else if (one != INCOMING) {
                                built.computeIfAbsent(at, k -> new LinkedHashSet<>()).add((CppClasses.Table) one);
                            }
                        }
                    }
                }
            }
        }
        return built;
    }

    /** Whether code that was not read, or does not store a table there, writes the pointer. */
    private boolean hasOtherWriter(long object) {
        for (Reference r : program.getReferenceManager().getReferencesTo(classes.address(object))) {
            if (!r.getReferenceType().isWrite()) continue;
            Function f = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
            Facts known = f == null ? null : facts.get(f);
            if (known == null || !writes(known, object)) return true;
        }
        return false;
    }

    // ---- Constructors and destructors ----

    /** The class whose table a function stores at the start of its first argument, or null. */
    private CppClasses.Table ownTable(Facts f) {
        Node self = f.parameters.get(firstArgument);
        Set<CppClasses.Table> stored = new LinkedHashSet<>();
        for (Event event : f.events) {
            CppClasses.Table table = event.what == What.STORE ? tableOf(event.value) : null;
            if (table == null || self == null) continue;
            Set<Value> to = places(f, event.where);
            if (to == null) return null;
            if (to.size() == 1 && to.contains(new Value(self, 0))) stored.add(table);
        }
        CppClasses.Table last = classes.mostDerived(stored);
        return last == null || last.offset != 0 ? null : last;
    }

    /** Whether control can get from one event to a later one. */
    private static boolean leadsTo(Facts f, Event from, Event to) {
        if (from.block == to.block && from.order < to.order) return true;
        Deque<Integer> todo = new ArrayDeque<>();
        Set<Integer> seen = new HashSet<>();
        for (int next : f.next[from.block]) todo.add(next);
        while (!todo.isEmpty()) {
            int block = todo.poll();
            if (block == to.block) return true;
            if (!seen.add(block)) continue;
            for (int next : f.next[block]) todo.add(next);
        }
        return false;
    }

    /**
     * Constructors and destructors that belong to one class beyond doubt.
     *
     * Storing the table of a class is not enough: a struct whose first member has that class
     * does it too, once the constructor of the member is inlined. But code that builds an
     * object calls the constructor of a base right where it then puts the table of the
     * derived class, and only a base can be there. Destructors do the same the other way
     * round, and also show in the vtable, which has a function that destroys and then frees.
     */
    List<Lifecycle> lifecycles(Map<Function, CppClasses.Slot> methods) {
        return settled(() -> findLifecycles(methods), List.<Lifecycle>of());
    }

    private List<Lifecycle> findLifecycles(Map<Function, CppClasses.Slot> methods) {
        Map<Function, Lifecycle> found = new LinkedHashMap<>();
        Set<Function> doubtful = new HashSet<>();
        for (Facts caller : facts.values()) {
            for (Event call : caller.events) {
                Facts callee = calleeOf(call);
                CppClasses.Table own = callee == null || callee == caller ? null : ownTable(callee);
                if (own == null || own.owner.ambiguous) continue;
                Boolean constructs = roleAt(caller, call, own);
                boolean deletes = isDeleting(caller, call, own,
                    methods.get(caller.function), methods.get(callee.function));
                if (deletes && constructs == null) constructs = false;
                if (constructs == null) continue;
                if (constructs && !effect(call, 0, 0).equals(Set.of(own))) continue;
                Lifecycle one = new Lifecycle(callee.function, own.owner, constructs,
                    callee.returnsFirst);
                Lifecycle other = found.putIfAbsent(callee.function, one);
                if (other != null && other.constructs != constructs) doubtful.add(callee.function);
                if (deletes) (other == null ? one : other).deleting = caller.function;
            }
        }
        found.keySet().removeAll(doubtful);
        return new ArrayList<>(found.values());
    }

    /** Whether a call builds (true) or destroys (false) the base part of an object, or null. */
    private Boolean roleAt(Facts caller, Event call, CppClasses.Table own) {
        Set<Value> given = places(caller, call.args[0]);
        if (given == null || given.size() != 1) return null;
        Boolean role = null;
        for (Event store : caller.events) {
            CppClasses.Table table = store.what == What.STORE ? tableOf(store.value) : null;
            if (table == null || table.owner == own.owner || !given.equals(places(caller, store.where))
                    || !classes.isDirectBase(table.owner, own.owner, table.offset)) continue;
            boolean before = leadsTo(caller, call, store);
            boolean after = leadsTo(caller, store, call);
            if (before == after || (role != null && role != before)) return null;
            role = before;
        }
        return role;
    }

    /** Whether `caller` is the deleting destructor in a vtable, and the call its destructor. */
    private boolean isDeleting(Facts caller, Event call, CppClasses.Table own, CppClasses.Slot slot,
            CppClasses.Slot called) {
        Node self = caller.parameters.get(firstArgument);
        if (slot == null || self == null || slot.offset != 0 || slot.owner != own.owner) return false;
        Set<Value> whole = Set.of(new Value(self, 0));
        if (!whole.equals(places(caller, call.args[0]))) return false;
        List<Event> calls = new ArrayList<>();
        for (Event event : caller.events) {
            if (event.what == What.CALL) calls.add(event);
        }
        if (calls.size() != 2 || calls.get(0) != call) return false;
        Event free = calls.get(1);
        if (free.args.length == 0 || !whole.equals(places(caller, free.args[0]))) return false;
        if (calleeOf(free) != null && !calleeOf(free).offsets.isEmpty()) return false;
        // The Itanium ABI puts the two next to each other. The Microsoft one has only this
        // function there, which frees the object if asked to and returns its address.
        return slot.owner.itanium ? called != null && called.owner == slot.owner && called.offset == 0
                && called.index == slot.index - 1
            : caller.returnsFirst && free.block != call.block;
    }

    /** Functions that leave the table of a class at the start of their first argument. */
    Map<CppClasses.Model, Set<Function>> builders() {
        return settled(() -> {
            Map<CppClasses.Model, Set<Function>> out = new HashMap<>();
            for (Facts f : facts.values()) {
                CppClasses.Table own = ownTable(f);
                if (own != null && answer(new Key(Ask.EFFECT, f.function, 0, 0)).equals(Set.of(own))) {
                    out.computeIfAbsent(own.owner, k -> new HashSet<>()).add(f.function);
                }
            }
            return out;
        }, Map.of());
    }

    // ---- Results ----

    /** The table every object a function returns points to, by function; one class only. */
    Map<Function, CppClasses.Table> returnedObjects() {
        return settled(() -> {
            Map<Function, CppClasses.Table> out = new LinkedHashMap<>();
            for (Facts f : facts.values()) {
                if (f.returnsFirst) continue;
                Set<Object> tables = answer(new Key(Ask.RETURNED, f.function, 0, 0));
                if (tables.size() != 1 || tables.contains(UNKNOWN)) continue;
                out.put(f.function, (CppClasses.Table) tables.iterator().next());
            }
            return out;
        }, Map.of());
    }

    /** For each function, the tables that the objects given as each parameter can have. */
    Map<Function, Map<Integer, Set<CppClasses.Table>>> givenObjects() {
        return settled(() -> {
            Map<Function, Map<Integer, Set<CppClasses.Table>>> out = new LinkedHashMap<>();
            for (Facts f : facts.values()) {
                Map<Event, Facts> calls = callersOf(f.function);
                if (calls == null || calls.isEmpty()) continue;
                for (Node parameter : f.parameters.values()) {
                    int index = parameter.kind == Kind.PARAMETER ? indexOf(f.function, parameter.storage) : -1;
                    if (index < 0) continue;
                    Set<Object> tables = answer(new Key(Ask.ARGUMENT, f.function, index, 0));
                    if (tables.isEmpty() || tables.contains(UNKNOWN)) continue;
                    Set<CppClasses.Table> given = new LinkedHashSet<>();
                    for (Object table : tables) given.add((CppClasses.Table) table);
                    out.computeIfAbsent(f.function, k -> new TreeMap<>()).put(index, given);
                }
            }
            return out;
        }, Map.of());
    }

    /** Where a virtual call is made, through which slot if known, and what becomes of it. */
    static class VirtualCall {
        Address address;
        /** The slot of the first class to declare the method. */
        CppClasses.Slot root;
        /** The only method it can reach, or null. */
        Function target;
        int read;
    }

    List<VirtualCall> virtualCalls(Map<Function, CppClasses.Slot> methods) {
        return settled(() -> findVirtualCalls(methods), List.<VirtualCall>of());
    }

    private List<VirtualCall> findVirtualCalls(Map<Function, CppClasses.Slot> methods) {
        List<VirtualCall> out = new ArrayList<>();
        for (Facts f : facts.values()) {
            for (Event event : f.events) {
                if (event.target == null) continue;
                VirtualCall call = new VirtualCall();
                call.address = event.address;
                call.read = event.read;
                Set<Value> targets = fresh(f, event.target, true);
                if (targets != null && targets.size() == 1) {
                    long target = targets.iterator().next().offset;
                    if (targets.iterator().next().root == null && classes.isCode(target)) {
                        call.target = program.getFunctionManager().getFunctionAt(classes.address(target));
                    }
                }
                call.root = slotOf(f, event.target, methods.get(f.function));
                if (call.root != null || call.target != null) out.add(call);
            }
        }
        return out;
    }

    /** The slot a call reads its target from, when every object it can meet agrees. */
    private CppClasses.Slot slotOf(Facts f, Node target, CppClasses.Slot method) {
        if (target.kind != Kind.LOAD) return null;
        Node slot = target.in[0];
        long offset = 0;
        while (slot.kind == Kind.SUM) {
            offset += slot.number;
            slot = slot.in[0];
        }
        if (offset < 0 || offset % pointerSize != 0) return null;
        int index = (int) (offset / pointerSize);
        Node table = slot;
        if (table.kind == Kind.LOAD && method != null) {
            // A method knows the class of its own object, if not that of a derived one.
            Set<Value> object = places(f, table.in[0]);
            if (object != null && object.size() == 1) {
                Value v = object.iterator().next();
                if (v.root != null && v.root == f.parameters.get(classes.thisAddress(f.function))) {
                    CppClasses.Table own = method.owner.tables.get((int) v.offset + method.offset);
                    if (own != null && index < own.targets.size()) {
                        return classes.root(new CppClasses.Slot(own.owner, own.offset, index));
                    }
                }
            }
        }
        Set<Value> found = fresh(f, table, true);
        CppClasses.Slot root = null;
        if (found == null) return null;
        for (Value v : found) {
            CppClasses.Table one = v.root == null ? classes.tables.get(v.offset) : null;
            if (one == null || index >= one.targets.size()) return null;
            CppClasses.Slot next = classes.root(new CppClasses.Slot(one.owner, one.offset, index));
            if (root != null && !root.equals(next)) return null;
            root = next;
        }
        return root;
    }
}
