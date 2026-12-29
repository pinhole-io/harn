use super::*;

pub(super) const PS: &[Opt] = &[
    Opt {
        long: "all",
        short: Some('a'),
        value: false,
    },
    Opt {
        long: "filter",
        short: Some('f'),
        value: true,
    },
    Opt {
        long: "format",
        short: None,
        value: true,
    },
    Opt {
        long: "last",
        short: Some('n'),
        value: true,
    },
    Opt {
        long: "latest",
        short: Some('l'),
        value: false,
    },
    Opt {
        long: "quiet",
        short: Some('q'),
        value: false,
    },
    Opt {
        long: "no-trunc",
        short: None,
        value: false,
    },
    Opt {
        long: "size",
        short: Some('s'),
        value: false,
    },
];

pub(super) const IMAGES: &[Opt] = &[
    Opt {
        long: "all",
        short: Some('a'),
        value: false,
    },
    Opt {
        long: "filter",
        short: Some('f'),
        value: true,
    },
    Opt {
        long: "format",
        short: None,
        value: true,
    },
    Opt {
        long: "quiet",
        short: Some('q'),
        value: false,
    },
    Opt {
        long: "digests",
        short: None,
        value: false,
    },
    Opt {
        long: "no-trunc",
        short: None,
        value: false,
    },
];

pub(super) const BUILD: &[Opt] = &[
    Opt {
        long: "tag",
        short: Some('t'),
        value: true,
    },
    Opt {
        long: "file",
        short: Some('f'),
        value: true,
    },
    Opt {
        long: "target",
        short: None,
        value: true,
    },
    Opt {
        long: "build-arg",
        short: None,
        value: true,
    },
    Opt {
        long: "label",
        short: None,
        value: true,
    },
    Opt {
        long: "platform",
        short: None,
        value: true,
    },
    Opt {
        long: "progress",
        short: None,
        value: true,
    },
    Opt {
        long: "pull",
        short: None,
        value: false,
    },
    Opt {
        long: "no-cache",
        short: None,
        value: false,
    },
    Opt {
        long: "quiet",
        short: Some('q'),
        value: false,
    },
    Opt {
        long: "rm",
        short: None,
        value: false,
    },
];

pub(super) const RUN: &[Opt] = &[
    Opt {
        long: "rm",
        short: None,
        value: false,
    },
    Opt {
        long: "read-only",
        short: None,
        value: false,
    },
    Opt {
        long: "quiet",
        short: Some('q'),
        value: false,
    },
    Opt {
        long: "entrypoint",
        short: None,
        value: true,
    },
    Opt {
        long: "env",
        short: Some('e'),
        value: true,
    },
    Opt {
        long: "label",
        short: Some('l'),
        value: true,
    },
    Opt {
        long: "platform",
        short: None,
        value: true,
    },
    Opt {
        long: "pull",
        short: None,
        value: true,
    },
    Opt {
        long: "user",
        short: Some('u'),
        value: true,
    },
];
