//! Parse the same typed settings as config set. Other values may be a JSON
//! scalar, list or object, or a literal string.
use super::*;
use std::net::IpAddr;

pub(super) enum Invalid {
    Usage(String),
    Closed(&'static str),
    Transfer,
}

impl From<&'static str> for Invalid {
    fn from(message: &'static str) -> Self {
        Self::Usage(message.to_owned())
    }
}

pub(super) fn parse(key: &str, raw: &str, global: bool) -> Result<Item, Invalid> {
    let raw = settings::trim(raw);
    let mut value = serde_json::from_str::<Item>(raw).unwrap_or_else(|_| Item::Text(raw.into()));
    value.order_keys();
    let quoted = || serde_json::to_string(&value).unwrap_or_default();
    let text = match &value {
        Item::Text(s) => Some(settings::trim(s)),
        _ => None,
    };
    match key{
        "sessions.mux"=>{
            let mode=text.unwrap_or_default().to_lowercase();
            match mode.as_str(){
                "none"|"tmux"|"auto"=>Ok(Item::Text(mode)),
                "zellij"=>Err(Invalid::Closed("sessions.mux=zellij was removed in v5. Install tmux, then unset sessions.mux (and HACK_SESSIONS_MUX) or set it to tmux.")),
                _=>Err("sessions.mux must be auto, tmux, or none.".into()),
            }
        }
        "logging.enabled"|"proxy.bind_address"|"containers.host_ca_bundle" if !global=>Err(Invalid::Usage(format!("{key} is global-only. Re-run with --global."))),
        "logging.enabled"=>match &value{
            Item::Bool(_)=>Ok(value),
            Item::Text(s) if matches!(s.as_str(),"true"|"false")=>Ok(Item::Bool(s=="true")),
            _=>Err(Invalid::Usage(format!("logging.enabled must be true or false (got {}). Fix it with: hack config set --global logging.enabled false",quoted()))),
        },
        "default_domain" if !global=>Err("default_domain is global-only. Use --global for new projects, or --dev-host during this project's init.".into()),
        "default_domain"=>{
            let suffix=text.ok_or("default_domain must be a domain string")?.to_lowercase();
            if crate::config::domain(&suffix){Ok(Item::Text(suffix))}else{Err("default_domain must be a valid domain suffix, such as hack.local or hack.gy".into())}
        }
        "proxy.bind_address"=>{
            let address=text.ok_or("proxy.bind_address must be an IP address string")?;
            let address=address.strip_prefix('[').and_then(|s|s.strip_suffix(']')).unwrap_or(address);
            if address.contains('%'){return Err(Invalid::Transfer);}
            if address.parse::<IpAddr>().is_err(){return Err(Invalid::Usage(format!("proxy.bind_address must be an IP address such as 127.0.0.1, 0.0.0.0 or ::1 (got {})",quoted())));}
            Ok(Item::Text(address.to_ascii_lowercase()))
        }
        "containers.host_ca_bundle"=>{
            const BAD:&str="containers.host_ca_bundle must be off, auto or the path of a CA bundle file";
            if let Item::Bool(on)=&value{return Ok(Item::Text(if *on{"auto"}else{"off"}.into()));}
            let Some(path)=text else{return Err(Invalid::Usage(format!("{BAD} (got {}).",quoted())))};
            match path.to_lowercase().as_str(){
                "auto"|"off"=>return Ok(Item::Text(path.to_lowercase())),
                ""=>return Err(Invalid::Usage(format!("{BAD} (got an empty value)."))),
                _=>{},
            }
            let path=if path=="~"||path.starts_with("~/"){
                let home=PathBuf::from(settings::var("HOME").ok_or(Invalid::Transfer)?);
                if !home.is_absolute(){return Err(Invalid::Transfer);}
                home.join(path.strip_prefix("~/").unwrap_or(""))
            }else if path.starts_with('/'){PathBuf::from(path)}
            else{return Err(Invalid::Usage(format!("{BAD}; a path must be absolute or start with ~/ (got {}).",quoted())));};
            Ok(Item::Text(settings::absolute(&path).and_then(|p|p.into_os_string().into_string().ok()).ok_or(Invalid::Transfer)?))
        }
        _=>Ok(value),
    }
}
