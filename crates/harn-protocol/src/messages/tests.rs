use super::{submit_command, unattended_submit_command};
use crate::v1::ui_command::Command;

#[test]
fn submit_mode_sets_unattended_marker() {
    let normal = submit_command("normal", "query", "cli");
    let unattended = unattended_submit_command("run", "query", "cli");
    let Some(Command::Submit(normal)) = normal.command else {
        panic!("normal submit missing");
    };
    let Some(Command::Submit(unattended)) = unattended.command else {
        panic!("unattended submit missing");
    };
    assert!(!normal.unattended);
    assert!(unattended.unattended);
}
