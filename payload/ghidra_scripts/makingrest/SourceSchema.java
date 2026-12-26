// Reads the schema that modules of Source 2 carry: for each class its fields, with their names
// and offsets. `SourceEngine.java` runs it.
//
// The records changed between versions of the engine, so their layout is not written down here.
// It is found in each program: only one makes sense of the records of the classes that RTTI
// knows, with as many named fields as a record says and offsets that grow inside the object.
import ghidra.program.model.mem.MemoryBlock;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.*;
import java.util.regex.Pattern;

class SourceSchema {
    /** With fewer classes to go by, the layout could be a coincidence. */
    private static final int MIN_CLASSES = 3;
    private static final int MAX_FIELDS = 5000;
    /** How far behind the name of a class the rest of its record is looked for. */
    private static final int RECORD = 0x60;
    private static final Pattern NAME = Pattern.compile("[A-Za-z_]\\w*");

    /** Where things are: in the record of a class from its name on, and in that of a field. */
    private static class Layout {
        final int fields;
        final int stride;
        final int offset;
        final int count;
        final int size;
        Layout(int fields, int stride, int offset, int count, int size) {
            this.fields = fields;
            this.stride = stride;
            this.offset = offset;
            this.count = count;
            this.size = size;
        }
        List<Integer> key() {
            return List.of(fields, stride, offset, count, size);
        }
        /** The same but for the size, which is only an upper limit. */
        List<Integer> shape() {
            return List.of(fields, stride, offset, count);
        }
    }

    private static class Vote {
        Layout layout;
        final Set<String> classes = new HashSet<>();
        long sizes;
    }

    private final CppClasses classes;
    private final int pointerSize;
    private final TreeMap<Long, ByteBuffer> data = new TreeMap<>();

    SourceSchema(CppClasses classes) {
        this.classes = classes;
        pointerSize = classes.pointerSize;
    }

    /** The members of each class the schema describes. */
    Map<CppClasses.Model, Map<Integer, SourceEngine.Member>> read() throws Exception {
        for (MemoryBlock block : classes.program.getMemory().getBlocks()) {
            if (!block.isInitialized() || block.isExecute() || block.isOverlay() || !block.isLoaded()
                    || block.getSize() > Integer.MAX_VALUE) continue;
            byte[] bytes = new byte[(int) block.getSize()];
            block.getBytes(block.getStart(), bytes);
            data.put(CppClasses.value(block.getStart()), ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN));
        }
        Map<String, CppClasses.Model> known = classes.byName();
        Map<Long, String> records = new TreeMap<>();
        classes.eachWord((at, value) -> {
            String name = text(value);
            if (name != null && known.containsKey(name)) records.put(at, name);
        });
        Map<CppClasses.Model, Map<Integer, SourceEngine.Member>> out = new LinkedHashMap<>();
        Layout layout = findLayout(records);
        if (layout == null) return out;
        Set<String> unclear = new HashSet<>();
        for (Map.Entry<Long, String> record : records.entrySet()) {
            TreeMap<Integer, String> fields = fields(record.getKey(), layout);
            if (fields == null) continue;
            int end = integer(record.getKey() + layout.size);
            Map<Integer, SourceEngine.Member> members = new TreeMap<>();
            fields.forEach((offset, name) -> {
                Integer next = fields.higherKey(offset);
                members.put(offset, SourceEngine.Member.upTo(name, (next == null ? end : next) - offset));
            });
            // Two classes can share a name in one program, in namespaces the schema leaves out.
            if (out.put(known.get(record.getValue()), members) != null) unclear.add(record.getValue());
        }
        for (String name : unclear) out.remove(known.get(name));
        return out;
    }

    /** The layout that fits the records of the most classes, or null if none stands out. */
    private Layout findLayout(Map<Long, String> records) throws Exception {
        Map<List<Integer>, Vote> votes = new HashMap<>();
        for (Map.Entry<Long, String> record : records.entrySet()) {
            classes.monitor().checkCancelled();
            long at = record.getKey();
            for (int fields = pointerSize; fields < RECORD; fields += pointerSize) {
                if (name(pointer(pointer(at + fields))) == null) continue;
                for (int stride = 2 * pointerSize; stride <= 8 * pointerSize; stride += pointerSize) {
                    int named = countNames(pointer(at + fields), stride);
                    for (int count = pointerSize; named > 1 && count < RECORD - 2; count += 2) {
                        int fieldCount = integer(at + count) & 0xffff;
                        // One field alone cannot show that offsets grow.
                        if (fieldCount < 2 || fieldCount > named) continue;
                        for (int offset = pointerSize; offset + 4 <= stride; offset += 4) {
                            Integer last = lastOffset(pointer(at + fields), stride, offset, fieldCount);
                            for (int size = pointerSize; last != null && size < RECORD - 4; size += 4) {
                                int bytes = integer(at + size);
                                if (bytes <= last || bytes > CppClasses.MAX_OBJECT) continue;
                                Layout layout = new Layout(fields, stride, offset, count, size);
                                Vote vote = votes.computeIfAbsent(layout.key(), k -> new Vote());
                                vote.layout = layout;
                                if (vote.classes.add(record.getValue())) vote.sizes += bytes;
                            }
                        }
                    }
                }
            }
        }
        Vote best = null;
        for (Vote vote : votes.values()) {
            // Several numbers can be larger than every offset. The size is the closest one.
            if (best == null || vote.classes.size() > best.classes.size()
                    || (vote.classes.size() == best.classes.size() && vote.sizes < best.sizes)) best = vote;
        }
        if (best == null || best.classes.size() < MIN_CLASSES) return null;
        for (Vote vote : votes.values()) {
            if (vote.classes.size() == best.classes.size()
                    && !vote.layout.shape().equals(best.layout.shape())) return null;
        }
        return best.layout;
    }

    /** The largest offset if they never get smaller and are not all the same, or null. */
    private Integer lastOffset(long fields, int stride, int offset, int count) {
        int before = -1;
        int first = integer(fields + offset);
        for (int i = 0; i < count; i++) {
            int next = integer(fields + (long) i * stride + offset);
            if (next < 0 || next < before) return null;
            before = next;
        }
        return before == first ? null : before;
    }

    private int countNames(long fields, int stride) {
        Set<String> names = new HashSet<>();
        while (names.size() < MAX_FIELDS) {
            String name = name(pointer(fields + (long) names.size() * stride));
            if (name == null || !names.add(name)) break;
        }
        return names.size();
    }

    /** The fields of a class by offset, or null if this is no record of one. */
    private TreeMap<Integer, String> fields(long record, Layout layout) {
        int count = integer(record + layout.count) & 0xffff;
        int size = integer(record + layout.size);
        long at = pointer(record + layout.fields);
        if (count == 0 || size <= 0 || size > CppClasses.MAX_OBJECT || countNames(at, layout.stride) < count) {
            return null;
        }
        TreeMap<Integer, String> out = new TreeMap<>();
        for (int i = 0; i < count; i++) {
            int offset = integer(at + (long) i * layout.stride + layout.offset);
            if (offset < 0 || offset >= size) return null;
            // Parts of one number share its offset, and the first of them stands for it.
            out.putIfAbsent(offset, name(pointer(at + (long) i * layout.stride)));
        }
        return out;
    }

    // ---- Reading data ----

    private ByteBuffer block(long at, int size) {
        Map.Entry<Long, ByteBuffer> block = data.floorEntry(at);
        return block != null && at - block.getKey() + size <= block.getValue().capacity() ? block.getValue() : null;
    }

    private long pointer(long at) {
        ByteBuffer block = block(at, pointerSize);
        if (block == null) return 0;
        int index = (int) (at - data.floorKey(at));
        return pointerSize == 8 ? block.getLong(index) : block.getInt(index) & 0xffffffffL;
    }

    private int integer(long at) {
        ByteBuffer block = block(at, 4);
        return block == null ? -1 : block.getInt((int) (at - data.floorKey(at)));
    }

    private String name(long at) {
        String text = text(at);
        return text != null && NAME.matcher(text).matches() ? text : null;
    }

    private String text(long at) {
        ByteBuffer block = block(at, 1);
        if (block == null) return null;
        int start = (int) (at - data.floorKey(at));
        for (int end = start; end < block.capacity() && end - start < 200; end++) {
            byte b = block.get(end);
            if (b == 0) {
                return end == start ? null
                    : new String(block.array(), start, end - start, java.nio.charset.StandardCharsets.US_ASCII);
            }
            if (b < 0x21 || b > 0x7e) return null;
        }
        return null;
    }
}
