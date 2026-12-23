//! The digest comes from release metadata, never from the download.
//! Drop each response and its unnamed file before retrying a failed read.
use super::{Error, Result, check, release::Asset};
use crate::saved::Directory;
use reqwest::{
    Client, Response, Url,
    header::{ACCEPT_ENCODING, CONTENT_LENGTH, LOCATION},
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    future::Future,
    io::{Seek, Write},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const LIMIT: u64 = 512 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(30);
const TOTAL: Duration = Duration::from_secs(600);
const OFFICIAL: &str = "Refusing nonofficial or non-HTTPS download; installation unchanged.";
const INTERRUPTED: &str = "Release download interrupted; installation unchanged. Retry the update.";

struct Budget<'a> {
    signal: &'a AtomicUsize,
    end: Instant,
}

impl Budget<'_> {
    async fn wait<T>(&self, task: impl Future<Output = T>) -> Result<T> {
        let mut task = std::pin::pin!(task);
        let end = self.end.min(Instant::now() + IDLE);
        loop {
            check(self.signal)?;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::from(
                    "Release download timed out; installation unchanged.",
                ));
            }
            if let Ok(value) =
                tokio::time::timeout(left.min(Duration::from_millis(80)), &mut task).await
            {
                check(self.signal)?;
                return Ok(value);
            }
        }
    }
}

fn official(url: Url) -> Result<Url> {
    if url.scheme() != "https"
        || !matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "api.github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
    {
        return Err(OFFICIAL.into());
    }
    Ok(url)
}

fn length(raw: Option<&[u8]>) -> Result<Option<u64>> {
    let Some(value) = raw else { return Ok(None) };
    if value.is_empty() || value.len() > 12 || !value.iter().all(u8::is_ascii_digit) {
        return Err("Malformed release download length; installation unchanged.".into());
    }
    let n = value
        .iter()
        .fold(0_u64, |n, d| n * 10 + u64::from(d - b'0'));
    if n > LIMIT {
        return Err("Release download exceeds its size budget; installation unchanged.".into());
    }
    Ok(Some(n))
}

async fn response(client: &Client, mut url: Url, budget: &Budget<'_>) -> Result<Response> {
    for hop in 0..=5 {
        let reply=budget.wait(client.get(url.clone()).header(ACCEPT_ENCODING,"identity").send()).await?
       .map_err(|_|Error::retry("Network unavailable or interrupted; installation unchanged. Retry when connectivity returns."))?;
        let code = reply.status().as_u16();
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            let location = reply
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty());
            let Some(next) = location.filter(|_| hop < 5) else {
                break;
            };
            url = official(url.join(next).map_err(|_| Error::from(OFFICIAL))?)?;
            continue;
        }
        if !reply.status().is_success() {
            let message = format!("Release download failed ({code}); installation unchanged.");
            return Err(if matches!(code, 502..=504) {
                Error::retry(message)
            } else {
                Error::from(message)
            });
        }
        return Ok(reply);
    }
    Err("Release redirect budget exceeded; installation unchanged.".into())
}

/// An attempt only owns an inode. An interrupted download cannot be
/// mistaken for a release on disk or overwrite the next attempt.
pub(super) fn partial(dir: &Directory) -> Result<File> {
    let name = c"release.tar.gz";
    let file = dir.file(name, libc::O_CREAT | libc::O_EXCL | libc::O_RDWR)?;
    if !dir.names(name, &file.metadata()?) {
        return Err("Release staging file changed.".into());
    }
    dir.unlink(name);
    if dir.names(name, &file.metadata()?) {
        return Err("Could not retire release staging name.".into());
    }
    Ok(file)
}

struct Payload {
    file: File,
    hash: Sha256,
    length: Option<u64>,
    size: u64,
}

impl Payload {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.size += bytes.len() as u64;
        if self.size > LIMIT || self.length.is_some_and(|n| self.size > n) {
            return Err("Release download exceeds its size budget or declared length; installation unchanged.".into());
        }
        self.hash.update(bytes);
        self.file.write_all(bytes)?;
        Ok(())
    }
    fn finish(mut self, sha256: &str) -> Result<File> {
        if self.length.is_some_and(|n| n != self.size) {
            return Err(Error::retry(
                "Release download is incomplete; installation unchanged.",
            ));
        }
        if format!("{:x}", hack_runtime_core::Hex(self.hash.finalize())) != sha256 {
            return Err("Release checksum mismatch; installation unchanged.".into());
        }
        self.file.sync_all()?;
        self.file.rewind()?;
        Ok(self.file)
    }
}

async fn attempt(
    client: &Client,
    url: Url,
    sha256: &str,
    dir: &Directory,
    budget: &Budget<'_>,
) -> Result<File> {
    let mut reply = response(client, url, budget).await?;
    let length = length(reply.headers().get(CONTENT_LENGTH).map(|h| h.as_bytes()))?;
    let mut body = Payload {
        file: partial(dir)?,
        hash: Sha256::new(),
        length,
        size: 0,
    };
    while let Some(chunk) = budget
        .wait(reply.chunk())
        .await?
        .map_err(|_| Error::retry(INTERRUPTED))?
    {
        body.write(&chunk)?;
    }
    body.finish(sha256)
}

pub(super) fn download(asset: &Asset, root: &Directory, signal: &AtomicUsize) -> Result<File> {
    let sha256 = asset.digest()?;
    let url = official(Url::parse(&asset.url).map_err(|_| Error::from(OFFICIAL))?)?;
    let budget = Budget {
        signal,
        end: Instant::now() + TOTAL,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = rt.block_on(async {
        let client = Client::builder()
            .https_only(true)
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("hack-cli")
            .build()
            .map_err(|_| Error::from(INTERRUPTED))?;
        for delay in [50, 100] {
            match attempt(&client, url.clone(), sha256, root, &budget).await {
                Err(e) if e.retry => {
                    budget
                        .wait(tokio::time::sleep(Duration::from_millis(delay)))
                        .await?
                }
                result => return result,
            }
        }
        attempt(&client, url, sha256, root, &budget).await
    });
    rt.shutdown_timeout(Duration::from_secs(2));
    result
}

#[cfg(test)]
mod tests {
    use super::super::Temp;
    use super::*;
    #[test]
    fn one_origin_policy_applies_to_every_redirect_and_size() {
        for uri in [
            "http://github.com/file",
            "https://github.com:10443/file",
            "https://github.com.evil.invalid/x",
            "https://github.com@objects.githubusercontent.com/x",
            "https://github.com/file#anchor",
        ] {
            assert!(official(Url::parse(uri).unwrap()).is_err());
        }
        for host in [
            "github.com",
            "api.github.com",
            "release-assets.githubusercontent.com",
            "objects.githubusercontent.com",
        ] {
            assert!(official(Url::parse(&format!("https://{host}/asset?x=1")).unwrap()).is_ok());
        }
        assert_eq!(length(None).unwrap(), None);
        assert_eq!(length(Some(b"42")).unwrap(), Some(42));
        for invalid in ["", "2x", "100,100", "536870913"] {
            assert!(length(Some(invalid.as_bytes())).is_err())
        }
    }

    #[test]
    fn only_incomplete_reads_retry_and_an_old_partial_is_never_reused() {
        let temp = Temp::new().unwrap();
        let make = || Payload {
            file: partial(&temp.0).unwrap(),
            hash: Sha256::new(),
            length: Some(4),
            size: 0,
        };
        let mut first = make();
        first.write(b"ab").unwrap();
        assert!(first.finish("unused").unwrap_err().retry);
        let mut second = make();
        second.write(b"abcd").unwrap();
        let bad = second.finish("wrong").unwrap_err();
        assert!(!bad.retry);
        assert!(bad.message.contains("checksum mismatch"));
        let mut extra = make();
        assert!(extra.write(b"abcde").is_err());
        assert!(temp.0.path().read_dir().unwrap().next().is_none());
    }
}
