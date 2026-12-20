use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub const NAME: &str = "eirene-skills";
pub const ID: &str = "eirene-skills@eirene-bundled";
pub const DESCRIPTION: &str =
    "Bundled skills for documents, design, frontend, testing, MCP and skill authoring";

const FILES: &[(&str, &[u8], bool)] = include!(concat!(env!("OUT_DIR"), "/bundled_skills.rs"));

pub fn matches(source: &str) -> bool {
    matches!(source, NAME | ID)
}

pub fn stage(directory: &Path) -> io::Result<(PathBuf, Value, String)> {
    let root = directory.join("bundled");
    let mut skills = Vec::new();
    for (relative, bytes, _executable) in FILES {
        let relative = Path::new(relative);
        let file = root.join(relative);
        fs::create_dir_all(file.parent().expect("bundle file has a parent"))?;
        fs::write(&file, bytes)?;
        #[cfg(unix)]
        if *_executable {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
        }
        if relative.starts_with("skills")
            && relative.file_name().is_some_and(|name| name == "SKILL.md")
        {
            skills.push(relative);
        }
    }
    Ok((root, json!({"name":NAME,"skills":skills}), ID.into()))
}
