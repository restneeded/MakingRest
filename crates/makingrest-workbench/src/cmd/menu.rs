//! `makingrest-wb menu check|generate`

use crate::build::{self, BuildSpec};
use crate::common;
use crate::envelope::ErrorEnvelope;
use clap::Subcommand;
use makingrest_wbcore::{
    DEFAULT_TEMPLATE_ID, MenuTemplate, Severity, TypedFailure, WbResult, menu, state_dir,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum MenuCmd {
    /// List every problem in a menu template. Only errors fail the check.
    Check {
        /// A saved template's id or a template file (default: the run's pinned menu, then
        /// `default`).
        #[arg(long)]
        template: Option<String>,
    },
    /// Generate a menu's C++ and compile it with the external scaffold. No game is needed.
    Generate {
        /// A saved template's id or a template file (default: the run's pinned menu, then
        /// `default`).
        #[arg(long)]
        template: Option<String>,
        /// Output directory (default: `menu-build` in the workbench folder).
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

pub fn run(cmd: MenuCmd) -> Result<ExitCode, TypedFailure> {
    match cmd {
        MenuCmd::Check { template } => {
            let (report, passed) = check(&template_file(template)?)?;
            common::print_json(&report)?;
            Ok(if passed {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        MenuCmd::Generate { template, out } => {
            let path = template_file(template)?;
            let (report, passed) = check(&path)?;
            if !passed {
                common::print_json(&report)?;
                return Ok(ExitCode::from(1));
            }
            let out = out.unwrap_or_else(|| common::workbench_dir().join("menu-build"));
            // With no sources of its own, the build uses the bundled external scaffold.
            let spec = BuildSpec {
                mode: "external".into(),
                driver: "ironshield".into(),
                defines: vec!["WIN32_LEAN_AND_MEAN".into()],
                menu: Some(path.to_string_lossy().into_owned()),
                ..BuildSpec::default()
            };
            build::build(spec, &path, &out, &out)
        }
    }
}

/// The absolute path of the template a command is about.
fn template_file(template: Option<String>) -> WbResult<PathBuf> {
    let saved = |id: &str| {
        let state = state_dir();
        menu::ensure_store(&state)?;
        Ok(menu::template_path(&state, id))
    };
    let path = match template.as_deref().map(str::trim) {
        Some(id) if menu::valid_slug(id) => saved(id)?,
        Some(file) => PathBuf::from(file),
        None => match build::pinned_menu() {
            Some(pinned) => pinned,
            None => saved(DEFAULT_TEMPLATE_ID)?,
        },
    };
    if !path.is_file() {
        return Err(TypedFailure::new(
            "MenuTemplateMissing",
            format!("menu template {} was not found", path.display()),
            "pass --template with a saved template's id or a template file",
        ));
    }
    Ok(std::path::absolute(&path).unwrap_or(path))
}

/// The report on one template, and whether it is free of errors. A file that is not a
/// template at all has no diagnostics, so that is a failure of its own.
fn check(path: &Path) -> WbResult<(Value, bool)> {
    let template = match menu::read_template_file(path) {
        Ok((template, _, _)) => template,
        // The failure names only the first errors; the diagnostics have them all.
        Err(failure) => parse(path).ok_or(failure)?,
    };
    let diagnostics = template.diagnostics();
    let errors = diagnostics
        .iter()
        .filter(|found| found.severity == Severity::Error)
        .count();
    let mut report = json!({
        "ok": true,
        "template": {"id": template.id, "name": template.name, "path": path},
        "errors": errors,
        "warnings": diagnostics.len() - errors,
        "diagnostics": diagnostics,
    });
    if errors > 0 {
        let failure = TypedFailure::new(
            "MenuTemplateInvalid",
            format!(
                "menu template `{}` has {errors} error{}",
                template.id,
                if errors == 1 { "" } else { "s" }
            ),
            "change the field each error in `diagnostics` names, then check again",
        );
        report = ErrorEnvelope::from(failure).with_result(report);
    }
    Ok((report, errors == 0))
}

fn parse(path: &Path) -> Option<MenuTemplate> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}
