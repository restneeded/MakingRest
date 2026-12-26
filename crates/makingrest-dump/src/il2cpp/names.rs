//! C# type names and method declarations, as Il2CppDumper prints them.

use std::fmt;

/// `Game.Pool<int, string>[]`: a path, its type arguments, and what follows them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeName {
    /// The namespace, enclosing classes, and name, without type arguments.
    pub path: String,
    pub args: Vec<TypeName>,
    /// Array brackets and pointer stars.
    pub suffix: String,
}

impl TypeName {
    pub fn parse(text: &str) -> Self {
        let text = text.trim();
        let mut path = String::new();
        let mut args = Vec::new();
        let mut rest = text;
        loop {
            let end = segment_end(rest);
            path.push_str(rest[..end].trim());
            rest = &rest[end..];
            if rest.starts_with('<')
                && let Some(close) = closing(rest)
            {
                args.extend(split_top(&rest[1..close], ',').map(TypeName::parse));
                rest = &rest[close + 1..];
            }
            match rest.strip_prefix('.') {
                Some(after) => {
                    path.push('.');
                    rest = after;
                }
                None => break,
            }
        }
        Self {
            path,
            args,
            suffix: rest.chars().filter(|c| !c.is_whitespace()).collect(),
        }
    }

    pub fn plain(path: &str) -> Self {
        Self {
            path: path.to_string(),
            args: Vec::new(),
            suffix: String::new(),
        }
    }

    /// The type with each type parameter replaced by its argument.
    pub fn substitute(&self, params: &[String], args: &[TypeName]) -> Self {
        if self.args.is_empty()
            && let Some(at) = params.iter().position(|p| *p == self.path)
            && let Some(arg) = args.get(at)
        {
            let mut out = arg.clone();
            out.suffix.push_str(&self.suffix);
            return out;
        }
        Self {
            path: self.path.clone(),
            args: self
                .args
                .iter()
                .map(|arg| arg.substitute(params, args))
                .collect(),
            suffix: self.suffix.clone(),
        }
    }

    /// The type an array or pointer is of.
    pub fn element(&self) -> Option<Self> {
        let suffix = if let Some(rest) = self.suffix.strip_suffix(['*', '&']) {
            rest
        } else {
            &self.suffix[..self.suffix.rfind('[')?]
        };
        Some(Self {
            suffix: suffix.to_string(),
            ..self.clone()
        })
    }
}

impl fmt::Display for TypeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path)?;
        if !self.args.is_empty() {
            let args: Vec<String> = self.args.iter().map(TypeName::to_string).collect();
            write!(f, "<{}>", args.join(", "))?;
        }
        f.write_str(&self.suffix)
    }
}

/// Where the first part of a type name ends. The compiler's own names start with a bracket,
/// as `<Respawn>d__12` does, and that one holds no type arguments.
fn segment_end(text: &str) -> usize {
    let start = if text.starts_with('<') {
        closing(text).map_or(text.len(), |close| close + 1)
    } else {
        0
    };
    text[start..]
        .find(['.', '<', '[', '*', '&'])
        .map_or(text.len(), |at| start + at)
}

/// The index of the bracket that closes the one `text` starts with.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0i32;
    text.char_indices().find_map(|(at, c)| {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(at)
    })
}

/// Splits at `separator` outside any brackets.
pub fn split_top(text: &str, separator: char) -> impl Iterator<Item = &str> {
    let mut depth = 0i32;
    text.split(move |c: char| {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            _ => {}
        }
        depth == 0 && c == separator
    })
    .map(str::trim)
    .filter(|part| !part.is_empty())
}

/// Splits off the last word, where spaces inside brackets do not count.
fn split_last_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    let mut depth = 0i32;
    for (at, c) in text.char_indices().rev() {
        match c {
            '>' | ']' | ')' => depth += 1,
            '<' | '[' | '(' => depth -= 1,
            c if c.is_whitespace() && depth == 0 => {
                return (text[..at].trim_end(), &text[at + c.len_utf8()..]);
            }
            _ => {}
        }
    }
    ("", text)
}

/// Drops the `[Attribute(...)]` groups in front of a declaration.
pub fn skip_attributes(decl: &str) -> &str {
    let mut rest = decl.trim();
    while rest.starts_with('[') {
        let mut depth = 0i32;
        let end = rest.char_indices().find_map(|(at, c)| {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(at)
        });
        let Some(end) = end else { return "" };
        rest = rest[end + 1..].trim_start();
    }
    rest
}

/// The words before a declaration's type.
const MODIFIERS: [&str; 17] = [
    "public",
    "private",
    "protected",
    "internal",
    "static",
    "readonly",
    "const",
    "volatile",
    "virtual",
    "abstract",
    "override",
    "sealed",
    "extern",
    "new",
    "unsafe",
    "async",
    "partial",
];

/// Splits the modifiers off the front of a declaration.
pub fn split_modifiers(decl: &str) -> (Vec<&str>, &str) {
    let mut rest = decl.trim();
    let mut modifiers = Vec::new();
    while let Some((word, after)) = rest.split_once(char::is_whitespace) {
        if !MODIFIERS.contains(&word) {
            break;
        }
        modifiers.push(word);
        rest = after.trim_start();
    }
    (modifiers, rest)
}

/// The type and name of `Dictionary<int, string> names`.
pub fn typed_name(decl: &str) -> Option<(&str, &str)> {
    let (ty, name) = split_last_word(decl);
    (!ty.is_empty() && !name.is_empty()).then_some((ty, name))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Class,
    Struct,
    Enum,
    Interface,
}

/// The first line of a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    /// With enclosing classes and type parameters, without a namespace.
    pub name: String,
    /// The base class, if there is one, and then the interfaces.
    pub bases: Vec<String>,
}

pub fn header(decl: &str) -> Option<Header> {
    let (_, rest) = split_modifiers(decl);
    let rest = rest.strip_prefix("ref ").unwrap_or(rest).trim_start();
    let (word, rest) = rest.split_once(char::is_whitespace)?;
    let kind = match word {
        "class" => Kind::Class,
        "struct" => Kind::Struct,
        "enum" => Kind::Enum,
        "interface" => Kind::Interface,
        _ => return None,
    };
    // `where T : Base` constrains a type parameter and names no base.
    let rest = rest.split(" where ").next()?;
    let mut parts = split_top(rest, ':');
    let name = parts.next()?.to_string();
    let bases = parts
        .next()
        .map(|bases| split_top(bases, ',').map(str::to_string).collect())
        .unwrap_or_default();
    Some(Header { kind, name, bases })
}

/// A method declaration without its body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodName<'a> {
    pub name: &'a str,
    pub is_static: bool,
    pub result: &'a str,
    /// The type and name of each parameter. A `ref` or `out` one keeps the word.
    pub params: Vec<(String, &'a str)>,
}

pub fn method(decl: &str) -> Option<MethodName<'_>> {
    let decl = decl.trim();
    let mut depth = 0i32;
    let open = decl.char_indices().rev().find_map(|(at, c)| {
        match c {
            ')' => depth += 1,
            '(' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(at)
    })?;
    if !decl.ends_with(')') {
        return None;
    }
    let (modifiers, rest) = split_modifiers(&decl[..open]);
    let (result, name) = typed_name(rest)?;
    let params = split_top(&decl[open + 1..decl.len() - 1], ',')
        .filter_map(|param| {
            let param = skip_attributes(param.split(" = ").next()?);
            let param = param.strip_prefix("params ").unwrap_or(param);
            let (ty, name) = typed_name(param)?;
            Some((ty.to_string(), name))
        })
        .collect();
    Some(MethodName {
        name,
        is_static: modifiers.contains(&"static"),
        result,
        params,
    })
}

/// Splits `ref int` into its type and whether it is passed by address.
pub fn by_address(ty: &str) -> (&str, bool) {
    for word in ["ref readonly ", "ref ", "out ", "in "] {
        if let Some(rest) = ty.strip_prefix(word) {
            return (rest.trim(), true);
        }
    }
    (ty, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_names_keep_their_arguments_apart_from_compiler_names() {
        for (text, path, args, suffix) in [
            ("int", "int", 0, ""),
            ("Dictionary<string, List<int>>[]", "Dictionary", 2, "[]"),
            ("Player.<Respawn>d__12", "Player.<Respawn>d__12", 0, ""),
            ("Pool.<Fill>d__3<TKey, TValue>", "Pool.<Fill>d__3", 2, ""),
            (
                "Pool.<<Run>g__Step|1_0>d",
                "Pool.<<Run>g__Step|1_0>d",
                0,
                "",
            ),
            ("byte*", "byte", 0, "*"),
            ("Outer<int>.Inner<string>", "Outer.Inner", 2, ""),
        ] {
            let name = TypeName::parse(text);
            assert_eq!(
                (name.path.as_str(), name.args.len(), name.suffix.as_str()),
                (path, args, suffix),
                "{text}"
            );
        }
        let name = TypeName::parse("Dictionary<TKey,List<TValue>[]>");
        let params = ["TKey".to_string(), "TValue".to_string()];
        let args = [TypeName::parse("int"), TypeName::parse("Foo<bool>")];
        assert_eq!(
            name.substitute(&params, &args).to_string(),
            "Dictionary<int, List<Foo<bool>>[]>"
        );
        assert_eq!(
            TypeName::parse("int[][]").element().unwrap().to_string(),
            "int[]"
        );
        assert!(TypeName::parse("int").element().is_none());
    }

    #[test]
    fn method_declarations_are_taken_apart() {
        let m = method("public static bool TryGet<T>(Dictionary<int, T> from, [Out] ref T value)")
            .unwrap();
        assert_eq!((m.name, m.is_static, m.result), ("TryGet<T>", true, "bool"));
        assert_eq!(
            m.params,
            [
                ("Dictionary<int, T>".to_string(), "from"),
                ("ref T".to_string(), "value")
            ]
        );
        let m = method(
            "private void System.Collections.Generic.ICollection<KeyValuePair<K, V>>.Add(int a = 1)",
        )
        .unwrap();
        assert_eq!(
            m.name,
            "System.Collections.Generic.ICollection<KeyValuePair<K, V>>.Add"
        );
        assert_eq!(m.params, [("int".to_string(), "a")]);
        assert_eq!(method("public void .ctor()").unwrap().name, ".ctor");
        assert!(method("public int health").is_none());
    }

    #[test]
    fn headers_name_every_kind_of_type() {
        let h = header("public sealed class A.B<T> : Base<T, int>, IFoo<T>").unwrap();
        assert_eq!((h.kind, h.name.as_str()), (Kind::Class, "A.B<T>"));
        assert_eq!(h.bases, ["Base<T, int>", "IFoo<T>"]);
        let h = header("internal readonly struct Slot").unwrap();
        assert_eq!((h.kind, h.bases.len()), (Kind::Struct, 0));
        assert_eq!(header("public enum E").unwrap().kind, Kind::Enum);
        assert!(header("public int health;").is_none());
    }
}
