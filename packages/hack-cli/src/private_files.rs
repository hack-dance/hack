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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IgnoreFile {
    Project,
    SharedExclude,
}

/// A shared Git exclude file can contain blocks for multiple projects.
/// Only replace an uninterrupted pair of our markers. If there is none,
/// preserve the damaged text and append a block we can find next time.
pub(crate) fn merge_ignore_block(
    existing: Option<&str>,
    block: &str,
    file: IgnoreFile,
) -> Option<String> {
    let block = block.strip_suffix('\n').unwrap_or(block);
    let Some(text) = existing else {
        return Some(format!("{block}\n"));
    };
    let begin = block.lines().next()?;
    let end = block.lines().next_back()?;
    let mut offset = 0;
    let mut start = None;
    for line in text.split_inclusive('\n') {
        let marker = crate::settings::trim(line);
        if marker == begin {
            if file == IgnoreFile::Project && start.is_some() {
                return None;
            }
            start = Some(offset);
        } else if let Some(at) = start
            && marker == end
        {
            let tail = &text[offset + line.len()..];
            let mut next = format!("{}{block}\n{tail}", &text[..at]);
            if !next.ends_with('\n') {
                next.push('\n');
            }
            return Some(next);
        } else if file == IgnoreFile::SharedExclude
            && (marker.starts_with("# managed by hack ")
                || marker.starts_with("# end managed by hack"))
        {
            start = None;
        }
        offset += line.len();
    }
    if file == IgnoreFile::Project && start.is_some() {
        return None;
    }
    let mut next = text.to_owned();
    if !next.ends_with('\n') {
        next.push('\n');
    }
    if !crate::settings::trim(text).is_empty() {
        next.push('\n');
    }
    next.push_str(block);
    next.push('\n');
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::{IgnoreFile, merge_ignore_block};

    #[test]
    fn a_complete_block_is_stable_with_empty_text_extra_markers_or_no_final_newline() {
        let block = "begin\ncurrent\nend";
        for (text, expected) in [
            (None, "begin\ncurrent\nend\n"),
            (Some(""), "\nbegin\ncurrent\nend\n"),
            (Some("end"), "end\n\nbegin\ncurrent\nend\n"),
            (Some("begin\nold\nend"), "begin\ncurrent\nend\n"),
            (
                Some("begin\nend\nbegin\nold\nend"),
                "begin\ncurrent\nend\nbegin\nold\nend\n",
            ),
        ] {
            for input in [text, Some(expected)] {
                for file in [IgnoreFile::Project, IgnoreFile::SharedExclude] {
                    let result = merge_ignore_block(input, block, file);
                    assert_eq!(result.as_deref(), Some(expected), "{input:?}");
                }
            }
        }
    }
}
