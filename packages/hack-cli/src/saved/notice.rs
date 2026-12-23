//! Advisory handover notice for log followers. It cannot select the new run.
use super::*;
use std::{
    ffi::CString,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) struct RestartNotice {
    dir: Directory,
    notice: Record,
}
impl RestartNotice {
    pub(crate) fn publish(
        home: &Path,
        root: &Path,
        branch: Option<&str>,
        remaining: Duration,
    ) -> Option<Self> {
        let held = Directory::hold(home, false)?;
        held.ensure_child(c"log-restart-notices").ok()?;
        let dir = Directory::hold(&home.join("log-restart-notices"), true)?;
        let key = Hex(Sha256::digest(serde_json::to_vec(&(root, branch)).ok()?));
        let name = CString::new(format!("{key:x}.json")).ok()?;
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis() as u64;
        let lifetime = remaining.as_millis().min(300000) as u64 + 30000;
        let bytes=serde_json::to_vec(&serde_json::json!({
            "version":1,"createdAt":created,"expiresAt":created+lifetime,"token":crate::process::uuid().ok()?,
        })).ok()?;
        // Competing restarts own their own notices. Never replace one.
        held.check()?;
        let notice = Record::create(&dir, &name, &bytes, 256)?;
        Some(Self { dir, notice })
    }
}
impl Drop for RestartNotice {
    fn drop(&mut self) {
        let _ = self.notice.retire(&self.dir);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_notice_is_scoped_and_only_its_publisher_can_retire_it() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(crate::process::uuid().unwrap());
        std::fs::create_dir(&dir).unwrap();
        let record =
            RestartNotice::publish(&dir, &dir, Some("demo"), Duration::from_secs(2)).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        assert!(log_restart_pending(&dir, &dir, Some("demo"), now));
        assert!(!log_restart_pending(&dir, &dir, None, now));
        assert!(!log_restart_pending(
            &dir,
            &dir,
            Some("demo"),
            now + 330_001
        ));
        assert!(RestartNotice::publish(&dir, &dir, Some("demo"), Duration::ZERO).is_none());
        let path = record.notice.path.clone();
        drop(record);
        assert!(!path.exists());
        let record = RestartNotice::publish(&dir, &dir, Some("demo"), Duration::ZERO).unwrap();
        std::fs::rename(&path, path.with_extension("old")).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        drop(record);
        assert_eq!(std::fs::read(path).unwrap(), b"replacement");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
