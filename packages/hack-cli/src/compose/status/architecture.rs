//! Only annotate a mismatch the engine and image actually reported. Unknown
//! architecture is normal on old clients and for containers removed mid-read.
use super::{Duration, Instant, Item, Row, docker, field};
use indexmap::{IndexMap, IndexSet};
use serde::Deserialize;
use std::{collections::HashMap, sync::atomic::AtomicUsize, thread};

fn normalize(arch: &str) -> String {
    match crate::settings::trim(arch).to_ascii_lowercase().as_str() {
        "x86_64" | "x64" => "amd64".to_owned(),
        "aarch64" => "arm64".to_owned(),
        value => value.to_owned(),
    }
}

fn usable(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id.len() <= 256
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":_.-".contains(&b))
}

fn engine(signal: &AtomicUsize, end: Instant) -> Option<String> {
    let reply = docker::read(
        docker::command().args(["version", "--format", "{{json .Server.Arch}}"]),
        signal,
        end,
    )
    .ok()?;
    if reply.code != 0 {
        return None;
    }
    let value = serde_json::from_str::<String>(crate::settings::trim(&reply.stdout)).ok()?;
    let arch = normalize(&value);
    (!arch.is_empty()).then_some(arch)
}

#[derive(Deserialize)]
struct Container {
    id: String,
    image: String,
}
#[derive(Deserialize)]
struct Image {
    id: String,
    arch: String,
}

fn images(
    ids: &IndexSet<&str>,
    signal: &AtomicUsize,
    end: Instant,
) -> Option<HashMap<String, String>> {
    let response = docker::read(
        docker::command()
            .args([
                "inspect",
                "--type",
                "container",
                "--format",
                r#"{"id":{{json .Id}},"image":{{json .Image}}}"#,
            ])
            .args(ids),
        signal,
        end,
    )
    .ok()?;
    let mut containers = IndexMap::new();
    for line in response.stdout.lines() {
        if let Ok(Container { id, image }) = serde_json::from_str(line)
            && usable(&id)
            && usable(&image)
        {
            containers.insert(id, image);
        }
    }
    if containers.is_empty() {
        return None;
    }
    let wanted: IndexSet<_> = containers.values().collect();
    let response = docker::read(
        docker::command()
            .args([
                "image",
                "inspect",
                "--format",
                r#"{"id":{{json .Id}},"arch":{{json .Architecture}}}"#,
            ])
            .args(wanted),
        signal,
        end,
    )
    .ok()?;
    let mut arches = HashMap::new();
    for line in response.stdout.lines() {
        if let Ok(Image { id, arch }) = serde_json::from_str(line)
            && !arch.is_empty()
        {
            arches.insert(id, normalize(&arch));
        }
    }
    let mut result = HashMap::new();
    for (id, image) in containers {
        let Some(arch) = arches.get(&image).filter(|arch| !arch.is_empty()) else {
            continue;
        };
        // Docker inspect expands a short ID. Bound the lookup by the ID
        // length instead of rescanning the whole input list for each row.
        for i in 1..=id.len() {
            if let Some(&prefix) = ids.get(&id[..i]) {
                result.insert(prefix.to_owned(), arch.clone());
            }
        }
    }
    Some(result)
}

pub(super) fn annotate(items: &mut [Row], signal: &AtomicUsize) {
    let ids: IndexSet<_> = items
        .iter()
        .filter_map(|row| field(row, "ID"))
        .filter(|id| usable(id))
        .collect();
    if ids.is_empty() {
        return;
    }
    let end = Instant::now() + Duration::from_secs(3);
    let Some((engine, images)) = thread::scope(|scope| {
        let server = thread::Builder::new()
            .name("engine-architecture".into())
            .spawn_scoped(scope, || engine(signal, end))
            .ok()?;
        let map = images(&ids, signal, end);
        Some((server.join().ok()??, map?))
    }) else {
        return;
    };
    if Instant::now() >= end {
        return;
    }
    for row in items {
        if let Some(id) = field(row, "ID")
            && images.get(id).is_some_and(|arch| arch != &engine)
        {
            row.insert("emulated".into(), Item::Bool(true));
        }
    }
}
