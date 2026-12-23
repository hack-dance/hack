//! Shared policy for the managed Git ignore block and Compose build warnings.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rules {
    pub generated_state_dirs: Vec<String>,
    pub hack_dir_ignore: Vec<String>,
    pub env_key: String,
    pub private_staging_dir: String,
}

pub fn load() -> Rules {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../src/project-private-files.json"
    )))
    .expect("project ignore rules")
}
