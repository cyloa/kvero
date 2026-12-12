//! The list the connection form's "Find…" opens for an Azure Monitor Logs profile
//! (PLAN-APPINSIGHTS section 8): the App Insights resources and Log Analytics workspaces the
//! Azure CLI's account can read, as Azure Resource Graph lists them, found by typing as the
//! connection switcher's are. Choosing one fills the form's target, ID and, if it is empty, its
//! name; nothing is saved until the form is. The list asks the engine when it opens, and waits
//! for its answer in place; closing it drops what the engine was doing for it.

use kvero_core::config::AzureTargetKind;
use kvero_engine::{AzureResource, AzureResources};
use kvero_ui::widgets::palette::{Palette, PaletteItem};

/// What the list says in its field before anything is typed, while it waits.
const PLACEHOLDER: &str = "Find an App Insights resource or Log Analytics workspace…";

/// What the list says while Resource Graph is asked.
const ASKING: &str = "Asking Azure Resource Graph what the Azure CLI's account can read…";

/// The list of the targets one "Find…" asked for.
pub struct TargetFinder {
    pub palette: Box<Palette>,
    /// The number the engine's answer carries.
    pub find: u64,
    /// The targets listed, in the palette's order; none while the engine is asked.
    resources: Vec<AzureResource>,
    /// Whether the engine's answer came.
    answered: bool,
    /// What its field says while nothing is typed: what to find among, and how many.
    heading: String,
}

impl TargetFinder {
    /// The list for find `find`, waiting for the engine's answer.
    pub fn new(find: u64) -> TargetFinder {
        let mut palette = Palette::new(Vec::new(), PLACEHOLDER);
        palette.set_empty_text(ASKING);
        palette.set_footer(&[("Enter", "fill in the form"), ("Esc", "back to the form")]);
        TargetFinder { palette: Box::new(palette), find, resources: Vec::new(), answered: false, heading: PLACEHOLDER.to_string() }
    }

    /// What its field says while nothing is typed.
    pub fn heading(&self) -> &str {
        &self.heading
    }

    /// Whether the engine's answer is still to come.
    pub fn waiting(&self) -> bool {
        !self.answered
    }

    /// The engine listed `list`, which has at least one target: the palette offers them, and
    /// its field says how many, and when the list was cut, of how many.
    pub fn listed(&mut self, list: &AzureResources) {
        self.answered = true;
        self.resources = list.resources.clone();
        self.palette.set_items(self.resources.iter().map(item).collect());
        self.palette.set_empty_text("Nothing matches");
        let n = self.resources.len();
        let found = match (list.cut, list.total) {
            (true, Some(total)) => format!("Find among the first {} of {} (the list was cut; the others' IDs can be typed)…", count(n), count(total as usize)),
            (true, None) => format!("Find among the first {} (the list was cut; the others' IDs can be typed)…", count(n)),
            (false, _) => format!("Find among {} App Insights resources and workspaces…", count(n)),
        };
        self.palette.set_placeholder(&found);
        self.heading = found;
    }

    /// The target of item `i`.
    pub fn chosen(&self, i: usize) -> Option<&AzureResource> {
        self.resources.get(i)
    }
}

/// `n` with a comma between thousands, as the list's field says it.
fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// What the kind of target is called in the list's column of kinds.
fn kind_label(kind: AzureTargetKind) -> &'static str {
    match kind {
        AzureTargetKind::App => "App Insights",
        AzureTargetKind::Workspace => "Log Analytics",
    }
}

/// A target as the list shows it: its name, its kind in a column, and the resource group,
/// subscription and location after it. They are matched too, and so is the ID.
fn item(r: &AzureResource) -> PaletteItem {
    let detail =
        [r.resource_group.as_str(), r.subscription.as_str(), r.location.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    let extra = format!("{detail} {} {}", kind_label(r.kind), r.id);
    PaletteItem { kind: kind_label(r.kind).to_string(), extra, ..PaletteItem::new(&r.name, &detail) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_have_commas() {
        assert_eq!([0, 12, 999, 1000, 5000, 1234567].map(count), ["0", "12", "999", "1,000", "5,000", "1,234,567"]);
    }
}
