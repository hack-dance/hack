//! Convert to Hack config: what the CLI's converter says about a legacy
//! project (`hack config import --dry-run --json`, and `hack config adopt
//! --dry-run --json` for the exact conversion), read into rows the preview
//! shows. Nothing here writes; converting is the CLI's `hack config adopt`.
//!
//! The report is the CLI's (`NativeImportReport`): `report_version` 1, a
//! `complete` flag (`supported` in older adoption plans) and one field per
//! mapped or refused input, each with its document, JSON pointer, line,
//! column, status and code.

use serde_json::Value;

/// Which input a field came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Document {
    Config,
    Compose,
    /// `hack.config.local.json` (or similar) beside the shared config.
    PrimaryLocal,
    /// A checkout's own local config.
    CheckoutLocal,
}

impl Document {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "config" => Self::Config,
            "compose" => Self::Compose,
            "primary_local" => Self::PrimaryLocal,
            "checkout_local" => Self::CheckoutLocal,
            _ => return None,
        })
    }

    /// The checkout-relative file Config can open for it: none for the
    /// main checkout's local config, which belongs to another checkout.
    /// `docker-compose.yml` is placed by the app (its project folder).
    pub fn local_path(self) -> Option<&'static str> {
        match self {
            Self::CheckoutLocal => Some(".hack/hack.local.json"),
            _ => None,
        }
    }

    /// The file it names, as the user knows it.
    pub fn file(self) -> &'static str {
        match self {
            Self::Config => "hack.config.json",
            Self::Compose => "docker-compose.yml",
            Self::PrimaryLocal => "hack.local.json (main checkout)",
            Self::CheckoutLocal => "hack.local.json",
        }
    }
}

/// How a field converts. Ordered from best to worst.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// Carried over as written.
    Exact,
    /// Carried over in Hack config's own form.
    Normalized,
    /// Can't convert yet: the whole conversion waits on it.
    Refused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub document: Document,
    pub pointer: String,
    pub line: usize,
    pub column: usize,
    pub status: Status,
    pub code: String,
    /// Where it lands in the new file, when the CLI says.
    pub target: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// Every field converts: the CLI would convert the project.
    pub complete: bool,
    pub fields: Vec<Field>,
    /// What the adoption would act on (`adopt --dry-run` only, once it
    /// could look at the instance).
    pub summary: Option<Summary>,
}

/// `adopt --dry-run`'s counts: `{ "containers": 2, "volumes": 1, "stop":
/// "requested" }` beside the fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub containers: u64,
    pub volumes: u64,
    /// The adoption stops the original containers first (`--stop`).
    pub stops: bool,
}

/// Read the CLI's JSON report. Unknown documents or statuses are refused
/// rather than guessed: the app must never show "converts" for something
/// it doesn't understand.
///
/// # Errors
/// A plain reason when the output isn't a report this app reads.
pub fn parse(text: &str) -> Result<Report, String> {
    let value: Value = serde_json::from_str(text.trim()).map_err(|_| UNREADABLE.to_owned())?;
    if value.get("report_version").and_then(Value::as_u64) != Some(1) {
        return Err("This CLI's conversion report is a version the app doesn't read.".into());
    }
    report_fields(&value)
}

/// Read `hack config adopt --dry-run --json`. Its report is its own shape:
/// `{ complete, adoption: "not_performed", fields }`, with no
/// `report_version` (`previewLegacyComposeAdoption`). A version, if one is
/// ever added, must be 1.
///
/// # Errors
/// A plain reason when the output isn't an adoption preview.
pub fn parse_adoption(text: &str) -> Result<Report, String> {
    let value: Value = serde_json::from_str(text.trim()).map_err(|_| UNREADABLE.to_owned())?;
    if value.get("adoption").and_then(Value::as_str) != Some("not_performed")
        || value
            .get("report_version")
            .is_some_and(|version| version.as_u64() != Some(1))
    {
        return Err(UNREADABLE.into());
    }
    report_fields(&value)
}

const UNREADABLE: &str = "The CLI's conversion report couldn't be read.";

fn report_fields(value: &Value) -> Result<Report, String> {
    let complete = value
        .get("complete")
        .or_else(|| value.get("supported"))
        .and_then(Value::as_bool)
        .ok_or(UNREADABLE)?;
    let mut fields = Vec::new();
    for item in value
        .get("fields")
        .and_then(Value::as_array)
        .ok_or(UNREADABLE)?
    {
        let text = |key: &str| item.get(key).and_then(Value::as_str);
        let number = |key: &str| {
            item.get(key)
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(1)
        };
        let status = match text("status").ok_or(UNREADABLE)? {
            "exact" => Status::Exact,
            "normalized" => Status::Normalized,
            "refused" => Status::Refused,
            _ => return Err(UNREADABLE.into()),
        };
        fields.push(Field {
            document: text("document")
                .and_then(Document::parse)
                .ok_or(UNREADABLE)?,
            pointer: text("pointer").unwrap_or_default().to_owned(),
            line: number("line"),
            column: number("column"),
            status,
            code: text("code").unwrap_or_default().to_owned(),
            target: text("target").map(ToOwned::to_owned),
        });
    }
    // A report that says complete while refusing a field is not complete.
    let complete = complete && fields.iter().all(|field| field.status != Status::Refused);
    let summary = match (
        value.get("containers").and_then(Value::as_u64),
        value.get("volumes").and_then(Value::as_u64),
    ) {
        (Some(containers), Some(volumes)) => Some(Summary {
            containers,
            volumes,
            stops: value.get("stop").and_then(Value::as_str) == Some("requested"),
        }),
        _ => None,
    };
    Ok(Report {
        complete,
        fields,
        summary,
    })
}

/// A conversion preview: how the files map, and whether the CLI would
/// convert this project now.
///
/// Import maps files. Adoption also checks the existing instance, routes
/// and named volumes. Only the adoption preview decides whether Convert
/// can run. Import still explains the files if adoption refused the whole
/// project before it could map any fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    /// `hack config import --dry-run`: every field and how it maps.
    pub mapping: Result<Report, String>,
    /// `hack config adopt --dry-run --stop`: the exact conversion, with the
    /// instance and its data. Always asked.
    pub conversion: Option<Result<Report, String>>,
}

impl Preview {
    /// Convert may run: the exact conversion's preview is complete.
    pub fn ready(&self) -> bool {
        matches!(&self.conversion, Some(Ok(report)) if report.complete)
    }

    /// The report "What maps where" shows: the adoption's, once it mapped
    /// fields (not only a whole-project refusal); else the import's.
    pub fn table(&self) -> Option<&Report> {
        match (&self.conversion, &self.mapping) {
            (Some(Ok(conversion)), _)
                if conversion
                    .fields
                    .iter()
                    .any(|field| !field.pointer.is_empty()) =>
            {
                Some(conversion)
            }
            (_, Ok(mapping)) => Some(mapping),
            (Some(Ok(conversion)), Err(_)) => Some(conversion),
            _ => None,
        }
    }

    /// What's in the way: the table's refused fields, then any refusal of
    /// the whole project by the conversion check (no instance, containers
    /// that must stop).
    pub fn blockers(&self) -> Vec<Field> {
        let refused = |report: &Report| -> Vec<Field> {
            report
                .fields
                .iter()
                .filter(|field| field.status == Status::Refused)
                .cloned()
                .collect()
        };
        let table = self.table();
        let mut fields = table.map(refused).unwrap_or_default();
        if let Some(Ok(conversion)) = &self.conversion
            && table != Some(conversion)
        {
            fields.extend(refused(conversion));
        }
        fields
    }

    /// The adoption's counts, when it's ready.
    pub fn summary(&self) -> Option<Summary> {
        match &self.conversion {
            Some(Ok(report)) if report.complete => report.summary,
            _ => None,
        }
    }
}

/// Convert's or Undo's command for the terminal drawer, and a private
/// directory it uses (the checked Docker plugin overlay its `DOCKER_CONFIG`
/// points at), which the caller removes once the command has finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub spec: crate::terminal::CommandSpec,
    pub cleanup: Option<std::path::PathBuf>,
}

/// Where `hack config adopt` records a conversion, relative to the
/// checkout.
pub const RECEIPT: &str = ".hack/.internal/legacy-compose-adoption-v1/receipt.json";

/// The receipt says the project is converted: adopted, and not rolled
/// back. While it is, the CLI pins `.hack/hack.project.json`: any change
/// to it, even the same valid edit written in place, makes `hack up` and
/// Undo refuse (HACK-2905; `tests/fixtures/convert/up-after-in-place-edit.txt`),
/// so the app must not save that file.
pub fn converted_receipt(text: &str) -> bool {
    serde_json::from_str::<Value>(text.trim()).is_ok_and(|value| {
        value.get("kind").and_then(Value::as_str) == Some("legacy-compose-adopted")
            && value
                .pointer("/publication/phase")
                .and_then(Value::as_str)
                .is_some_and(|phase| phase != "rolled-back")
    })
}

/// [`converted_receipt`] for the checkout at `root`, read the way the
/// editor reads (bounded, no links). No receipt, or one that can't be read,
/// is not converted.
pub fn converted(root: &std::path::Path) -> bool {
    match super::disk::read(&root.join(RECEIPT)) {
        Ok(super::disk::DiskState::Present { bytes, .. }) => {
            std::str::from_utf8(&bytes).is_ok_and(converted_receipt)
        }
        _ => false,
    }
}

/// A CLI result that isn't a report: its own error message when it gave
/// one (`{ "error": { "message" } }`), else a plain line.
pub fn cli_error(stdout: &str) -> String {
    serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "The CLI couldn't preview the conversion.".into())
}

/// One row of "What maps where": a part of a file and how it converts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub document: Document,
    /// "service api", "lifecycle", or the whole file.
    pub label: String,
    /// The worst status among its fields.
    pub status: Status,
    /// Where it lands, from its first field that names one.
    pub target: Option<String>,
    /// Its first refused field: the cause and where to look.
    pub blocker: Option<Field>,
    pub fields: usize,
}

/// The report's fields grouped by file and part, files in a fixed order and
/// parts in the order the CLI listed them.
pub fn rows(report: &Report) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for field in &report.fields {
        let label = part(field.document, &field.pointer);
        match rows
            .iter_mut()
            .find(|row| row.document == field.document && row.label == label)
        {
            Some(row) => {
                row.fields += 1;
                row.status = row.status.max(field.status);
                if row.target.is_none() {
                    row.target.clone_from(&field.target);
                }
                if row.blocker.is_none() && field.status == Status::Refused {
                    row.blocker = Some(field.clone());
                }
            }
            None => rows.push(Row {
                document: field.document,
                label,
                status: field.status,
                target: field.target.clone(),
                blocker: (field.status == Status::Refused).then(|| field.clone()),
                fields: 1,
            }),
        }
    }
    rows.sort_by_key(|row| row.document);
    rows
}

/// The part of a file a pointer is in: a named service, volume or network
/// in Compose; the top-level key elsewhere; the whole file at the root.
fn part(document: Document, pointer: &str) -> String {
    let segments: Vec<String> = pointer
        .split('/')
        .skip(1)
        .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
        .collect();
    match (document, segments.as_slice()) {
        (_, []) => "whole file".to_owned(),
        (Document::Compose, [group, name, ..]) => {
            let kind = match group.as_str() {
                "services" => "service",
                "volumes" => "volume",
                "networks" => "network",
                "configs" => "config",
                "secrets" => "secret",
                other => other,
            };
            format!("{kind} {name}")
        }
        (_, [first, ..]) => first.clone(),
    }
}

/// What a refusal code means and what to do, in plain words. Codes the app
/// doesn't know show as written, so nothing is hidden.
pub fn blocker_message(code: &str) -> String {
    match code {
        "unsupported_field" => "Hack config has no place for this yet. Remove it, or keep the project on docker-compose.yml for now.".into(),
        "unsafe_changed_or_unavailable_input" => {
            "A file changed or couldn't be read while Hack looked. Check again.".into()
        }
        "candidate_compiler_refused" => {
            "The converted file wouldn't pass Hack config's own checks.".into()
        }
        "isolated_ingress_unsupported" => {
            "Keep docker-compose.yml to preserve network isolation. A route alone cannot preserve it.".into()
        }
        "http_probe_contract_unsupported" => {
            "Keep healthcheck.x-hack-http in docker-compose.yml to preserve its HTTP startup timing.".into()
        }
        "native_application_pending" => {
            "Hack config can store this setting but doesn't apply it yet. Keep your existing project files.".into()
        }
        "invalid_syntax" => "The file doesn't parse. Fix it, then check again.".into(),
        "unsupported_yaml_reference" | "unsupported_yaml_directive" => {
            "YAML anchors, aliases and directives aren't converted. Write the values out.".into()
        }
        "unsafe_changed_or_unavailable_binding" => {
            "Hack couldn't verify this checkout and its existing Compose resources. Check the files and permissions. If the project has never run, start it once with hack up on the Compose backend, then check again.".into()
        }
        "unsafe_adoption_directory_mode" => {
            "Check who can write to the project, .hack, Git and mounted folders. Only you may write to them. Private adoption folders require mode 700.".into()
        }
        "dev_host_with_storage_requires_retained_route" => {
            "To keep dev_host and named volumes together, Hack needs a matching Compose route it can retain. Keep your existing files and volumes.".into()
        }
        "original_containers_must_be_stopped" => {
            "The project is running. Converting stops it first.".into()
        }
        "explicit_identity_and_owned_storage_required" => {
            "Hack needs an explicit Compose project name and matching local named volumes. Check how the project stores its data before converting.".into()
        }
        "explicit_retained_routing_required" | "one_shot_label_contract_unsupported" => {
            "Check the route host, labels, upstream and network in docker-compose.yml. Keep your current files if Hack cannot preserve the route.".into()
        }
        "generated_env_override_holds_values" => {
            "An older Hack wrote env values into a generated file. Run hack up once, then check again.".into()
        }
        "local_or_dotenv_input_outside_first_slice" => {
            "Local config and .env inputs aren't converted yet.".into()
        }
        "git_file_layout_outside_first_slice" => {
            "This checkout's Git layout isn't converted yet.".into()
        }
        "unsupported_network_policy" | "unsupported_network_attachment" => {
            "This network setup isn't converted yet.".into()
        }
        other => {
            let words = other.replace('_', " ");
            let mut chars = words.chars();
            match chars.next() {
                Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
                None => "The converter refused this.".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCKED: &str = r#"{
      "report_version": 1, "complete": false, "adoption": "not_performed",
      "fields": [
        { "document": "config", "pointer": "/name", "line": 2, "column": 3, "status": "exact", "code": "exact", "target": "/name" },
        { "document": "compose", "pointer": "/services/api/image", "line": 3, "column": 5, "status": "exact", "code": "exact", "target": "/services/api/image" },
        { "document": "compose", "pointer": "/services/api/ports/0", "line": 7, "column": 9, "status": "refused", "code": "unsupported_field" },
        { "document": "compose", "pointer": "/services/db/environment", "line": 12, "column": 5, "status": "normalized", "code": "environment_map" }
      ]
    }"#;

    #[test]
    fn generated_compose_blockers_explain_what_conversion_cannot_keep() {
        assert!(blocker_message("isolated_ingress_unsupported").contains("network isolation"));
        assert!(blocker_message("http_probe_contract_unsupported").contains("HTTP startup timing"));
        assert!(blocker_message("native_application_pending").contains("doesn't apply"));
    }

    #[test]
    fn groups_fields_by_file_and_part_with_the_worst_status() {
        let report = parse(BLOCKED).unwrap();
        assert!(!report.complete);
        let rows = rows(&report);
        let labels: Vec<(Document, &str, Status)> = rows
            .iter()
            .map(|row| (row.document, row.label.as_str(), row.status))
            .collect();
        assert_eq!(
            labels,
            [
                (Document::Config, "name", Status::Exact),
                (Document::Compose, "service api", Status::Refused),
                (Document::Compose, "service db", Status::Normalized),
            ]
        );
        let api = &rows[1];
        assert_eq!(api.fields, 2);
        assert_eq!(api.blocker.as_ref().map(|field| field.line), Some(7));
        assert!(blocker_message("unsupported_field").starts_with("Hack config has no place"));
        assert_eq!(blocker_message("odd_new_code"), "Odd new code.");
    }

    /// Real CLI output (`tests/fixtures/convert/README.md`).
    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!("../../tests/fixtures/convert/", $name))
        };
    }

    fn preview(import: &str, adopt: &str) -> Preview {
        Preview {
            mapping: parse(import),
            conversion: Some(parse_adoption(adopt)),
        }
    }

    #[test]
    fn real_previews_of_a_project_with_a_route_name_each_refusal() {
        let report = parse(fixture!("import-route-refused.json")).unwrap();
        assert!(!report.complete);
        let rows = rows(&report);
        let web = rows
            .iter()
            .find(|row| row.document == Document::Compose && row.label == "service web")
            .unwrap();
        assert_eq!(web.status, Status::Refused);
        assert_eq!(web.blocker.as_ref().map(|field| field.line), Some(6));
        // Without an adoptable instance the adoption refuses the whole
        // project: the import's fields stay the table.
        let preview = preview(
            fixture!("import-route-refused.json"),
            fixture!("adopt-dry-no-instance.json"),
        );
        assert!(!preview.ready());
        assert_eq!(preview.table(), preview.mapping.as_ref().ok());
        let codes: Vec<String> = preview
            .blockers()
            .into_iter()
            .map(|field| field.code)
            .collect();
        assert!(codes.contains(&"unsupported_network_policy".to_owned()));
        assert!(codes.contains(&"unsafe_changed_or_unavailable_binding".to_owned()));
        let hint = blocker_message("unsafe_changed_or_unavailable_binding");
        assert!(hint.contains("hack up"));
        assert!(!hint.contains("dev_host"));
    }

    #[test]
    fn conversion_explains_the_specific_blocker_without_discarding_routes_or_data() {
        let mode = blocker_message("unsafe_adoption_directory_mode");
        assert!(mode.contains("Git") && mode.contains("700"));
        let storage = blocker_message("dev_host_with_storage_requires_retained_route");
        assert!(storage.contains("matching Compose route"));
        assert!(storage.contains("Keep your existing files and volumes"));
        assert!(blocker_message("explicit_retained_routing_required").contains("upstream"));
    }

    #[test]
    fn the_adoption_preview_decides_even_when_import_refuses_volumes() {
        // Only adoption checks the volumes against the existing instance.
        let preview = preview(
            fixture!("import-volumes-refused.json"),
            fixture!("adopt-dry-stop-ready.json"),
        );
        assert!(!preview.mapping.as_ref().unwrap().complete);
        assert!(preview.ready());
        assert_eq!(
            preview.table(),
            preview.conversion.as_ref().unwrap().as_ref().ok()
        );
        assert!(preview.blockers().is_empty());
        assert_eq!(
            preview.summary(),
            Some(Summary {
                containers: 2,
                volumes: 1,
                stops: true
            })
        );
        assert!(
            rows(preview.table().unwrap())
                .iter()
                .any(|row| row.label == "volume site" && row.target.as_deref() == Some("/storage"))
        );
    }

    #[test]
    fn a_running_project_needs_stop_and_a_complete_import_is_not_enough() {
        let running = preview(
            fixture!("import-volumes-refused.json"),
            fixture!("adopt-dry-running-without-stop.json"),
        );
        assert!(!running.ready());
        assert!(
            running
                .blockers()
                .iter()
                .any(|field| field.code == "original_containers_must_be_stopped")
        );
        // Mapping every field does not prove an instance exists to adopt.
        let mapped = preview(
            fixture!("import-complete.json"),
            fixture!("adopt-dry-no-instance.json"),
        );
        assert!(mapped.mapping.as_ref().unwrap().complete && !mapped.ready());
        // The import reader refuses the adoption's shape (no version).
        assert!(parse(fixture!("adopt-dry-stop-ready.json")).is_err());
    }

    #[test]
    fn local_config_refusals_name_their_own_file() {
        // The adoption reports `hack.local.json` refusals as these documents:
        // this checkout's opens here; the main checkout's is only named.
        assert_eq!(
            Document::CheckoutLocal.local_path(),
            Some(".hack/hack.local.json")
        );
        assert_eq!(Document::PrimaryLocal.local_path(), None);
        assert_eq!(
            Document::PrimaryLocal.file(),
            "hack.local.json (main checkout)"
        );
        assert_eq!(Document::Config.local_path(), None);
    }

    #[test]
    fn a_converted_project_is_known_by_its_receipt() {
        // Real receipts: after Convert, and after Undo.
        assert!(converted_receipt(fixture!("receipt-active.json")));
        assert!(!converted_receipt(fixture!("receipt-rolled-back.json")));
        assert!(!converted_receipt("{}") && !converted_receipt("not json"));
        // Why the app doesn't save a converted project's file: the same
        // valid edit written in place (same inode) still made `hack up`
        // refuse on the real CLI.
        assert!(fixture!("up-after-in-place-edit.txt").contains("generation state is invalid"));
        let dir = std::env::temp_dir().join(format!("hack-convert-receipt-{}", std::process::id()));
        let receipt = dir.join(RECEIPT);
        std::fs::create_dir_all(receipt.parent().unwrap()).unwrap();
        assert!(!converted(&dir));
        std::fs::write(&receipt, fixture!("receipt-active.json")).unwrap();
        assert!(converted(&dir));
        std::fs::write(&receipt, fixture!("receipt-rolled-back.json")).unwrap();
        assert!(!converted(&dir));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_the_adoption_preview_as_the_cli_prints_it() {
        // `hack config adopt --dry-run --json`: no report_version.
        let ready = parse_adoption(
            r#"{ "complete": true, "adoption": "not_performed", "fields": [
                { "document": "compose", "pointer": "/services/api/image", "line": 3, "column": 5, "status": "exact", "code": "exact" } ] }"#,
        )
        .unwrap();
        assert!(ready.complete);
        let running = parse_adoption(
            r#"{ "complete": false, "adoption": "not_performed", "fields": [
                { "document": "config", "pointer": "", "line": 1, "column": 1, "status": "refused", "code": "original_containers_must_be_stopped" } ] }"#,
        )
        .unwrap();
        assert!(!running.complete);
        // Not an adoption preview, or a version it doesn't read.
        assert!(parse_adoption(r#"{ "complete": true, "fields": [] }"#).is_err());
        assert!(
            parse_adoption(r#"{ "report_version": 2, "complete": true, "adoption": "not_performed", "fields": [] }"#)
                .is_err()
        );
    }

    #[test]
    fn refuses_what_it_does_not_understand() {
        assert!(parse("not json").is_err());
        assert!(parse(r#"{ "report_version": 2, "complete": true, "fields": [] }"#).is_err());
        assert!(
            parse(r#"{ "report_version": 1, "complete": true, "fields": [{ "document": "x", "status": "exact" }] }"#)
                .is_err()
        );
        // "complete" can't hide a refused field; older plans say "supported".
        let lying = r#"{ "report_version": 1, "complete": true, "fields": [
            { "document": "config", "pointer": "", "line": 1, "column": 1, "status": "refused", "code": "invalid_root" } ] }"#;
        assert!(!parse(lying).unwrap().complete);
        assert!(
            parse(r#"{ "report_version": 1, "supported": true, "fields": [] }"#)
                .unwrap()
                .complete
        );
    }
}
