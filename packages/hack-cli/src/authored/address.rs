//! An address is display metadata. A configuration edit cannot add a
//! hostname to the authenticated run or make its upstream port public.
use super::{Authored, Invocation, Path, Project, Receipt, Status, Value, config};
use crate::native::https::{self, Https};
use hack_runtime_core::project::RoutingPlan;
use std::sync::atomic::AtomicUsize;

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Address {
    service: String,
    url: String,
}

pub(crate) fn url(route: &RoutingPlan, port: u16, preferred: Option<&str>) -> Option<String> {
    let host = preferred
        .filter(|host| route.hostnames.iter().any(|published| published == host))
        .or_else(|| {
            route
                .hostnames
                .iter()
                .find(|h| !h.ends_with(".localhost"))
                .map(String::as_str)
        })
        .or_else(|| route.hostnames.first().map(String::as_str))?;
    Some(if port == 443 {
        format!("https://{host}")
    } else {
        format!("https://{host}:{port}")
    })
}

impl Address {
    /// The receipt validates at most one routed service. Unrouted runs
    /// need no configuration read. An unreadable project name permits
    /// only an explicit HTTPS selection, as in the authored launcher.
    pub(super) fn select(
        cmd: &Invocation,
        project: &Project,
        home: &Path,
        ready: &Receipt,
        signal: &AtomicUsize,
    ) -> Option<Option<Self>> {
        let Some((service, route)) = ready
            .resources()
            .values()
            .find_map(|resource| Some((&resource.key, resource.routing.as_ref()?)))
        else {
            return Some(None);
        };
        let authored = Authored::from_root(&project.root)?;
        let text = authored
            .text
            .strip_prefix('\u{feff}')
            .unwrap_or(&authored.text);
        let document = serde_json::from_str::<Value>(text).ok();
        let name = document.as_ref().and_then(|doc| doc.get("name")?.as_str());
        let Https::Port(port) = https::select(&project.root, name, || Some(home.to_owned()))?
        else {
            return Some(None);
        };
        let preferred = match document.as_ref() {
            Some(input) if route.hostnames.len() > 1 && input["oauth"]["enabled"] == true => {
                config::preferred_route_host(cmd, &project.root, input, signal)?
            }
            _ => None,
        };
        authored.unchanged().then_some(())?;
        Some(Some(Self {
            service: service.clone(),
            url: url(route, port, preferred.as_deref())?,
        }))
    }

    /// Attach only to the row already verified against the selected
    /// receipt. A changed machine setting suppresses this optional hint.
    pub(super) fn attach(self, status: &mut Status, current: Option<Self>) {
        if current.as_ref() == Some(&self)
            && let Some(item) = status
                .items
                .iter_mut()
                .find(|row| row.service == self.service)
        {
            item.address = Some(self.url);
        }
    }
}
