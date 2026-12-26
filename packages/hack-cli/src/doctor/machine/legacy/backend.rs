use super::*;
use hack_runtime_core::provider::image_platform::ImagePlatform;

fn rosetta() -> bool {
    let path = c"/Library/Apple/usr/libexec/oah/RosettaLinux/rosetta";
    cfg!(all(target_os="macos",target_arch="aarch64"))
        && fs::symlink_metadata(path.to_str().expect("ASCII path")).is_ok_and(|m|m.is_file())
        // SAFETY: a constant NUL-terminated path, valid throughout the call.
        && unsafe{libc::access(path.as_ptr(),libc::X_OK)==0}
}

impl Check<'_> {
    pub(super) fn backend(&self, audit: &mut Audit) {
        let start = Instant::now();
        let info = &self.info;
        let build = if info.builds {
            "a Compose build field other than context, dockerfile, target and args, or image together with build"
        } else {
            "a Compose build outside the basic context, dockerfile and target form"
        };
        let mut features = vec![];
        let mut phrases = vec![];
        for (present, code, phrase) in [
            (
                info.external,
                "external_network",
                "an external Compose network",
            ),
            (
                info.duplicate,
                "duplicate_hack_network",
                "multiple logical aliases of one Hack shared network",
            ),
            (info.volume, "external_volume", "an external Compose volume"),
            (info.unsupported, "unsupported_build", build),
            (
                info.foreign,
                "foreign_platform",
                match info.guest.platform {
                    ImagePlatform::LinuxArm64 => "a service platform other than linux/arm64",
                    ImagePlatform::LinuxAmd64 => "a service platform other than linux/amd64",
                },
            ),
        ] {
            if present {
                features.push(code);
                phrases.push(phrase);
            }
        }
        let mut report = json!({"features":features});
        let launcher = &self.launcher;
        let root = &self.selector;
        let compose = format!("HACK_RUNTIME_BACKEND=compose {launcher} up --path {root}");
        let advice = if info.disabled_build {
            report["nativeUpRefusals"] = json!(["basic_build"]);
            format!(
                "Unset HACK_NATIVE_BUILDS (it is 0) to build it in the native runtime, or preview the authored native conversion with `{launcher} config import --dry-run --path {root}`"
            )
        } else {
            String::new()
        };
        let (status, detail) = if let Some((last, rest)) = phrases.split_last() {
            let uses = if rest.is_empty() {
                last.to_string()
            } else {
                format!("{} and {last}", rest.join(", "))
            };
            let mut msg = format!(
                "This project uses {uses}, so native up refuses it and the project runs on the Compose backend. To run it there: {compose}."
            );
            if info.external {
                msg.push_str(" An external network can stay on native instead: list it by name in `isolatedNetworks` of the `HACK_NATIVE_ADAPTATION` selection, and native start replaces it with an owned isolated network that does not join the external one.");
            }
            if info.disabled_build {
                msg.push_str(&format!(
                    " Its basic Compose build is also refused by native image-project up. {advice}."
                ));
            }
            ("warn", msg)
        } else if info.disabled_build {
            (
                "warn",
                format!(
                    "No Compose-only features found, but native image-project up refuses this project's basic Compose build while HACK_NATIVE_BUILDS=0 turns native builds off. {advice}, or run it on the Compose backend: {compose}."
                ),
            )
        } else {
            ("ok","No Compose-only features found; native up still reviews the rest of the configuration when it starts.".into())
        };
        audit.record("compose backend features", start, status, detail)["composeBackend"] = report;
    }

    pub(super) fn emulation(&self, audit: &mut Audit) {
        let start = Instant::now();
        let amd64 = self.info.amd64;
        let preferred = self.info.prefer_native;
        let total = amd64 + preferred;
        let rosetta = rosetta();
        let (status, msg) = if total == 0 {
            (
                "ok",
                "No service opts in to amd64 (x86_64) emulation; native services run Linux arm64."
                    .into(),
            )
        } else {
            let services = if total == 1 {
                "1 service opts".into()
            } else {
                format!("{total} services opt")
            };
            let scope = format!(
                "{services} in to amd64 (x86_64) emulation ({amd64} always, {preferred} only when the image has no arm64 variant)"
            );
            (
                "warn",
                if rosetta {
                    format!(
                        "{scope}. They run under Rosetta 2 in the native VM, which is slower and can differ from arm64 builds; prefer images that publish an arm64 variant."
                    )
                } else {
                    format!(
                        "{scope}, but Rosetta 2 is not installed, so native up refuses them. Install it with `softwareupdate --install-rosetta` on an Apple silicon Mac, or remove the amd64Emulation selection to use arm64 images."
                    )
                },
            )
        };
        audit.record("amd64 emulation", start, status, msg)["amd64Emulation"] =
            json!({"amd64":amd64,"preferNative":preferred,"hostRosetta":rosetta});
    }

    pub(in crate::doctor::machine) fn builder(&self, audit: &mut Audit, builder: Option<&Builder>) {
        let start = Instant::now();
        let n = self.info.build_services;
        let scope = if n == 1 {
            "1 service builds an image".into()
        } else {
            format!("{n} services build an image")
        };
        let setup = format!("{} native setup --accept-downloads", self.launcher);
        let (status,state,detail)=match builder.map(|b|b.state.as_str()){
            _ if n==0=>("ok","not_checked","No service builds an image, so this project does not need the native image builder.".into()),
            _ if !self.info.builds=>("ok","not_checked",format!("{scope}, but HACK_NATIVE_BUILDS=0 turns native builds off, so this project does not need the native image builder.")),
            Some("prepared")=>("ok","prepared",format!("{scope}; the image builder is installed in this native home.")),
            Some("not_prepared")=>("warn","not_prepared",format!("{scope}, but the image builder is not installed in this native home, so native up cannot build {}. Run {setup} to add it; offline, add --builder <pinned builder file> to the offline setup inputs.",if n==1{"it"}else{"them"})),
            Some("changed")=>{
                let remove=match builder.and_then(|b|b.paths.as_ref()){
                    Some((dir,record))=>format!("Remove {dir} and {record} from the native home"),
                    None=>"Remove the image builder's directory and record from .hack-local/providers in the native home".into()
                };
                ("warn","changed",format!("{scope}, but the image builder in this native home does not match the pinned release, so native up refuses to build with it. {remove}, then run {setup}."))
            },
            _=>("warn","unknown",format!("{scope}, but the native runtime did not report its image builder, so it could not be checked."))
        };
        audit.record("native image builder", start, status, detail)["nativeBuilder"] =
            json!({"buildServices":n,"builder":state});
    }
}
