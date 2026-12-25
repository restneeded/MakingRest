// Repacks the function ID databases of Ghidra for the payload. Args: <data folder>
// `build-payload.ps1` runs it, once, on the freshly extracted Ghidra.
//
// The databases hold a hash and a name for each function of the Visual C++ libraries, from
// 1998 to 2019. What goes: the debug libraries, which may not be shipped with programs and so
// are not in them, and the paths the libraries had where the databases were made. What stays
// is unchanged, so a match is as good as before.
//
// They are also marked as fit for programs linked by Clang, for which Ghidra has a compiler
// of its own. On Windows those use the same libraries.
import db.DBHandle;
import db.DBRecord;
import db.RecordIterator;
import db.Table;
import ghidra.app.script.GhidraScript;
import java.io.File;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.HashSet;
import java.util.Set;

public class TrimFunctionIds extends GhidraScript {
    private static final String LIBRARIES = "Libraries Table";
    private static final String FUNCTIONS = "Functions Table";
    private static final String STRINGS = "Strings Table";
    private static final String[] RELATIONS = {"Superior Table", "Inferior Table"};

    private static int column(Table table, String name) throws IOException {
        String[] names = table.getSchema().getFieldNames();
        for (int i = 0; i < names.length; i++) {
            if (names[i].equals(name)) return i;
        }
        throw new IOException(table.getName() + " has no column " + name);
    }

    private static Table open(DBHandle db, String name) throws IOException {
        Table table = db.getTable(name);
        if (table == null) throw new IOException("no table " + name);
        return table;
    }

    private static Table create(DBHandle db, Table like) throws IOException {
        return db.createTable(like.getName(), like.getSchema(), like.getIndexedColumns());
    }

    /** Copies what is kept of `from` and returns how many functions that is. */
    private int copy(DBHandle from, DBHandle to) throws Exception {
        Table libraries = open(from, LIBRARIES);
        int variant = column(libraries, "Library Variant");
        int compilers = libraries.getSchema().getFieldCount() - 1;
        Table keptLibraries = create(to, libraries);
        Set<Long> kept = new HashSet<>();
        for (RecordIterator all = libraries.iterator(); all.hasNext();) {
            DBRecord library = all.next();
            if (!library.getString(variant).equals("Release")) continue;
            String fits = library.getString(compilers);
            if (!fits.equals("windows") && !fits.startsWith("windows:")) throw new IOException("unexpected compilers: " + fits);
            library.setString(compilers, "windows,clangwindows" + fits.substring("windows".length()));
            keptLibraries.putRecord(library);
            kept.add(library.getKey());
        }

        Table strings = open(from, STRINGS);
        Table keptStrings = create(to, strings);
        DBRecord noPath = strings.getSchema().createRecord(strings.getMaxKey() + 1);
        noPath.setString(0, "/");
        keptStrings.putRecord(noPath);

        Table functions = open(from, FUNCTIONS);
        int library = column(functions, "Library ID");
        int name = column(functions, "Name ID");
        int path = column(functions, "Domain Path ID");
        Table keptFunctions = create(to, functions);
        Set<Long> names = new HashSet<>();
        for (RecordIterator all = functions.iterator(); all.hasNext();) {
            monitor.checkCancelled();
            DBRecord function = all.next();
            if (!kept.contains(function.getLongValue(library))) continue;
            function.setLongValue(path, noPath.getKey());
            keptFunctions.putRecord(function);
            if (names.add(function.getLongValue(name))) {
                keptStrings.putRecord(strings.getRecord(function.getLongValue(name)));
            }
        }

        // Which function calls which, as hashes that do not say whose they are.
        for (String relation : RELATIONS) {
            Table calls = open(from, relation);
            Table keptCalls = create(to, calls);
            for (RecordIterator all = calls.iterator(); all.hasNext();) keptCalls.putRecord(all.next());
        }
        return keptFunctions.getRecordCount();
    }

    private void trim(File file) throws Exception {
        File out = new File(file.getPath() + ".new");
        Files.deleteIfExists(out.toPath());
        DBHandle from = new DBHandle(file);
        DBHandle to = new DBHandle();
        int count;
        try {
            long transaction = to.startTransaction();
            count = copy(from, to);
            to.endTransaction(transaction, true);
            to.saveAs(out, false, monitor);
        } finally {
            to.close();
            from.close();
        }
        println("TRIMMED " + file.getName() + ": " + count + " functions, " + file.length() / 1024
            + " to " + out.length() / 1024 + " KB");
        Files.move(out.toPath(), file.toPath(), StandardCopyOption.REPLACE_EXISTING);
    }

    @Override
    public void run() throws Exception {
        File[] files = new File(getScriptArgs()[0]).listFiles((dir, name) -> name.endsWith(".fidbf"));
        if (files == null || files.length == 0) throw new IOException("no function ID databases");
        for (File file : files) trim(file);
        println("TRIMMED ALL " + files.length);
    }
}
