//! The menu builder's **Check build**: `makingrest-wb menu check` on one saved template.

use crate::readiness;
use makingrest_wbcore::menu::{Diagnostic, valid_slug};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MenuCheck {
    /// Every problem in the saved template. Only errors stop a build.
    pub diagnostics: Vec<Diagnostic>,
}

pub fn check(state_dir: &Path, id: &str) -> Result<MenuCheck, String> {
    check_with(id, |args| readiness::run_helper(state_dir, args))
}

fn check_with(
    id: &str,
    run: impl FnOnce(&[&str]) -> Result<Value, String>,
) -> Result<MenuCheck, String> {
    // The helper takes anything else for a file path.
    if !valid_slug(id) {
        return Err(format!("menu template id `{id}` is not a safe id"));
    }
    let report = run(&["menu", "check", "--template", id])?;
    // A template with errors fails the command, but the report still lists them all.
    if let Some(found) = report.get("diagnostics") {
        let diagnostics = serde_json::from_value(found.clone())
            .map_err(|e| format!("could not read the menu check: {e}"))?;
        return Ok(MenuCheck { diagnostics });
    }
    match (report["message"].as_str(), report["fix"].as_str()) {
        (Some(message), Some(fix)) => Err(format!("{message} (fix: {fix})")),
        (Some(message), None) => Err(message.to_string()),
        _ => Err("the workbench helper returned no menu check".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use makingrest_wbcore::menu::Severity;
    use serde_json::json;

    #[test]
    fn the_saved_template_is_checked_by_id_and_a_clean_one_has_no_diagnostics() {
        let mut asked = Vec::new();
        let check = check_with("my-menu", |args| {
            asked = args.iter().map(|arg| arg.to_string()).collect();
            Ok(json!({"ok": true, "errors": 0, "warnings": 0, "diagnostics": []}))
        });
        assert_eq!(asked, ["menu", "check", "--template", "my-menu"]);
        assert!(check.unwrap().diagnostics.is_empty());
    }

    #[test]
    fn a_failed_check_still_returns_what_it_found() {
        let found = json!([
            {"severity": "error", "widget": "speed", "field": "max", "message": "max is low"},
            {"severity": "warning", "widget": null, "field": "name", "message": "odd name"}
        ]);
        let check = check_with("menu", |_| {
            Ok(json!({
                "ok": false, "code": "MenuTemplateInvalid", "message": "1 error", "fix": "fix it",
                "retryable": false, "errors": 1, "warnings": 1, "diagnostics": found
            }))
        })
        .unwrap();
        assert_eq!(check.diagnostics[0].severity, Severity::Error);
        assert_eq!(check.diagnostics[0].widget.as_deref(), Some("speed"));
        assert_eq!(check.diagnostics[1].widget, None);
        // The builder reads the same shape the helper printed.
        assert_eq!(json!(check), json!({"diagnostics": found}));
    }

    #[test]
    fn a_check_that_could_not_run_is_an_error() {
        let failed = |report| check_with("menu", |_| report).unwrap_err();
        assert_eq!(
            failed(Ok(json!({
                "ok": false, "code": "MenuTemplateMissing", "message": "not found",
                "fix": "save it", "retryable": false
            }))),
            "not found (fix: save it)"
        );
        assert_eq!(
            failed(Err("makingrest-wb was not found".into())),
            "makingrest-wb was not found"
        );
        assert!(failed(Ok(json!({"ok": true}))).contains("no menu check"));
        assert!(failed(Ok(json!({"diagnostics": "?"}))).contains("could not read"));
    }

    #[test]
    fn only_a_template_id_reaches_the_helper() {
        for id in ["", "..\\menu.json", "C:\\menu.json", "--bogus"] {
            let refused = check_with(id, |_| panic!("ran for {id}")).unwrap_err();
            assert!(refused.contains("not a safe id"), "{refused}");
        }
    }
}
