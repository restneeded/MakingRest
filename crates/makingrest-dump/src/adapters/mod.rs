//! Adapters for each dumper's output. Every adapter normalizes into `EngineModel`.

pub mod generic;
pub mod il2cpp;
pub mod mono;
pub mod unreal;
pub mod zircon;

/// Chooses an adapter from file extension and content. Adapter failures are typed.
pub fn detect(
    path: &std::path::Path,
    text: &str,
) -> Result<crate::EngineModel, makingrest_wbcore::TypedFailure> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name.ends_with(".hpp") || name.ends_with(".h") {
        // Dumper-7 and UE4SS name headers after packages, such as `Engine_classes.hpp`.
        return unreal::parse(text).or_else(|sdk| generic::parse_text(text).map_err(|_| sdk));
    }
    if name.contains("zircon") {
        return zircon::parse(text);
    }
    if name.contains("mono") || name.contains("dnspy") || name.contains("types.txt") {
        // C# text never opens with a brace, so this is a JSON export.
        return if text.trim_start().starts_with('{') {
            generic::parse_json(text)
        } else {
            mono::parse(text)
        };
    }
    let json = text.trim_start().starts_with(['{', '[']);
    if name == "script.json" && text.contains("\"ScriptMethod\"") {
        // It has no fields. Those are in the dump next to it.
        return il2cpp::parse_script(path);
    }
    if name.contains("dump.cs") || text.contains("// Namespace:") {
        return il2cpp::parse_beside(path, text);
    }
    if !json && text.lines().any(unreal::is_sdk_field) {
        return unreal::parse(text);
    }
    // Il2CppDumper is not one of the Unreal dumpers.
    if name.contains("il2cpp") {
        return if json {
            generic::parse_json(text)
        } else {
            il2cpp::parse(text)
        };
    }
    if name.contains("unreal") || name.contains("dumper") || name.contains("sdk") {
        return unreal::parse(text);
    }
    // Ordinary C# declarations are Mono/dnSpy text unless Il2CppDumper's own markers
    // identify them. A class declaration alone is not an IL2CPP signature.
    if name.ends_with(".cs") || text.lines().any(declares_csharp_class) {
        return if text.lines().any(has_il2cpp_offset) {
            il2cpp::parse(text)
        } else {
            mono::parse(text)
        };
    }
    if json {
        return generic::parse_json(text);
    }
    generic::parse_text(text)
}

/// A C# class or struct declaration with an access modifier. The opening brace may be on
/// the next line, which is how dnSpy writes it.
fn declares_csharp_class(line: &str) -> bool {
    let line = line.trim();
    ["public ", "private ", "protected ", "internal "]
        .iter()
        .any(|access| line.starts_with(access))
        && mono::class_header(line.split('{').next().unwrap_or(line)).is_some()
}

/// The offset comment Il2CppDumper ends a field with: `public int health; // 0x10`.
fn has_il2cpp_offset(line: &str) -> bool {
    line.split_once("//").is_some_and(|(code, comment)| {
        code.trim_end().ends_with(';') && comment.trim_start().starts_with("0x")
    })
}
