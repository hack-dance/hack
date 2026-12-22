//! A generation covers only the documented Hack configuration inputs.
//! Hash the bytes that supply the observation, including presence and size.
use super::{
    inspection::{
        Failure::{Defer, Target as Refuse},
        Read,
    },
    owner,
};
use crate::{compose::Compose, project::Project, settings};
use hack_runtime_core::Hex;
use saphyr_parser::{Event, Parser, ScalarStyle};
use serde::Serialize;
use serde_json::Value;
use serde_yaml_ng::Value as Yaml;
use sha2::{Digest, Sha256};
use std::{io, path::Path};

const LIMIT: usize = 4 * 1024 * 1024;
const INPUTS: [&str; 3] = ["hack.config.json", "hack.toml", "docker-compose.yml"];

#[derive(Serialize)]
struct Input {
    file: &'static str,
    present: bool,
}

#[derive(Serialize)]
pub(in crate::project) struct Generation {
    pub id: String,
    scope: &'static str,
    inputs: Vec<Input>,
}

pub(super) struct Documents {
    pub generation: Generation,
    bytes: [Option<Vec<u8>>; 3],
}

fn bounded(path: &Path) -> Read<Option<Vec<u8>>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() && m.len() > LIMIT as u64 => {
            return Err(Refuse("generation_input_too_large"));
        }
        Ok(m) if !m.is_file() => return Err(Defer),
        Err(_) => return Err(Defer),
        _ => (),
    }
    settings::read_regular(path, LIMIT)
        .map(Some)
        .map_err(|_| Defer)
}

// The two YAML readers disagree on some plain scalars. In particular
// 001 is a number for the original reader, 0b10 is text and 1e999 is
// non-finite. Never accept a pin for the other interpretation. Quoting
// these spellings makes them ordinary strings in both readers.
fn compatible(text: &str) -> bool {
    Parser::new_from_str(text).all(|event| match event {
        Ok((Event::Scalar(raw, ScalarStyle::Plain, 0, None), _)) => {
            let unsigned = raw.strip_prefix(['+', '-']).unwrap_or(&raw);
            !unsigned.starts_with("0b")
                && !unsigned
                    .strip_prefix('0')
                    .is_some_and(|tail| tail.as_bytes().first().is_some_and(u8::is_ascii_digit))
                && !raw.parse::<f64>().is_ok_and(|v| !v.is_finite())
        }
        Ok((Event::Scalar(_, _, 0, None), _)) => true,
        Ok((Event::Alias(_), _)) | Err(_) => false,
        _ => true,
    })
}

impl Documents {
    pub fn read(project: &Project) -> Read<Self> {
        let mut hash = Sha256::new();
        let mut inputs = Vec::with_capacity(INPUTS.len());
        let mut bytes: [Option<Vec<u8>>; 3] = Default::default();
        for (file, slot) in INPUTS.into_iter().zip(&mut bytes) {
            let raw = bounded(&project.dir.join(file))?;
            hash.update(file);
            hash.update(b"\n");
            inputs.push(Input {
                file,
                present: raw.is_some(),
            });
            if let Some(data) = &raw {
                hash.update(format!("1\n{}\n", data.len()));
                hash.update(data);
            } else {
                hash.update(b"0\n");
            }
            *slot = raw;
        }
        let id = format!("cfg-v0:{:x}", Hex(&hash.finalize()[..16]));
        let generation = Generation {
            id,
            scope: "hack_config",
            inputs,
        };
        Ok(Self { generation, bytes })
    }

    pub fn parse(&self, project: &Project) -> Read<(Compose, Yaml)> {
        let [config, toml, compose] = &self.bytes;
        if toml.is_some() && config.is_none() {
            return Err(Defer);
        }
        let config: Value = match config {
            Some(bytes) => serde_json::from_slice(bytes).map_err(|_| Defer)?,
            None => Value::Object(Default::default()),
        };
        if config.get("schema_version").is_some() {
            return Err(Defer);
        }
        owner::Owner::checked(&config)?;
        let raw = std::str::from_utf8(compose.as_deref().ok_or(Defer)?).map_err(|_| Defer)?;
        if !crate::inputs::ordinary_yaml(raw) || !compatible(raw) {
            return Err(Defer);
        }
        let yaml: Yaml = serde_yaml_ng::from_str(raw).map_err(|_| Defer)?;
        if !yaml.is_mapping()
            || yaml
                .get("services")
                .is_some_and(|v| !v.is_mapping() && !v.is_null())
        {
            return Err(Refuse("compose_parse_failed"));
        }
        let parsed = Compose::from_document(project, config, &yaml).ok_or(Defer)?;
        Ok((parsed, yaml))
    }
}
