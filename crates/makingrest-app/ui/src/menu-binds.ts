// The names a brick's `bind` can have: it becomes a member of the generated C++ `State`. The
// same rules as in makingrest-wbcore; the lists are tested against fixtures/menu/names.json.

/** C++ keywords, then lowercase macros of `windows.h` and the C runtime. */
export const RESERVED_BINDS: readonly string[] = [
  "alignas", "alignof", "and", "and_eq", "asm", "auto", "bitand", "bitor", "bool", "break", "case", "catch", "char",
  "char16_t", "char32_t", "char8_t", "class", "co_await", "co_return", "co_yield", "compl", "concept", "const",
  "const_cast", "consteval", "constexpr", "constinit", "continue", "decltype", "default", "delete", "do", "double",
  "dynamic_cast", "else", "enum", "explicit", "export", "extern", "false", "float", "for", "friend", "goto", "if",
  "inline", "int", "long", "mutable", "namespace", "new", "noexcept", "not", "not_eq", "nullptr", "operator", "or",
  "or_eq", "private", "protected", "public", "register", "reinterpret_cast", "requires", "return", "short",
  "signed", "sizeof", "static", "static_assert", "static_cast", "struct", "switch", "template", "this",
  "thread_local", "throw", "true", "try", "typedef", "typeid", "typename", "union", "unsigned", "using", "virtual",
  "void", "volatile", "wchar_t", "while", "xor", "xor_eq", "abnormal_termination", "alloca", "cdecl", "clear87",
  "control87", "environ", "errno", "exception_code", "far", "h_addr", "h_errno", "hyper", "interface", "isascii",
  "iscsym", "iscsymf", "lstrcat", "lstrcmp", "lstrcmpi", "lstrcpy", "lstrcpyn", "lstrlen", "math_errhandling",
  "matherr", "midl_user_allocate", "midl_user_free", "near", "onexit_t", "pascal", "rpc_binding_handle_t",
  "rpc_binding_vector_t", "s_addr", "s_host", "s_imp", "s_impno", "s_lh", "s_net", "setjmp", "small", "status87",
  "stderr", "stdin", "stdout", "sys_errlist", "sys_nerr", "toascii", "ua_lstrcmp", "ua_lstrcmpi", "ua_lstrlen",
  "ua_tcscpy", "ua_tcscpy_s", "uuid_t", "uuid_vector_t", "wcswcs", "wsprintf", "wvsprintf",
];

/** `windows.h` defines each of these with a number after it, such as `rad1`. */
export const RESERVED_NUMBERED_BINDS: readonly string[] = [
  "chx", "cmb", "ctl", "edt", "frm", "grp", "ico", "lst", "psh", "rad", "rct", "scr", "stc",
];

/** Whether the text has the shape of a bind name. `isReservedBind` rules out more. */
export function isBind(text: string): boolean {
  return text.length <= 64 && /^[a-z](_?[a-z0-9])*$/.test(text);
}

/** Whether a well-formed name would clash with C++ or with other generated members. */
export function isReservedBind(name: string): boolean {
  const word = name.replace(/[0-9]+$/, "");
  return RESERVED_BINDS.includes(name)
    || (word !== name && RESERVED_NUMBERED_BINDS.includes(word))
    || /^(w|consume)_/.test(name) || name.endsWith("_pressed");
}
