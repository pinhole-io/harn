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

/// Where a catalog entry came from after the merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillOrigin {
    Builtin,
    User,
    Project,
}

/// Write target for create, update, and delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillTier {
    User,
    Project,
}

/// Failure while creating, updating, or deleting a skill file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillWriteError {
    InvalidId,
    InvalidBody,
    TooLarge,
    CapReached,
    NotFound,
    NoWorkspace,
    Io,
}

impl SkillWriteError {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidId => "invalid skill id",
            Self::InvalidBody => "invalid skill body",
            Self::TooLarge => "skill file is too large",
            Self::CapReached => "skill catalog is full",
            Self::NotFound => "skill not found",
            Self::NoWorkspace => "workspace is unavailable",
            Self::Io => "skill write failed",
        }
    }
}

/// Catalog entry with the tier that won for this id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CatalogSkill {
    pub(crate) skill: Skill,
    pub(crate) origin: SkillOrigin,
}

/// Built-in skill bodies. Empty until a catalog is shipped.
pub(crate) const BUILTIN_SKILLS: &[Skill] = &[];

/// Built-ins, then the user directory, then the project directory.
pub(crate) fn load_skills() -> Vec<Skill> {
    load_skill_catalog()
        .into_iter()
        .map(|entry| entry.skill)
        .collect()
}

/// Catalog with the origin that won for each id.
pub(crate) fn load_skill_catalog() -> Vec<CatalogSkill> {
    load_skills_from(BUILTIN_SKILLS, &user_skills_dir(), &project_skills_dir())
}

/// Effective skill and origin after the merge. `None` when the id is unknown.
pub(crate) fn skill_detail(id: &str) -> Option<(Skill, SkillOrigin)> {
    let key = id.trim().to_ascii_lowercase();
    load_skill_catalog().into_iter().find_map(|entry| {
        if entry.skill.id == key {
            Some((entry.skill, entry.origin))
        } else {
            None
        }
    })
}

/// Expand a skill into a submit prompt. `None` when the id is unknown.
pub(crate) fn skill_prompt(id: &str, args: &str) -> Option<String> {
    let skills = load_skills();
    let key = id.trim().to_ascii_lowercase();
    let skill = skills.iter().find(|skill| skill.id == key)?;
    let body = skill.body.trim();
    let extra = args.trim();
    if extra.is_empty() {
        Some(body.to_string())
    } else {
        Some(format!("{body}\n\n{extra}"))
    }
}

/// Short slash line shown in the transcript for one skill invoke.
pub(crate) fn skill_display(id: &str, args: &str) -> String {
    let id = id.trim().to_ascii_lowercase();
    let args = args.trim();
    if args.is_empty() {
        format!("/{id}")
    } else {
        format!("/{id} {args}")
    }
}

/// Create or replace a skill at one tier.
pub(crate) fn upsert_skill(
    tier: SkillTier,
    id: &str,
    description: &str,
    body: &str,
) -> Result<(), SkillWriteError> {
    let dir = tier_dir(tier)?;
    let key = id.trim().to_ascii_lowercase();
    let catalog = load_skills();
    let exists = catalog.iter().any(|skill| skill.id == key);
    upsert_skill_in_dir(&dir, id, description, body, catalog.len(), exists)
}

/// Delete a skill directory at one tier.
pub(crate) fn delete_skill(tier: SkillTier, id: &str) -> Result<(), SkillWriteError> {
    let dir = tier_dir(tier)?;
    delete_skill_in_dir(&dir, id)
}

fn origin_rank(origin: SkillOrigin) -> u8 {
    match origin {
        SkillOrigin::Builtin => 0,
        SkillOrigin::User => 1,
        SkillOrigin::Project => 2,
    }
}

fn load_skills_from(builtins: &[Skill], user_dir: &Path, project_dir: &Path) -> Vec<CatalogSkill> {
    let mut by_id = BTreeMap::new();
    for skill in builtins {
        if let Some(parsed) = accept_skill(&skill.id, &skill.description, &skill.body) {
            by_id.insert(
                parsed.id.clone(),
                CatalogSkill {
                    skill: parsed,
                    origin: SkillOrigin::Builtin,
                },
            );
        }
    }
    load_skill_dir(&mut by_id, user_dir, SkillOrigin::User);
    if !project_dir.as_os_str().is_empty() {
        load_skill_dir(&mut by_id, project_dir, SkillOrigin::Project);
    }
    by_id.into_values().collect()
}

fn user_skills_dir() -> PathBuf {
    harn_home().join("skills")
}

fn project_skills_dir() -> PathBuf {
    workspace_root().join(".harn").join("skills")
}

fn tier_dir(tier: SkillTier) -> Result<PathBuf, SkillWriteError> {
    match tier {
        SkillTier::User => Ok(user_skills_dir()),
        SkillTier::Project => {
            let root = workspace_root();
            if root.as_os_str().is_empty() {
                return Err(SkillWriteError::NoWorkspace);
            }
            Ok(root.join(".harn").join("skills"))
        }
    }
}

fn load_skill_dir(by_id: &mut BTreeMap<String, CatalogSkill>, dir: &Path, origin: SkillOrigin) {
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
        if by_id
            .get(&parsed.id)
            .is_some_and(|existing| origin_rank(existing.origin) <= origin_rank(origin))
        {
            continue;
        }
        by_id.insert(
            parsed.id.clone(),
            CatalogSkill {
                skill: parsed,
                origin,
            },
        );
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
        let Some(head) = trimmed.get(..prefix.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(&prefix) {
            continue;
        }
        return trimmed[prefix.len()..].trim().to_string();
    }
    String::new()
}

fn upsert_skill_in_dir(
    dir: &Path,
    id: &str,
    description: &str,
    body: &str,
    merged_len: usize,
    exists: bool,
) -> Result<(), SkillWriteError> {
    let Some(skill) = accept_skill(id, description, body) else {
        let name = id.trim().to_ascii_lowercase();
        if !valid_skill_id(&name) {
            return Err(SkillWriteError::InvalidId);
        }
        return Err(SkillWriteError::InvalidBody);
    };
    if description_invalid(&skill.description) {
        return Err(SkillWriteError::InvalidBody);
    }
    let rendered = render_skill_file(&skill.description, &skill.body);
    if rendered.len() as u64 > MAX_FILE_BYTES {
        return Err(SkillWriteError::TooLarge);
    }
    if !exists && merged_len >= MAX_SKILLS {
        return Err(SkillWriteError::CapReached);
    }
    ensure_writable_dir(dir)?;
    let skill_dir = dir.join(&skill.id);
    if skill_dir.exists() {
        let meta = std::fs::symlink_metadata(&skill_dir).map_err(|_| SkillWriteError::Io)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(SkillWriteError::Io);
        }
    } else {
        std::fs::create_dir(&skill_dir).map_err(|_| SkillWriteError::Io)?;
        let meta = std::fs::symlink_metadata(&skill_dir).map_err(|_| SkillWriteError::Io)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            let _ = std::fs::remove_dir(&skill_dir);
            return Err(SkillWriteError::Io);
        }
    }
    let dest = skill_dir.join("SKILL.md");
    let tmp = skill_dir.join(format!(
        ".SKILL.md.tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&tmp, rendered.as_bytes()).map_err(|_| SkillWriteError::Io)?;
    std::fs::rename(&tmp, &dest).map_err(|_| {
        let _ = std::fs::remove_file(&tmp);
        SkillWriteError::Io
    })?;
    Ok(())
}

fn delete_skill_in_dir(dir: &Path, id: &str) -> Result<(), SkillWriteError> {
    let name = id.trim().to_ascii_lowercase();
    if !valid_skill_id(&name) {
        return Err(SkillWriteError::InvalidId);
    }
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return Err(SkillWriteError::NotFound);
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(SkillWriteError::NotFound);
    }
    let skill_dir = dir.join(&name);
    let Ok(child_meta) = std::fs::symlink_metadata(&skill_dir) else {
        return Err(SkillWriteError::NotFound);
    };
    if child_meta.file_type().is_symlink() || !child_meta.file_type().is_dir() {
        return Err(SkillWriteError::NotFound);
    }
    std::fs::remove_dir_all(&skill_dir).map_err(|_| SkillWriteError::Io)
}

fn ensure_writable_dir(dir: &Path) -> Result<(), SkillWriteError> {
    if !dir.exists() {
        std::fs::create_dir_all(dir).map_err(|_| SkillWriteError::Io)?;
    }
    let meta = std::fs::symlink_metadata(dir).map_err(|_| SkillWriteError::Io)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(SkillWriteError::Io);
    }
    Ok(())
}

fn description_invalid(description: &str) -> bool {
    description.contains('\0') || description.contains('\n') || description.contains('\r')
}

fn render_skill_file(description: &str, body: &str) -> String {
    format!("---\ndescription: {description}\n---\n{body}\n")
}

#[cfg(test)]
mod tests {
    use super::{
        CatalogSkill, MAX_FILE_BYTES, MAX_SKILLS, Skill, SkillOrigin, SkillWriteError,
        delete_skill_in_dir, load_skills_from, skill_display, upsert_skill_in_dir, valid_skill_id,
    };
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
        fs::create_dir_all(&skill_dir).unwrap_or_else(|error| panic!("skill dir: {error:?}"));
        fs::write(skill_dir.join("SKILL.md"), text)
            .unwrap_or_else(|error| panic!("skill file: {error:?}"));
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
        fs::write(user.join("Bad Name"), "").unwrap_or_else(|error| panic!("bad name: {error:?}"));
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
                .map(|entry| entry.skill.id.as_str())
                .collect::<Vec<_>>(),
            ["debug", "plan"]
        );
        assert_eq!(skills[0].skill.description, "Isolate bugs");
        assert_eq!(skills[0].skill.body, "Trace the bug.");
        assert_eq!(skills[0].origin, SkillOrigin::Builtin);
        assert_eq!(skills[1].origin, SkillOrigin::Builtin);
    }

    #[test]
    fn project_skill_does_not_replace_user_skill_and_symlink_is_dropped() {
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
        fs::create_dir_all(&outside).unwrap_or_else(|error| panic!("outside: {error:?}"));
        fs::write(outside.join("SKILL.md"), "Secret.\n")
            .unwrap_or_else(|error| panic!("secret: {error:?}"));
        symlink(&outside, project.join("secret"))
            .unwrap_or_else(|error| panic!("dir symlink: {error:?}"));
        let linked = project.join("notes");
        fs::create_dir_all(&linked).unwrap_or_else(|error| panic!("notes: {error:?}"));
        symlink(outside.join("SKILL.md"), linked.join("SKILL.md"))
            .unwrap_or_else(|error| panic!("file symlink: {error:?}"));
        let skills = load_skills_from(&[], &user, &project);
        assert_eq!(
            skills
                .iter()
                .map(|entry| entry.skill.id.as_str())
                .collect::<Vec<_>>(),
            ["debug", "plan"]
        );
        assert_eq!(skills[0].skill.body, "User body.");
        assert_eq!(skills[0].origin, SkillOrigin::User);
        assert!(
            !skills
                .iter()
                .any(|entry| entry.skill.body.contains("Secret"))
        );
    }

    #[test]
    fn skill_directory_and_file_name_match_without_case() {
        let project = scratch("case").join("skills");
        let dir = project.join("STORY");
        fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("dir: {error:?}"));
        fs::write(dir.join("SKILL.MD"), "Tell a story like a pirate\n")
            .unwrap_or_else(|error| panic!("file: {error:?}"));
        let skills = load_skills_from(&[], Path::new("/missing"), &project);
        assert_eq!(
            skills,
            [CatalogSkill {
                skill: Skill {
                    id: "story".into(),
                    description: String::new(),
                    body: "Tell a story like a pirate".into(),
                },
                origin: SkillOrigin::Project,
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
        let body = skills[0].skill.body.trim();
        let extra = "focus on tests";
        assert_eq!(format!("{body}\n\n{extra}"), "Body.\n\nfocus on tests");
        assert_eq!(skill_display("Story", "about a dog"), "/story about a dog");
        assert_eq!(skill_display("story", ""), "/story");
    }

    #[test]
    fn upsert_and_delete_respect_tier_shadowing() {
        let root = scratch("crud-shadow");
        let user = root.join("user");
        let project = root.join("project");
        upsert_skill_in_dir(&user, "debug", "User", "User body.", 0, false)
            .unwrap_or_else(|error| panic!("user: {error:?}"));
        upsert_skill_in_dir(&project, "debug", "Project", "Project body.", 1, true)
            .unwrap_or_else(|error| panic!("project: {error:?}"));
        let skills = load_skills_from(&[], &user, &project);
        assert_eq!(skills[0].skill.body, "User body.");
        assert_eq!(skills[0].origin, SkillOrigin::User);
        delete_skill_in_dir(&project, "debug")
            .unwrap_or_else(|error| panic!("delete project: {error:?}"));
        let skills = load_skills_from(&[], &user, &project);
        assert_eq!(skills[0].skill.body, "User body.");
        assert_eq!(skills[0].origin, SkillOrigin::User);
    }

    #[test]
    fn upsert_rejects_invalid_id_empty_body_and_oversize() {
        let dir = scratch("crud-validate");
        assert_eq!(
            upsert_skill_in_dir(&dir, "-bad", "", "Body.", 0, false),
            Err(SkillWriteError::InvalidId)
        );
        assert_eq!(
            upsert_skill_in_dir(&dir, "debug", "", "   ", 0, false),
            Err(SkillWriteError::InvalidBody)
        );
        let huge = "x".repeat((MAX_FILE_BYTES as usize) + 1);
        assert_eq!(
            upsert_skill_in_dir(&dir, "debug", "", &huge, 0, false),
            Err(SkillWriteError::TooLarge)
        );
    }

    #[test]
    fn upsert_refuses_symlink_skill_dir() {
        let root = scratch("crud-symlink");
        let dir = root.join("skills");
        fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("skills: {error:?}"));
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap_or_else(|error| panic!("outside: {error:?}"));
        symlink(&outside, dir.join("debug")).unwrap_or_else(|error| panic!("symlink: {error:?}"));
        assert_eq!(
            upsert_skill_in_dir(&dir, "debug", "", "Body.", 0, false),
            Err(SkillWriteError::Io)
        );
    }

    #[test]
    fn upsert_rejects_new_id_when_catalog_is_full() {
        let dir = scratch("crud-cap");
        assert_eq!(
            upsert_skill_in_dir(&dir, "extra", "", "Body.", MAX_SKILLS, false),
            Err(SkillWriteError::CapReached)
        );
        upsert_skill_in_dir(&dir, "extra", "", "Body.", MAX_SKILLS, true)
            .unwrap_or_else(|error| panic!("overwrite: {error:?}"));
    }
}
