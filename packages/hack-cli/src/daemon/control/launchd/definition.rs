use crate::{cli::Invocation, config::ConfigEdit, output::Item};
use serde_json::Value;
use std::path::{Path, PathBuf};

const TEMPLATE: &str = include_str!("../../../../hackd.plist.in");
const GUI: &str = "\n  <key>LimitLoadToSessionType</key>\n  <string>Aqua</string>\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Options {
    pub at_load: bool,
    pub gui: bool,
}
pub(super) struct Settings {
    pub edit: ConfigEdit,
    pub options: Options,
}

impl Settings {
    pub fn read(path: &Path, cmd: &Invocation) -> Option<Self> {
        let file = ConfigEdit::read(path)?;
        let doc: Value = serde_json::from_str(file.file.previous().unwrap_or("{}")).ok()?;
        let current = &doc["controlPlane"]["daemon"]["launchd"];
        let setting = |key: &str| {
            if let Some(value) = current.get(key) {
                value.as_bool()
            } else {
                Some(true)
            }
        };
        let at_load =
            cmd.flag("run-at-load") || (!cmd.flag("no-run-at-load") && setting("runAtLoad")?);
        let gui = !cmd.flag("no-gui-only") && (cmd.flag("gui-only") || setting("guiSessionOnly")?);
        Some(Self {
            edit: file,
            options: Options { at_load, gui },
        })
    }
    pub fn encode(&mut self, install: bool) -> Option<String> {
        for (key, value) in [
            ("installed", install),
            ("runAtLoad", self.options.at_load),
            ("guiSessionOnly", self.options.gui),
        ] {
            self.edit
                .put(
                    &["controlPlane", "daemon", "launchd", key].map(str::to_owned),
                    Item::Bool(value),
                )
                .ok()?;
            if !install {
                break;
            }
        }
        self.edit.encode()
    }
}

pub(super) struct Program {
    pub exe: PathBuf,
    pub home: PathBuf,
    pub search: String,
}
impl Program {
    pub fn new(home: PathBuf, exe: PathBuf) -> Option<Self> {
        for path in [&exe, &home] {
            let text = path.to_str()?;
            if !path.is_absolute()
                || text.chars().any(char::is_control)
                || text.trim() != text
                || text.contains(['<', '>', '&', ':'])
                || text.ends_with(" = {")
            {
                return None;
            }
        }
        let home_text = home.to_str()?;
        let search = format!(
            "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:{home_text}/.bun/bin:{home_text}/.hack/bin"
        );
        Some(Self { home, exe, search })
    }

    pub fn render(&self, options: Options) -> Option<String> {
        let (head, body) = TEMPLATE.split_once("/template/bin/hack")?;
        let body = if options.gui {
            body.to_owned()
        } else {
            body.replace(GUI, "")
        };
        let body = if options.at_load {
            body
        } else {
            body.replacen("  <true/>", "  <false/>", 1)
        };
        let body = body.replace("/template/user", self.home.to_str()?);
        Some(format!("{head}{}{body}", self.exe.to_str()?))
    }
    pub fn identify(&self, text: &str) -> Option<Options> {
        for at_load in [true, false] {
            for gui in [true, false] {
                let options = Options { at_load, gui };
                if self.render(options)? == text {
                    return Some(options);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_pair_of_switches_preserves_the_argument_and_environment_blocks() {
        let program = Program::new("/template/user".into(), "/template/bin/hack".into()).unwrap();
        for at_load in [true, false] {
            for gui in [true, false] {
                let opts = Options { at_load, gui };
                let doc = program.render(opts).unwrap();
                assert_eq!(program.identify(&doc), Some(opts));
                assert_eq!(
                    doc,
                    TEMPLATE.replace(GUI, if gui { GUI } else { "" }).replace(
                        "  <true/>",
                        if at_load { "  <true/>" } else { "  <false/>" }
                    )
                );
                assert!(doc.contains(&program.search));
                assert!(doc.contains("\n</dict>\n</plist>\n"));
            }
        }
        assert!(
            program
                .identify(&TEMPLATE.replace("--foreground", "--help"))
                .is_none()
        );
        assert!(Program::new("/template/user".into(), "/x</string>".into()).is_none());
    }
}
