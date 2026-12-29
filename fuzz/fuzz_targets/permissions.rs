#![no_main]

use std::path::PathBuf;

use fuzzkit::{Input, ScratchDir};
use harn_lua::{Outcome, PermissionSpec, Permissions, Query, RuleSpec, Verdict};
use libfuzzer_sys::fuzz_target;

fn rank(verdict: Verdict) -> u8 {
    match verdict {
        Verdict::None => 0,
        Verdict::Allow => 1,
        Verdict::Ask => 2,
        Verdict::Deny => 3,
    }
}

fn outcome(input: &mut Input<'_>) -> Option<Outcome> {
    input.choose(&[Outcome::Allow, Outcome::Ask, Outcome::Deny])
}

fn spec(input: &mut Input<'_>) -> Option<PermissionSpec> {
    let count = usize::from(input.next_u8()? % 4);
    let mut rules = Vec::new();
    for _ in 0..count {
        let tool = input.choose(&["read", "write", "shell", "fetch", "*"])?;
        rules.push(RuleSpec {
            tool: tool.to_string(),
            command: None,
            resource: None,
            place: None,
            outcome: outcome(input)?,
        });
    }
    Some(PermissionSpec {
        configured: true,
        fallback: Outcome::Ask,
        preset: harn_lua::Preset::None,
        rules,
    })
}

fuzz_target!(|data: &[u8]| {
    let mut input = Input::new(data);
    let Some(user_spec) = spec(&mut input) else {
        return;
    };
    let Some(package_spec) = spec(&mut input) else {
        return;
    };
    let Ok(user) = Permissions::compile(&user_spec) else {
        return;
    };
    let Ok(package) = Permissions::compile(&package_spec) else {
        return;
    };
    let tool = input
        .choose(&["read", "write", "shell", "fetch"])
        .unwrap_or("read");
    let root = ScratchDir::global();
    let query = Query {
        tool,
        command: Some("echo"),
        paths: &[] as &[PathBuf],
        project: root.path(),
        config_dir: None,
        resource: "tool://default",
    };
    let user_verdict = user.verdict(&query);
    let tightened = user.tighten(package);
    assert!(rank(tightened.verdict(&query)) >= rank(user_verdict));
});
