//! External listeners stay outside the lifecycle ownership record. Only
//! service names already proved live by the selected controller skip a probe.
use super::*;
use crate::compose::lifecycle::hooks::journal::Journal;
use std::{
    collections::BTreeSet,
    net::{Ipv4Addr, TcpListener},
};

fn display(ports: &[u64]) -> String {
    ports
        .iter()
        .map(|p| format!(":{p}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn inspect(step: &CommandSpec) -> Result<Option<String>, String> {
    let Some(policy) = &step.singleton else {
        return Ok(None);
    };
    let ports = policy
        .ports
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut used = vec![];
    for &port in &ports {
        let value = u16::try_from(port)
            .map_err(|_| format!("Failed to inspect singleton port :{port}: invalid port"))?;
        match TcpListener::bind((Ipv4Addr::LOCALHOST, value)) {
            Ok(listener) => drop(listener),
            Err(err) if err.kind() == io::ErrorKind::AddrInUse => used.push(port),
            Err(err) => return Err(format!("Failed to inspect singleton port :{port}: {err}")),
        }
    }
    if used.is_empty() {
        return Ok(None);
    }
    let name = &step.service;
    let occupied = display(&used);
    if ports != used {
        let expected = display(&ports);
        return Err(format!(
            r#"Lifecycle process "{name}" expected singleton ports {expected}, but only {occupied} already have listeners. Resolve the partial conflict before retrying."#
        ));
    }
    if policy.on_conflict.as_deref() == Some("adopt") {
        return Ok(Some(format!(
            r#"Lifecycle process "{name}" adopted existing listeners on {occupied}. Hack will leave them running on down."#
        )));
    }
    Err(format!(
        r#"Lifecycle process "{name}" cannot start because singleton ports {occupied} already have listeners. Stop the existing process or set lifecycle.singleton.onConflict to "adopt"."#
    ))
}

impl Lease<'_> {
    pub(super) fn external(
        &self,
        scope: &ProcessContext,
        step: &CommandSpec,
    ) -> Result<bool, Error> {
        if step.singleton.is_none() {
            return Ok(false);
        }
        if self.recorded(&step.service) {
            return Ok(false);
        }
        self.check()?;
        let Some(message) = inspect(step).map_err(|s| Error::Reported("E_LIFECYCLE_FAILED", s))?
        else {
            return Ok(false);
        };
        self.check()?;
        Journal::for_project(&scope.checkout.dir, scope.project, &step.service)
            .append("meta", &format!("[adopt] {message}"));
        if !scope.quiet {
            output::diagnostic(&message);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn singleton_decision_is_all_or_nothing_and_never_contacts_a_listener() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let free = other.local_addr().unwrap().port();
        drop(other);
        let config = json!({"lifecycle":{"processes":[
            {"name":"busy","command":"false","singleton":{"ports":[port,port]}},
            {"name":"partial","command":"false","singleton":{"ports":[free,port],"onConflict":"adopt"}},
            {"name":"external","command":"false","singleton":{"ports":[port],"onConflict":"adopt"}},
            {"name":"free","command":"false","singleton":{"ports":[free],"onConflict":"adopt"}},
            {"name":"invalid","command":"false","singleton":{"ports":[70000]}}
        ]}});
        let steps = definition::Definition::read(&config).processes;
        assert!(inspect(&steps[0]).unwrap_err().contains("cannot start"));
        assert!(inspect(&steps[1]).unwrap_err().contains("partial conflict"));
        assert!(
            inspect(&steps[2])
                .unwrap()
                .unwrap()
                .contains("leave them running")
        );
        assert_eq!(inspect(&steps[3]).unwrap(), None);
        assert!(inspect(&steps[4]).unwrap_err().contains(":70000"));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}
