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
    if name.contains("zircon") {
        return zircon::parse(text);
    }
    if name.contains("dump.cs") || text.contains("// Namespace:") || text.contains("public class ")
    {
        return il2cpp::parse(text);
    }
    if name.contains("mono") || name.contains("dnspy") || name.contains("types.txt") {
        return mono::parse(text);
    }
    if name.contains("unreal") || name.contains("dumper") || name.contains("sdk") {
        return unreal::parse(text);
    }
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return generic::parse_json(text);
    }
    generic::parse_text(text)
}
