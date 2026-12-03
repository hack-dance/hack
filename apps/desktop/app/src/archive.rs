//! Stale registry entries: projects whose folder is gone and branch
//! instances whose worktree is gone. The sidebar keeps them in a collapsed
//! Archived group and Doctor shows them as one row; both offer the same
//! fix, `hack projects prune`, run in the shared command drawer. Without
//! `--json` the CLI prints what it would remove and asks before changing
//! anything, so the drawer is the preview.

use gpui_kit::{AnyElement, Context, Window};
use hack_desktop_core::terminal::{CommandAvailability, CommandControl, CommandControlSize};
use hack_desktop_ui::components::Ui;

use crate::view::HackApp;

/// The command control's stable ID.
pub(crate) const PRUNE_ID: &str = "projects-prune";

/// What the fix runs.
pub(crate) const PRUNE_ARGS: [&str; 2] = ["projects", "prune"];

/// `hack projects prune` bound to the checked CLI, or why it cannot run.
pub(crate) fn prune_control(app: &HackApp) -> CommandControl {
    let args = PRUNE_ARGS.iter().map(|&a| a.to_owned()).collect();
    let availability = match app.health_report().command(args) {
        Ok(spec) if crate::health_commands::AVAILABLE => CommandAvailability::Ready(spec),
        Ok(spec) => CommandAvailability::CopyOnly(spec),
        Err(_) => CommandAvailability::Blocked("Waiting for the CLI check".into()),
    };
    CommandControl {
        id: PRUNE_ID.into(),
        label: "hack projects prune".into(),
        title: "Remove stale entries".into(),
        availability,
        size: CommandControlSize::Compact,
        cwd: None,
        expects_password: false,
    }
}

/// Run and Copy for the prune command. After the command exits the list
/// and Doctor read again, so removed entries disappear.
pub(crate) fn render_prune(
    app: &HackApp,
    busy: bool,
    ui: &Ui,
    window: &Window,
    cx: &mut Context<HackApp>,
) -> AnyElement {
    let control = prune_control(app);
    #[cfg(hack_terminal)]
    {
        let _ = window;
        crate::command_control::render(control, busy, app, ui, cx, |app, _, cx| {
            app.refresh_now_async(cx);
            app.load_doctor(cx);
        })
    }
    #[cfg(not(hack_terminal))]
    {
        crate::health_commands::render(app, control, None, busy, ui, window, cx)
    }
}

impl HackApp {
    /// The sidebar's "Remove all": run the prune in the drawer, where the
    /// CLI lists what it would remove and asks first. Builds without the
    /// drawer copy the command instead.
    pub(crate) fn run_prune(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let control = prune_control(self);
        #[cfg(hack_terminal)]
        if matches!(control.availability, CommandAvailability::Ready(_)) {
            self.run_drawer_command(
                control,
                |app, _, cx| {
                    app.refresh_now_async(cx);
                    app.load_doctor(cx);
                },
                window,
                cx,
            );
            return;
        }
        let _ = window;
        if !matches!(control.availability, CommandAvailability::Blocked(_)) {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(control.label));
        }
    }
}

/// "3 stale project entries".
pub(crate) fn stale_count_label(n: usize) -> String {
    if n == 1 {
        "1 stale project entry".into()
    } else {
        format!("{n} stale project entries")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_stale_count_reads_naturally() {
        assert_eq!(super::stale_count_label(1), "1 stale project entry");
        assert_eq!(super::stale_count_label(91), "91 stale project entries");
    }
}
