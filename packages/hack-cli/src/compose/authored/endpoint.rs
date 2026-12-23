//! The compiler selects the endpoint and validates shared service networks.
//! The consumer determines which address space can use that selection.
use hack_config_compiler::{
    endpoint::{
        EndpointProtocol as Protocol, EndpointReference as Reference, EndpointTarget as Target,
    },
    environment::EnvironmentBinding as Binding,
};

#[derive(Clone, Copy)]
pub(super) enum Consumer {
    Service,
    ComposeHook,
    #[cfg(direct_authored)]
    DirectHook,
}

pub(super) fn url(binding: &Binding, consumer: Consumer) -> Result<String, &'static str> {
    let Binding::Endpoint { reference, target } = binding else {
        return Err("E_COMPOSE_ENDPOINT");
    };
    let (name, protocol, port): (&str, _, _) = match (reference, target) {
        #[cfg(direct_authored)]
        (
            Reference::HostBinding { .. },
            Target::Host {
                context: hack_config_compiler::endpoint::EndpointContext::Host,
                port,
                protocol,
            },
        ) if matches!(consumer, Consumer::DirectHook) => ("127.0.0.1", protocol, port),
        (
            Reference::HostBinding { .. },
            Target::External {
                hostname,
                protocol,
                port,
            },
        ) => (hostname, protocol, port),
        (
            Reference::Service { .. },
            Target::Service {
                name,
                protocol,
                port,
            },
        ) if matches!(consumer, Consumer::Service) => (name, protocol, port),
        (_, Target::Host { .. } | Target::Route { .. }) => return Err("E_COMPOSE_ENDPOINT_OWNER"),
        _ => return Err("E_COMPOSE_ENDPOINT"),
    };
    let scheme = match protocol {
        Protocol::Tcp => return Err("E_COMPOSE_ENDPOINT_PROTOCOL"),
        Protocol::Http => "http",
        Protocol::Https => "https",
    };
    Ok(format!("{scheme}://{name}:{port}"))
}
