//! Compose interpolation and the running service have different views.
//! Reproduce the launcher's value-free reference names in memory. A name
//! present only in the stored override must not inherit the caller's value.
use super::super::managed::{Bindings, Values, blank_stale_names};
use super::{Selection, files::Files};

pub(super) struct Delivery {
    pub env: Values,
    pub warning: Option<String>,
    pub files: Files,
    modern: bool,
    has_values: bool,
}

impl Delivery {
    pub fn prepare(selection: &Selection, target: &str) -> Option<Self> {
        let mut bindings = Bindings::resolve(selection, Some(target), |_, _, _| Some(()))?;
        let modern = bindings.modern;
        let has_values = bindings.has_values;
        let files = Files::read(selection, modern, has_values)?;
        if let Some(text) = &files.references {
            blank_stale_names(&mut bindings.env, text);
        }
        let warning = selection
            .launch
            .selected
            .as_ref()
            .and_then(|saved| saved.freshness.as_ref())
            .and_then(|record| {
                record.warning(
                    target,
                    &bindings.current,
                    selection.environment.references(target),
                )
            });
        Some(Self {
            env: bindings.checked()?,
            warning,
            files,
            modern,
            has_values,
        })
    }

    pub fn unchanged(&self, selection: &Selection) -> Option<()> {
        (self.files == Files::read(selection, self.modern, self.has_values)?).then_some(())
    }
}
