//! Skill files that become a user prompt.
//!
//! Files live in `$HARN_HOME/skills` and `<workspace>/.harn/skills`.
//! A later file with the same id replaces the earlier one.
//! The directory name and `SKILL.md` match without case.
//! The body stays on the server. Clients receive id and description only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::rules::{harn_home, workspace_root};

const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_SKILLS: usize = 64;

/// One skill. The body is expanded only when a client invokes the id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Skill {
    pub(crate) id: String,
    pub(crate) description: String,
    pub(crate) body: String,
}

/// Built-in skill bodies. Empty until a catalog is shipped.
pub(crate) const BUILTIN_SKILLS: &[Skill] = &[];

/// Built-ins, then the user directory, then the project directory.
pub(crate) fn load_skills() -> Vec<Skill> {
    load_skills_from(BUILTIN_SKILLS, &user_skills_dir(), &project_skills_dir())
}

/// Expand a skill into a submit prompt. `None` when the id is unknown.
pub(crate) fn skill_prompt(id: &str, args: &str) -> Option<String> {
    let skills = load_skills();
    let skill = skills.iter().find(|skill| skill.id == id)?;
    let body = skill.body.trim();
    let extra = args.trim();
    if extra.is_empty() {
        Some(body.to_string())
    } else {
        Some(format!("{body}\n\n{extra}"))
    }
}

fn load_skills_from(builtins: &[Skill], user_dir: &Path, project_dir: &Path) -> Vec<Skill> {
    let mut by_id = BTreeMap::new();
    for skill in builtins {
        if let Some(parsed) = accept_skill(&skill.id, &skill.description, &skill.body) {
            by_id.insert(parsed.id.clone(), parsed);
        }
    }
    load_skill_dir(&mut by_id, user_dir);
    if !project_dir.as_os_str().is_empty() {
        load_skill_dir(&mut by_id, project_dir);
    }
    by_id.into_values().collect()
}

fn user_skills_dir() -> PathBuf {
    harn_home().join("skills")
}

fn project_skills_dir() -> PathBuf {
    workspace_root().join(".harn").join("skills")
}

fn load_skill_dir(by_id: &mut BTreeMap<String, Skill>, dir: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        names.push(entry.file_name());
    }
    names.sort();
    for name in names {
        let Some(raw) = name.to_str() else {
            continue;
        };
        let id = raw.to_ascii_lowercase();
        if by_id.len() >= MAX_SKILLS && !by_id.contains_key(&id) {
            continue;
        }
        if !valid_skill_id(&id) {
            continue;
        }
        let child = dir.join(&name);
        let Ok(child_meta) = std::fs::symlink_metadata(&child) else {
            continue;
        };
        if child_meta.file_type().is_symlink() || !child_meta.file_type().is_dir() {
            continue;
        }
        let Some(file) = find_skill_file(&child) else {
            continue;
        };
        let Some(text) = read_skill_file(&file) else {
            continue;
        };
        let Some(parsed) = parse_skill_file(&id, &text) else {
            continue;
        };
        by_id.insert(parsed.id.clone(), parsed);
    }
}

/// `SKILL.md` in any case. An exact `SKILL.md` wins when both exist.
fn find_skill_file(dir: &Path) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return None;
    };
    let mut match_name = None;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(raw) = name.to_str() else {
            continue;
        };
        if raw == "SKILL.md" {
            return Some(dir.join(raw));
        }
        if raw.eq_ignore_ascii_case("skill.md") {
            match_name = Some(raw.to_string());
        }
    }
    match_name.map(|name| dir.join(name))
}

fn accept_skill(id: &str, description: &str, body: &str) -> Option<Skill> {
    let name = id.trim().to_ascii_lowercase();
    let text = body.trim();
    if !valid_skill_id(&name) || text.is_empty() || text.contains('\0') {
        return None;
    }
    Some(Skill {
        id: name,
        description: description.trim().to_string(),
        body: text.to_string(),
    })
}

fn valid_skill_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    let Some((last, middle)) = rest.split_last() else {
        return true;
    };
    if !(last.is_ascii_lowercase() || last.is_ascii_digit()) {
        return false;
    }
    middle
        .iter()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn read_skill_file(file: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(file).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    if meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(file).ok()
}

fn parse_skill_file(id: &str, text: &str) -> Option<Skill> {
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return accept_skill(id, "", text);
    };
    let rest = rest.trim_start_matches(['\r', '\n']);
    let Some(end) = rest.find("\n---") else {
        return accept_skill(id, "", text);
    };
    let front = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    accept_skill(id, &front_field(front, "description"), body)
}

fn front_field(block: &str, key: &str) -> String {
    let prefix = format!("{key}:");
    for line in block.lines() {
        let trimmed = line.trim();
        if trimmed.len() < prefix.len() {
            continue;
        }
        if !trimmed[..prefix.len()].eq_ignore_ascii_case(&prefix) {
            continue;
        }
        return trimmed[prefix.len()..].trim().to_string();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::{Skill, load_skills_from, valid_skill_id};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/harn-sandbox/skills")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn write_skill(dir: &Path, id: &str, text: &str) {
        let skill_dir = dir.join(id);
        fs::create_dir_all(&skill_dir).expect("skill dir");
        fs::write(skill_dir.join("SKILL.md"), text).expect("skill file");
    }

    #[test]
    fn user_skill_overrides_builtin_and_bad_file_is_dropped() {
        let user = scratch("user-override");
        write_skill(
            &user,
            "debug",
            "---\nname: debug\ndescription: Local debug\n---\nLook here.\n",
        );
        write_skill(&user, "notes", "   ");
        fs::write(user.join("Bad Name"), "").expect("bad name");
        let builtins = [
            Skill {
                id: "debug".into(),
                description: "Isolate bugs".into(),
                body: "Trace the bug.".into(),
            },
            Skill {
                id: "plan".into(),
                description: "Plan".into(),
                body: "Plan it.".into(),
            },
        ];
        let skills = load_skills_from(&builtins, &user, Path::new(""));
        assert_eq!(
            skills
                .iter()
                .map(|skill| skill.id.as_str())
                .collect::<Vec<_>>(),
            ["debug", "plan"]
        );
        assert_eq!(skills[0].description, "Local debug");
        assert_eq!(skills[0].body, "Look here.");
    }

    #[test]
    fn project_skill_replaces_user_skill_and_symlink_is_dropped() {
        let root = scratch("project-override");
        let user = root.join("home").join("skills");
        let project = root.join("work").join(".harn").join("skills");
        write_skill(&user, "debug", "User body.\n");
        write_skill(
            &project,
            "debug",
            "---\ndescription: Project debug\n---\nProject body.\n",
        );
        write_skill(&project, "plan", "Plan the work.\n");
        let outside = root.join("outside");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(outside.join("SKILL.md"), "Secret.\n").expect("secret");
        symlink(&outside, project.join("secret")).expect("dir symlink");
        let linked = project.join("notes");
        fs::create_dir_all(&linked).expect("notes");
        symlink(outside.join("SKILL.md"), linked.join("SKILL.md")).expect("file symlink");
        let skills = load_skills_from(&[], &user, &project);
        assert_eq!(
            skills
                .iter()
                .map(|skill| skill.id.as_str())
                .collect::<Vec<_>>(),
            ["debug", "plan"]
        );
        assert_eq!(skills[0].description, "Project debug");
        assert_eq!(skills[0].body, "Project body.");
        assert!(!skills.iter().any(|skill| skill.body.contains("Secret")));
    }

    #[test]
    fn skill_directory_and_file_name_match_without_case() {
        let project = scratch("case").join("skills");
        let dir = project.join("STORY");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("SKILL.MD"), "Tell a story like a pirate\n").expect("file");
        let skills = load_skills_from(&[], Path::new("/missing"), &project);
        assert_eq!(
            skills,
            [Skill {
                id: "story".into(),
                description: String::new(),
                body: "Tell a story like a pirate".into(),
            }]
        );
    }

    #[test]
    fn skill_ids_and_prompt_args() {
        assert!(valid_skill_id("debug"));
        assert!(valid_skill_id("a"));
        assert!(!valid_skill_id("-bad"));
        assert!(!valid_skill_id("bad-"));
        let user = scratch("prompt-args");
        write_skill(&user, "debug", "Body.\n");
        let skills = load_skills_from(&[], &user, Path::new(""));
        assert_eq!(skills.len(), 1);
        let body = skills[0].body.trim();
        let extra = "focus on tests";
        assert_eq!(format!("{body}\n\n{extra}"), "Body.\n\nfocus on tests");
    }
}
