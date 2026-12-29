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
