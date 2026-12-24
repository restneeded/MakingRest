//! What a widget says about other widgets: the page it is on, and when it is shown or enabled.
//!
//! These links must not go round in a circle. Two controls that each need the other to be on
//! could never be switched on again, and the generator follows pages up through their tabs.

use super::{Checks, MenuCondition, MenuPage, MenuTemplate, MenuWidget, MenuWidgetKind};
use serde_json::Value;
use std::collections::HashSet;

impl MenuWidget {
    /// The ids of the widgets this one depends on.
    fn links(&self) -> impl Iterator<Item = &str> {
        let conditions = [&self.visible_when, &self.enabled_when];
        let controls = conditions.into_iter().flatten();
        let page = self.page.iter().map(|page| page.tabs.as_str());
        page.chain(controls.filter_map(|when| when.control.as_deref()))
    }
}

pub(super) fn check_links(widget: &MenuWidget, template: &MenuTemplate, checks: &mut Checks) {
    if let Some(page) = &widget.page {
        check_page(widget, page, template, checks);
    }
    if let Some(when) = &widget.visible_when {
        check_condition(widget, "visible_when", when, template, checks);
    }
    if let Some(when) = &widget.enabled_when {
        if widget.kind.is_control() {
            check_condition(widget, "enabled_when", when, template, checks);
        } else {
            checks.error(
                "enabled_when",
                format!(
                    "{} `{}` has nothing to enable",
                    widget.kind.as_str(),
                    widget.id
                ),
            );
        }
    }
}

fn check_page(widget: &MenuWidget, page: &MenuPage, template: &MenuTemplate, checks: &mut Checks) {
    let Some(tabs) = linked(widget, "page", &page.tabs, template, checks) else {
        return;
    };
    let (id, MenuPage { tabs: other, name }) = (&widget.id, page);
    if tabs.kind != MenuWidgetKind::Tabs {
        checks.error(
            "page",
            format!(
                "page of `{id}` names {} `{other}`, which is not tabs",
                tabs.kind.as_str()
            ),
        );
    } else if !has_option(tabs, name) {
        checks.error(
            "page",
            format!("page of `{id}` is `{name}`, which is not one of the pages of `{other}`"),
        );
    }
}

fn check_condition(
    widget: &MenuWidget,
    field: &str,
    when: &MenuCondition,
    template: &MenuTemplate,
    checks: &mut Checks,
) {
    use MenuWidgetKind::*;
    let id = &widget.id;
    let other = match (&when.control, when.attached) {
        (Some(other), None) => other,
        (None, Some(_)) => {
            if when.is.is_some() {
                checks.error(
                    field,
                    format!("{field} of `{id}` uses `is`, which only goes with `control`"),
                );
            }
            return;
        }
        _ => {
            checks.error(
                field,
                format!("{field} of `{id}` needs either `control` or `attached`"),
            );
            return;
        }
    };
    let Some(control) = linked(widget, field, other, template, checks) else {
        return;
    };
    let kind = control.kind.as_str();
    let wanted = match (control.kind, &when.is) {
        (Checkbox | Keybind, None | Some(Value::Bool(_))) | (MultiSelect, None) => return,
        (Checkbox | Keybind, Some(_)) => "true or false for",
        (Combo | Tabs | MultiSelect, Some(Value::String(name))) if has_option(control, name) => {
            return;
        }
        (Combo | Tabs | MultiSelect, _) => "one of the options of",
        _ => {
            checks.error(
                field,
                format!(
                    "{field} of `{id}` names {kind} `{other}`, which cannot be used in a condition"
                ),
            );
            return;
        }
    };
    checks.error(
        field,
        format!("{field} of `{id}` needs `is` to be {wanted} {kind} `{other}`"),
    );
}

/// The widget that `field` names, unless it is missing or leads back to where it began.
fn linked<'a>(
    widget: &MenuWidget,
    field: &str,
    other: &str,
    template: &'a MenuTemplate,
    checks: &mut Checks,
) -> Option<&'a MenuWidget> {
    let id = &widget.id;
    let found = template.widget(other);
    if found.is_none() {
        checks.error(
            field,
            format!("{field} of `{id}` names `{other}`, which is not in this menu"),
        );
    } else if depends_on(template, other, id) {
        checks.error(
            field,
            format!("{field} of `{id}` is circular: `{id}` depends on itself through `{other}`"),
        );
        return None;
    }
    found
}

/// Whether following every link from `from` arrives at `to`, or starts there.
fn depends_on(template: &MenuTemplate, from: &str, to: &str) -> bool {
    let mut waiting = vec![from];
    let mut seen = HashSet::new();
    while let Some(id) = waiting.pop() {
        if id == to {
            return true;
        }
        if seen.insert(id)
            && let Some(widget) = template.widget(id)
        {
            waiting.extend(widget.links());
        }
    }
    false
}

fn has_option(widget: &MenuWidget, name: &str) -> bool {
    let options = widget.options.iter().flatten();
    options.into_iter().any(|option| option == name)
}
