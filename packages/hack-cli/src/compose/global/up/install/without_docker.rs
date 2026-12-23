//! Optional tools for both forms of global installation. No proxy, DNS or
//! trust changes here. The caller owns all failures after starting this step.
use super::*;
use crate::{
    prompt,
    session::{self, config::Mode},
};
use std::path::Path;

pub(super) struct Tools<'a> {
    pub interactive: bool,
    approved: bool,
    brew: Option<String>,
    mux: Mode,
    explicit_tmux: bool,
    signal: &'a AtomicUsize,
}

impl<'a> Tools<'a> {
    pub fn read(cmd: &Invocation, signal: &'a AtomicUsize) -> Option<Self> {
        let (mux, explicit_tmux) = session::config::global_mux()?;
        let mut tools = Self {
            interactive: prompt::available(cmd)?,
            approved: cmd.flag("install-brew-deps"),
            brew: None,
            mux,
            explicit_tmux,
            signal,
        };
        if cfg!(target_os = "macos")
            && let Some(path) = Program::on_path("brew")
        {
            tools.brew = Some(path.into_os_string().into_string().ok()?);
        }
        Some(tools)
    }

    pub fn without_docker(&self, home: &Path, launcher: &str) -> io::Result<ExitCode> {
        let code = self.install(home)?;
        if code != ExitCode::SUCCESS {
            return Ok(code);
        }
        output::text(&format!(
            "Docker is not installed, so the Docker steps (networks, proxy, DNS and logging containers) were skipped. Native projects do not need them; for Compose projects, install Docker and rerun {launcher} global install."
        ))?;
        Ok(code)
    }

    pub fn install(&self, home: &Path) -> io::Result<ExitCode> {
        let signal = self.signal;
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        match crate::update::install_mutagen(home, signal) {
            Ok(status) => output::text(status)?,
            Err(reason) => {
                output::text("mutagen not installed")?;
                output::diagnostic(&format!("WARN: mutagen install skipped ({reason})"));
                output::diagnostic(
                    "WARN: Remote sync may fail without mutagen. Repair with: hack doctor --fix",
                );
            }
        }
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        let code = self.packages()?;
        if code != ExitCode::SUCCESS {
            return Ok(code);
        }
        if let Some(code) = interrupted_exit(signal) {
            return Ok(code);
        }
        if self.mux == Mode::Removed {
            return output::closed(false, session::REMOVED);
        }
        if self.mux == Mode::Tmux && Program::on_path("tmux").is_none() {
            let message = if self.explicit_tmux {
                "sessions.mux is set to tmux but tmux is not on PATH."
            } else {
                "sessions.mux is auto, but tmux is unavailable on PATH."
            };
            let hint = if cfg!(target_os = "macos") {
                "brew install tmux"
            } else {
                "install tmux with your package manager"
            };
            output::diagnostic(&format!("WARN: {message}\nInstall hint: {hint}"));
        }
        Ok(ExitCode::SUCCESS)
    }

    fn packages(&self) -> io::Result<ExitCode> {
        let signal = self.signal;
        let brew = &self.brew;
        if cfg!(target_os = "macos") {
            for (tool, message, default) in [
                (
                    "chafa",
                    "Install chafa via Homebrew? (used for hack the planet)",
                    true,
                ),
                (
                    "mkcert",
                    "Install mkcert via Homebrew? (used for hack global cert)",
                    false,
                ),
            ] {
                let Some(brew) = brew else {
                    output::diagnostic(&format!(
                        "WARN: Homebrew not found; skipping {tool} install."
                    ));
                    continue;
                };
                let listed = Task::capture_bounded(
                    process::tool(brew).args(["list", tool]),
                    &[],
                    signal,
                    Duration::from_secs(60),
                    1024 * 1024,
                    65536,
                )?;
                if let Some(code) = interrupted_exit(signal) {
                    return Ok(code);
                }
                if listed.status.success() {
                    continue;
                }
                let consent = if self.approved {
                    true
                } else if self.interactive {
                    match prompt::ask(signal, |p| p.confirm(message, default)) {
                        Ok(value) => value,
                        Err(prompt::Error::Canceled) => return Ok(ExitCode::from(130)),
                        Err(_) => {
                            return output::closed(
                                false,
                                "Could not read the Homebrew installation choice.",
                            );
                        }
                    }
                } else {
                    false
                };
                if !consent {
                    output::diagnostic(&format!(
                        "WARN: Skipping {tool} install. Run: brew install {tool}"
                    ));
                    continue;
                }
                output::text(&format!("Installing {tool} via Homebrew…"))?;
                let exit = inherited(process::tool(brew).args(["install", tool]), signal)?;
                if exit != 0 {
                    return output::closed(
                        false,
                        &format!("brew install {tool} failed (exit {exit})"),
                    );
                }
            }
        } else {
            output::diagnostic("WARN: Skipping chafa install (only automated on macOS for now).");
        }
        Ok(ExitCode::SUCCESS)
    }
}
