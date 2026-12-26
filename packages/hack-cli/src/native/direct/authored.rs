//! Bind the authored compiler selection and managed source keys to a
//! Direct VM launch. No normalized file, registry call or pool is involved.
use super::{
    input::{Input, Source},
    review::{Options, Review},
};
use crate::{config::GraphPlan, settings};
use hack_runtime_core::{
    Candidate,
    provider::{direct_project::authored::plan_id, graph::native::selection},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

pub(super) struct Snapshot {
    preview: selection::Preview,
    worktree: selection::DirectLocal,
    graph: std::sync::Arc<GraphPlan>,
    overlay: Value,
    pub(super) build_policy: Option<&'static str>,
}

impl PartialEq for Snapshot {
    fn eq(&self, other: &Self) -> bool {
        self.build_policy == other.build_policy
            && self.overlay == other.overlay
            && self.worktree == other.worktree
            && self.graph.metadata == other.graph.metadata
            && self.graph.domain() == other.graph.domain()
            && self.preview.authored_review().compiler_identity()
                == other.preview.authored_review().compiler_identity()
    }
}

fn process_names(graph: &GraphPlan) -> Option<Vec<String>> {
    let host = graph.plan.host.as_ref()?;
    (!host.processes.is_empty()).then(|| host.processes.keys().cloned().collect())
}

impl Snapshot {
    pub fn has_processes(&self) -> bool {
        self.graph
            .plan
            .host
            .as_ref()
            .is_some_and(|host| !host.processes.is_empty())
    }

    pub fn confirm_processes(
        &self,
        client: &super::Client<'_>,
        run: &super::Run,
        plan: &str,
    ) -> Option<()> {
        if (self.has_processes() || run.host_processes.is_some()) && run.plan_id != plan {
            return None;
        }
        crate::compose::NativeHooks::confirm_processes(
            client.project,
            client.branch,
            client.signal,
            &self.graph,
            run,
        )
    }
    pub(super) fn images(&self, project: &super::Project) -> Option<Vec<String>> {
        let mut names = Vec::new();
        let mut builds = Vec::new();
        for workload in self
            .graph
            .plan
            .services
            .values()
            .chain(self.graph.plan.jobs.values())
        {
            match (&workload.image, &workload.build) {
                (Some(image), None) => names.push(image.clone()),
                (None, Some(build)) if self.build_policy.is_some() => builds.push(build),
                _ => return None,
            }
        }
        for build in builds {
            names.extend(super::input::build::Build::authored(build).bases(project)?);
        }
        Some(names)
    }

    pub fn check(&self, candidate: &Candidate, signal: &AtomicUsize) -> Option<()> {
        self.graph.check(signal)?;
        self.preview.assert_fresh(candidate).ok()
    }
    pub fn payload<'a>(&'a self, review: &'a Review, shared_source: bool) -> impl Serialize + 'a {
        #[derive(Serialize)]
        struct Payload<'b> {
            authored: Request<'b>,
        }
        #[derive(Serialize)]
        struct Processes<'b> {
            semantic_hash: &'b str,
            names: Vec<String>,
        }
        #[derive(Serialize)]
        struct Request<'b> {
            plan: &'b str,
            #[serde(skip_serializing_if = "Option::is_none")]
            build_policy: Option<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            finite_hooks: Option<&'b str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            host_processes: Option<Processes<'b>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            worktree: Option<&'b selection::DirectLocal>,
            profiles: &'b [String],
            overlay: &'b Value,
            env_metadata: &'b Value,
            global_domain: Option<&'b str>,
            publish_route: bool,
            https: bool,
            shared_source: bool,
            environment: &'b hack_runtime_core::project::native::ManagedValues,
        }
        Payload {
            authored: Request {
                plan: &review.id,
                build_policy: self.build_policy,
                finite_hooks: self
                    .graph
                    .plan
                    .host
                    .as_ref()
                    .filter(|host| host.processes.is_empty())
                    .map(|_| self.graph.semantic_hash.as_str()),
                host_processes: process_names(&self.graph).map(|names| Processes {
                    semantic_hash: &self.graph.semantic_hash,
                    names,
                }),
                worktree: (!matches!(self.worktree, selection::DirectLocal::Unspecified))
                    .then_some(&self.worktree),
                profiles: &review.profiles,
                overlay: &self.overlay,
                env_metadata: &self.graph.metadata,
                global_domain: self.graph.domain(),
                publish_route: self.graph.route.is_some(),
                https: review.https.is_some(),
                shared_source,
                environment: &review.input.managed,
            },
        }
    }
}

fn preview(
    graph: &GraphPlan,
    project: &crate::project::Project,
    branch: Option<&str>,
    profiles: &[String],
    name: &Option<String>,
    candidate: &Candidate,
) -> Option<(selection::Preview, selection::DirectLocal, String, String)> {
    let route = graph.route.as_ref();
    let run = crate::process::uuid().ok()?.replace('-', "");
    let worktree = if let Some(root) = graph.primary_root() {
        selection::DirectLocal::Primary(root.to_owned())
    } else if !crate::worktree::enabled() {
        selection::DirectLocal::Isolated
    } else {
        selection::DirectLocal::Unspecified
    };
    let request = selection::Options {
        project: &project.root,
        branch,
        run: &run,
        profiles,
        explicit_overlay: Some(name.clone()),
        metadata: serde_json::from_value(graph.metadata.clone()).ok()?,
        // The compiler accepts at most five minutes for a local read pin.
        // The configured VM startup timeout is a separate budget.
        deadline: Instant::now() + Duration::from_secs(300),
        publish_route: route.is_some(),
        global_domain: graph.domain(),
    };
    let preview = match (process_names(graph), graph.plan.host.is_some()) {
        (None, false) => selection::preview_direct(candidate, request, &worktree),
        #[cfg(direct_finite)]
        (None, true) => {
            selection::preview_direct_finite(candidate, request, &worktree, &graph.semantic_hash)
        }
        #[cfg(direct_processes)]
        (Some(names), _) => selection::preview_direct_processes(
            candidate,
            request,
            &worktree,
            &graph.semantic_hash,
            &names,
        ),
        #[cfg(not(direct_processes))]
        _ => return None,
    }
    .ok()?;
    let observed = preview.authored_review();
    let identity = observed.compiler_identity();
    let namespace = candidate
        .plan_with_branch(&project.root, branch)
        .ok()?
        .namespace;
    observed.validate_for_namespace(&namespace).ok()?;
    if graph.semantic_hash != identity.semantic_hash
        || graph.local_hash != identity.local_resolution_hash
        || graph.plan.selected_profiles != identity.selected_profiles
        || identity.image_pins_hash.is_some()
    {
        return None;
    }
    let id = plan_id(observed).ok()?;

    Some((preview, worktree, namespace, id))
}

pub(super) fn start_hooks(
    client: &super::Client<'_>,
    review: &Review,
    until: Instant,
) -> Option<crate::compose::NativeHooks> {
    let Source::Authored(snapshot) = &review.input.source else {
        return None;
    };
    if snapshot.graph.plan.host.is_none() {
        return Some(crate::compose::NativeHooks::default());
    }
    let hooks = crate::compose::authored::hooks::direct::Direct::new(
        snapshot.graph.clone(),
        &client.project.root,
        &review.id,
        Some(until),
        false,
    )?;
    crate::compose::NativeHooks::authored(hooks).with_processes(
        client.project,
        client.branch,
        client.signal,
        None,
    )
}

/// Recompile from the committed selection without opening unrelated
/// service credentials. A changed command cannot inherit a prior claim.
pub(super) fn stop_hooks(
    client: &super::Client<'_>,
    run: &super::Run,
    batch: Option<&crate::config::HookBatch>,
) -> Option<crate::compose::NativeHooks> {
    let mut graph = GraphPlan::for_start(
        client.project,
        client.branch,
        &run.profiles,
        Some(run.effective_env_name.clone()),
        client.signal,
    )?;
    if !crate::compose::authored::hooks::direct::qualified(&graph) {
        return None;
    }
    let candidate = client.candidate()?;
    let (review, _, namespace, id) = preview(
        &graph,
        client.project,
        client.branch,
        &run.profiles,
        &run.effective_env_name,
        &candidate,
    )?;
    if namespace != run.namespace || id != run.plan_id {
        return None;
    }
    match batch {
        Some(batch) => graph.accept_shutdown(&id, batch, client.signal)?,
        None => graph.open_down_hooks(client.signal)?,
    }
    review.assert_fresh(&candidate).ok()?;
    graph.check(client.signal)?;
    let hooks = crate::compose::authored::hooks::direct::Direct::new(
        std::sync::Arc::new(graph),
        &client.project.root,
        &id,
        None,
        batch.is_some(),
    )?;
    let owner = crate::compose::NativeHooks::authored(hooks).with_processes(
        client.project,
        client.branch,
        client.signal,
        Some(run),
    )?;
    owner.has_owner_work().then_some(owner)
}

pub(super) fn review(
    options: &Options<'_>,
    candidate: &Candidate,
    signal: &AtomicUsize,
) -> Option<Review> {
    let project = options.project;
    let profiles = options.profiles.as_deref().unwrap_or_default();
    let mut graph = GraphPlan::for_start(
        project,
        options.branch,
        profiles,
        options.overlay.clone(),
        signal,
    )?;
    if graph.external_issue().is_some()
        || graph.plan.name != options.name
        || !crate::compose::authored::hooks::direct::qualified(&graph)
    {
        return None;
    }
    // Local resolution hashes include whether the selector was explicit.
    // Pin the effective selection once for both first launch and reopen.
    let name: Option<String> =
        serde_json::from_value(graph.metadata.get("overlay")?.clone()).ok()?;
    if let Some(expected) = &options.overlay {
        if expected != &name {
            return None;
        }
    } else {
        let pinned = GraphPlan::for_start(
            project,
            options.branch,
            profiles,
            Some(name.clone()),
            signal,
        )?;
        graph.check(signal)?;
        if pinned.metadata != graph.metadata
            || pinned.semantic_hash != graph.semantic_hash
            || pinned.external_issue().is_some()
        {
            return None;
        }
        graph = pinned;
    }
    let build_policy = super::input::build::authored_policy(&graph)?;
    let (preview, worktree, namespace, id) =
        preview(&graph, project, options.branch, profiles, &name, candidate)?;
    let route = graph.route.as_ref();
    let identity = preview.authored_review().compiler_identity();
    let profiles = identity.selected_profiles.clone();
    settings::valid_profiles(&profiles)?;
    let mut routes = BTreeMap::new();
    if let Some((intent, _)) = route {
        routes.insert(intent.service.clone(), intent.routing.clone());
    }
    let overlay = match &name {
        None => json!("base"),
        Some(value) => json!({"named":value}),
    };
    let services: BTreeSet<String> = graph
        .plan
        .services
        .keys()
        .chain(graph.plan.jobs.keys())
        .cloned()
        .collect();
    graph.open_managed(signal)?;
    let mut managed = graph.values()?;
    if services.iter().ne(managed.keys()) {
        return None;
    }
    managed.retain(|_, values| !values.is_empty());
    // Retain the checked source only while the hook owner needs it.
    if graph.plan.host.is_none() {
        graph.forget_values();
    }
    let snapshot = Snapshot {
        graph: std::sync::Arc::new(graph),
        preview,
        build_policy,
        worktree,
        overlay,
    };
    snapshot.check(candidate, signal)?;
    Some(Review {
        input: Input {
            source: Source::Authored(Box::new(snapshot)),
            name,
            services,
            managed,
            unmanaged: false,
            base_only: false,
        },
        namespace,
        id,
        profiles,
        routes,
        https: options.https,
    })
}

// The authored pool and Direct VM use the same per-branch path. Only a
// verified pool record, safe pool recovery or unsupported fresh request may transfer.
pub(super) enum Decision {
    Direct,
    Fresh,
    InitialRestart(Box<crate::saved::EmptyStore>),
    Other,
}

// A failed pool start can leave a diagnostic, admission or HTTPS lease
// without a run. Its owner must still be able to inspect and recover it.
// Only committed pool history can send a new start through this path.
fn pool_recovery(
    cmd: &super::Invocation,
    client: &super::Client<'_>,
    missing: &std::path::Path,
) -> Option<Decision> {
    use crate::{
        inputs::absent,
        saved::{Directory, instance_key, recovery},
    };
    let starting = match cmd.path.as_str() {
        "ps" | "status" => false,
        "down" if super::prepare::supported(cmd) => false,
        "up" | "restart" if super::prepare::supported(cmd) => true,
        _ => return None,
    };
    (client.validate)()?;
    let key = instance_key(client.branch)?;
    let internal = client.project.dir.join(".internal");
    let parent = Directory::hold(&internal, false)?;
    for family in ["native-runs", "native-authored-runs"] {
        let dir = internal.join(family);
        if absent(&dir) {
            if starting && family == "native-authored-runs" {
                return None;
            }
            continue;
        }
        let runs = Directory::hold(&dir, true)?;
        let prefix = dir.join(&key);
        for suffix in [
            "restart.lock.operation",
            "down-hooks.lock",
            "down-hooks.json",
        ] {
            if !absent(&prefix.with_extension(suffix)) {
                return None;
            }
        }
        if family == "native-authored-runs" {
            recovery::pool(
                client.project,
                client.home,
                client.branch,
                &prefix,
                starting,
            )?;
        } else if !absent(&prefix.with_extension("json")) || !absent(&prefix.with_extension("lock"))
        {
            return None;
        }
        runs.check()?;
    }
    parent.check()?;
    absent(missing).then_some(Decision::Other)
}

pub(super) fn select(
    cmd: &super::Invocation,
    client: &super::Client<'_>,
    doc: &Value,
) -> Option<Decision> {
    use super::Store;
    use crate::{inputs::absent, saved::Selection};
    let project = client.project;
    let home = client.home;
    let branch = client.branch;
    if branch != cmd.value("branch") {
        return None;
    }
    let existing = Store::open(project, home, branch, false);
    if let Some(store) = &existing
        && store.run().is_some()
    {
        client.check(store)?;
        return Some(Decision::Direct);
    }
    let internal = project.dir.join(".internal");
    if absent(home) {
        if super::prepare::first(project).is_none() {
            return pool_recovery(cmd, client, home);
        }
    } else {
        let candidate = client.candidate()?;
        let namespace = candidate
            .plan_with_branch(&project.root, branch)
            .ok()?
            .namespace;
        let retained = candidate.state_root.join("direct/projects").join(namespace);
        if !absent(&retained) {
            return None;
        }
        let Some(saved) = Selection::inspect(project, home, branch, &candidate) else {
            return pool_recovery(cmd, client, &retained);
        };
        if saved.pending() || saved.run.is_some() {
            saved.check()?;
            return Some(Decision::Other);
        }
        if !absent(&internal.join("native-runs"))
            || saved.route_history_clear().is_none()
            || existing
                .as_ref()
                .is_some_and(|store| store.vacant().is_none())
        {
            return pool_recovery(cmd, client, &retained);
        }
    }
    if !(matches!(cmd.path.as_str(), "up" | "restart") && super::prepare::supported(cmd)
        || super::pull::supported(cmd))
        || !absent(&project.dir.join("native"))
        || (!cfg!(direct_finite) && doc.get("host").is_some())
        || (!cfg!(direct_processes) && doc.pointer("/host/processes").is_some())
        || (doc.get("host_bindings").is_some() && doc.get("host").is_none())
        // The compiler validates project settings on both engines. Only
        // Compose runs host tool checks. A satisfied minimum and valid
        // declarations alone must not route a new project to the pool.
        || crate::config::legacy::prerequisites::validate(doc).is_err()
        || crate::config::needs_file_delivery(doc)
        || crate::settings::var("HACK_AUTOSTART_LOGIN")? == "1"
    {
        return Some(Decision::Other);
    }
    if cmd.path == "restart" {
        // Reuse the authored stop owner's evidence for "nothing running".
        // An unreadable owner, pending start or a retained lease is not empty.
        return Some(Decision::InitialRestart(Box::new(
            crate::saved::EmptyStore::for_branch(project, home, branch)?,
        )));
    }
    Some(Decision::Fresh)
}

pub(super) fn open(
    cmd: &super::Invocation,
    client: &super::Client<'_>,
    store: &super::Store,
    run: &super::Run,
) -> Option<std::io::Result<std::process::ExitCode>> {
    use crate::routes::{Backend, Route};
    if !cmd.only(&[
        "@target",
        "project",
        "path",
        "prefer",
        "branch",
        "json",
        "no-interactive",
    ]) {
        return None;
    }
    let json = cmd.flag("json");
    let resolve = || {
        crate::config::routes::selected_endpoint(
            cmd,
            client.signal,
            &run.profiles,
            Some(run.effective_env_name.clone()),
        )
    };
    let target = match resolve()? {
        Ok(target) if client.project.root == target.root => target,
        Ok(_) => return None,
        Err(error) => return Some(error.print(json)),
    };
    let status = client.status(store, run)?;
    let serving = status.serves(client, run, &target);
    let local = target
        .local_alias(cmd)
        .filter(|name| serving && status.owns_alias(&target, name));
    client.check(store)?;
    if resolve()?.ok()? != target {
        return None;
    }
    Route {
        url: &target.url,
        service: Some(&target.service),
        serving: Some(serving),
        direct: None,
        backend: Backend::Native(&target.dev, local.as_deref()),
    }
    .show(json, None, client.signal)
}
