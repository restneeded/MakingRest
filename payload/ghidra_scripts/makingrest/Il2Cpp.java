// Puts the names, types, and layouts from the metadata of an IL2CPP game into the project of
// its native module. `ExportFunctions.java` runs it when the metadata has been imported.
//
// Everything is decided before: the file says for each address what it is, in the format that
// `plan.rs` of `makingrest-dump` describes. What is checked here is that it is about this
// program at all, since a dump of another version of the game has the wrong addresses.
import ghidra.app.script.GhidraScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.data.*;
import ghidra.program.model.listing.*;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.scalar.Scalar;
import ghidra.program.model.symbol.*;
import ghidra.util.exception.CancelledException;
import java.io.BufferedReader;
import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.*;

class Il2Cpp {
    private static final String HEADER = "MakingRest-il2cpp 1 ";
    private static final CategoryPath CATEGORY = new CategoryPath("/il2cpp");
    /** How many of the methods that share a function its comment lists. */
    private static final int LISTED = 12;
    /** How many instructions at the start of a method are looked at for its object. */
    private static final int START = 12;

    private final GhidraScript script;
    private final Program program;
    private final DataTypeManager types;
    private final FunctionManager functions;
    private final SymbolTable symbols;
    private final Address base;
    private final Map<Integer, DataType> known = new HashMap<>();
    private final Map<String, Namespace> scopes = new HashMap<>();
    private int named;
    private int typed;
    private int shared;
    private int variables;
    private int failed;

    Il2Cpp(GhidraScript script) {
        this.script = script;
        program = script.getCurrentProgram();
        types = program.getDataTypeManager();
        functions = program.getFunctionManager();
        symbols = program.getSymbolTable();
        base = program.getImageBase();
    }

    private interface Line {
        void read(String[] parts) throws Exception;
    }

    private void eachLine(File file, String letters, Line line) throws Exception {
        try (BufferedReader in = Files.newBufferedReader(file.toPath(), StandardCharsets.UTF_8)) {
            for (String text = in.readLine(); text != null; text = in.readLine()) {
                if (text.isEmpty() || letters.indexOf(text.charAt(0)) < 0
                        || text.length() < 2 || text.charAt(1) != '\t') continue;
                script.getMonitor().checkCancelled();
                line.read(text.split("\t", -1));
            }
        }
    }

    private Address at(String rva) {
        return base.add(Long.parseUnsignedLong(rva, 16));
    }

    /** Applies the file and returns what came of it as JSON. */
    String apply(File file) throws Exception {
        try (BufferedReader in = Files.newBufferedReader(file.toPath(), StandardCharsets.UTF_8)) {
            String first = in.readLine();
            if (first == null || !first.startsWith(HEADER)) {
                return "{\"status\":\"rejected\",\"reason\":\"the metadata file is from another version of MakingRest\"}";
            }
        }
        long[] fits = check(file);
        // A few methods lie in code that analysis took for something else.
        if (fits[0] == 0 || fits[1] * 20 > fits[0]) {
            return "{\"status\":\"rejected\",\"reason\":\"" + fits[1] + " of " + fits[0]
                + " method addresses are not the start of a function, so the dump is of another build\"}";
        }
        createTypes(file);
        createShared(file);
        eachLine(file, "MN", this::method);
        eachLine(file, "G", this::variable);
        script.println("IL2CPP metadata: named " + named + " methods, typed " + typed + ", " + shared
            + " shared functions, " + variables + " variables, " + failed + " not applied");
        return "{\"status\":\"applied\",\"named\":" + named + ",\"typed\":" + typed + ",\"shared\":" + shared
            + ",\"variables\":" + variables + ",\"failed\":" + failed + "}";
    }

    /** How many addresses there are, and how many of them are in no code or inside a function. */
    private long[] check(File file) throws Exception {
        long[] out = new long[2];
        eachLine(file, "MNX", parts -> {
            out[0]++;
            Address at = at(parts[1]);
            MemoryBlock block = program.getMemory().getBlock(at);
            Function around = functions.getFunctionContaining(at);
            Instruction over = program.getListing().getInstructionContaining(at);
            if (block == null || !block.isExecute()
                    || (around != null && !around.getEntryPoint().equals(at) && !isJumpTarget(around, at))
                    || (over != null && !over.getMinAddress().equals(at))) out[1]++;
        });
        return out;
    }

    /**
     * Whether a function also has the code of another one that it ends in a jump to. Ghidra
     * joins those when nothing else calls the second.
     */
    private boolean isJumpTarget(Function around, Address at) {
        for (Reference r : program.getReferenceManager().getReferencesTo(at)) {
            if (r.getReferenceType().isJump() && around.getBody().contains(r.getFromAddress())) return true;
        }
        return false;
    }

    // ---- Types ----

    private void createTypes(File file) throws Exception {
        // First only names and sizes, since the types refer to each other.
        Map<Integer, EnumDataType> enums = new LinkedHashMap<>();
        EnumDataType[] last = new EnumDataType[1];
        eachLine(file, "ESV", parts -> {
            if (parts[0].equals("V")) {
                if (last[0] == null) return;
                try {
                    last[0].add(parts[1], Long.parseLong(parts[2]));
                } catch (IllegalArgumentException e) {
                    // Another name for a value, or one that does not fit, keeps the first.
                }
                return;
            }
            int id = Integer.parseInt(parts[1]);
            int size = Integer.parseInt(parts[3]);
            if (parts[0].equals("E")) {
                last[0] = new EnumDataType(CATEGORY, parts[2], size, types);
                enums.put(id, last[0]);
            } else {
                last[0] = null;
                known.put(id, types.addDataType(new StructureDataType(CATEGORY, parts[2], size, types),
                    DataTypeConflictHandler.REPLACE_HANDLER));
            }
        });
        for (Map.Entry<Integer, EnumDataType> one : enums.entrySet()) {
            known.put(one.getKey(), types.addDataType(one.getValue(), DataTypeConflictHandler.REPLACE_HANDLER));
        }
        Structure[] open = new Structure[2];
        eachLine(file, "SF", parts -> {
            if (parts[0].equals("S")) {
                close(open);
                DataType type = known.get(Integer.parseInt(parts[1]));
                open[0] = type instanceof Structure ? (Structure) type : null;
                open[1] = open[0] == null ? null
                    : new StructureDataType(CATEGORY, open[0].getName(), open[0].getLength(), types);
                return;
            }
            if (open[1] == null) return;
            int offset = Integer.parseInt(parts[1], 16);
            DataType type = type(parts[2]);
            int length = type == null ? 0 : type.getLength();
            if (length <= 0 || offset + length > open[1].getLength()) return;
            open[1].replaceAtOffset(offset, type, length, parts[3],
                parts[3].contains("__inferred") ? "worked out from the order of the fields" : null);
        });
        close(open);
    }

    private static void close(Structure[] open) {
        if (open[0] != null) open[0].replaceWith(open[1]);
        open[0] = open[1] = null;
    }

    /** The type a kind stands for, or null for one that is not known. */
    private DataType type(String kind) {
        switch (kind) {
            case "v": return VoidDataType.dataType;
            case "p": return new PointerDataType(VoidDataType.dataType, types);
            case "b1": return BooleanDataType.dataType;
            case "c2": return WideChar16DataType.dataType;
            case "f4": return FloatDataType.dataType;
            case "f8": return DoubleDataType.dataType;
            case "i1": return SignedByteDataType.dataType;
            case "u1": return ByteDataType.dataType;
            case "i2": return ShortDataType.dataType;
            case "u2": return UnsignedShortDataType.dataType;
            case "i4": return IntegerDataType.dataType;
            case "u4": return UnsignedIntegerDataType.dataType;
            case "i8": return LongLongDataType.dataType;
            case "u8": return UnsignedLongLongDataType.dataType;
            default: break;
        }
        String rest = kind.substring(1);
        if (kind.startsWith("&")) {
            DataType to = type(rest);
            return new PointerDataType(to == null ? VoidDataType.dataType : to, types);
        }
        if (kind.startsWith("@")) {
            DataType one = type(rest);
            return one == null || one.getLength() <= 0 ? null : new ArrayDataType(one, 1, one.getLength());
        }
        if (kind.startsWith("=")) return known.get(Integer.parseInt(rest));
        if (!kind.startsWith("?")) return null;
        int size = Integer.parseInt(rest);
        return size <= 8 ? Undefined.getUndefinedDataType(size)
            : new ArrayDataType(Undefined1DataType.dataType, size, 1);
    }

    // ---- Functions ----

    private Function functionAt(Address at) throws Exception {
        Function f = functions.getFunctionAt(at);
        if (f != null) return f;
        Function around = functions.getFunctionContaining(at);
        if (program.getListing().getInstructionAt(at) == null && !script.disassemble(at)) return null;
        // The metadata says that a method starts here, whatever analysis made of it.
        f = script.createFunction(at, null);
        if (f == null && around != null) {
            around.setBody(around.getBody().subtract(new ghidra.program.model.address.AddressSet(at,
                around.getBody().getRangeContaining(at).getMaxAddress())));
            f = script.createFunction(at, null);
        }
        return f;
    }

    /** Lists what methods are at a function that the linker kept for several of them. */
    private void createShared(File file) throws Exception {
        Map<String, Integer> counts = new HashMap<>();
        eachLine(file, "X", parts -> counts.put(parts[1], Integer.parseInt(parts[2])));
        Map<String, List<String>> names = new HashMap<>();
        eachLine(file, "D", parts -> {
            if (!counts.containsKey(parts[1])) return;
            List<String> list = names.computeIfAbsent(parts[1], k -> new ArrayList<>());
            if (list.size() < LISTED && !list.contains(parts[2])) list.add(parts[2]);
        });
        for (Map.Entry<String, Integer> one : counts.entrySet()) {
            Function f = functionAt(at(one.getKey()));
            if (f == null) {
                failed++;
                continue;
            }
            int count = one.getValue();
            List<String> list = names.getOrDefault(one.getKey(), List.of());
            String more = count > list.size() ? "\n... and " + (count - list.size()) + " more" : "";
            f.setComment("The same code for " + count + " methods:\n" + String.join("\n", list) + more);
            shared++;
        }
    }

    private Namespace scope(String path) throws Exception {
        Namespace found = scopes.get(path);
        if (found != null) return found;
        int cut = path.lastIndexOf('\u001f');
        Namespace outer = cut < 0 ? program.getGlobalNamespace() : scope(path.substring(0, cut));
        String name = path.substring(cut + 1);
        found = symbols.getNamespace(name, outer);
        if (found == null) found = symbols.createNameSpace(outer, name, SourceType.IMPORTED);
        scopes.put(path, found);
        return found;
    }

    private void method(String[] parts) throws Exception {
        try {
            Function f = functionAt(at(parts[1]));
            if (f == null) {
                failed++;
                return;
            }
            if (f.getSymbol().getSource() != SourceType.USER_DEFINED) {
                f.getSymbol().setNameAndNamespace(parts[3], scope(parts[2]), SourceType.IMPORTED);
                named++;
            }
            if (parts[0].equals("M") && f.getSignatureSource() != SourceType.USER_DEFINED) sign(f, parts);
        } catch (CancelledException e) {
            throw e;
        } catch (Exception e) {
            // Each step leaves a valid program, and the other methods do not depend on it.
            if (failed++ < 10) script.println("could not apply " + parts[3] + " at " + parts[1] + ": " + e);
        }
    }

    private void sign(Function f, String[] parts) throws Exception {
        DataType result = type(parts[4]);
        List<Variable> params = new ArrayList<>();
        for (int i = 5; i + 1 < parts.length; i += 2) {
            DataType type = type(parts[i]);
            if (type == null || type.getLength() <= 0) return;
            if (i == 5 && parts[i + 1].equals("this") && isBoxed(f, type)) {
                type = new PointerDataType(VoidDataType.dataType, types);
            }
            params.add(new ParameterImpl(parts[i + 1], type, program, SourceType.IMPORTED));
        }
        if (result == null) return;
        // The methods became plain C functions, with the object as the first argument.
        f.updateFunction(program.getCompilerSpec().getDefaultCallingConvention().getName(),
            new ReturnParameterImpl(result, program), params,
            Function.FunctionUpdateType.DYNAMIC_STORAGE_FORMAL_PARAMS, true, SourceType.IMPORTED);
        typed++;
    }

    /**
     * Whether a method of a struct gets it inside an object, as older versions of Unity pass
     * it. Such a method first skips the header of the object.
     */
    private boolean isBoxed(Function f, DataType type) {
        DataType to = type instanceof Pointer ? ((Pointer) type).getDataType() : null;
        if (!(to instanceof Structure)) return false;
        DataTypeComponent first = ((Structure) to).getComponentAt(0);
        if (first != null && "klass".equals(first.getFieldName())) return false;
        int header = 2 * program.getDefaultPointerSize();
        Instruction i = program.getListing().getInstructionAt(f.getEntryPoint());
        for (int n = 0; i != null && n < START && i.getFlowType().isFallthrough(); n++, i = i.getNext()) {
            Scalar added = i.getMnemonicString().equals("ADD") ? i.getScalar(1) : null;
            if (added != null && added.getValue() == header && i.getRegister(0) != null
                    && !i.getRegister(0).equals(program.getCompilerSpec().getStackPointer())) return true;
        }
        return false;
    }

    // ---- Variables ----

    private void variable(String[] parts) throws Exception {
        Address at = at(parts[1]);
        MemoryBlock block = program.getMemory().getBlock(at);
        if (block == null || block.isExecute()) return;
        try {
            Symbol old = symbols.getPrimarySymbol(at);
            if (old != null && old.getSource() == SourceType.USER_DEFINED) return;
            String name = parts[3].length() > 200 ? parts[3].substring(0, 200) : parts[3];
            // Strings with the same start, for one, would have the same name.
            List<Symbol> same = symbols.getGlobalSymbols(name);
            if (!same.isEmpty() && !same.get(0).getAddress().equals(at)) name += "_" + at;
            if (old == null || old.getSource() == SourceType.DEFAULT) {
                script.createLabel(at, name, true, SourceType.IMPORTED);
            } else if (!old.getName().equals(name)) {
                old.setName(name, SourceType.IMPORTED);
            }
            if (!parts[4].isEmpty()) {
                program.getListing().setComment(at, CodeUnit.EOL_COMMENT, parts[4]);
            }
            DataType type = type(parts[2]);
            if (type != null) {
                program.getListing().clearCodeUnits(at, at.add(type.getLength() - 1), false);
                program.getListing().createData(at, type);
            }
            variables++;
        } catch (CancelledException e) {
            throw e;
        } catch (Exception e) {
            if (failed++ < 10) script.println("could not apply " + parts[3] + " at " + parts[1] + ": " + e);
        }
    }
}
