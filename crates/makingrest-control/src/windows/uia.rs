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
//! the target app to answer. All the children of an element come in one such trip too,
//! already cached. They are stepped through one by one when an app cannot do that, and in
//! lists, trees, and tables, which can hold any number of them: nothing cuts a bulk read
//! short, and one of a list of 10,000 items can take over ten seconds.
//!
//! Two limits keep a large window from stalling a run: the tree is cut at a node count
//! and depth, and reading stops at a deadline. What was read by then is handed back with
//! a note, and a caller that got next to nothing reads the text off the screen instead.
//! An app that is busy or hung can make a single call block for much longer than that,
//! so each call has a timeout of its own.
//!
//! Password fields are marked and their text is never read, so a secret cannot reach the
//! model through the tree.

use super::{rect_of, window_bounds, window_title};
use crate::{ControlError, TreeLimits, UiNode};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation, CUIAutomation8, ExpandCollapseState, IUIAutomation,
    IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTextPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, ToggleState, TreeScope_Children, TreeScope_Element,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ClassNamePropertyId,
    UIA_ControlTypePropertyId, UIA_E_TIMEOUT, UIA_ExpandCollapsePatternId,
    UIA_HasKeyboardFocusPropertyId, UIA_HelpTextPropertyId, UIA_IsEnabledPropertyId,
    UIA_IsPasswordPropertyId, UIA_NamePropertyId, UIA_SelectionItemPatternId, UIA_TextPatternId,
    UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::Interface;

/// Longest a whole tree read may take before it is cut short. Most windows read in well
/// under this; one that does not is slow to answer, and waiting longer for it holds up
/// every screenshot.
const TREE_BUDGET: Duration = Duration::from_millis(300);
/// Longest the first call into an app may take, before the budget starts. An app that has
/// never been asked for its elements may be slow to begin with.
const OPEN_TIMEOUT: Duration = Duration::from_secs(1);
const CUT_AT_NODES: &str = "the tree was cut at the node limit";
const CUT_AT_TIME: &str = "the tree was cut because reading it took too long";

pub(crate) struct Uia {
    automation: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    /// Matches every element, for reading all the children of one. The cache request
    /// keeps that to the control view.
    every: IUIAutomationCondition,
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

/// Whether an element of this role can hold thousands of children, too many to ask for
/// all at once when only a few hundred will be read.
fn may_be_long(role: &str) -> bool {
    matches!(role, "list" | "tree" | "tree item" | "data grid" | "table")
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
    /// When the caller needs the tree, which the deadline never moves past.
    needed: Option<Instant>,
    /// Whether children are still read in bulk.
    bulk: bool,
    /// Set when the walk stopped early, so the caller can say so.
    ran_out: Option<&'static str>,
}

impl Budget {
    fn new(limits: &TreeLimits, now: Instant, needed: Option<Instant>) -> Self {
        let mut budget = Self {
            nodes: limits.max_nodes.max(1),
            deadline: now,
            needed,
            bulk: true,
            ran_out: None,
        };
        budget.start_time(now);
        budget
    }

    fn start_time(&mut self, now: Instant) {
        let full = now + TREE_BUDGET;
        self.deadline = self.needed.map_or(full, |needed| full.min(needed));
    }

    /// Whether there is time for more, noting it when there is not.
    fn in_time(&mut self, now: Instant) -> bool {
        if now >= self.deadline {
            self.ran_out.get_or_insert(CUT_AT_TIME);
            return false;
        }
        true
    }

    /// Looks at how long one bulk read took. It brings every child, however many there
    /// are, so it can use up the time on its own. The rest is then read step by step,
    /// which stops at the node limit, with the time started over once.
    fn after_bulk(&mut self, asked: Instant, now: Instant) {
        if now >= self.deadline && now - asked >= TREE_BUDGET / 2 {
            self.bulk = false;
            self.start_time(now);
        }
    }

    /// Whether another element may be read, noting why when it may not.
    fn allows_another(&mut self, now: Instant) -> bool {
        if self.nodes == 0 {
            self.ran_out.get_or_insert(CUT_AT_NODES);
            return false;
        }
        self.in_time(now)
    }
}

/// Where the walk gets elements from: UI Automation, or a scripted tree in tests.
trait Elements {
    type Element;
    fn now(&self) -> Instant {
        Instant::now()
    }
    /// The element itself, without its children.
    fn read(&self, element: &Self::Element, max_value_chars: usize) -> UiNode;
    /// Up to `max` children in one trip, or None when they should be stepped through.
    fn children(&self, element: &Self::Element, max: usize) -> Option<Vec<Self::Element>>;
    fn first_child(&self, element: &Self::Element) -> Option<Self::Element>;
    fn next_sibling(&self, element: &Self::Element) -> Option<Self::Element>;
}

/// Reads an element and what is under it, depth first, until the budget runs out.
fn walk<E: Elements>(
    from: &E,
    element: &E::Element,
    depth: usize,
    limits: &TreeLimits,
    budget: &mut Budget,
) -> UiNode {
    budget.nodes = budget.nodes.saturating_sub(1);
    let mut node = from.read(element, limits.max_value_chars);
    if depth + 1 >= limits.max_depth || budget.ran_out.is_some() || !budget.in_time(from.now()) {
        return node;
    }
    if budget.nodes == 0 {
        // Nothing more is read, but the note is only right if something was left out.
        if from.first_child(element).is_some() {
            budget.ran_out = Some(CUT_AT_NODES);
        }
        return node;
    }
    if budget.bulk {
        let asked = from.now();
        // One more than may be read, so that running out of nodes is noticed.
        let found = from.children(element, budget.nodes.saturating_add(1));
        budget.after_bulk(asked, from.now());
        if let Some(children) = found {
            for child in &children {
                if !budget.allows_another(from.now()) {
                    break;
                }
                node.children
                    .push(walk(from, child, depth + 1, limits, budget));
            }
            return node;
        }
        if !budget.in_time(from.now()) {
            return node;
        }
    }
    let mut next = from.first_child(element);
    while let Some(child) = next {
        if !budget.allows_another(from.now()) {
            break;
        }
        node.children
            .push(walk(from, &child, depth + 1, limits, budget));
        if budget.ran_out.is_some() || !budget.in_time(from.now()) {
            break;
        }
        next = from.next_sibling(&child);
    }
    // An app that stops answering looks like one with nothing more to read.
    budget.in_time(from.now());
    node
}

/// Puts the reason a tree was cut on its root.
fn note_cut(tree: &mut UiNode, why: &str) {
    tree.truncated = true;
    tree.value = Some(match tree.value.take() {
        Some(v) => format!("{v} [{why}]"),
        None => format!("[{why}]"),
    });
}

/// Starts UI Automation, in the version that has timeouts where Windows has it.
fn start_automation() -> windows::core::Result<IUIAutomation> {
    unsafe {
        CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))
    }
}

impl Uia {
    pub(crate) fn new() -> Result<Self, ControlError> {
        unsafe {
            // Already initialized in another mode is fine: UI Automation works in both.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let automation = start_automation()
                .map_err(|e| ControlError::Failed(format!("could not start UI Automation: {e}")))?;
            let walker = automation
                .ControlViewWalker()
                .map_err(|e| ControlError::Failed(format!("no UI Automation walker: {e}")))?;
            let every = automation
                .CreateTrueCondition()
                .map_err(|e| ControlError::Failed(format!("no UI Automation condition: {e}")))?;
            let cache = build_cache(&automation)?;
            Ok(Self {
                automation,
                walker,
                every,
                cache,
            })
        }
    }

    /// Reads the tree of a window, or with `time` what can be read of it in that long.
    pub(crate) fn tree(
        &self,
        hwnd: HWND,
        limits: TreeLimits,
        time: Option<Duration>,
    ) -> Result<UiNode, ControlError> {
        let needed = time.map(|time| Instant::now() + time);
        self.limit_calls(time.map_or(OPEN_TIMEOUT, |time| time.min(OPEN_TIMEOUT)));
        let root = match self.root(hwnd) {
            Ok(root) => root,
            // The window is there but its app does not answer. The bare window lets the
            // caller go on with what is on screen.
            Err(e) if e.code().0 as u32 == UIA_E_TIMEOUT => {
                let mut bare = UiNode {
                    role: "window".into(),
                    name: window_title(hwnd),
                    bounds: window_bounds(hwnd).filter(|r| !r.is_empty()),
                    enabled: true,
                    ..UiNode::default()
                };
                note_cut(&mut bare, CUT_AT_TIME);
                return Ok(bare);
            }
            // A window that has just closed makes this fail, which is not the same as
            // a window that has no accessible content.
            Err(e) => {
                return Err(ControlError::Gone(format!(
                    "UI Automation could not open the window: {e}"
                )));
            }
        };
        let now = Instant::now();
        let mut budget = Budget::new(&limits, now, needed);
        self.limit_calls(budget.deadline - now);
        let mut tree = walk(self, &root, 0, &limits, &mut budget);
        if let Some(why) = budget.ran_out {
            note_cut(&mut tree, why);
        }
        Ok(tree)
    }

    /// Sets how long one call into an app may take from now on.
    fn limit_calls(&self, timeout: Duration) {
        if let Ok(automation) = self.automation.cast::<IUIAutomation2>() {
            // Not 0, which might be taken for no limit at all.
            let ms = (timeout.as_millis() as u32).max(1);
            unsafe {
                let _ = automation.SetConnectionTimeout(ms);
                let _ = automation.SetTransactionTimeout(ms);
            }
        }
    }

    fn root(&self, hwnd: HWND) -> windows::core::Result<IUIAutomationElement> {
        unsafe {
            self.automation
                .ElementFromHandleBuildCache(hwnd, &self.cache)
        }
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

impl Elements for Uia {
    type Element = IUIAutomationElement;

    fn read(&self, element: &IUIAutomationElement, max_value_chars: usize) -> UiNode {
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
            let (value, truncated) = self.value_of(element, &node.role, max_value_chars);
            node.value = value;
            node.truncated = truncated;
        }
        node
    }

    fn children(
        &self,
        element: &IUIAutomationElement,
        max: usize,
    ) -> Option<Vec<IUIAutomationElement>> {
        unsafe {
            if may_be_long(&role_name(element.CachedControlType().ok()?.0)) {
                return None;
            }
            let found = element
                .FindAllBuildCache(TreeScope_Children, &self.every, &self.cache)
                .ok()?;
            let count = usize::try_from(found.Length().ok()?).ok()?.min(max);
            (0..count)
                .map(|i| found.GetElement(i as i32).ok())
                .collect()
        }
    }

    fn first_child(&self, element: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        unsafe {
            self.walker
                .GetFirstChildElementBuildCache(element, &self.cache)
        }
        .ok()
    }

    fn next_sibling(&self, element: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        unsafe {
            self.walker
                .GetNextSiblingElementBuildCache(element, &self.cache)
        }
        .ok()
    }
}

/// A cache request for the properties and patterns every node is read with. The scope is
/// the element itself, in the control view: children are fetched a level at a time, each
/// with its own cache, so the depth and node limits still decide how much is read.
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
        // The control view is the default, but reading children in bulk depends on it, so
        // it is asked for by name.
        automation
            .ControlViewCondition()
            .and_then(|view| cache.SetTreeFilter(&view))
            .map_err(|e| {
                ControlError::Failed(format!("could not set the UI Automation view: {e}"))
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
    use std::cell::Cell;

    #[test]
    fn roles_are_named_and_unknown_ones_keep_their_id() {
        assert_eq!(role_name(50000), "button");
        assert_eq!(role_name(50004), "edit");
        assert_eq!(role_name(50032), "window");
        assert_eq!(role_name(50999), "control 50999");
        assert_eq!(role_name(0), "control 0");
    }

    #[test]
    fn only_containers_that_can_be_long_are_stepped_through() {
        let long: Vec<&str> = ROLES.into_iter().filter(|r| may_be_long(r)).collect();
        assert_eq!(long, ["list", "tree", "tree item", "data grid", "table"]);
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

    /// A tree of numbered elements that counts the trips made to read it, which take
    /// time on a clock of its own.
    struct Scripted {
        /// The children of each element, by number.
        children: Vec<Vec<usize>>,
        /// Elements whose children cannot be read in one trip.
        no_bulk: Vec<usize>,
        bulk_trip: Duration,
        step_trip: Duration,
        /// How long the caller can wait.
        time: Option<Duration>,
        start: Instant,
        clock: Cell<Duration>,
        bulk: Cell<usize>,
        steps: Cell<usize>,
    }

    impl Scripted {
        fn new(children: Vec<Vec<usize>>) -> Self {
            Self {
                children,
                no_bulk: Vec::new(),
                bulk_trip: Duration::ZERO,
                step_trip: Duration::ZERO,
                time: None,
                start: Instant::now(),
                clock: Cell::new(Duration::ZERO),
                bulk: Cell::new(0),
                steps: Cell::new(0),
            }
        }

        /// A window holding 3 panes of 100 buttons each: 304 elements.
        fn panes() -> Self {
            let mut children = vec![vec![1, 2, 3]];
            children.extend((0..3).map(|p| (4 + p * 100..104 + p * 100).collect()));
            children.resize(304, Vec::new());
            Self::new(children)
        }

        fn read_all(&self, max_nodes: usize) -> (Vec<usize>, Budget) {
            let limits = TreeLimits {
                max_nodes,
                ..TreeLimits::default()
            };
            let needed = self.time.map(|time| self.now() + time);
            let mut budget = Budget::new(&limits, self.now(), needed);
            let tree = walk(self, &0, 0, &limits, &mut budget);
            let read = tree.walk().into_iter();
            (read.map(|(_, n)| n.name.parse().unwrap()).collect(), budget)
        }

        fn count(&self, trips: &Cell<usize>, took: Duration) {
            trips.set(trips.get() + 1);
            self.clock.set(self.clock.get() + took);
        }
    }

    impl Elements for Scripted {
        type Element = usize;

        fn now(&self) -> Instant {
            self.start + self.clock.get()
        }

        fn read(&self, element: &usize, _: usize) -> UiNode {
            UiNode {
                name: element.to_string(),
                ..UiNode::default()
            }
        }

        fn children(&self, element: &usize, max: usize) -> Option<Vec<usize>> {
            self.count(&self.bulk, self.bulk_trip);
            let all = &self.children[*element];
            (!self.no_bulk.contains(element)).then(|| all.iter().copied().take(max).collect())
        }

        fn first_child(&self, element: &usize) -> Option<usize> {
            self.count(&self.steps, self.step_trip);
            self.children[*element].first().copied()
        }

        fn next_sibling(&self, element: &usize) -> Option<usize> {
            self.count(&self.steps, self.step_trip);
            let among = self.children.iter().find(|c| c.contains(element))?;
            let at = among.iter().position(|c| c == element)?;
            among.get(at + 1).copied()
        }
    }

    /// The order elements get their ids in: each pane, then its buttons.
    fn in_order() -> Vec<usize> {
        let mut order = vec![0];
        for p in 0..3 {
            order.push(p + 1);
            order.extend(4 + p * 100..104 + p * 100);
        }
        order
    }

    #[test]
    fn children_are_read_in_one_trip_each() {
        let tree = Scripted::panes();
        let (read, budget) = tree.read_all(400);
        assert_eq!(read, in_order());
        assert_eq!(budget.ran_out, None);
        // One trip for each element's children, and no stepping from one to the next.
        assert_eq!((tree.bulk.get(), tree.steps.get()), (304, 0));
    }

    #[test]
    fn an_app_without_bulk_reads_gives_the_same_tree_step_by_step() {
        let mut tree = Scripted::panes();
        tree.no_bulk = vec![0, 2];
        let (read, budget) = tree.read_all(400);
        assert_eq!(read, in_order());
        assert_eq!(budget.ran_out, None);
        // A first child and then a sibling for each of 3 panes and of 100 buttons.
        assert_eq!(tree.steps.get(), (1 + 3) + (1 + 100));
    }

    #[test]
    fn the_node_limit_is_exact_and_noted_only_when_something_is_left_out() {
        for no_bulk in [vec![], (0..304).collect()] {
            let mut tree = Scripted::panes();
            tree.no_bulk = no_bulk;
            for max in [1, 2, 3, 102, 303] {
                let (read, budget) = tree.read_all(max);
                assert_eq!(read, in_order()[..max]);
                assert_eq!(budget.ran_out, Some(CUT_AT_NODES), "{max}");
            }
            let (read, budget) = tree.read_all(304);
            assert_eq!(read.len(), 304);
            assert_eq!(budget.ran_out, None);
        }
    }

    #[test]
    fn a_slow_app_is_cut_at_the_time_budget_with_what_was_read() {
        for no_bulk in [vec![], (0..304).collect()] {
            let mut tree = Scripted::panes();
            tree.no_bulk = no_bulk;
            tree.bulk_trip = Duration::from_millis(20);
            tree.step_trip = Duration::from_millis(20);
            let (read, budget) = tree.read_all(400);
            assert_eq!(budget.ran_out, Some(CUT_AT_TIME));
            assert!(read.len() > 1 && read.len() < 304, "{}", read.len());
            assert_eq!(read, in_order()[..read.len()]);
            // No trip starts once the time is up.
            assert_eq!(tree.clock.get(), TREE_BUDGET);
        }
    }

    #[test]
    fn a_bulk_read_that_takes_all_the_time_is_followed_by_steps() {
        // Whether the slow call fails or brings the children in the end.
        for no_bulk in [vec![], vec![0]] {
            let mut tree = Scripted::panes();
            tree.no_bulk = no_bulk;
            tree.bulk_trip = Duration::from_secs(1);
            let (read, budget) = tree.read_all(400);
            assert_eq!(read, in_order());
            assert_eq!(budget.ran_out, None);
            assert_eq!(tree.bulk.get(), 1);
        }
        // The time starts over only once, so an app that hangs does not hold the run up.
        let mut hung = Scripted::panes();
        hung.no_bulk = vec![0];
        hung.bulk_trip = TREE_BUDGET;
        hung.step_trip = TREE_BUDGET;
        let (read, budget) = hung.read_all(400);
        assert_eq!((read, budget.ran_out), (vec![0], Some(CUT_AT_TIME)));
        assert_eq!((hung.bulk.get(), hung.steps.get()), (1, 1));
    }

    #[test]
    fn a_caller_that_cannot_wait_gets_what_was_read_in_time() {
        for no_bulk in [vec![], (0..304).collect()] {
            let mut tree = Scripted::panes();
            tree.no_bulk = no_bulk;
            tree.bulk_trip = Duration::from_millis(20);
            tree.step_trip = Duration::from_millis(20);
            tree.time = Some(Duration::from_millis(100));
            let (read, budget) = tree.read_all(400);
            assert_eq!(budget.ran_out, Some(CUT_AT_TIME));
            assert_eq!(read, in_order()[..read.len()]);
            assert_eq!(tree.clock.get(), Duration::from_millis(100));
        }
        // The time does not start over after a slow bulk read when it is needed sooner.
        let mut tree = Scripted::panes();
        tree.bulk_trip = Duration::from_millis(400);
        tree.time = Some(Duration::from_millis(300));
        let (read, budget) = tree.read_all(400);
        assert_eq!((read, budget.ran_out), (vec![0], Some(CUT_AT_TIME)));
        assert_eq!((tree.bulk.get(), tree.steps.get()), (1, 0));
        // More time than a read may take changes nothing.
        let mut tree = Scripted::panes();
        tree.step_trip = Duration::from_millis(20);
        tree.no_bulk = (0..304).collect();
        tree.time = Some(Duration::from_secs(10));
        tree.read_all(400);
        assert_eq!(tree.clock.get(), TREE_BUDGET);
    }

    #[test]
    fn a_cut_tree_says_so_on_its_root() {
        let mut tree = UiNode::default();
        note_cut(&mut tree, CUT_AT_TIME);
        assert!(tree.truncated);
        assert_eq!(
            tree.value.as_deref(),
            Some("[the tree was cut because reading it took too long]")
        );
        tree.value = Some("text".into());
        note_cut(&mut tree, CUT_AT_NODES);
        assert_eq!(
            tree.value.as_deref(),
            Some("text [the tree was cut at the node limit]")
        );
    }

    /// UI Automation, stepping from child to child as if no app could do better.
    struct Stepping<'a>(&'a Uia);

    impl Elements for Stepping<'_> {
        type Element = IUIAutomationElement;
        fn read(&self, element: &IUIAutomationElement, max: usize) -> UiNode {
            self.0.read(element, max)
        }
        fn children(&self, _: &IUIAutomationElement, _: usize) -> Option<Vec<Self::Element>> {
            None
        }
        fn first_child(&self, element: &IUIAutomationElement) -> Option<Self::Element> {
            self.0.first_child(element)
        }
        fn next_sibling(&self, element: &IUIAutomationElement) -> Option<Self::Element> {
            self.0.next_sibling(element)
        }
    }

    /// Reads every open window both ways, compares the trees, and prints only sizes and
    /// times. It changes nothing on screen:
    /// `cargo test --release -p makingrest-control -- --ignored --nocapture live_trees`
    #[test]
    #[ignore = "reads the windows open on the real desktop"]
    fn live_trees_are_the_same_in_bulk_and_step_by_step() {
        use crate::Desktop;
        let mut desktop = super::super::WindowsDesktop::new().unwrap();
        let uia = Uia::new().unwrap();
        let limits = TreeLimits::default();
        let shape = |t: &UiNode| -> Vec<_> {
            t.walk()
                .into_iter()
                .map(|(d, n)| {
                    (
                        d,
                        n.role.clone(),
                        n.automation_id.clone(),
                        n.class_name.clone(),
                    )
                })
                .collect()
        };
        let mut compared = 0;
        for w in desktop.windows().unwrap().iter().filter(|w| !w.minimized) {
            let Ok(root) = uia.root(super::super::hwnd(w.id)) else {
                continue;
            };
            let unhurried = || Budget {
                nodes: limits.max_nodes,
                deadline: Instant::now() + Duration::from_secs(8),
                needed: None,
                bulk: true,
                ran_out: None,
            };
            // Once unmeasured, so neither way pays for waking the app up.
            walk(&uia, &root, 0, &limits, &mut unhurried());
            let start = Instant::now();
            let bulk = walk(&uia, &root, 0, &limits, &mut unhurried());
            let bulk_took = start.elapsed();
            let start = Instant::now();
            let steps = walk(&Stepping(&uia), &root, 0, &limits, &mut unhurried());
            let steps_took = start.elapsed();
            let again = walk(&uia, &root, 0, &limits, &mut unhurried());
            let same = shape(&bulk) == shape(&steps);
            eprintln!(
                "{} elements: bulk {bulk_took:?}, step by step {steps_took:?}, same: {same}",
                bulk.count()
            );
            // A window that changes by itself cannot be compared.
            if shape(&bulk) == shape(&again) {
                compared += 1;
                assert!(same, "a window of {}", w.process_name);
            }
        }
        eprintln!("{compared} windows compared");
    }

    const LIST_ITEMS: &str = "MAKINGREST_TEST_LIST_ITEMS";
    const LIST_HANGS: &str = "MAKINGREST_TEST_LIST_HANGS";

    /// The other process of `live_slow_windows_are_read_within_the_budget`: shows a list
    /// box where no monitor does, says its handle, and lives for half a minute at most.
    #[test]
    #[ignore = "only run by another test"]
    fn live_list_window() {
        use windows::Win32::Foundation::LPARAM;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        let Ok(items) = std::env::var(LIST_ITEMS) else {
            return;
        };
        let ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let style = WS_POPUP | WS_VISIBLE | WINDOW_STYLE(LBS_HASSTRINGS as u32);
        let (class, title) = (w!("LISTBOX"), w!("MakingRest list test"));
        let until = Instant::now() + Duration::from_secs(30);
        unsafe {
            let h = CreateWindowExW(
                ex, class, title, style, -30000, -30000, 300, 400, None, None, None, None,
            )
            .unwrap();
            for _ in 0..items.parse::<usize>().unwrap() {
                let text = w!("a line");
                SendMessageW(h, LB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize)));
            }
            println!("\nwindow {}", super::super::id_of(h));
            while Instant::now() < until {
                let mut msg = MSG::default();
                while std::env::var(LIST_HANGS).is_err()
                    && PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool()
                {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Reads the tree of a list box in another process, and how long that took.
    fn read_list(items: usize, hangs: bool) -> (Result<UiNode, ControlError>, Duration) {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact", "--nocapture"])
            .arg("windows::uia::tests::live_list_window")
            .env(LIST_ITEMS, items.to_string())
            .stdout(Stdio::piped());
        if hangs {
            command.env(LIST_HANGS, "1");
        }
        let mut child = command.spawn().unwrap();
        let window = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix("window ")?.parse().ok())
            .unwrap();
        let uia = Uia::new().unwrap();
        let start = Instant::now();
        let tree = uia.tree(super::super::hwnd(window), TreeLimits::default(), None);
        let took = start.elapsed();
        let _ = child.kill();
        let _ = child.wait();
        (tree, took)
    }

    /// `cargo test --release -p makingrest-control -- --ignored --nocapture live_slow`
    #[test]
    #[ignore = "makes windows on the real desktop, out of sight"]
    fn live_slow_windows_are_read_within_the_budget() {
        for items in [300, 10_000] {
            let (tree, took) = read_list(items, false);
            let tree = tree.unwrap();
            eprintln!("list of {items}: {} elements in {took:?}", tree.count());
            eprintln!("  note: {:?}", tree.value);
            // However long it is, what there was time for comes back in time.
            assert!(tree.count() > 20);
            assert!(took < Duration::from_secs(2), "{took:?}");
        }
        let (tree, took) = read_list(1, true);
        eprintln!("a window that does not answer: {took:?}, {tree:?}");
        assert!(took < Duration::from_secs(3), "{took:?}");
    }
}
