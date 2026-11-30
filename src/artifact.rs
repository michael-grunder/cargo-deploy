use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Result, ensure};
use cargo_metadata::Message;

pub struct ParsedMessage {
    pub diagnostics: String,
    pub compiled: Option<String>,
}

pub fn parse(
    line: &str,
    manifest: &Path,
    bins: &[String],
    artifacts: &mut BTreeMap<String, PathBuf>,
) -> Result<ParsedMessage> {
    let mut diagnostics = String::new();
    let mut compiled = None;
    for message in Message::parse_stream(line.as_bytes()) {
        match message? {
            Message::CompilerArtifact(artifact) => {
                if !artifact.fresh {
                    compiled = Some(artifact.target.name.clone());
                }
                if artifact.manifest_path.as_std_path() == manifest
                    && artifact.target.is_bin()
                    && !artifact.profile.test
                    && bins.contains(&artifact.target.name)
                    && let Some(executable) = artifact.executable
                {
                    ensure!(
                        executable.is_absolute(),
                        "Cargo returned a relative artifact path: {executable}"
                    );
                    artifacts.insert(
                        artifact.target.name,
                        executable.into_std_path_buf(),
                    );
                }
            }
            Message::CompilerMessage(message) => {
                if let Some(rendered) = message.message.rendered {
                    diagnostics.push_str(&rendered);
                }
            }
            Message::TextLine(line) => {
                diagnostics.push_str(&line);
                diagnostics.push('\n');
            }
            Message::BuildFinished(finished) => ensure!(
                finished.success,
                "Cargo reported an unsuccessful build"
            ),
            // cargo_metadata may add new Cargo message types independently.
            _ => {}
        }
    }
    Ok(ParsedMessage {
        diagnostics,
        compiled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn collects_only_selected_package_executables() {
        let mut message = json!({"reason":"compiler-artifact", "package_id":"path+file:///work#app@1.0.0", "manifest_path":"/work/Cargo.toml", "target":{"kind":["bin"], "crate_types":["bin"], "name":"app", "src_path":"/work/src/main.rs", "edition":"2024", "doc":true,"doctest":false,"test":true}, "profile":{"opt_level":"3","debuginfo":0,"debug_assertions":false,"overflow_checks":false,"test":false}, "features":[],"filenames":["/unusual/artifact"],"executable":"/unusual/artifact","fresh":true});
        let mut artifacts = BTreeMap::new();
        parse(
            &message.to_string(),
            Path::new("/work/Cargo.toml"),
            &["app".into()],
            &mut artifacts,
        )
        .unwrap();
        assert_eq!(artifacts["app"], Path::new("/unusual/artifact"));
        artifacts.clear();
        message["manifest_path"] = json!("/dependency/Cargo.toml");
        parse(
            &message.to_string(),
            Path::new("/work/Cargo.toml"),
            &["app".into()],
            &mut artifacts,
        )
        .unwrap();
        assert!(artifacts.is_empty());
        message["manifest_path"] = json!("/work/Cargo.toml");
        message["profile"]["test"] = json!(true);
        parse(
            &message.to_string(),
            Path::new("/work/Cargo.toml"),
            &["app".into()],
            &mut artifacts,
        )
        .unwrap();
        assert!(artifacts.is_empty());
    }
}
