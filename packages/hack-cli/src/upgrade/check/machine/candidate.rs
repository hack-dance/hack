use super::{Context, Finding, Status};
pub(super) fn inspect(ctx: &Context<'_>) -> Option<Finding> {
    let (ok, text) = crate::installation::candidate::inspect(ctx.exe, ctx.signal)?;
    Some(Finding::new(
        "candidate-processes",
        if ok { Status::Info } else { Status::Warn },
        text,
    ))
}
