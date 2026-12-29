use super::*;

#[test]
fn command_checks_cover_parser_and_boundary_mutants() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    std::fs::write(cwd.join("note.txt"), b"ok").unwrap_or_else(|err| panic!("write: {err}"));
    std::fs::write(cwd.join("-note.txt"), b"ok").unwrap_or_else(|err| panic!("dash: {err}"));
    std::fs::write(cwd.join("note\n.txt"), b"ok").unwrap_or_else(|err| panic!("nl: {err}"));

    assert!(command_pushes("git --no-pager push"));
    assert!(command_pushes("git -p push origin"));
    assert!(!command_pushes("git --no-pager status"));

    assert!(workspace_file(&cwd, "-note.txt").is_none());
    assert!(workspace_file(&cwd, "note\n.txt").is_none());
    assert!(workspace_file(&cwd, "note?.txt").is_none());

    allowed(&cwd, "echo \"a\\\\$HOME\"");
    allowed(&cwd, "echo \"a\\\"b\"");
    refused_opaque(&cwd, "echo \"a\\\"\" $HOME");

    refused(&cwd, &nest_subst("rm -rf /", 8));
    refused(&cwd, &nest_subst("rm -rf /", 9));
    allowed(&cwd, &nest_subst("echo hello", 8));
    refused(&cwd, &nest_subst("echo hello", 9));
    assert!(!needs_destructive_ask(&cwd, &nest_subst("echo hello", 8)));
    assert!(needs_destructive_ask(&cwd, &nest_subst("echo hello", 9)));

    assert!(needs_destructive_ask(&cwd, "echo hi > note.txt > /tmp/out"));
    assert!(needs_destructive_ask(&cwd, "git -Crepo status"));
    assert!(needs_destructive_ask(&cwd, "git -c alias.x=y status"));
    assert!(needs_destructive_ask(&cwd, "sh -c 'echo $HOME'"));
    assert!(needs_destructive_ask(&cwd, "sh -c 'echo `pwd`'"));
    refused_opaque(&cwd, "sh -c 'echo $HOME'");
    refused_opaque(&cwd, "sh -c 'echo `pwd`'");

    match check_command(&cwd, "env") {
        Ok(()) => {}
        Err(err) => panic!("env: {err}"),
    }
    refused(&cwd, "env -i rm -rf /");
    refused(&cwd, "env -- rm -rf /");
    refused(&cwd, "env -C /tmp rm -rf /");
    refused(&cwd, "command -- rm -rf /");
    refused(&cwd, "busybox -- rm -rf /");
    refused(&cwd, "FOO_BAR=1 rm -rf /");
    allowed(&cwd, "1FOO=bar echo hi");
    refused(&cwd, "mkfs /dev/sda");

    refused(&cwd, "find . -delete");
    refused_opaque(&cwd, "find ( -delete");
    allowed(&cwd, "find . -name '*.o'");
    refused(&cwd, "rm -- /etc/passwd");
    allowed(&cwd, "rm -- note.txt");
    refused(&cwd, "rm - -- /etc/passwd");

    refused_opaque(&cwd, "rm `echo /etc/passwd`");
    refused_opaque(&cwd, "rm $(echo /etc/passwd)");
    refused_opaque(&cwd, "rm $HOME/secret");
    refused(&cwd, "rm ~/secret");
    refused(&cwd, "rm //");
    refused(&cwd, "rm /");
    refused(&cwd, "rm /*");
    refused(&cwd, "rm ./*");
    allowed(&cwd, "rm sub/*");

    let outside = std::env::temp_dir().join(format!("harn-ws-link-{}", std::process::id()));
    std::fs::write(&outside, b"no").unwrap_or_else(|err| panic!("outside: {err}"));
    std::os::unix::fs::symlink(&outside, cwd.join("escape"))
        .unwrap_or_else(|err| panic!("symlink: {err}"));
    refused(&cwd, "rm escape");
    let _ = std::fs::remove_file(&outside);

    assert!(command_pushes("echo \"`git push`\""));
    assert!(command_pushes("echo \"$(git push)\""));
    assert!(!command_pushes("echo $git"));
    refused(&cwd, "echo \"$(rm -rf /)\"");
    refused(&cwd, "echo \"`rm -rf /`\"");

    assert!(needs_destructive_ask(
        &cwd,
        "echo hi > note.txt >> /tmp/out"
    ));
    match check_command(&cwd, "command") {
        Ok(()) => {}
        Err(err) => panic!("command: {err}"),
    }
    match check_command(&cwd, "busybox") {
        Ok(()) => {}
        Err(err) => panic!("busybox: {err}"),
    }
    refused(&cwd, "command -p rm -rf /");
    refused(&cwd, "exec rm -rf /");
    allowed(&cwd, "1FOO=bar rm /etc/passwd");
    refused(&cwd, "find /tmp -delete");
    refused(&cwd, "find . ! -delete");
    allowed(&cwd, "rm -- -note.txt");
    refused(&cwd, "rm -- - /etc/passwd");
    assert!(workspace_file(&cwd, "$HOME/note.txt").is_none());
    assert!(workspace_file(&cwd, "note`.txt").is_none());
    refused(&cwd, "rm /tmp/note?");
    refused(&cwd, "rm /tmp/note[");
    allowed(&cwd, "rm note?");
    allowed(&cwd, "echo \"$HOME\"; echo hi");
    assert!(!command_pushes("echo \"$HOME\"; git status"));
    assert!(command_pushes("echo \"$HOME\"; git push"));
}

#[test]
fn command_checks_cover_remaining_sandbox_mutants() {
    let dir = temp_dir();
    let cwd = canonical(&dir.0);
    std::fs::write(cwd.join("note.txt"), b"ok").unwrap_or_else(|err| panic!("write: {err}"));
    std::fs::write(cwd.join("note$x.txt"), b"ok").unwrap_or_else(|err| panic!("dollar: {err}"));
    std::fs::write(cwd.join("note`.txt"), b"ok").unwrap_or_else(|err| panic!("tick: {err}"));

    assert!(needs_destructive_ask(&cwd, "> /tmp/out"));
    assert!(!needs_destructive_ask(&cwd, "> note.txt"));
    refused(&cwd, "command -p -v rm -rf /");
    refused(&cwd, "busybox -foo -bar rm -rf /");
    allowed(&cwd, "find . -exec echo file");
    allowed(&cwd, "find . -execdir echo file");
    assert!(command_wipes(&cwd, &words(&["find", "(", "-delete"])));
    assert!(command_wipes(&cwd, &words(&["find", "!", "-delete"])));
    assert!(command_wipes(&cwd, &words(&["find", ",", "-delete"])));
    refused(&cwd, &format!("rm -- -/{}etc/passwd", "../".repeat(16)));
    assert!(command_wipes(&cwd, &words(&["rm", "note$x.txt"])));
    assert!(command_wipes(&cwd, &words(&["rm", "note`.txt"])));
    assert!(workspace_file(&cwd, "note$x.txt").is_none());
    assert!(workspace_file(&cwd, "note`.txt").is_none());
    refused(&cwd, "rm -rf ?");
    refused(&cwd, "rm -rf [x]");

    match single_command("echo hello") {
        Some(parsed) => assert_eq!(parsed, words(&["echo", "hello"])),
        None => panic!("plain command"),
    }
    match single_command("echo $HOME") {
        Some(parsed) => assert_eq!(parsed, words(&["echo", "$HOME"])),
        None => panic!("dollar word"),
    }
    assert!(single_command("echo `pwd`").is_none());
    assert!(single_command("echo $(pwd)").is_none());

    assert!(command_pushes("echo \"$(true)\"; git push"));
    assert!(command_pushes("echo \"`true`\"; git push"));
    refused(&cwd, "echo \"$(true)\"; rm -rf /");
    refused(&cwd, "echo \"`true`\"; rm -rf /");
    refused_opaque(&cwd, "echo \"$( (true) && rm -rf / )\"");
    refused_opaque(&cwd, "echo \"$(echo $(rm -rf /))\"");
    assert!(command_pushes("echo \"$(git pu\\sh)\""));
    refused(&cwd, "echo \"$(rm -rf \\/)\"");
    assert!(command_pushes("echo \"$(echo ')'; git push)\""));
    refused(&cwd, "echo \"$(echo ')'; rm -rf /)\"");
    assert!(command_pushes("echo \"`git pu\\sh`\""));
    assert!(command_pushes("echo \"$(git push)\""));
    assert!(!command_pushes("echo \"$(git status)\""));
    refused(&cwd, "echo \"`rm -rf /`\"");
    allowed(&cwd, "echo \"hello\\`world\"");
    allowed(&cwd, "echo \"$(echo hi)\" tail");
}

#[test]
fn parser_records_nested_text_and_the_following_command() {
    parsed_eq("echo \"hello\\\\world\"", &[&["echo", "hello\\world"]], &[]);
    parsed_eq("echo \"hello\\`world\"", &[&["echo", "hello`world"]], &[]);
    parsed_eq("echo \"`git push`\"", &[&["echo"]], &["git push"]);
    parsed_eq("echo \"`git pu\\sh`\"", &[&["echo"]], &["git pu\\sh"]);
    parsed_eq("echo \"`foo\\\\`\"", &[&["echo"]], &["foo\\\\"]);
    parsed_eq("echo \"`foo\\`\"", &[&["echo"]], &["foo\\`\""]);
    parsed_eq("echo \"$(git push)\"", &[&["echo"]], &["git push"]);
    parsed_eq("echo \"$(git pu\\sh)\"", &[&["echo"]], &["git pu\\sh"]);
    parsed_eq(
        "echo \"$(echo ')'; git push)\"",
        &[&["echo"]],
        &["echo ')'; git push"],
    );
    parsed_eq(
        "echo \"$( (true) && git push )\"",
        &[&["echo"]],
        &[" (true) && git push "],
    );
    parsed_eq(
        "echo \"$(echo $(git push))\"",
        &[&["echo"]],
        &["echo $(git push)"],
    );
    parsed_eq(
        "echo \"$(true)\"; git push",
        &[&["echo"], &["git", "push"]],
        &["true"],
    );
    parsed_eq(
        "echo \"`true`\"; git push",
        &[&["echo"], &["git", "push"]],
        &["true"],
    );
    parsed_eq("echo \"$(true)\" tail", &[&["echo", "tail"]], &["true"]);
    parsed_eq("$(git push)", &[], &["git push"]);
    parsed_eq("`git push`", &[], &["git push"]);
    parsed_eq("echo \"$(foo\\)\"", &[&["echo"]], &["foo\\)\""]);
    parsed_eq("echo \"$(foo\\\\)\"", &[&["echo"]], &["foo\\\\"]);
    parsed_eq("echo \"$(foo')'bar)\"", &[&["echo"]], &["foo')'bar"]);
    parsed_eq("echo \"$(foo'bar)\"", &[&["echo"]], &["foo'bar)\""]);
    parsed_eq("echo \"$(foo\\\")\"", &[&["echo"]], &["foo\\\""]);
    let _ = parse("`\\");
    let _ = parse("$(\\");
    let _ = parse("echo \"`\\");
    let _ = parse("echo \"$(\\");
}
