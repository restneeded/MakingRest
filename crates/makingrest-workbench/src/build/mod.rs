//! `makingrest-wb build --spec cheat.toml` and `makingrest-wb build --self-test`

mod ironshield;
pub mod manifest;
pub mod menu;
pub mod templates;
pub mod toolchain;

use crate::common;
use clap::Args;
use makingrest_wbcore::{BinaryId, Diagnostic, TypedFailure, WbResult, now_ms, runtime_driver};
use manifest::{Artifact, BUILD_SCHEMA, BuildCommand, BuildManifest, MenuArtifact};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Args)]
pub struct BuildArgs {
    /// The build spec (cheat.toml).
    #[arg(long, required_unless_present = "self_test")]
    pub spec: Option<PathBuf>,
    /// Build the overlay's self-test instead of a spec. It draws a fixed scene and needs no
    /// game. Start it with `launch --self-test`.
    #[arg(long, conflicts_with = "spec")]
    pub self_test: bool,
    /// Output directory (default: `<spec dir>/build`, or `overlay-self-test` in the workbench
    /// folder for the self-test).
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Accepted for compatibility; output is always JSON.
    #[arg(long)]
    pub json: bool,
}

/// Title-agnostic build specification.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BuildSpec {
    /// `external`, `internal`, or `dma`.
    pub mode: String,
    pub arch: String,
    /// Runtime driver id for external builds, or empty for the default. Checked against the
    /// built-in catalog, but not used yet.
    pub driver: String,
    /// Source files for the EXE (external/dma) or the DLL (internal).
    pub sources: Vec<String>,
    /// Loader sources for internal mode (the loader injects the DLL).
    pub loader_sources: Vec<String>,
    pub includes: Vec<String>,
    pub defines: Vec<String>,
    pub libraries: Vec<String>,
    pub output: Option<String>,
    pub dll_output: Option<String>,
    pub loader_output: Option<String>,
    pub overlay: bool,
    /// Trusted overlay renderer selected for this build. The run's provider environment is
    /// used when this is omitted; an empty value retains the standalone overlay.
    pub overlay_provider: Option<String>,
    /// Optional overlay menu template file, relative to the spec folder. When omitted,
    /// `<workbench_dir>/menu.json` is used if the run pinned one.
    #[serde(alias = "menu_template")]
    pub menu: Option<String>,
    /// Builds without any menu, even one the run pinned. Not a spec field.
    #[serde(skip)]
    pub no_menu: bool,
    pub target_memprocfs_root: Option<String>,
    pub compile_flags: Vec<String>,
    pub link_flags: Vec<String>,
}

pub fn run(args: BuildArgs) -> Result<ExitCode, TypedFailure> {
    let Some(path) = args.spec else {
        return build_self_test(&args.out.unwrap_or_else(self_test_dir));
    };
    let spec_text = std::fs::read_to_string(&path).map_err(|e| {
        TypedFailure::new(
            "BuildSpecInvalid",
            format!("could not read build spec {}: {e}", path.display()),
            "pass --spec <cheat.toml>",
        )
    })?;
    let spec: BuildSpec = toml::from_str(&spec_text).map_err(|e| {
        TypedFailure::new(
            "BuildSpecInvalid",
            format!("{} is not a valid build spec: {e}", path.display()),
            "see payload/templates/*/cheat.toml for the fields",
        )
    })?;
    let spec_dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let out_dir = args.out.unwrap_or_else(|| spec_dir.join("build"));
    build(spec, &path, &spec_dir, &out_dir)
}

/// Where `build --self-test` writes by default, and where `launch --self-test` looks.
pub fn self_test_dir() -> PathBuf {
    common::workbench_dir().join("overlay-self-test")
}

fn build_self_test(out_dir: &Path) -> Result<ExitCode, TypedFailure> {
    let payload_dir = toolchain::resolve()?.payload_dir;
    let source = templates::overlay_self_test(payload_dir.as_deref()).ok_or_else(|| {
        TypedFailure::new(
            "BuildToolMissing",
            "the payload has no templates/overlay-d3d11/self_test.cpp",
            "reinstall MakingRest, or set MAKINGREST_ROOT for a development build",
        )
    })?;
    let spec = BuildSpec {
        mode: "external".into(),
        sources: vec![source.to_string_lossy().into_owned()],
        defines: vec!["WIN32_LEAN_AND_MEAN".into()],
        output: Some("overlay-self-test.exe".into()),
        overlay: true,
        no_menu: true,
        ..BuildSpec::default()
    };
    build(spec, &source, out_dir, out_dir)
}

/// The menu template the run pinned into its workbench folder, if it has one.
pub fn pinned_menu() -> Option<PathBuf> {
    let path = common::workbench_dir().join("menu.json");
    path.is_file().then_some(path)
}

fn collect_driver_sources(dir: &Path, sources: &mut Vec<PathBuf>) -> WbResult<()> {
    for entry in std::fs::read_dir(dir).map_err(|e| {
        TypedFailure::new(
            "RuntimeDriverUnavailable",
            format!(
                "could not read uploaded driver folder {}: {e}",
                dir.display()
            ),
            "replace the driver files in Settings, Drivers",
        )
    })? {
        let path = entry
            .map_err(|e| {
                TypedFailure::new(
                    "RuntimeDriverUnavailable",
                    e.to_string(),
                    "replace the uploaded driver",
                )
            })?
            .path();
        if path.is_dir() {
            collect_driver_sources(&path, sources)?;
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("c" | "cc" | "cpp" | "cxx")
        ) {
            sources.push(path);
        }
    }
    Ok(())
}

/// Compiles `spec` into `out_dir` and prints the result. `source` is the file the spec came
/// from, and `spec_dir` is what its relative paths start at.
pub fn build(
    mut spec: BuildSpec,
    source: &Path,
    spec_dir: &Path,
    out_dir: &Path,
) -> Result<ExitCode, TypedFailure> {
    std::fs::create_dir_all(out_dir).map_err(|e| {
        TypedFailure::new(
            "BuildFailed",
            format!("could not create {}: {e}", out_dir.display()),
            "choose a writable --out folder",
        )
    })?;
    let mode = match spec.mode.trim().to_ascii_lowercase().as_str() {
        "" | "external" => "external",
        "internal" => "internal",
        "dma" => "dma",
        other => {
            return Err(TypedFailure::invalid_argument(
                format!("unknown build mode `{other}`"),
                "set mode = \"external\", \"internal\", or \"dma\"",
            ));
        }
    };
    let driver = spec.driver.trim().to_ascii_lowercase();
    let adapter = if driver.is_empty() {
        if mode == "external" && !spec.no_menu {
            return Err(TypedFailure::invalid_argument(
                "an External build needs a memory driver",
                "set driver = \"ironshield\" or select an uploaded driver",
            ));
        }
        "process".to_string()
    } else {
        if mode != "external" {
            return Err(TypedFailure::invalid_argument(
                format!("driver `{driver}` does not apply to {mode} builds"),
                "remove the driver line, or set mode = \"external\"",
            ));
        }
        runtime_driver::resolve(&makingrest_wbcore::workbench::state_dir(), &driver)
            .map_err(|error| {
                if error.code != "RuntimeDriverMissing" {
                    return error;
                }
                let ids: Vec<String> = runtime_driver::builtin()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|known| known.id)
                    .collect();
                TypedFailure::invalid_argument(
                    format!("unknown runtime driver `{driver}`"),
                    format!(
                        "set driver to a built-in ({}) or saved personal runtime driver, or remove the driver line",
                        ids.join(", ")
                    ),
                )
            })?
            .adapter
    };
    let toolchain = toolchain::resolve()?;
    let payload_dir = toolchain.payload_dir.clone();
    let template = templates::template_dir(payload_dir.as_deref(), mode);

    let output_name = spec.output.clone().unwrap_or_else(|| match mode {
        "external" => "cheat.exe".into(),
        "dma" => "dma-cheat.exe".into(),
        _ => "cheat.dll".into(),
    });
    let out_path = out_dir.join(&output_name);
    let menu_source = if spec.no_menu {
        None
    } else if let Some(rel) = spec
        .menu
        .as_deref()
        .map(str::trim)
        .filter(|rel| !rel.is_empty())
    {
        let path = PathBuf::from(rel);
        Some(if path.is_absolute() {
            path
        } else {
            spec_dir.join(path)
        })
    } else {
        pinned_menu()
    };
    let mut warnings: Vec<Diagnostic> = Vec::new();
    let menu_artifact = if let Some(path) = &menu_source {
        let (template, _, template_hash) = makingrest_wbcore::menu::read_template_file(path)?;
        // A template with errors was refused above, so only warnings are left.
        warnings = template.diagnostics();
        let header = menu::generate(&template)?;
        let header_path = out_dir.join(menu::GENERATED_MENU_FILE);
        std::fs::write(&header_path, &header).map_err(|e| {
            TypedFailure::new(
                "BuildFailed",
                format!("could not write {}: {e}", header_path.display()),
                "choose a writable --out folder",
            )
        })?;
        spec.defines.push("MAKINGREST_MENU".into());
        Some(MenuArtifact {
            template_id: template.id,
            template_name: template.name,
            template_path: path.to_string_lossy().into_owned(),
            template_sha256: template_hash,
            header_path: header_path.to_string_lossy().into_owned(),
            header_sha256: makingrest_wbcore::menu::sha256_hex(header.as_bytes()),
        })
    } else {
        None
    };
    let effective_overlay = spec.overlay || menu_artifact.is_some();
    if effective_overlay && let Some(define) = overlay_provider_define(&spec)? {
        spec.defines.push(define.into());
    }
    let mut sources = resolve_sources(&spec.sources, spec_dir)?;
    let needs_scaffold = sources.is_empty();
    let custom_driver = (adapter == "custom").then(|| {
        runtime_driver::user_files_dir(&makingrest_wbcore::workbench::state_dir(), &driver)
    });
    if let Some(dir) = &custom_driver {
        spec.defines.push("MAKINGREST_DRIVER_CUSTOM".into());
        collect_driver_sources(dir, &mut sources)?;
    }
    if adapter == "ironshield" {
        let template = template.as_ref().ok_or_else(|| {
            TypedFailure::new(
                "RuntimeDriverUnavailable",
                "the Ironshield runtime adapter is missing from this payload",
                "update or reinstall MakingRest before selecting Ironshield",
            )
        })?;
        sources.push(template.join("ironshield").join("tvk.cpp"));
        spec.defines.push("MAKINGREST_DRIVER_IRONSHIELD".into());
        spec.libraries.push("bcrypt".into());
        spec.libraries.push("advapi32".into());
    }
    // A staged template source still includes the headers beside it in the template.
    let mut template_include = None;
    if needs_scaffold
        && let Some(staged) =
            templates::stage_template_source(template.as_deref(), "main.cpp", out_dir)
    {
        sources.push(staged);
        template_include = template.clone();
    }
    if sources.is_empty() {
        return Err(TypedFailure::new(
            "BuildSpecInvalid",
            format!("build spec {} lists no sources", source.display()),
            "add sources = [\"main.cpp\"] or ship payload/templates/<mode>/main.cpp",
        ));
    }
    let mut includes = resolve_includes(&spec.includes, spec_dir)?;
    if let Some(dir) = &custom_driver
        && !includes.contains(dir)
    {
        includes.push(dir.clone());
    }
    if menu_artifact.is_some() && !includes.iter().any(|include| include == out_dir) {
        includes.push(out_dir.to_path_buf());
    }
    if let Some(dir) = template_include
        && !includes.contains(&dir)
    {
        includes.push(dir);
    }
    if adapter == "ironshield"
        && let Some(dir) = template.clone()
        && !includes.contains(&dir)
    {
        includes.push(dir);
    }
    let mut commands = Vec::new();
    let mut artifacts = Vec::new();

    let mut build_one = |role: &str,
                         sources: &[PathBuf],
                         out_path: &Path,
                         overlay: bool,
                         shared: bool,
                         commands: &mut Vec<BuildCommand>|
     -> WbResult<()> {
        let args = compile_args(
            &toolchain, &spec, sources, &includes, out_path, mode, overlay, shared,
        )?;
        let (exit, _log) = toolchain::run_tool(&toolchain.clang, &args)?;
        commands.push(BuildCommand {
            program: toolchain.clang.to_string_lossy().into_owned(),
            args,
            exit,
        });
        if !out_path.is_file() {
            return Err(TypedFailure::new(
                "BuildOutputMissing",
                format!(
                    "{} reported success but did not write {}",
                    toolchain.clang.display(),
                    out_path.display()
                ),
                "check the compiler command; the spec output path may be wrong",
            ));
        }
        if adapter == "ironshield" {
            ironshield::mark(out_path)?;
        }
        let sha256 = BinaryId::of_file(out_path)
            .map_err(|e| {
                TypedFailure::new("HashFailed", e.to_string(), "check output permissions")
            })?
            .0;
        let bytes = std::fs::metadata(out_path).map(|m| m.len()).unwrap_or(0);
        artifacts.push(Artifact {
            role: role.to_string(),
            path: out_path.to_string_lossy().into_owned(),
            sha256,
            bytes,
        });
        Ok(())
    };

    if mode == "internal" {
        let dll_path = out_dir.join(
            spec.dll_output
                .clone()
                .unwrap_or_else(|| "cheat.dll".into()),
        );
        build_one(
            "dll",
            &sources,
            &dll_path,
            effective_overlay,
            true,
            &mut commands,
        )?;
        let mut loader_sources = resolve_sources(&spec.loader_sources, spec_dir)?;
        if loader_sources.is_empty()
            && let Some(staged) =
                templates::stage_template_source(template.as_deref(), "loader.cpp", out_dir)
        {
            loader_sources.push(staged);
        }
        if loader_sources.is_empty() {
            return Err(TypedFailure::new(
                "BuildSpecInvalid",
                "internal mode needs loader_sources (the loader owns injection)",
                "add loader_sources = [\"loader.cpp\"] to cheat.toml",
            ));
        }
        let loader_path = out_dir.join(
            spec.loader_output
                .clone()
                .unwrap_or_else(|| "loader.exe".into()),
        );
        build_one(
            "loader",
            &loader_sources,
            &loader_path,
            spec.overlay,
            false,
            &mut commands,
        )?;
    } else {
        build_one(
            "main",
            &sources,
            &out_path,
            effective_overlay,
            false,
            &mut commands,
        )?;
    }

    let manifest = BuildManifest {
        schema: BUILD_SCHEMA,
        mode: mode.to_string(),
        spec: source.to_string_lossy().into_owned(),
        toolchain: toolchain.info(),
        artifacts: artifacts.clone(),
        commands,
        built_at: now_ms(),
        menu: menu_artifact,
    };
    let manifest_path = BuildManifest::path_in(out_dir);
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|e| TypedFailure::new("BuildFailed", e.to_string(), "report this as a bug"))?;
    std::fs::write(&manifest_path, text + "\n").map_err(|e| {
        TypedFailure::new(
            "BuildFailed",
            format!("could not write {}: {e}", manifest_path.display()),
            "check that the output folder is writable",
        )
    })?;
    // What `launch` starts from this build and reports the same hash for.
    let output = manifest.launch_artifact();
    common::print_json(&json!({
        "ok": true,
        "mode": mode,
        "exe": output.map(|artifact| &artifact.path),
        "sha256": output.map(|artifact| &artifact.sha256),
        "out_dir": out_dir,
        "manifest": manifest_path,
        "artifacts": artifacts,
        "commands": manifest.commands,
        "menu": manifest.menu,
        "warnings": warnings,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn overlay_provider_define(spec: &BuildSpec) -> WbResult<Option<&'static str>> {
    let provider = spec
        .overlay_provider
        .clone()
        .or_else(|| std::env::var("MAKINGREST_OVERLAY_PROVIDER").ok())
        .unwrap_or_default();
    match provider.trim().to_ascii_lowercase().as_str() {
        "" => Ok(None),
        "nvidia" => Ok(Some("MAKINGREST_OVERLAY_NVIDIA")),
        "steelseries" => Ok(Some("MAKINGREST_OVERLAY_STEELSERIES")),
        "discord" => Ok(Some("MAKINGREST_OVERLAY_DISCORD")),
        other => Err(TypedFailure::invalid_argument(
            format!("unknown overlay provider `{other}`"),
            "use nvidia, steelseries, or discord, or omit overlay_provider",
        )),
    }
}

fn resolve_sources(list: &[String], spec_dir: &Path) -> WbResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    for item in list {
        let p = PathBuf::from(item);
        let abs = if p.is_absolute() { p } else { spec_dir.join(p) };
        if !abs.is_file() {
            return Err(TypedFailure::new(
                "BuildSpecInvalid",
                format!("source {} does not exist", abs.display()),
                "fix the sources list in cheat.toml",
            ));
        }
        out.push(abs);
    }
    Ok(out)
}

fn resolve_includes(list: &[String], spec_dir: &Path) -> WbResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    for item in list {
        let p = PathBuf::from(item);
        let abs = if p.is_absolute() { p } else { spec_dir.join(p) };
        if !abs.is_dir() {
            return Err(TypedFailure::new(
                "BuildSpecInvalid",
                format!("include folder {} does not exist", abs.display()),
                "fix the includes list in cheat.toml",
            ));
        }
        out.push(abs);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn compile_args(
    toolchain: &toolchain::Toolchain,
    spec: &BuildSpec,
    sources: &[PathBuf],
    includes: &[PathBuf],
    output: &Path,
    mode: &str,
    overlay: bool,
    shared: bool,
) -> WbResult<Vec<String>> {
    let mut args: Vec<String> = Vec::new();
    if shared {
        args.push("-shared".into());
    }
    let target = match spec.arch.trim().to_ascii_lowercase().as_str() {
        "" | "x64" | "x86_64" => "x86_64-pc-windows-msvc",
        other => {
            return Err(TypedFailure::invalid_argument(
                format!("unsupported arch `{other}`"),
                "use x64; the bundled compiler runtime and sysroot are x64 only",
            ));
        }
    };
    args.push(format!("--target={target}"));
    args.push("-std=c++20".into());
    args.push("-O2".into());
    args.push("-fuse-ld=lld".into());
    if let Some(lld) = &toolchain.lld_link {
        args.push(format!("--ld-path={}", lld.display()));
    }
    if let Some(sysroot) = &toolchain.sysroot {
        // The sysroot's MSVC intrinsic headers only declare the SSE functions ImGui uses;
        // clang's own headers define them, so they have to be found first.
        if let Some(headers) = toolchain::clang_headers(&toolchain.clang) {
            args.push("-isystem".into());
            args.push(headers.to_string_lossy().into_owned());
        }
        args.push("-isystem".into());
        args.push(sysroot.join("include").to_string_lossy().into_owned());
        args.push("-L".into());
        args.push(sysroot.join("lib").to_string_lossy().into_owned());
    }
    for inc in includes {
        args.push("-I".into());
        args.push(inc.to_string_lossy().into_owned());
    }
    if overlay {
        args.push("-DMAKINGREST_OVERLAY".into());
        for include in templates::overlay_includes(toolchain.payload_dir.as_deref()) {
            args.push("-I".into());
            args.push(include.to_string_lossy().into_owned());
        }
        for source in templates::overlay_sources(toolchain.payload_dir.as_deref()) {
            // A spec that already lists its own copy would otherwise link it twice.
            if !sources.iter().any(|s| s.file_name() == source.file_name()) {
                args.push(source.to_string_lossy().into_owned());
            }
        }
    }
    if mode == "dma"
        && let Some(dma) = templates::dma_include(toolchain.payload_dir.as_deref())
    {
        args.push("-I".into());
        args.push(dma.to_string_lossy().into_owned());
    }
    for define in &spec.defines {
        args.push(format!("-D{define}"));
    }
    args.extend(spec.compile_flags.iter().cloned());
    for source in sources {
        args.push(source.to_string_lossy().into_owned());
    }
    args.push("-o".into());
    args.push(output.to_string_lossy().into_owned());
    for lib in &spec.libraries {
        if lib.contains('/') || lib.contains('\\') || lib.ends_with(".lib") {
            args.push(lib.clone());
        } else {
            args.push(format!("-l{lib}"));
        }
    }
    if overlay {
        for lib in ["d3d11", "dxgi", "d3dcompiler", "dwmapi", "gdi32", "user32"] {
            args.push(format!("-l{lib}"));
        }
    }
    args.extend(spec.link_flags.iter().cloned());
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_overlay_providers_select_their_renderer() {
        for (provider, define) in [
            ("nvidia", "MAKINGREST_OVERLAY_NVIDIA"),
            ("steelseries", "MAKINGREST_OVERLAY_STEELSERIES"),
            ("discord", "MAKINGREST_OVERLAY_DISCORD"),
        ] {
            let spec = BuildSpec {
                overlay_provider: Some(provider.into()),
                ..BuildSpec::default()
            };
            assert_eq!(overlay_provider_define(&spec).unwrap(), Some(define));
        }
        let standalone = BuildSpec {
            overlay_provider: Some(String::new()),
            ..BuildSpec::default()
        };
        assert_eq!(overlay_provider_define(&standalone).unwrap(), None);
        let invalid = BuildSpec {
            overlay_provider: Some("other".into()),
            ..BuildSpec::default()
        };
        assert_eq!(
            overlay_provider_define(&invalid).unwrap_err().code,
            "InvalidArgument"
        );
    }
}
