//! Reading a window's UI Automation tree.
//!
//! The control view of a window is walked, which is what a person sees and can use. Each
//! element is read once: its role, name, position, and the state that tells a model
//! whether it can act on it, such as whether a check box is on or a menu is open.
//!
//! Every property and pattern is asked for in a cache request, so UI Automation fetches
//! them in one round trip to the app that owns the window instead of one per property.
//! That is the difference between reading a large window in well under a second and
//! taking several, because each uncached call crosses a process boundary and waits for
//! the target app to answer.
//!
//! Two limits keep a large window from stalling a run: the tree is cut at a node count
//! and depth, and reading stops at a deadline. An app that is busy or hung can make UI
//! Automation calls block for seconds each, so without a deadline one window could stall
//! a run for minutes.
//!
//! Password fields are marked and their text is never read, so a secret cannot reach the
//! model through the tree.

use super::rect_of;
use crate::{ControlError, TreeLimits, UiNode};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation, ExpandCollapseState, IUIAutomation,
    IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTextPattern, IUIAutomationTogglePattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, ToggleState, TreeScope_Element,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId,
    UIA_ControlTypePropertyId, UIA_ExpandCollapsePatternId, UIA_HasKeyboardFocusPropertyId,
    UIA_HelpTextPropertyId, UIA_IsEnabledPropertyId, UIA_IsPasswordPropertyId, UIA_NamePropertyId,
    UIA_SelectionItemPatternId, UIA_TextPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};

/// Longest a whole tree read may take before it is cut short.
const TREE_BUDGET: Duration = Duration::from_secs(8);

pub(crate) struct Uia {
    automation: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    /// The properties and patterns every node is read with. Building it once means a
    /// tree read never pays for it again.
    cache: IUIAutomationCacheRequest,
}

/// UI Automation control type ids (50000 and up) and the names shown to the model.
const ROLES: [&str; 41] = [
    "button",
    "calendar",
    "check box",
    "combo box",
    "edit",
    "hyperlink",
    "image",
    "list item",
    "list",
    "menu",
    "menu bar",
    "menu item",
    "progress bar",
    "radio button",
    "scroll bar",
    "slider",
    "spinner",
    "status bar",
    "tab",
    "tab item",
    "text",
    "tool bar",
    "tool tip",
    "tree",
    "tree item",
    "custom",
    "group",
    "thumb",
    "data grid",
    "data item",
    "document",
    "split button",
    "window",
    "pane",
    "header",
    "header item",
    "table",
    "title bar",
    "separator",
    "semantic zoom",
    "app bar",
];

fn role_name(id: i32) -> String {
    usize::try_from(id - 50000)
        .ok()
        .and_then(|i| ROLES.get(i))
        .map_or_else(|| format!("control {id}"), |r| r.to_string())
}

fn text_of(b: &windows::core::BSTR) -> String {
    String::from_utf16_lossy(b)
}

/// Cuts text to `max` characters. Returns the text and whether it was cut.
fn clip(text: String, max: usize) -> (String, bool) {
    if text.chars().count() <= max {
        return (text, false);
    }
    let mut cut: String = text.chars().take(max).collect();
    cut.push_str(" [...]");
    (cut, true)
}

fn toggle_name(state: ToggleState) -> &'static str {
    match state.0 {
        0 => "off",
        1 => "on",
        _ => "indeterminate",
    }
}

fn expanded_of(state: ExpandCollapseState) -> bool {
    // 0 collapsed, 1 expanded, 2 partially expanded, 3 leaf node.
    matches!(state.0, 1 | 2)
}

/// What the walk is allowed to read before it stops.
struct Budget {
    nodes: usize,
    deadline: Instant,
    /// Set when the walk stopped early, so the caller can say so.
    ran_out: Option<&'static str>,
}

impl Uia {
    pub(crate) fn new() -> Result<Self, ControlError> {
        unsafe {
            // Already initialized in another mode is fine: UI Automation works in both.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| {
                    ControlError::Failed(format!("could not start UI Automation: {e}"))
                })?;
            let walker = automation
                .ControlViewWalker()
                .map_err(|e| ControlError::Failed(format!("no UI Automation walker: {e}")))?;
            let cache = build_cache(&automation)?;
            Ok(Self {
                automation,
                walker,
                cache,
            })
        }
    }

    /// Reads the tree of a window.
    pub(crate) fn tree(&self, hwnd: HWND, limits: TreeLimits) -> Result<UiNode, ControlError> {
        let root = unsafe {
            self.automation
                .ElementFromHandleBuildCache(hwnd, &self.cache)
        }
        .map_err(|e| {
            // A window that has just closed makes this fail, which is not the same as
            // a window that has no accessible content.
            ControlError::Gone(format!("UI Automation could not open the window: {e}"))
        })?;
        let mut budget = Budget {
            nodes: limits.max_nodes.max(1),
            deadline: Instant::now() + TREE_BUDGET,
            ran_out: None,
        };
        let mut tree = self.node(&root, 0, &limits, &mut budget);
        if let Some(why) = budget.ran_out {
            tree.truncated = true;
            tree.value = Some(match tree.value {
                Some(v) => format!("{v} [{why}]"),
                None => format!("[{why}]"),
            });
        }
        Ok(tree)
    }

    fn node(
        &self,
        element: &IUIAutomationElement,
        depth: usize,
        limits: &TreeLimits,
        budget: &mut Budget,
    ) -> UiNode {
        budget.nodes = budget.nodes.saturating_sub(1);
        let password = unsafe { element.CachedIsPassword() }
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let mut node = unsafe {
            UiNode {
                role: element
                    .CachedControlType()
                    .map(|t| role_name(t.0))
                    .unwrap_or_else(|_| "unknown".into()),
                name: element
                    .CachedName()
                    .map(|b| text_of(&b))
                    .unwrap_or_default(),
                automation_id: element
                    .CachedAutomationId()
                    .map(|b| text_of(&b))
                    .unwrap_or_default(),
                class_name: element
                    .CachedClassName()
                    .map(|b| text_of(&b))
                    .unwrap_or_default(),
                bounds: element
                    .CachedBoundingRectangle()
                    .ok()
                    .map(rect_of)
                    .filter(|r| !r.is_empty()),
                enabled: element
                    .CachedIsEnabled()
                    .map(|b| b.as_bool())
                    .unwrap_or(true),
                focused: element
                    .CachedHasKeyboardFocus()
                    .map(|b| b.as_bool())
                    .unwrap_or(false),
                value: None,
                help: element
                    .CachedHelpText()
                    .ok()
                    .map(|b| text_of(&b))
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty()),
                toggle: None,
                selected: None,
                expanded: None,
                password,
                truncated: false,
                children: Vec::new(),
            }
        };
        node.toggle = self.toggle_of(element);
        node.selected = self.selected_of(element);
        node.expanded = self.expanded_of(element);
        if !password {
            let (value, truncated) = self.value_of(element, &node.role, limits.max_value_chars);
            node.value = value;
            node.truncated = truncated;
        }
        if depth + 1 >= limits.max_depth {
            return node;
        }
        let mut child = unsafe {
            self.walker
                .GetFirstChildElementBuildCache(element, &self.cache)
        }
        .ok();
        while let Some(c) = child {
            if budget.nodes == 0 {
                budget.ran_out = Some("the tree was cut at the node limit");
                break;
            }
            if Instant::now() >= budget.deadline {
                budget.ran_out = Some("the tree was cut because reading it took too long");
                break;
            }
            node.children.push(self.node(&c, depth + 1, limits, budget));
            child = unsafe { self.walker.GetNextSiblingElementBuildCache(&c, &self.cache) }.ok();
        }
        node
    }

    fn toggle_of(&self, element: &IUIAutomationElement) -> Option<String> {
        unsafe {
            let pattern = element
                .GetCachedPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                .ok()?;
            let state = pattern.CachedToggleState().ok()?;
            Some(toggle_name(state).to_string())
        }
    }

    fn selected_of(&self, element: &IUIAutomationElement) -> Option<bool> {
        unsafe {
            let pattern = element
                .GetCachedPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                .ok()?;
            Some(pattern.CachedIsSelected().ok()?.as_bool())
        }
    }

    fn expanded_of(&self, element: &IUIAutomationElement) -> Option<bool> {
        unsafe {
            let pattern = element
                .GetCachedPatternAs::<IUIAutomationExpandCollapsePattern>(
                    UIA_ExpandCollapsePatternId,
                )
                .ok()?;
            Some(expanded_of(pattern.CachedExpandCollapseState().ok()?))
        }
    }

    /// The text of edits and documents, or the value of other controls that have one.
    /// Returns the text and whether it was cut.
    ///
    /// The value pattern comes from the cache. A document's text is not a cached
    /// property, so it is read through a range, and only for documents and edits.
    fn value_of(
        &self,
        element: &IUIAutomationElement,
        role: &str,
        max: usize,
    ) -> (Option<String>, bool) {
        unsafe {
            if let Ok(pattern) =
                element.GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                && let Ok(value) = pattern.CachedValue()
            {
                let text = text_of(&value);
                if !text.is_empty() || role == "edit" {
                    let (cut, truncated) = clip(text, max);
                    return (Some(cut), truncated);
                }
            }
            if matches!(role, "document" | "edit")
                && let Ok(pattern) =
                    element.GetCachedPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                && let Ok(range) = pattern.DocumentRange()
                && let Ok(text) = range.GetText((max + 1) as i32)
            {
                let (cut, truncated) = clip(text_of(&text), max);
                return (Some(cut), truncated);
            }
        }
        (None, false)
    }
}

/// A cache request for the properties and patterns every node is read with. The scope is
/// the element itself: children are fetched with the walker, each with its own cache, so
/// the depth and node limits still decide how much is read.
fn build_cache(automation: &IUIAutomation) -> Result<IUIAutomationCacheRequest, ControlError> {
    unsafe {
        let cache = automation.CreateCacheRequest().map_err(|e| {
            ControlError::Failed(format!("could not build a UI Automation cache: {e}"))
        })?;
        for property in [
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_ClassNamePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_HelpTextPropertyId,
            UIA_IsPasswordPropertyId,
        ] {
            // A property a provider does not support simply comes back empty.
            let _ = cache.AddProperty(property);
        }
        for pattern in [
            UIA_ValuePatternId,
            UIA_TogglePatternId,
            UIA_SelectionItemPatternId,
            UIA_ExpandCollapsePatternId,
            UIA_TextPatternId,
        ] {
            let _ = cache.AddPattern(pattern);
        }
        cache.SetTreeScope(TreeScope_Element).map_err(|e| {
            ControlError::Failed(format!("could not scope the UI Automation cache: {e}"))
        })?;
        cache
            .SetAutomationElementMode(AutomationElementMode_Full)
            .map_err(|e| {
                ControlError::Failed(format!("could not set the UI Automation cache mode: {e}"))
            })?;
        Ok(cache)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_are_named_and_unknown_ones_keep_their_id() {
        assert_eq!(role_name(50000), "button");
        assert_eq!(role_name(50004), "edit");
        assert_eq!(role_name(50032), "window");
        assert_eq!(role_name(50999), "control 50999");
        assert_eq!(role_name(0), "control 0");
    }

    #[test]
    fn clipping_says_whether_it_cut() {
        assert_eq!(clip("short".into(), 10), ("short".to_string(), false));
        assert_eq!(clip("abcdef".into(), 3), ("abc [...]".to_string(), true));
    }

    #[test]
    fn states_read_as_words() {
        assert_eq!(toggle_name(ToggleState(0)), "off");
        assert_eq!(toggle_name(ToggleState(1)), "on");
        assert_eq!(toggle_name(ToggleState(2)), "indeterminate");
        assert!(expanded_of(ExpandCollapseState(1)));
        assert!(expanded_of(ExpandCollapseState(2)));
        assert!(!expanded_of(ExpandCollapseState(0)));
        assert!(!expanded_of(ExpandCollapseState(3)));
    }
}
