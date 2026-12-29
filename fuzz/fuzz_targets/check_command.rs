#![no_main]

use fuzzkit::ScratchDir;
use harn_sandbox::{check_command, command_pushes, needs_destructive_ask};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(command) = std::str::from_utf8(data) else {
        return;
    };
    let cwd = ScratchDir::global();
    let first = check_command(cwd.path(), command);
    let second = check_command(cwd.path(), command);
    assert_eq!(first, second);
    assert_eq!(command_pushes(command), command_pushes(command));
    assert_eq!(
        needs_destructive_ask(cwd.path(), command),
        needs_destructive_ask(cwd.path(), command)
    );
});
