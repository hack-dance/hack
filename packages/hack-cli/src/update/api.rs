//! A lookup is one unauthenticated HTTPS request. A check never fetches
//! release assets, starts an engine, or follows a user-selected mirror.
use reqwest::{blocking::Client, header::ACCEPT};
use serde_json::Value;
use std::{io::Read, time::Duration};

const ROOT: &str = "https://api.github.com/repos/hack-dance/hack/releases";
const LIMIT: u64 = 16 * 1024 * 1024;
pub(super) const PAGE: usize = 100;

pub(super) enum Query<'a> {
    Latest,
    Next,
    Tag(&'a str),
}
impl Query<'_> {
    fn url(&self) -> String {
        match self {
            Self::Latest => format!("{ROOT}/latest"),
            Self::Next => format!("{ROOT}?per_page={PAGE}"),
            Self::Tag(tag) => {
                let mut url = url::Url::parse(ROOT).expect("static release URL");
                url.path_segments_mut()
                    .expect("absolute release URL")
                    .extend(["tags", tag]);
                url.to_string()
            }
        }
    }
}

#[derive(Debug)]
pub(super) enum Error {
    Network,
    Invalid,
    Http(u16, String),
}
impl Error {
    pub fn message(self) -> String {
        match self {
            Self::Network => {
                "Network unavailable; installation unchanged. Retry when connectivity returns."
                    .into()
            }
            Self::Invalid => "Invalid GitHub release response".into(),
            Self::Http(status, text) => format!("GitHub API error ({status}): {text}"),
        }
    }
}

pub(super) fn get(query: Query<'_>, timeout: Duration) -> Result<Value, Error> {
    let client = Client::builder()
        .https_only(true)
        .user_agent("hack-cli")
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(timeout)
        .build()
        .map_err(|_| Error::Network)?;
    let reply = client
        .get(query.url())
        .header(ACCEPT, "application/vnd.github+json")
        .send()
        .map_err(|_| Error::Network)?;
    let status = reply.status();
    let mut data = Vec::new();
    if reply.content_length().is_some_and(|n| n > LIMIT) {
        return Err(Error::Invalid);
    }
    reply
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| Error::Invalid)?;
    if data.len() as u64 > LIMIT {
        return Err(Error::Invalid);
    }
    if !status.is_success() {
        let reason = std::str::from_utf8(&data)
            .ok()
            .map(str::trim)
            .filter(|s| {
                !s.is_empty() && s.len() <= 4096 && !s.chars().any(|c| c.is_control() && c != '\n')
            })
            .unwrap_or_else(|| status.canonical_reason().unwrap_or("Request failed"));
        return Err(Error::Http(status.as_u16(), reason.into()));
    }
    serde_json::from_slice(&data).map_err(|_| Error::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_name_is_one_path_component() {
        assert_eq!(
            Query::Tag("v1/@../?urgent#x").url(),
            format!("{ROOT}/tags/v1%2F@..%2F%3Furgent%23x")
        );
        assert_eq!(Query::Next.url(), format!("{ROOT}?per_page=100"));
        assert_eq!(Query::Latest.url(), format!("{ROOT}/latest"));
    }
}
