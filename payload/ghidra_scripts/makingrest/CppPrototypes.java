// Settles what virtual methods return and take, from what holds for a whole family of them:
// every override returns what the first method does and is called the same way.
// `CppClasses.java` runs it.
//
// Only virtual calls lead to these methods, so what direct callers show does not help here;
// `ExportFunction.java` uses that for the functions it decompiles.
import ghidra.program.model.address.Address;
import ghidra.program.model.data.*;
import ghidra.program.model.lang.PrototypeModel;
import ghidra.program.model.lang.Register;
import ghidra.program.model.listing.*;
import ghidra.program.model.pcode.*;
import ghidra.program.model.symbol.Reference;
import ghidra.program.model.symbol.SourceType;
import java.util.*;

class CppPrototypes {
    /** How far back from a call to look for what its registers hold. */
    private static final int MAX_BACK = 400;

    private final CppClasses classes;
    private final Program program;

    CppPrototypes(CppClasses classes) {
        this.classes = classes;
        program = classes.program;
    }

    void settle(List<CppObjects.VirtualCall> calls) throws Exception {
        Map<CppClasses.Slot, List<Function>> families = new LinkedHashMap<>();
        for (Map.Entry<Function, CppClasses.Slot> one : classes.methods.entrySet()) {
            Function f = one.getKey();
            // Destructors return nothing, or the object, whatever the others in the slot do.
            if (classes.isLifecycle(f) || !CppClasses.isGuess(f)) continue;
            families.computeIfAbsent(classes.root(one.getValue()), k -> new ArrayList<>()).add(f);
        }
        Map<CppClasses.Slot, Integer> read = new HashMap<>();
        Map<CppClasses.Slot, List<Address>> sites = new HashMap<>();
        for (CppObjects.VirtualCall call : calls) {
            if (call.root == null) continue;
            read.merge(call.root, call.read, Math::max);
            sites.computeIfAbsent(call.root, k -> new ArrayList<>()).add(call.address);
        }
        settleReturns(families, read);
        dropLeftovers(families, sites);
    }

    // ---- Results ----

    /** Ghidra found no result, which it also does when a method uses the value itself. */
    private static boolean isOpen(DataType type) {
        return type == null || type instanceof VoidDataType || type == DataType.DEFAULT;
    }

    private void settleReturns(Map<CppClasses.Slot, List<Function>> families,
            Map<CppClasses.Slot, Integer> read) throws Exception {
        Set<Function> settled = new LinkedHashSet<>();
        Map<CppClasses.Slot, List<Function>> open = new LinkedHashMap<>();
        for (Map.Entry<CppClasses.Slot, List<Function>> family : families.entrySet()) {
            for (Function f : family.getValue()) {
                // The address of a returned object is given back too, but is not the result.
                if (classes.isBehindResult(f)) continue;
                if (isOpen(f.getReturnType())) {
                    open.computeIfAbsent(family.getKey(), k -> new ArrayList<>()).add(f);
                } else {
                    settled.add(f);
                }
            }
        }
        for (List<Function> family : families.values()) {
            if (family.stream().allMatch(settled::contains)) settled.removeAll(family);
        }
        Set<Function> clear = new HashSet<>(classes.decompile(settled,
            (f, high) -> isDefined(high) && isDeliberate(high) ? f : null));
        Map<Function, DataType> before = new LinkedHashMap<>();
        for (Map.Entry<CppClasses.Slot, List<Function>> one : open.entrySet()) {
            List<DataType> known = new ArrayList<>();
            for (Function f : families.get(one.getKey())) {
                if (clear.contains(f)) known.add(f.getReturnType());
            }
            DataType type = common(known, read.getOrDefault(one.getKey(), 0));
            if (type == null) continue;
            for (Function f : one.getValue()) {
                before.put(f, f.getReturnType());
                classes.setReturn(f, type);
            }
        }
        // It only is a result if the method does set it, on every path.
        Set<Function> right = new HashSet<>(classes.decompile(before.keySet(),
            (f, high) -> isDefined(high) ? f : null));
        int count = 0;
        for (Map.Entry<Function, DataType> one : before.entrySet()) {
            if (right.contains(one.getKey())) count++;
            else classes.setReturn(one.getKey(), one.getValue());
        }
        classes.print("settled the results of " + count + " virtual methods");
    }

    /** The type the family returns, given what some of it returns and what callers read. */
    private DataType common(List<DataType> known, int read) {
        DataType out = null;
        int size = read;
        for (DataType type : known) {
            boolean real = type instanceof AbstractFloatDataType;
            if (real && read > 0) return null;
            if (out == null) {
                out = type;
            } else if (!out.isEquivalent(type)) {
                if (real || out instanceof AbstractFloatDataType) return null;
                // Constants look wider than they are.
                out = Undefined.getUndefinedDataType(Math.min(out.getLength(), type.getLength()));
            }
        }
        if (out == null) return size > 0 ? Undefined.getUndefinedDataType(size) : null;
        // Nobody reads more than there is.
        if (size > out.getLength()) return Undefined.getUndefinedDataType(size);
        return out;
    }

    /** Whether every return gives back something the function has set or was given. */
    private static boolean isDefined(HighFunction high) {
        int returns = 0;
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.RETURN) continue;
            returns++;
            if (op.getNumInputs() < 2 || !isDefined(op.getInput(1), new HashSet<>())) return false;
        }
        return returns > 0;
    }

    private static boolean isDefined(Varnode v, Set<Varnode> seen) {
        if (v.isConstant() || v.isAddress() || !seen.add(v)) return true;
        PcodeOp def = v.getDef();
        if (def == null) return v.getHigh() instanceof HighParam;
        switch (def.getOpcode()) {
            case PcodeOp.INDIRECT:
                // A register the call left behind has no earlier value.
                return !def.getInput(0).isConstant() && isDefined(def.getInput(0), seen);
            case PcodeOp.COPY:
            case PcodeOp.CAST:
            case PcodeOp.SUBPIECE:
            case PcodeOp.INT_ZEXT:
            case PcodeOp.INT_SEXT:
                return isDefined(def.getInput(0), seen);
            case PcodeOp.PIECE:
                return isDefined(def.getInput(0), seen) && isDefined(def.getInput(1), seen);
            case PcodeOp.MULTIEQUAL:
                for (Varnode in : def.getInputs()) {
                    if (!isDefined(in, seen)) return false;
                }
                return true;
            default:
                return true;
        }
    }

    /**
     * Whether a function computes something only to return it. What a call left, or a value
     * with another use, can be in the register by chance.
     */
    private static boolean isDeliberate(HighFunction high) {
        for (Iterator<PcodeOpAST> ops = high.getPcodeOps(); ops.hasNext();) {
            PcodeOp op = ops.next();
            if (op.getOpcode() != PcodeOp.RETURN || op.getNumInputs() < 2) continue;
            Varnode v = op.getInput(1);
            while (v.getDef() != null && CppClasses.isCopy(v.getDef()) && v.getLoneDescend() != null) {
                v = v.getDef().getInput(0);
            }
            if (v.isConstant()) return true;
            PcodeOp def = v.getDef();
            if (def == null || v.getLoneDescend() == null) continue;
            switch (def.getOpcode()) {
                case PcodeOp.CALL:
                case PcodeOp.CALLIND:
                case PcodeOp.INDIRECT:
                case PcodeOp.MULTIEQUAL:
                    break;
                default:
                    return true;
            }
        }
        return false;
    }

    // ---- Parameters ----

    /**
     * Drops parameters that some call provably leaves unset. They come from registers a
     * method uses for its own work and the decompiler then sees passed to another call.
     */
    private void dropLeftovers(Map<CppClasses.Slot, List<Function>> families,
            Map<CppClasses.Slot, List<Address>> sites) throws Exception {
        Map<Function, Integer> keep = new LinkedHashMap<>();
        for (Map.Entry<CppClasses.Slot, List<Function>> family : families.entrySet()) {
            Map<Address, Boolean> unset = new HashMap<>();
            for (Function f : family.getValue()) {
                Parameter[] all = f.getParameters();
                int first = classes.isBehindResult(f) ? 2 : 1;
                for (int i = first; i < all.length; i++) {
                    Register register = all[i].getRegister();
                    if (register == null) continue;
                    boolean leftover = unset.computeIfAbsent(all[i].getVariableStorage().getMinAddress(), k -> {
                        for (Address site : sites.getOrDefault(family.getKey(), List.of())) {
                            if (isUnset(site, register.getBaseRegister())) return true;
                        }
                        return false;
                    });
                    if (leftover) {
                        keep.put(f, i);
                        break;
                    }
                }
            }
        }
        // A method that does work with it contradicts the call, and then nothing is clear.
        int count = 0;
        for (Function f : classes.decompile(keep.keySet(),
            (f, high) -> isOnlyPassedOn(f, high, keep.get(f)) ? f : null)) {
            truncate(f, keep.get(f));
            count++;
        }
        classes.print("dropped leftover parameters of " + count + " virtual methods");
    }

    private static boolean isOnlyPassedOn(Function f, HighFunction high, int from) {
        LocalSymbolMap symbols = high.getLocalSymbolMap();
        for (int i = from; i < symbols.getNumParams(); i++) {
            HighVariable variable = symbols.getParamSymbol(i).getHighVariable();
            if (variable == null) continue;
            for (Varnode v : variable.getInstances()) {
                if (v.isInput() && CppClasses.isRead(v, new HashSet<>())) return false;
            }
        }
        return symbols.getNumParams() >= from;
    }

    private void truncate(Function f, int count) throws Exception {
        setParameters(f, declared(f, count));
    }

    /** The first parameters of a function as they were declared, so without an implied `this`. */
    private List<Variable> declared(Function f, int count) throws Exception {
        List<Variable> out = new ArrayList<>();
        for (Parameter p : Arrays.copyOf(f.getParameters(), count)) {
            if (p.isAutoParameter()) continue;
            String name = p.getSource() == SourceType.DEFAULT ? null : p.getName();
            out.add(f.hasCustomVariableStorage()
                ? new ParameterImpl(name, p.getDataType(), p.getVariableStorage(), program)
                : new ParameterImpl(name, p.getDataType(), program));
        }
        return out;
    }

    private static void setParameters(Function f, List<Variable> params) throws Exception {
        f.updateFunction(f.getCallingConventionName(), f.getReturn(), params, f.hasCustomVariableStorage()
            ? Function.FunctionUpdateType.CUSTOM_STORAGE
            : Function.FunctionUpdateType.DYNAMIC_STORAGE_FORMAL_PARAMS, true, SourceType.ANALYSIS);
    }

    /**
     * Declares arguments that a function only hands on to another. Ghidra leaves them out
     * where the call was indirect, and with the target known they come from nowhere.
     */
    int addForwarded(Collection<Function> functions) throws Exception {
        Set<Function> next = new LinkedHashSet<>(functions);
        int count = 0;
        // Its callers may only hand on the argument as well.
        for (int round = 0; round < 3 && !next.isEmpty(); round++) {
            next.removeIf(f -> f.getSignatureSource() != SourceType.ANALYSIS || f.hasVarArgs()
                // There the callee removes its arguments, which says how many it has.
                || (classes.x86_32 && f.getStackPurgeSize() != 0));
            Map<Function, List<Object[]>> found = new LinkedHashMap<>();
            for (Object[] one : classes.decompile(next, (f, high) -> new Object[] { f, forwarded(high) })) {
                @SuppressWarnings("unchecked")
                List<Object[]> inputs = (List<Object[]>) one[1];
                if (!inputs.isEmpty()) found.put((Function) one[0], inputs);
            }
            next = new LinkedHashSet<>();
            for (Map.Entry<Function, List<Object[]>> one : found.entrySet()) {
                int added = 0;
                while (addNext(one.getKey(), one.getValue())) added++;
                if (added == 0) continue;
                count += added;
                for (Reference r : program.getReferenceManager()
                        .getReferencesTo(one.getKey().getEntryPoint())) {
                    Function caller = program.getFunctionManager().getFunctionContaining(r.getFromAddress());
                    if (caller != null && functions.contains(caller)) next.add(caller);
                }
            }
        }
        return count;
    }

    /** Values a function starts with that are no parameters but go straight to a call. */
    private static List<Object[]> forwarded(HighFunction high) {
        List<Object[]> out = new ArrayList<>();
        for (Iterator<VarnodeAST> all = high.locRange(); all.hasNext();) {
            Varnode v = all.next();
            boolean place = v.isRegister() || v.getAddress().isStackAddress();
            if (!v.isInput() || !place || v.getHigh() instanceof HighParam || !reachesCall(v, 0)) continue;
            // Its variable can have other uses later, so only what decides the register counts.
            DataType type = v.getHigh() == null ? null : v.getHigh().getDataType();
            if (!(type instanceof AbstractFloatDataType) || type.getLength() != v.getSize()) {
                type = Undefined.getUndefinedDataType(v.getSize());
            }
            out.add(new Object[] { v.getAddress(), type });
        }
        return out;
    }

    private static boolean reachesCall(Varnode v, int depth) {
        for (Iterator<PcodeOp> uses = v.getDescendants(); uses.hasNext() && depth < 8;) {
            PcodeOp op = uses.next();
            int code = op.getOpcode();
            if ((code == PcodeOp.CALL || code == PcodeOp.CALLIND) && op.getInput(0) != v) return true;
            if ((CppClasses.isCopy(op) || code == PcodeOp.SUBPIECE || code == PcodeOp.INT_ZEXT
                    || code == PcodeOp.INT_SEXT) && reachesCall(op.getOutput(), depth + 1)) return true;
        }
        return false;
    }

    /** Adds the one of these values that arrives where the next parameter would. */
    private boolean addNext(Function f, List<Object[]> inputs) throws Exception {
        int count = f.getParameterCount();
        for (Iterator<Object[]> all = inputs.iterator(); all.hasNext();) {
            Object[] input = all.next();
            DataType type = (DataType) input[1];
            List<Variable> params = declared(f, count);
            if (f.hasCustomVariableStorage()) {
                PrototypeModel model = f.getCallingConvention();
                if (model == null) model = program.getCompilerSpec().getDefaultCallingConvention();
                VariableStorage at = model.getArgLocation(count, f.getParameters(), type, program);
                if (!isAt(at, input[0])) continue;
                params.add(new ParameterImpl(null, type, at, program));
                setParameters(f, params);
            } else {
                params.add(new ParameterImpl(null, type, program));
                setParameters(f, params);
                if (!isAt(f.getParameter(count).getVariableStorage(), input[0])) {
                    setParameters(f, declared(f, count));
                    continue;
                }
            }
            all.remove();
            return true;
        }
        return false;
    }

    private static boolean isAt(VariableStorage storage, Object address) {
        return storage != null && storage.getVarnodeCount() == 1 && storage.getMinAddress().equals(address);
    }

    /**
     * Whether on every way to a call an argument register was last changed by another call,
     * which may leave anything in it, and nothing set it since.
     */
    private boolean isUnset(Address site, Register register) {
        Listing listing = program.getListing();
        Deque<Instruction> todo = new ArrayDeque<>();
        Set<Address> seen = new HashSet<>();
        Instruction start = listing.getInstructionAt(site);
        if (start == null || !addBefore(start, todo)) return false;
        while (!todo.isEmpty()) {
            Instruction i = todo.poll();
            if (!seen.add(i.getAddress())) continue;
            if (seen.size() > MAX_BACK) return false;
            if (i.getFlowType().isCall()) {
                if (!leavesNothing(i)) return false;
                continue;
            }
            for (Object changed : i.getResultObjects()) {
                if (changed instanceof Register
                        && ((Register) changed).getBaseRegister().equals(register)) return false;
            }
            if (!addBefore(i, todo)) return false;
        }
        return !seen.isEmpty();
    }

    /** Adds every instruction that can run just before one; false if some are not known. */
    private boolean addBefore(Instruction i, Deque<Instruction> out) {
        Listing listing = program.getListing();
        Function f = program.getFunctionManager().getFunctionContaining(i.getAddress());
        if (f == null || f.getEntryPoint().equals(i.getAddress())) return false;
        boolean found = false;
        Address fall = i.getFallFrom();
        if (fall != null) {
            out.add(listing.getInstructionAt(fall));
            found = true;
        }
        for (Reference r : program.getReferenceManager().getReferencesTo(i.getAddress())) {
            if (!r.getReferenceType().isFlow() || r.getReferenceType().isCall()) continue;
            Instruction from = listing.getInstructionAt(r.getFromAddress());
            if (from == null || !f.getBody().contains(from.getAddress())) return false;
            out.add(from);
            found = true;
        }
        return found;
    }

    /** Whether a call goes to a function whose result does not reach into argument registers. */
    private boolean leavesNothing(Instruction call) {
        for (Reference r : call.getReferencesFrom()) {
            if (!r.getReferenceType().isCall()) continue;
            Function callee = program.getFunctionManager().getFunctionAt(r.getToAddress());
            DataType type = callee == null ? null : callee.getReturnType();
            // Wide results use a second register, on many processors one for arguments.
            return !isOpen(type) && type.getLength() > 0 && type.getLength() <= classes.pointerSize;
        }
        return false;
    }
}
