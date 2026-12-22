use super::*;
use std::env;

const START: &str = "HACK_COMPOSE_STARTUP_TIMEOUT_MS";
const CEL: &str = "HACK_COMPOSE_STARTUP_CEILING_MS";
const IMAGE: &str = "HACK_COMPOSE_IMAGE_TIMEOUT_MS";

pub(super) struct Budgets {
    pub images: Duration,
    pub startup: Duration,
    pub ceiling: Duration,
}
fn duration(
    doc: &Value,
    env: &str,
    config: Option<&str>,
    fallback: u64,
    max: u64,
) -> Option<Duration> {
    let ms = if let Some(text) = env::var_os(env) {
        let raw = text.to_str()?;
        if !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        raw.parse().ok()?
    } else if let Some(value) = config.and_then(|key| doc.get(key)) {
        value.as_u64()?
    } else {
        fallback
    };
    (1000..=max)
        .contains(&ms)
        .then(|| Duration::from_millis(ms))
}
impl Budgets {
    pub fn select(selection: &Selection) -> Option<Self> {
        let doc = &selection.compose.settings["compose"];
        let images = duration(doc, IMAGE, None, 1_800_000, 14_400_000)?;
        let startup = duration(doc, START, Some("startupTimeoutMs"), 90_000, 3_600_000)?;
        let ceiling =
            duration(doc, CEL, Some("startupCeilingMs"), 1_800_000, 14_400_000)?.max(startup);
        Some(Self {
            images,
            startup,
            ceiling,
        })
    }

    pub fn announce(&self, scope: &Scope, repair: bool) -> Result<(), Error> {
        let text = format!(
            "Compose {}: image build/pull and container creation (budget {} ms, {IMAGE}), then start and dependency wait (budget {} ms, {START} without progress, at most {} ms while one-shot dependencies run, {CEL})",
            if repair { "repair" } else { "startup" },
            self.images.as_millis(),
            self.startup.as_millis(),
            self.ceiling.as_millis()
        );
        let code = if scope.cmd.flag("json") {
            stream::line(io::stderr(), &format!("STEP: {text}"), scope.signal)
        } else if scope.cmd.path == "restart" {
            stream::line(io::stdout(), &text, scope.signal)
        } else {
            return Ok(());
        };
        code.ok()
            .filter(|code| *code == ExitCode::SUCCESS)
            .map(|_| ())
            .ok_or_else(conflict)
    }

    pub fn failure(&self, scope: &Scope, images: bool, exit: i32, in_progress: &[String]) -> Error {
        let (phase, label, budget, variable) = if images {
            (
                "images",
                "image build/pull and container creation",
                self.images.as_millis(),
                IMAGE,
            )
        } else {
            (
                "start",
                "start and dependency wait",
                self.startup.as_millis(),
                START,
            )
        };
        let restart = scope.cmd.path == "restart";
        let action = if restart && scope.requested.is_empty() {
            "Restart up phase"
        } else if restart {
            "Targeted service restart"
        } else {
            "docker compose up"
        };
        let (code, message) = if exit != 124 {
            (
                "E_COMPOSE_FAILED",
                format!("{action} failed (exit {exit}) during Compose {label}"),
            )
        } else if images {
            (
                "E_STARTUP_TIMEOUT",
                format!(
                    "{action} exceeded its Compose image build/pull budget of {budget} ms (phase: {label}). Raise it with {variable}=<ms> on the host invocation (max 14400000); it is separate from {START}. The Compose process group was terminated before this attempt started containers; containers may have been created or recreated but not started. Inspect hack ps before retrying."
                ),
            )
        } else {
            (
                "E_STARTUP_TIMEOUT",
                format!(
                    "{action} exceeded its detached Compose startup budget of {budget} ms (phase: {label}). Raise it with {variable}=<ms> on the host invocation (max 3600000) or compose.startupTimeoutMs in .hack/hack.config.json. The Compose process group was terminated; inspect hack ps and hack logs before retrying. Containers may still be running. Image build/pull is not counted against this budget, and it does not cover lifecycle hooks or application readiness."
                ),
            )
        };
        let (message, budget, variable) = if exit == 124 && !in_progress.is_empty() {
            let names = in_progress.join(", ");
            let ceiling = self.ceiling.as_millis();
            (
                format!(
                    "{action} stopped waiting after its start ceiling of {ceiling} ms while the one-shot service {names} was still running: the start is still in progress. Services that depend on it stay Created, and nothing starts them when it finishes; once hack ps shows {names} exited, run hack up -d again to start them. Running hack restart or hack down now would interrupt {names}. Raise the ceiling with {CEL}=<ms> on the host invocation or compose.startupCeilingMs in .hack/hack.config.json."
                ),
                ceiling,
                CEL,
            )
        } else {
            (message, budget, variable)
        };
        let mut detail = if restart && !scope.requested.is_empty() {
            json!({"services":scope.requested})
        } else {
            json!({"exitCode":exit,"composePhase":phase,"budgetMs":budget,"budgetEnv":variable})
        };
        if exit == 124 && !in_progress.is_empty() {
            detail["inProgress"] = json!(in_progress);
        }
        if restart && scope.requested.is_empty() {
            detail["phase"] = json!("up")
        }
        Error::Lifecycle {
            code,
            message,
            detail,
            exit,
        }
    }
}
