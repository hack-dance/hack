use super::*;
impl Run {
    pub(super) fn mapped(&self) -> Option<(Record, Value)> {
        let project = Project::exact(&self.root, &self.dir)?;
        let (file, mapping) =
            crate::saved::legacy::read(&project, &self.home, self.branch.as_deref())?;
        (mapping["run"] == self.id && mapping["namespace"] == self.namespace)
            .then_some((file, mapping))
    }
}
