// Builds the function index for one analyzed program: every function with its entry/end
// RVA, signature, and called function RVAs. Args: <out.json>
//
// During the import it also names what MSVC RTTI proves about virtual methods, so the
// names are saved in the project and the index and later decompilations agree on them.
import ghidra.app.util.headless.HeadlessScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.data.AbstractFloatDataType;
import ghidra.program.model.listing.Data;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.FunctionIterator;
import ghidra.program.model.listing.GhidraClass;
import ghidra.program.model.listing.Library;
import ghidra.program.model.listing.Parameter;
import ghidra.program.model.listing.ParameterImpl;
import ghidra.program.model.listing.Variable;
import ghidra.program.model.symbol.Namespace;
import ghidra.program.model.symbol.Reference;
import ghidra.program.model.symbol.SourceType;
import ghidra.program.model.symbol.Symbol;
import java.io.FileWriter;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.TreeMap;

public class ExportFunctions extends HeadlessScript {
    private static final int CAP = 50000;
    /** Bodies this small are the ones linkers fold together (`return 0`, plain getters). */
    private static final int FOLDABLE_BYTES = 16;

    /** One place a function appears: slot `index` of the table at `offset` in `owner`. */
    private static class Slot {
        final Namespace owner;
        final int offset;
        final int index;
        Slot(Namespace owner, int offset, int index) {
            this.owner = owner;
            this.offset = offset;
            this.index = index;
        }
        String name() {
            return "vfunc_" + index + (offset == 0 ? "" : "_at_0x" + Integer.toHexString(offset));
        }
    }

    private List<Address> pointers(Address at) {
        List<Address> out = new ArrayList<>();
        Data data = getDataAt(at);
        if (data == null) return out;
        if (data.getValue() instanceof Address) {
            out.add((Address) data.getValue());
        }
        for (int i = 0; i < data.getNumComponents(); i++) {
            Object value = data.getComponent(i).getValue();
            // Slot numbers are positions, so an unreadable slot keeps its place.
            out.add(value instanceof Address ? (Address) value : null);
        }
        return out;
    }

    /** The class and every base, from the base class array of its RTTI. */
    private Set<Namespace> lineage(Namespace owner) {
        Set<Namespace> out = new HashSet<>();
        out.add(owner);
        for (Symbol array : currentProgram.getSymbolTable().getSymbols("RTTI_Base_Class_Array", owner)) {
            for (Address descriptor : pointers(array.getAddress())) {
                Symbol base = descriptor == null ? null : getSymbolAt(descriptor);
                if (base != null && base.getName().startsWith("RTTI_Base_Class_Descriptor")) {
                    out.add(base.getParentNamespace());
                }
            }
        }
        return out;
    }

    /** The slot of the one class that introduced or overrode the method, or null. */
    private static Slot owningSlot(List<Slot> slots, Map<Namespace, Set<Namespace>> lineages) {
        Slot found = null;
        for (Slot candidate : slots) {
            boolean owns = true;
            for (Slot other : slots) {
                // Unrelated classes sharing one function are linker folding, not inheritance.
                owns &= other.index == candidate.index
                    && lineages.get(other.owner).contains(candidate.owner);
            }
            if (!owns) continue;
            if (found != null) return null;
            found = candidate;
        }
        return found;
    }

    private boolean calledDirectly(Address entry) {
        for (Reference r : getReferencesTo(entry)) {
            if (r.getReferenceType().isCall()) return true;
        }
        return false;
    }

    /** Turns the first recovered parameter into a `this` of the class the method is in. */
    private void typeThis(Function f, int pointerSize) throws Exception {
        SourceType source = f.getSignatureSource();
        if (f.hasCustomVariableStorage()
                || (source != SourceType.DEFAULT && source != SourceType.ANALYSIS)) return;
        Parameter[] known = f.getParameters();
        // On x86 only a method already seen taking ECX, and nothing in EDX, is known not to
        // be __stdcall or __cdecl.
        if (pointerSize == 4
                && (!f.getCallingConventionName().equals("__fastcall") || known.length > 1)) return;
        if (known.length > 0 && known[0].getLength() != pointerSize) return;
        if (known.length > 0 && known[0].getDataType() instanceof AbstractFloatDataType) return;
        List<Variable> rest = new ArrayList<>();
        for (int i = 1; i < known.length; i++) {
            // Default names count positions, and `this` no longer takes one.
            rest.add(new ParameterImpl(null, known[i].getDataType(), currentProgram));
        }
        f.updateFunction("__thiscall", f.getReturn(), rest,
            Function.FunctionUpdateType.DYNAMIC_STORAGE_FORMAL_PARAMS, true, source);
    }

    private void nameVirtualMethods() throws Exception {
        int pointerSize = currentProgram.getDefaultPointerSize();
        Map<Namespace, Set<Namespace>> lineages = new HashMap<>();
        Map<Address, List<Slot>> uses = new TreeMap<>();
        for (Symbol table : currentProgram.getSymbolTable().getSymbols("vftable")) {
            monitor.checkCancelled();
            Namespace owner = table.getParentNamespace();
            if (!(owner instanceof GhidraClass)) continue;
            // The pointer before a table leads to its locator, which holds the offset of
            // the base sub-object the table serves.
            List<Address> locator = pointers(table.getAddress().subtract(pointerSize));
            if (locator.size() != 1 || locator.get(0) == null) continue;
            Symbol locatorSymbol = getSymbolAt(locator.get(0));
            if (locatorSymbol == null
                    || !locatorSymbol.getName().equals("RTTI_Complete_Object_Locator")) continue;
            int offset = getInt(locator.get(0).add(4));
            if (!lineages.containsKey(owner)) lineages.put(owner, lineage(owner));
            List<Address> targets = pointers(table.getAddress());
            for (int i = 0; i < targets.size(); i++) {
                if (targets.get(i) == null) continue;
                uses.computeIfAbsent(targets.get(i), k -> new ArrayList<>())
                    .add(new Slot(owner, offset, i));
            }
            // Statically built objects start with a pointer to their table.
            for (Reference r : getReferencesTo(table.getAddress())) {
                Data holder = getDataAt(r.getFromAddress());
                Symbol label = getSymbolAt(r.getFromAddress());
                if (holder == null || !holder.isPointer() || label == null
                        || label.getSource() != SourceType.DEFAULT) continue;
                createLabel(r.getFromAddress(), "PTR_" + owner.getName() + "_vftable_"
                    + r.getFromAddress(), true, SourceType.ANALYSIS);
            }
        }

        Map<Function, Slot> named = new HashMap<>();
        Map<String, Integer> claims = new HashMap<>();
        for (Map.Entry<Address, List<Slot>> use : uses.entrySet()) {
            Function f = getFunctionAt(use.getKey());
            if (f == null || f.isThunk() || f.getSymbol().getSource() != SourceType.DEFAULT) continue;
            Slot slot = owningSlot(use.getValue(), lineages);
            if (slot == null) continue;
            if (f.getBody().getNumAddresses() < FOLDABLE_BYTES && calledDirectly(use.getKey())) continue;
            named.put(f, slot);
            claims.merge(slot.owner.getName(true) + "::" + slot.name(), 1, Integer::sum);
        }
        boolean hasThis = currentProgram.getCompilerSpec().getCallingConvention("__thiscall") != null;
        int count = 0;
        for (Map.Entry<Function, Slot> entry : named.entrySet()) {
            Function f = entry.getKey();
            Slot slot = entry.getValue();
            // Two tables of same-named classes (anonymous namespaces) prove nothing.
            if (claims.get(slot.owner.getName(true) + "::" + slot.name()) != 1) continue;
            f.getSymbol().setNameAndNamespace(slot.name(), slot.owner, SourceType.ANALYSIS);
            count++;
            // A table at an offset passes a pointer into the object, not to its start.
            if (hasThis && slot.offset == 0) typeThis(f, pointerSize);
        }
        println("named " + count + " virtual methods from RTTI");
    }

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
    private static long rva(Address base, Address at) {
        return at.subtract(base);
    }

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        // Outside the import the project is read-only: names given here would be in the
        // index and nowhere else.
        if (isImporting()) nameVirtualMethods();
        Address base = currentProgram.getImageBase();
        FunctionIterator it = currentProgram.getFunctionManager().getFunctions(true);
        List<Function> functions = new ArrayList<>();
        while (it.hasNext() && functions.size() < CAP) {
            functions.add(it.next());
        }
        Collections.sort(functions, new Comparator<Function>() {
            @Override
            public int compare(Function a, Function b) {
                return a.getEntryPoint().compareTo(b.getEntryPoint());
            }
        });
        StringBuilder sb = new StringBuilder("{\"cache_version\":2,\"functions\":[");
        boolean firstFn = true;
        for (Function f : functions) {
            long entry = rva(base, f.getEntryPoint());
            long end = entry + 1;
            try {
                if (f.getBody() != null && !f.getBody().isEmpty()) {
                    end = rva(base, f.getBody().getMaxAddress()) + 1;
                }
            } catch (Exception e) {
                end = entry + 1;
            }
            List<Long> calls = new ArrayList<>();
            for (Function c : f.getCalledFunctions(monitor)) {
                Address entryPoint = c.getEntryPoint();
                if (!entryPoint.getAddressSpace().equals(base.getAddressSpace())) continue;
                long r = rva(base, entryPoint);
                if (r != entry && !calls.contains(r)) calls.add(r);
            }
            Collections.sort(calls);
            if (!firstFn) sb.append(',');
            firstFn = false;
            sb.append("{\"name\":\"").append(esc(qualified(f))).append("\"");
            sb.append(",\"entry_rva\":").append(entry);
            sb.append(",\"end_rva\":").append(end);
            sb.append(",\"signature\":\"").append(esc(f.getSignature().toString())).append("\"");
            sb.append(",\"calls\":[");
            boolean firstCall = true;
            for (Long r : calls) {
                if (!firstCall) sb.append(',');
                firstCall = false;
                sb.append(r);
            }
            sb.append("]}");
        }
        sb.append("]}");
        try (FileWriter w = new FileWriter(args[0])) {
            w.write(sb.toString());
        }
    }
}
