-- Example only. Harn does not load this directory.
-- The shell tool and the read tool still pass the approval gate.
harn.check({ id = "code", command = "cargo test --quiet" })
harn.check({ id = "config", path = "config.toml" })
