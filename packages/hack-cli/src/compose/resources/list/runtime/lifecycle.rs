use super::*;

pub(super) fn append(services: &mut Services, project: &str, dir: &Path, signal: &AtomicUsize) {
    for (name, item) in inventory::processes(project, dir, signal) {
        let row = Item::read(item, &name);
        services.entry(name).or_default().push(row);
    }
}
