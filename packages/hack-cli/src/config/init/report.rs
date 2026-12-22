use super::*;

pub(super) struct Next {
    pub command: String,
    pub routing: String,
}
impl Plan {
    pub fn next(&self, bin: &str) -> Next {
        let host = &self.host;
        let up = format!("{bin} up --detach");
        let open = format!("{bin} open");
        let native = self.engine == Engine::Native;
        if self.native {
            let validate = format!("{bin} config validate");
            let share = if native {
                format!(
                    "\nNative shares this checkout read-only, including ignored files. To allow it for one start, run HACK_NATIVE_SHARED_SOURCE=1 {up}."
                )
            } else {
                String::new()
            };
            if !self.routed() {
                return Next {
                    command: format!("{validate} && {up} && {bin} ps"),
                    routing: format!(
                        "No service has an HTTP route, so there is nothing to open yet; add one under routes.http in .hack/hack.config.json to serve a service at {host}.{share}"
                    ),
                };
            }
            let routing = if native {
                format!(
                    "Routes for {host} use the Native HTTPS frontend. Check it with {bin} doctor --browser-url https://{host}.{share}"
                )
            } else {
                format!(
                    "Routes for {host} go through the global proxy, which must be running before {up}; {bin} global install sets it up (needs sudo)."
                )
            };
            return Next {
                command: format!("{validate} && {up} && {open}"),
                routing,
            };
        }
        if native {
            Next {
                command: format!(
                    "HACK_NATIVE_SHARED_SOURCE=1 {bin} up (foreground; keep it running), then {open} from another terminal"
                ),
                routing: format!(
                    "Routes for {host} need the optional native HTTPS frontend (HACK_NATIVE_CADDY_BINARY, HACK_NATIVE_CADDY_SHA256, HACK_NATIVE_HTTPS_PORT); check one with {bin} doctor --browser-url https://{host}."
                ),
            }
        } else {
            Next {
                command: format!("{up} && {open}"),
                routing: format!(
                    "Check DNS/TLS for {host}; {bin} global install configures managed global domains (needs sudo)."
                ),
            }
        }
    }
    pub fn print(&self, bin: &str, placeholder: bool) -> io::Result<ExitCode> {
        let detail = if self.native {
            " (native format: .hack/hack.config.json)"
        } else {
            ""
        };
        output::text(&format!("Initialized .hack/ for {}{detail}", self.name))?;
        let next = self.next(bin);
        let edit = if placeholder {
            let (file, tip) = if self.native {
                (".hack/hack.config.json", "hack up --detach.")
            } else {
                (
                    ".hack/docker-compose.yml",
                    "hack up; hack init --compose --with claude or --with codex hands that to an agent.",
                )
            };
            output::diagnostic(&format!(
                "WARN: No runnable service was found in this repository, so {file} has a placeholder service \"app\" (a Bun image running \"bun run dev\"). Set its image and command to how this project starts before {tip}"
            ));
            format!("edit {file}, then ")
        } else {
            String::new()
        };
        output::text(&format!("Next: {edit}{}\n{}", next.command, next.routing))?;
        Ok(ExitCode::SUCCESS)
    }
}
