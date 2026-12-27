//! Answer the sibling protocol probe without providing a compatibility CLI.
use crate::common::Fixture;

pub fn protocol(f: &Fixture) {
    f.script(
        "hack-config-compiler",
        &format!(
            "test \"$1\" = --protocol\nprintf '%s' '{}'",
            hack_config_compiler::protocol()
        ),
    );
}
