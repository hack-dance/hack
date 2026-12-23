//! Resolve the release before considering an installation. A plain check
//! may report an archive without a digest. Installation must have a digest.
use super::{
    VERSION,
    api::{self, Query},
};
use crate::settings;
use semver::Version;
use serde::Serialize;
use serde_json::Value;
use std::{cmp::Ordering, time::Duration};

#[derive(Clone, Copy, Serialize)]
pub(super) struct Target {
    platform: &'static str,
    arch: &'static str,
}
impl Target {
    pub(super) fn current() -> Option<Self> {
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            "linux" => "linux",
            _ => return None,
        };
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "x86_64" => "x86_64",
            _ => return None,
        };
        Some(Self { platform, arch })
    }
    fn archive(&self, version: &str) -> String {
        format!("hack-{version}-{}-{}.tar.gz", self.platform, self.arch)
    }
}

pub(super) struct Asset {
    pub name: String,
    pub url: String,
    pub version: String,
    pub sha256: Option<String>,
}
impl Asset {
    pub(super) fn digest(&self) -> Result<&str, String> {
        let version = &self.version;
        self.sha256.as_deref().ok_or_else(||format!("Release metadata has no SHA-256 digest for {}; installation unchanged. Retry later. To install it anyway, run the current hack-install.sh with HACK_INSTALL_VERSION={version} and HACK_INSTALL_SHA256 set to the archive's SHA-256 from a source you trust.",self.name))
    }
}

pub(super) struct Release {
    pub version: String,
    pub available: bool,
    pub asset: Option<Asset>,
}

fn core(raw: &str) -> Option<(u64, u64, u64)> {
    let s = settings::trim(raw);
    let v = Version::parse(s.strip_prefix('v').unwrap_or(s)).ok()?;
    Some((v.major, v.minor, v.patch))
}

fn version_order(current: &str, latest: &str, explicit: bool) -> Result<Ordering, String> {
    let (Some(a), Some(b)) = (core(current), core(latest)) else {
        return Err(format!(
            "Unable to compare versions (current={current}, latest={latest})"
        ));
    };
    let order = a.cmp(&b);
    if order == Ordering::Greater && explicit {
        return Err(format!(
            "Refusing to downgrade v{current} to v{latest} via `hack update`; installation unchanged. To install an older release, download and verify hack-install.sh with HACK_INSTALL_TAG=v{latest}."
        ));
    }
    Ok(order)
}

fn digest(raw: &str) -> bool {
    raw.strip_prefix("sha256:").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    })
}

fn select(
    data: &Value,
    target: Target,
    repair: bool,
    explicit: bool,
    current: &str,
) -> Result<Release, String> {
    let invalid = || api::Error::Invalid.message();
    let tag = data["tag_name"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .ok_or_else(invalid)?;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    if version.trim().is_empty() {
        return Err("Invalid release tag_name".into());
    }
    let mut found = None;
    let expected = target.archive(version);
    for asset in data["assets"].as_array().into_iter().flatten() {
        let (Some(name), Some(url)) = (
            asset["name"].as_str(),
            asset["browser_download_url"].as_str(),
        ) else {
            continue;
        };
        if name.is_empty() || url.is_empty() {
            continue;
        }
        if asset["digest"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && !digest(s))
        {
            return Err(invalid());
        }
        if name == expected && found.is_none() {
            found = Some(Asset {
                name: name.into(),
                version: version.into(),
                url: url.into(),
                sha256: asset["digest"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("sha256:"))
                    .map(str::to_owned),
            });
        }
    }
    let order = version_order(current, version, explicit || repair)?;
    let available = order == Ordering::Less;
    let selected = available || repair && order == Ordering::Equal;
    if selected && found.is_none() {
        return Err(format!(
            "Release assets incomplete; retry later (missing {}/{} for v{version}).",
            target.platform, target.arch
        ));
    }
    Ok(Release {
        version: version.into(),
        available,
        asset: if selected { found } else { None },
    })
}

pub(super) fn resolve(target: Target, tag: Option<&str>, repair: bool) -> Result<Release, String> {
    let explicit = tag.is_some();
    let tag = tag
        .map(settings::trim)
        .or_else(|| repair.then_some(VERSION))
        .unwrap_or("");
    let normalized;
    let query = if tag.is_empty() {
        Query::Latest
    } else {
        normalized = if tag.starts_with('v') {
            tag.to_owned()
        } else {
            format!("v{tag}")
        };
        Query::Tag(&normalized)
    };
    let data = api::get(query, Duration::from_secs(30)).map_err(api::Error::message)?;
    select(&data, target, repair, explicit, VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn validates_metadata_and_selects_an_exact_platform_before_advertising() {
        let target = Target {
            platform: "linux",
            arch: "arm64",
        };
        let mut data = json!({"tag_name":"v5.0.2","assets":[{"name":"hack-5.0.2-linux-arm64.tar.gz","browser_download_url":"https://example.invalid/archive"}]});
        let check = |d: &Value| select(d, target, false, false, "5.0.1");
        assert!(check(&data).unwrap().available);
        data["assets"][0]["digest"] = json!("sha256:ABCD");
        assert!(check(&data).is_err());
        data["assets"][0]["digest"] = json!(format!("sha256:{}", "f".repeat(64)));
        assert!(check(&data).is_ok());
        data["assets"][0]["name"] = json!("hack-5.0.2-linux-x86_64.tar.gz");
        assert!(check(&data).err().unwrap().contains("missing linux/arm64"));
    }
    #[test]
    fn refuses_explicit_downgrades_and_only_repairs_the_current_or_newer_release() {
        let target = Target::current().unwrap();
        let mut data = json!({"tag_name":"v5.0.1"});
        assert!(
            select(&data, target, false, false, "5.1.0")
                .unwrap()
                .asset
                .is_none()
        );
        for (repair, explicit) in [(true, false), (false, true)] {
            let error = select(&data, target, repair, explicit, "5.1.0")
                .err()
                .unwrap();
            assert!(error.contains("Refusing to downgrade"));
        }
        assert!(select(&data, target, true, false, "5.0.1").is_err());
        data["assets"] = json!([{"name":target.archive("5.0.1"),"browser_download_url":"https://example.invalid/x"}]);
        let r = select(&data, target, true, false, "5.0.1").unwrap();
        assert!(r.asset.is_some() && !r.available)
    }
}
