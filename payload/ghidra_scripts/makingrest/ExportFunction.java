// Export one function (at or containing the target RVA) as JSON for `re_decompile`.
// Args: <rva> <out.json>
//
// Before the final decompilation it settles types the saved analysis left open, from what
// the code around the function proves. Those changes last for this run only: the project is
// opened read-only.
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.data.BooleanDataType;
import ghidra.program.model.data.DataType;
import ghidra.program.model.data.DefaultDataType;
import ghidra.program.model.data.IntegerDataType;
import ghidra.program.model.data.PointerDataType;
import ghidra.program.model.data.Undefined;
import ghidra.program.model.data.VoidDataType;
import ghidra.program.model.lang.PrototypeModel;
import ghidra.program.model.lang.Register;
import ghidra.program.model.listing.CodeUnit;
import ghidra.program.model.listing.Data;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.FunctionIterator;
import ghidra.program.model.listing.FunctionManager;
import ghidra.program.model.listing.Library;
import ghidra.program.model.listing.VariableStorage;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.pcode.HighFunction;
import ghidra.program.model.pcode.HighFunctionDBUtil;
import ghidra.program.model.pcode.HighParam;
import ghidra.program.model.pcode.PcodeOp;
import ghidra.program.model.pcode.PcodeOpAST;
import ghidra.program.model.pcode.Varnode;
import ghidra.program.model.pcode.VarnodeAST;
import ghidra.program.model.symbol.Namespace;
import ghidra.program.model.symbol.Reference;
import ghidra.program.model.symbol.ReferenceIterator;
import ghidra.program.model.symbol.SourceType;
import java.io.FileWriter;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashSet;
import java.util.Iterator;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;

public class ExportFunction extends GhidraScript {
    private static final int REF_CAP = 2048;
    private static final int DECOMPILE_SECS = 60;
    /** Limits on the callees and callers decompiled to settle the types of one function. */
    private static final int CALLEE_CAP = 64;
    private static final int CALLER_CAP = 16;
    private static final int NEIGHBOUR_SECS = 5;
    private static final long SETTLE_MILLIS = 20_000;

    private DecompInterface ifc;
    /** The register integers and pointers are returned in, or null where there is none. */
    private Register returnRegister;
    private long settleUntil;

    private static String esc(String s) {
        if (s == null) return "";
        StringBuilder b = new StringBuilder();
        for (char c : s.toCharArray()) {
            switch (c) {
                case '\\': b.append("\\\\"); break;
                case '"': b.append("\\\""); break;
                case '\n': b.append("\\n"); break;
                case '\r': b.append("\\r"); break;
                case '\t': b.append("\\t"); break;
                default: b.append(c);
            }
        }
        return b.toString();
    }

    /** The name as pseudocode prints it: with its classes, without the DLL of an import. */
    private static String qualified(Function f) {
        StringBuilder name = new StringBuilder(f.getName());
        // A jump to a method takes the method's name, which must keep meaning the method.
        // Imports have no body here, so their jumps stand for them.
        if (f.isThunk() && f.getSymbol().getSource() == SourceType.DEFAULT
                && !f.getThunkedFunction(true).isExternal() && name.indexOf("thunk_") != 0) {
            name.insert(0, "thunk_");
        }
        Namespace scope = f.getParentNamespace();
        while (scope != null && !scope.isGlobal() && !(scope instanceof Library)) {
            name.insert(0, scope.getName() + "::");
            scope = scope.getParentNamespace();
        }
        return name.toString();
    }
    private static class Named {
        long rva;
        String name;
        Named(long rva, String name) { this.rva = rva; this.name = name; }
    }

    private static void appendNamed(StringBuilder sb, String key, List<Named> items) {
        sb.append(",\"").append(key).append("\":[");
        boolean first = true;
        for (Named n : items) {
            if (!first) sb.append(',');
            first = false;
            sb.append(n.rva);
        }
        sb.append("],\"").append(key).append("_names\":[");
        first = true;
        for (Named n : items) {
            if (!first) sb.append(',');
            first = false;
            sb.append("\"").append(esc(n.name)).append("\"");
        }
        sb.append("]");
    }

    // --- Types proved by the surrounding code ---

    private boolean timeLeft() {
        return System.currentTimeMillis() < settleUntil;
    }

    private HighFunction high(Function f) {
        DecompileResults res = ifc.decompileFunction(f, NEIGHBOUR_SECS, monitor);
        return res != null && res.decompileCompleted() ? res.getHighFunction() : null;
    }

    /** Whether the prototype is only Ghidra's own guess, so evidence may improve it. */
    private static boolean isGuess(Function f) {
        SourceType source = f.getSignatureSource();
        return !f.isExternal() && !f.isThunk() && !f.hasNoReturn() && !f.hasCustomVariableStorage()
            && (source == SourceType.DEFAULT || source == SourceType.ANALYSIS);
    }

    /** Functions called by address, the call sites of each in order. */
    private Map<Address, List<PcodeOp>> directCalls(HighFunction h) {
        Map<Address, List<PcodeOp>> calls = new TreeMap<>();
        Iterator<PcodeOpAST> ops = h.getPcodeOps();
        while (ops.hasNext()) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.CALL) continue;
            Function callee = getFunctionAt(op.getInput(0).getAddress());
            if (callee != null && callee.isThunk()) callee = callee.getThunkedFunction(true);
            if (callee == null || callee.isExternal()) continue;
            calls.computeIfAbsent(callee.getEntryPoint(), k -> new ArrayList<>()).add(op);
        }
        return calls;
    }

    /**
     * Ghidra recovers no prototypes in large programs, and then guesses the arguments of
     * each call from the call alone. The callee's own code says which it takes.
     */
    private boolean recoverCallees(HighFunction h) throws Exception {
        boolean changed = false;
        int tried = 0;
        for (Address entry : directCalls(h).keySet()) {
            Function callee = getFunctionAt(entry);
            if (!isGuess(callee) || callee.getSignatureSource() != SourceType.DEFAULT) continue;
            if (callee.equals(h.getFunction())) continue;
            if (tried++ >= CALLEE_CAP || !timeLeft()) break;
            changed |= commitPrototype(high(callee));
        }
        return changed;
    }

    private static boolean commitPrototype(HighFunction h) throws Exception {
        if (h == null) return false;
        HighFunctionDBUtil.commitParamsToDatabase(h, true,
            HighFunctionDBUtil.ReturnCommitOption.COMMIT_NO_VOID, SourceType.ANALYSIS);
        return true;
    }

    /** A value that appears at a call out of nothing: a register the call left behind. */
    private static boolean isLeftByCall(Varnode v) {
        PcodeOp def = v.getDef();
        return def != null && def.getOpcode() == PcodeOp.INDIRECT && def.getInput(0).isConstant();
    }

    /**
     * How many low bytes of `v` the code depends on. Passing a value on, as an argument or
     * a return value, says nothing: compilers leave junk above narrow ones. The caller
     * picks whether it counts as using every byte or none.
     */
    private static int bytesUsed(Varnode v, boolean countPassedOn, Set<Varnode> seen) {
        if (v == null || !seen.add(v)) return 0;
        int size = v.getSize();
        int used = 0;
        Iterator<PcodeOp> uses = v.getDescendants();
        while (uses != null && uses.hasNext() && used < size) {
            PcodeOp op = uses.next();
            Varnode out = op.getOutput();
            int here = size;
            switch (op.getOpcode()) {
                case PcodeOp.CALLIND:
                    if (op.getInput(0) == v) break;
                    here = countPassedOn ? size : 0;
                    break;
                case PcodeOp.CALL:
                case PcodeOp.CALLOTHER:
                case PcodeOp.RETURN:
                    here = countPassedOn ? size : 0;
                    break;
                case PcodeOp.INT_AND: {
                    Varnode mask = op.getInput(1);
                    here = bytesUsed(out, countPassedOn, seen);
                    if (mask.isConstant()) here = Math.min(here, bytesIn(mask.getOffset(), size));
                    break;
                }
                case PcodeOp.COPY:
                case PcodeOp.CAST:
                case PcodeOp.INDIRECT:
                case PcodeOp.MULTIEQUAL:
                case PcodeOp.INT_ZEXT:
                case PcodeOp.INT_ADD:
                case PcodeOp.INT_SUB:
                case PcodeOp.INT_MULT:
                case PcodeOp.INT_OR:
                case PcodeOp.INT_XOR:
                case PcodeOp.INT_NEGATE:
                case PcodeOp.INT_2COMP:
                    // Low bytes of these come from low bytes alone.
                    if (!out.isAddress()) here = bytesUsed(out, countPassedOn, seen);
                    break;
                case PcodeOp.INT_RIGHT: {
                    // Moves an older value down to carry it above a narrow result.
                    Varnode by = op.getInput(1);
                    if (op.getInput(0) != v || !by.isConstant() || out.isAddress()) break;
                    int part = bytesUsed(out, countPassedOn, seen);
                    here = part == 0 ? 0 : (int) Math.min(size, part + (by.getOffset() + 7) / 8);
                    break;
                }
                case PcodeOp.SUBPIECE: {
                    int part = Math.min(out.getSize(), bytesUsed(out, countPassedOn, seen));
                    here = part == 0 ? 0 : (int) op.getInput(1).getOffset() + part;
                    break;
                }
                case PcodeOp.PIECE: {
                    int whole = out.isAddress() ? out.getSize() : bytesUsed(out, countPassedOn, seen);
                    here = op.getInput(1) == v ? whole
                        : Math.max(0, whole - op.getInput(1).getSize());
                    break;
                }
                default:
                    break;
            }
            used = Math.max(used, Math.min(size, here));
        }
        return used;
    }

    /** Bytes needed to hold `value` as an unsigned number: none for zero. */
    private static int bytesIn(long value, int size) {
        int bytes = 8 - Long.numberOfLeadingZeros(value) / 8;
        return Math.min(size, value == 0 ? 0 : bytes);
    }

    /** How many bytes of the return register the code after `call` reads. */
    private int resultBytesRead(HighFunction caller, PcodeOp call, boolean countPassedOn) {
        Varnode result = call.getOutput();
        int read = bytesUsed(result, countPassedOn, new HashSet<>());
        long start = returnRegister.getAddress().getOffset();
        Iterator<PcodeOpAST> ops = caller.getPcodeOps(call.getSeqnum().getTarget());
        while (ops.hasNext()) {
            Varnode left = ops.next().getOutput();
            if (left == null || !left.isRegister() || !isLeftByCall(left)) continue;
            long at = left.getOffset() - start;
            if (at < 0 || at >= returnRegister.getMinimumByteSize()) continue;
            int used = bytesUsed(left, countPassedOn, new HashSet<>());
            if (used > 0) read = Math.max(read, (int) at + used);
        }
        return read;
    }

    /** What the values a function returns are made of. */
    private class Returned {
        int bytes;
        int returns;
        /** Some path leaves bytes of an older value above the result. */
        boolean carried;
        /** On some path those bytes were never set by this function. */
        boolean undefined;
        boolean truth = true;
        private final Set<Varnode> seen = new HashSet<>();

        Returned(HighFunction h) {
            Iterator<PcodeOpAST> ops = h.getPcodeOps();
            while (ops.hasNext()) {
                PcodeOp op = ops.next();
                if (op.getOpcode() != PcodeOp.RETURN || op.getNumInputs() < 2) continue;
                returns++;
                add(op.getInput(1));
            }
        }

        private void add(Varnode v) {
            if (!seen.add(v)) return;
            if (v.isConstant()) {
                long mask = v.getSize() >= 8 ? -1L : (1L << (8 * v.getSize())) - 1;
                bytes = Math.max(bytes, bytesIn(v.getOffset() & mask, v.getSize()));
                truth &= (v.getOffset() & mask) <= 1;
                return;
            }
            PcodeOp def = v.getDef();
            int op = def == null ? -1 : def.getOpcode();
            if (op == PcodeOp.COPY || op == PcodeOp.CAST) {
                add(def.getInput(0));
            } else if (op == PcodeOp.MULTIEQUAL) {
                for (Varnode in : def.getInputs()) add(in);
            } else if (op == PcodeOp.SUBPIECE && def.getInput(1).getOffset() == 0) {
                // What is above the part kept does not matter, but what is in it does.
                int before = bytes;
                add(def.getInput(0));
                bytes = Math.max(before, Math.min(bytes, v.getSize()));
            } else if (op == PcodeOp.INT_ZEXT) {
                low(def.getInput(0));
            } else if (op == PcodeOp.PIECE && above(def.getInput(0), def.getInput(1).getSize())) {
                low(def.getInput(1));
            } else if (op == PcodeOp.INT_AND && clears(def.getInput(1), v.getSize()) > 0) {
                // `xor al, al`: a zero under an older value.
                carried = true;
                undefined |= isUndefined(def.getInput(0), new HashSet<>());
                bytes = Math.max(bytes, clears(def.getInput(1), v.getSize()));
            } else if (op == PcodeOp.INT_LEFT && isZeroUnderOlder(def)) {
                bytes = Math.max(bytes, (int) def.getInput(1).getOffset() / 8);
            } else if (op == PcodeOp.CALLIND && isTrap(def.getInput(0))) {
                // `int 3` does not come back, so what Ghidra returns after it is no result.
                return;
            } else {
                undefined |= isUndefined(v, new HashSet<>());
                bytes = Math.max(bytes, v.getSize());
                truth = false;
            }
        }

        /** `xor al, al` again, where Ghidra knows the older value only without its low part. */
        private boolean isZeroUnderOlder(PcodeOp shift) {
            Varnode by = shift.getInput(1);
            if (!by.isConstant() || by.getOffset() == 0 || by.getOffset() % 8 != 0) return false;
            Varnode high = shift.getInput(0);
            PcodeOp def = high.getDef();
            if (def != null && def.getOpcode() == PcodeOp.INT_ZEXT) high = def.getInput(0);
            return above(high, (int) by.getOffset() / 8);
        }

        private void low(Varnode v) {
            bytes = Math.max(bytes, v.getSize());
            truth &= isTruth(v, new HashSet<>());
        }

        /** Whether `high` is what an older value had above the low `size` bytes. */
        private boolean above(Varnode high, int size) {
            if (isUndefined(high, new HashSet<>())) {
                carried = undefined = true;
                return true;
            }
            PcodeOp def = high.getDef();
            if (def == null || def.getOpcode() != PcodeOp.SUBPIECE) return false;
            Varnode older = def.getInput(0);
            long skipped = def.getInput(1).getOffset();
            PcodeOp shift = older.getDef();
            if (skipped == 0 && shift != null && shift.getInput(1) != null
                    && (shift.getOpcode() == PcodeOp.INT_RIGHT || shift.getOpcode() == PcodeOp.INT_SRIGHT)
                    && shift.getInput(1).isConstant() && shift.getInput(1).getOffset() % 8 == 0) {
                skipped = shift.getInput(1).getOffset() / 8;
                older = shift.getInput(0);
            }
            if (skipped != size) return false;
            carried = true;
            undefined |= isUndefined(older, new HashSet<>());
            return true;
        }
    }

    /** Whether a call goes to the handler of a software interrupt, printed as `swi(3)`. */
    private static boolean isTrap(Varnode target) {
        PcodeOp def = target.getDef();
        while (def != null && (def.getOpcode() == PcodeOp.COPY || def.getOpcode() == PcodeOp.CAST)) {
            def = def.getInput(0).getDef();
        }
        return def != null && def.getOpcode() == PcodeOp.CALLOTHER
            && def.getInput(1) != null && def.getInput(1).isConstant() && def.getInput(1).getOffset() == 3;
    }

    /** How many low bytes a mask like `0xffffff00` clears, or 0 for any other. */
    private static int clears(Varnode mask, int size) {
        if (!mask.isConstant()) return 0;
        long all = size >= 8 ? -1L : (1L << (8 * size)) - 1;
        for (int n = 1; n < size; n++) {
            if ((mask.getOffset() & all) == (all & ~((1L << (8 * n)) - 1))) return n;
        }
        return 0;
    }

    /** Whether on some path `v` is a return register nobody set: at entry, or after a call. */
    private boolean isUndefined(Varnode v, Set<Varnode> seen) {
        if (!seen.add(v)) return false;
        PcodeOp def = v.getDef();
        if (def == null) {
            long at = v.getOffset() - returnRegister.getAddress().getOffset();
            return v.isRegister() && v.isInput() && !(v.getHigh() instanceof HighParam)
                && at >= 0 && at < returnRegister.getMinimumByteSize();
        }
        switch (def.getOpcode()) {
            case PcodeOp.INDIRECT:
                return v.isRegister() && isLeftByCall(v);
            case PcodeOp.COPY:
            case PcodeOp.CAST:
            case PcodeOp.PIECE:
                return isUndefined(def.getInput(0), seen);
            case PcodeOp.MULTIEQUAL:
                for (Varnode in : def.getInputs()) {
                    if (isUndefined(in, seen)) return true;
                }
                return false;
            default:
                return false;
        }
    }

    private static boolean isTruth(Varnode v, Set<Varnode> seen) {
        if (v.isConstant()) return v.getOffset() == 0 || v.getOffset() == 1;
        if (!seen.add(v)) return true;
        PcodeOp def = v.getDef();
        if (def == null) return false;
        switch (def.getOpcode()) {
            case PcodeOp.COPY:
            case PcodeOp.CAST:
                return isTruth(def.getInput(0), seen);
            case PcodeOp.MULTIEQUAL:
                for (Varnode in : def.getInputs()) {
                    if (!isTruth(in, seen)) return false;
                }
                return true;
            case PcodeOp.INT_EQUAL:
            case PcodeOp.INT_NOTEQUAL:
            case PcodeOp.INT_LESS:
            case PcodeOp.INT_LESSEQUAL:
            case PcodeOp.INT_SLESS:
            case PcodeOp.INT_SLESSEQUAL:
            case PcodeOp.FLOAT_EQUAL:
            case PcodeOp.FLOAT_NOTEQUAL:
            case PcodeOp.FLOAT_LESS:
            case PcodeOp.FLOAT_LESSEQUAL:
            case PcodeOp.BOOL_NEGATE:
            case PcodeOp.BOOL_AND:
            case PcodeOp.BOOL_OR:
            case PcodeOp.BOOL_XOR:
                return true;
            default:
                return false;
        }
    }

    /**
     * Gives `f` a return type of the width its callers read. A caller cannot read bytes the
     * function did not promise, so the narrower guess was wrong, provided `f` does set them.
     */
    private boolean widenReturn(Function f, int read) throws Exception {
        int size = read <= 2 ? read : read <= 4 ? 4 : 8;
        DataType old = f.getReturnType();
        boolean unknown = old instanceof VoidDataType || old instanceof DefaultDataType;
        if (read <= (unknown ? 0 : old.getLength())) return false;
        // Without a committed prototype a return type alone would mean "takes nothing".
        if (!isGuess(f) || f.getSignatureSource() == SourceType.DEFAULT) return false;
        if (size > returnRegister.getMinimumByteSize()) return false;
        DataType wide = old instanceof BooleanDataType && size == 4
            ? IntegerDataType.dataType : Undefined.getUndefinedDataType(size);
        f.setReturnType(wide, SourceType.ANALYSIS);
        ifc.flushCache();
        HighFunction h = high(f);
        Returned returned = h == null ? null : new Returned(h);
        if (returned != null && returned.returns > 0 && !returned.undefined && !returned.carried) return true;
        f.setReturnType(old, SourceType.ANALYSIS);
        ifc.flushCache();
        return false;
    }

    private boolean widenCallees(HighFunction h) throws Exception {
        boolean changed = false;
        int tried = 0;
        for (Map.Entry<Address, List<PcodeOp>> callee : directCalls(h).entrySet()) {
            int read = 0;
            int declared = Integer.MAX_VALUE;
            for (PcodeOp call : callee.getValue()) {
                read = Math.max(read, resultBytesRead(h, call, false));
                declared = Math.min(declared, call.getOutput() == null ? 0 : call.getOutput().getSize());
            }
            if (read <= declared) continue;
            if (tried++ >= CALLEE_CAP || !timeLeft()) break;
            changed |= widenReturn(getFunctionAt(callee.getKey()), read);
        }
        return changed;
    }

    /** Unwind tables list every function, by an offset too short to be a pointer to call. */
    private boolean isUnwindEntry(Reference r) {
        Data data = r.getReferenceType().isFlow() ? null
            : currentProgram.getListing().getDefinedDataContaining(r.getFromAddress());
        Data item = data == null ? null
            : data.getPrimitiveAt((int) r.getFromAddress().subtract(data.getMinAddress()));
        return item != null && item.getLength() < currentProgram.getDefaultPointerSize();
    }

    /** Fits the function's own return type to what it sets and what its callers read. */
    private boolean settleReturn(Function f, HighFunction h) throws Exception {
        if (!isGuess(f)) return false;
        // Callers outside the program, or through a pointer, are never seen.
        boolean allSeen = !currentProgram.getSymbolTable().isExternalEntryPoint(f.getEntryPoint());
        Set<Function> callers = new HashSet<>();
        List<Function> ordered = new ArrayList<>();
        for (Reference r : getReferencesTo(f.getEntryPoint())) {
            if (isUnwindEntry(r)) continue;
            Function caller = getFunctionContaining(r.getFromAddress());
            if (!r.getReferenceType().isCall() || caller == null) {
                allSeen = false;
            } else if (ordered.size() >= CALLER_CAP) {
                allSeen &= callers.contains(caller);
            } else if (callers.add(caller)) {
                ordered.add(caller);
            }
        }
        int read = 0;
        int readAtMost = 0;
        for (Function caller : ordered) {
            HighFunction in = timeLeft() ? high(caller) : null;
            List<PcodeOp> calls = in == null ? null : directCalls(in).get(f.getEntryPoint());
            if (calls == null) {
                allSeen = false;
                continue;
            }
            for (PcodeOp call : calls) {
                read = Math.max(read, resultBytesRead(in, call, false));
                readAtMost = Math.max(readAtMost, resultBytesRead(in, call, true));
            }
        }
        Returned returned = new Returned(h);
        if (returned.returns > 0 && returned.carried && returned.bytes > 0) {
            int size = returned.bytes <= 2 ? returned.bytes : 4;
            // Bytes the function never set are no result. Bytes of an older value could be,
            // unless every caller is known and ignores them.
            boolean proved = returned.undefined ? read <= size
                : allSeen && read > 0 && readAtMost <= size;
            if (returned.bytes <= 4 && size < returnRegister.getMinimumByteSize() && proved) {
                if (f.getSignatureSource() == SourceType.DEFAULT) commitPrototype(h);
                f.setReturnType(size == 1 && returned.truth ? BooleanDataType.dataType
                    : Undefined.getUndefinedDataType(size), SourceType.ANALYSIS);
                return true;
            }
        }
        DataType shown = h.getFunctionPrototype().getReturnType();
        boolean none = shown == null || shown instanceof VoidDataType || shown instanceof DefaultDataType;
        if (read <= (none ? 0 : shown.getLength())) return false;
        // Its own prototype has to be known before its return type can be judged.
        boolean committed = f.getSignatureSource() == SourceType.DEFAULT && commitPrototype(h);
        if (widenReturn(f, read)) return true;
        // Kept, it would only fix the guess in place, junk included.
        if (committed) f.setSignatureSource(SourceType.DEFAULT);
        return false;
    }

    /**
     * Gives a global the size the function reads or writes it with, when the listing holds
     * only untyped pieces there and nothing refers to a later piece on its own. Otherwise
     * the pieces are real and Ghidra's overlap warning stays.
     */
    private boolean joinGlobals(HighFunction h) throws Exception {
        TreeMap<Address, Integer> sizes = new TreeMap<>();
        Iterator<VarnodeAST> nodes = h.locRange();
        while (nodes.hasNext()) {
            Varnode v = nodes.next();
            int size = v.getSize();
            if (v.isAddress()) {
                sizes.merge(v.getAddress(), size, Math::max);
            }
        }
        boolean changed = false;
        for (Map.Entry<Address, Integer> global : sizes.entrySet()) {
            Address at = global.getKey();
            int size = global.getValue();
            if (size != 2 && size != 4 && size != 8) continue;
            MemoryBlock block = currentProgram.getMemory().getBlock(at);
            if (block == null || block.isExecute() || !block.contains(at.add(size - 1))) continue;
            Address next = sizes.higherKey(at);
            if (next != null && next.subtract(at) < size) continue;
            if (!isUntyped(at, size)) continue;
            clearListing(at, at.add(size - 1));
            createData(at, Undefined.getUndefinedDataType(size));
            changed = true;
        }
        return changed;
    }

    private boolean isUntyped(Address at, int size) {
        Data first = currentProgram.getListing().getDefinedDataContaining(at);
        // One piece of the full size is already right.
        if (first != null && (!first.getMinAddress().equals(at) || first.getLength() >= size)) return false;
        for (int i = 0; i < size; i++) {
            Address here = at.add(i);
            CodeUnit unit = currentProgram.getListing().getCodeUnitContaining(here);
            if (!(unit instanceof Data)) return false;
            Data data = (Data) unit;
            if (data.isDefined() && !Undefined.isUndefined(data.getDataType())) return false;
            if (data.getMaxAddress().compareTo(at.add(size - 1)) > 0) return false;
            if (i == 0) continue;
            if (getReferencesTo(here).length > 0) return false;
            if (currentProgram.getSymbolTable().getPrimarySymbol(here) != null) return false;
        }
        return true;
    }

    /** Improves what the program says about `f` and its surroundings; true if it changed. */
    private boolean settleTypes(Function f, HighFunction h) {
        settleUntil = System.currentTimeMillis() + SETTLE_MILLIS;
        boolean changed = false;
        try {
            PrototypeModel model = currentProgram.getCompilerSpec().getDefaultCallingConvention();
            VariableStorage storage = model.getReturnLocation(PointerDataType.dataType, currentProgram);
            returnRegister = storage == null ? null : storage.getRegister();
            changed = joinGlobals(h);
            if (returnRegister == null || currentProgram.getLanguage().isBigEndian()) return changed;
            if (recoverCallees(h)) {
                changed = true;
                ifc.flushCache();
                HighFunction again = high(f);
                if (again == null) return true;
                h = again;
            }
            changed |= widenCallees(h);
            changed |= settleReturn(f, h);
        } catch (Exception e) {
            // Every step leaves a valid program, so what was settled so far still counts.
            println("types of " + f.getName() + " settled only in part: " + e);
            return true;
        }
        return changed;
    }

    /** The decompilation of `f`, or null when Ghidra could not complete it. */
    private DecompileResults decompile(Function f) {
        DecompileResults res = ifc.decompileFunction(f, DECOMPILE_SECS, monitor);
        return res != null && res.decompileCompleted() && res.getDecompiledFunction() != null
            ? res : null;
    }

    private DecompileResults decompileSettled(Function f) {
        long start = System.currentTimeMillis();
        DecompileResults first = decompile(f);
        // A function this slow would use up the time of the run if decompiled again.
        if (first == null || System.currentTimeMillis() - start > NEIGHBOUR_SECS * 1000L) return first;
        if (first.getHighFunction() == null || !settleTypes(f, first.getHighFunction())) return first;
        ifc.flushCache();
        DecompileResults settled = decompile(f);
        return settled == null ? first : settled;
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        long targetRva = Long.decode(args[0]);
        Address base = currentProgram.getImageBase();
        Address target = base.add(targetRva);
        Function f = getFunctionAt(target);
        if (f == null) f = getFunctionContaining(target);
        StringBuilder sb = new StringBuilder("{\"functions\":[");
        if (f != null) {
            long entry = f.getEntryPoint().subtract(base);
            long end = entry + 1;
            try {
                if (f.getBody() != null && !f.getBody().isEmpty()) {
                    end = f.getBody().getMaxAddress().subtract(base) + 1;
                }
            } catch (Exception e) {
                end = entry + 1;
            }
            ifc = new DecompInterface();
            // Without this a call to a sibling method prints a bare name that names nothing.
            DecompileOptions options = new DecompileOptions();
            options.grabFromProgram(currentProgram);
            options.setNamespaceStrategy(DecompileOptions.NamespaceStrategy.All);
            ifc.setOptions(options);
            ifc.openProgram(currentProgram);
            String body = "";
            // The listing says `undefined` for whatever analysis did not settle, even when the
            // decompiler works it out, so its own prototype is preferred.
            String signature = f.getSignature().toString();
            try {
                DecompileResults res = decompileSettled(f);
                if (res != null) {
                    body = res.getDecompiledFunction().getC();
                    String prototype = res.getDecompiledFunction().getSignature();
                    if (prototype != null && !prototype.trim().isEmpty()) {
                        signature = prototype.trim().replaceAll(";$", "");
                    }
                }
            } finally {
                ifc.dispose();
            }
            FunctionManager fm = currentProgram.getFunctionManager();
            List<Named> callees = new ArrayList<>();
            for (Function c : f.getCalledFunctions(monitor)) {
                if (callees.size() >= REF_CAP) break;
                Address entryPoint = c.getEntryPoint();
                if (!entryPoint.getAddressSpace().equals(base.getAddressSpace())) continue;
                callees.add(new Named(entryPoint.subtract(base), qualified(c)));
            }
            Collections.sort(callees, new Comparator<Named>() {
                @Override
                public int compare(Named a, Named b) { return Long.compare(a.rva, b.rva); }
            });
            List<Long> callers = new ArrayList<>();
            List<Named> callerNames = new ArrayList<>();
            ReferenceIterator refs = currentProgram.getReferenceManager().getReferencesTo(f.getEntryPoint());
            while (refs.hasNext() && callers.size() < REF_CAP) {
                Reference r = refs.next();
                Address fromAddress = r.getFromAddress();
                if (!fromAddress.getAddressSpace().equals(base.getAddressSpace())) continue;
                long from = fromAddress.subtract(base);
                if (!callers.contains(from)) {
                    callers.add(from);
                    Function caller = fm.getFunctionContaining(fromAddress);
                    callerNames.add(new Named(from, caller == null ? "" : qualified(caller)));
                }
            }
            Collections.sort(callerNames, new Comparator<Named>() {
                @Override
                public int compare(Named a, Named b) { return Long.compare(a.rva, b.rva); }
            });
            callers.clear();
            for (Named n : callerNames) callers.add(n.rva);

            sb.append("{\"name\":\"").append(esc(qualified(f))).append("\"");
            sb.append(",\"entry_rva\":").append(entry);
            sb.append(",\"end_rva\":").append(end);
            sb.append(",\"signature\":\"").append(esc(signature)).append("\"");
            sb.append(",\"pseudo_c\":\"").append(esc(body)).append("\"");
            appendNamed(sb, "callees", callees);
            appendNamed(sb, "callers", callerNames);
            sb.append(",\"xrefs\":[");
            boolean first = true;
            for (Long r : callers) {
                if (!first) sb.append(',');
                first = false;
                sb.append(r);
            }
            sb.append("]}");
        }
        sb.append("]}");
        try (FileWriter w = new FileWriter(args[1])) {
            w.write(sb.toString());
        }
    }
}
