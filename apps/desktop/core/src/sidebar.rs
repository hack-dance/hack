//! Which sidebar rows are open, kept apart from the selection (HACK-2848).
//!
//! A project row lists its copies (main checkout, branch instances,
//! worktrees) when open; a copy row lists its services when open. A caret
//! toggles one row and nothing else. Selecting something opens the rows
//! above it once, when the selection changes, so a row collapsed while it is
//! selected stays collapsed until it is selected again.

use std::collections::HashSet;

use crate::viewmodel::InstanceKey;

#[derive(Debug, Default, Clone)]
pub struct SidebarOpen {
    projects: HashSet<String>,
    copies: HashSet<InstanceKey>,
    /// The selection the open rows last followed.
    followed: Option<InstanceKey>,
}

impl SidebarOpen {
    #[must_use]
    pub fn project_open(&self, project: &str) -> bool {
        self.projects.contains(project)
    }

    #[must_use]
    pub fn copy_open(&self, key: &InstanceKey) -> bool {
        self.copies.contains(key)
    }

    /// A project row's caret.
    pub fn toggle_project(&mut self, project: &str) {
        if !self.projects.remove(project) {
            self.projects.insert(project.to_owned());
        }
    }

    /// A copy row's caret.
    pub fn toggle_copy(&mut self, key: &InstanceKey) {
        if !self.copies.remove(key) {
            self.copies.insert(key.clone());
        }
    }

    /// Open `key`'s project and the copy itself: a row click, or a service
    /// selected under that copy.
    pub fn reveal(&mut self, key: &InstanceKey) {
        self.projects.insert(key.project.clone());
        self.copies.insert(key.clone());
        self.followed = Some(key.clone());
    }

    /// Open the rows above a selection that changed by any route (search,
    /// the Instances tab, the first selection at launch). An unchanged
    /// selection leaves the rows as the user set them.
    pub fn follow_selection(&mut self, selected: Option<&InstanceKey>) {
        if self.followed.as_ref() == selected {
            return;
        }
        match selected {
            Some(key) => self.reveal(key),
            None => self.followed = None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn main_of(project: &str) -> InstanceKey {
        InstanceKey::project(project.to_owned())
    }

    #[test]
    fn selecting_opens_the_rows_above_it() {
        let mut open = SidebarOpen::default();
        let branch = InstanceKey::branch("storefront", "fix-login");
        open.follow_selection(Some(&branch));
        assert!(open.project_open("storefront"));
        assert!(open.copy_open(&branch));
        assert!(!open.copy_open(&main_of("storefront")));
    }

    #[test]
    fn a_caret_collapses_the_selected_project_and_it_stays_collapsed() {
        let mut open = SidebarOpen::default();
        let main = main_of("storefront");
        open.follow_selection(Some(&main));
        assert!(open.project_open("storefront"));
        // The caret toggles; the selection does not change.
        open.toggle_project("storefront");
        assert!(!open.project_open("storefront"));
        // Refreshes keep reporting the same selection: it stays collapsed.
        open.follow_selection(Some(&main));
        assert!(!open.project_open("storefront"));
        // The copy caret works the same way on the selected copy.
        open.toggle_copy(&main);
        assert!(!open.copy_open(&main));
        open.follow_selection(Some(&main));
        assert!(!open.copy_open(&main));
    }

    #[test]
    fn a_row_click_selects_and_reopens_even_when_already_selected() {
        let mut open = SidebarOpen::default();
        let main = main_of("storefront");
        open.follow_selection(Some(&main));
        open.toggle_project("storefront");
        // Clicking the row (not the caret) reveals it again.
        open.reveal(&main);
        assert!(open.project_open("storefront"));
        assert!(open.copy_open(&main));
    }

    #[test]
    fn several_projects_stay_open_and_a_caret_does_not_follow_selection() {
        let mut open = SidebarOpen::default();
        open.follow_selection(Some(&main_of("storefront")));
        // A caret on another project opens it without selecting it.
        open.toggle_project("docs-site");
        assert!(open.project_open("storefront") && open.project_open("docs-site"));
        // Selecting a third project leaves both open.
        open.follow_selection(Some(&main_of("notes")));
        assert!(open.project_open("storefront"));
        assert!(open.project_open("docs-site"));
        assert!(open.project_open("notes"));
    }
}
