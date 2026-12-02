//! macOS Docker engine discovery and the two Developer ID identities used by Doctor.
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Engine {
    OrbStack,
    DockerDesktop,
    Colima,
}

impl Engine {
    pub const ALL: [Self; 3] = [Self::OrbStack, Self::DockerDesktop, Self::Colima];

    pub fn name(self) -> &'static str {
        match self {
            Self::OrbStack => "OrbStack",
            Self::DockerDesktop => "Docker Desktop",
            Self::Colima => "Colima",
        }
    }

    pub fn guide(self) -> &'static str {
        match self {
            Self::OrbStack => "https://docs.orbstack.dev/quick-start",
            Self::DockerDesktop => "https://docs.docker.com/desktop/setup/install/mac-install/",
            Self::Colima => "https://github.com/abiosoft/colima#installation",
        }
    }

    pub(crate) fn app(self) -> Option<&'static str> {
        match self {
            Self::OrbStack => Some("OrbStack.app"),
            Self::DockerDesktop => Some("Docker.app"),
            Self::Colima => None,
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn signing(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::OrbStack => Some(("HUAQ24HBR6", "dev.kdrag0n.MacVirt")),
            Self::DockerDesktop => Some(("9BNSXJN65R", "com.docker.docker")),
            Self::Colima => None,
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn cli(self) -> Option<&'static str> {
        match self {
            Self::OrbStack => Some("Contents/MacOS/xbin/docker"),
            Self::DockerDesktop => Some("Contents/Resources/bin/docker"),
            Self::Colima => None,
        }
    }

    /// Opening an engine is a user action. Verify and open one filesystem object:
    /// a replacement under the group-writable Applications directory cannot redirect it.
    pub fn open(self) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let bundle = Path::new("/Applications")
                .join(self.app().ok_or("Use colima start in a terminal.")?);
            crate::signed_docker::open_installed_app(self, &bundle)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("Opening a Docker app bundle requires macOS.".into())
        }
    }
}

pub(crate) fn installed(applications: &Path, path: &std::ffi::OsStr) -> Vec<Engine> {
    Engine::ALL
        .into_iter()
        .filter(|engine| match engine.app() {
            Some(name) => applications.join(name).is_dir(),
            None => std::env::split_paths(path)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("colima"))
                .any(|cli| {
                    use std::os::unix::fs::PermissionsExt;
                    cli.metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_engines_come_from_app_bundles_and_executable_colima() {
        let root = std::env::temp_dir().join(format!("hack-engine-fixture-{}", std::process::id()));
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let detect = || installed(&root, bin.as_os_str());
        assert!(detect().is_empty());
        for engine in [Engine::OrbStack, Engine::DockerDesktop] {
            std::fs::create_dir(root.join(engine.app().unwrap())).unwrap();
            assert!(detect().contains(&engine));
        }
        std::fs::write(bin.join("colima"), "not executable").unwrap();
        assert!(!detect().contains(&Engine::Colima));
        crate::test_support::script(&bin.join("colima"), "fixture");
        assert_eq!(detect(), Engine::ALL);
        std::fs::remove_dir_all(root).unwrap();
    }
}
