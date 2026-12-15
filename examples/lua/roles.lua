-- Example only. Harn does not load this directory.
-- Explorer cannot gain shell. A name outside the ceiling is dropped.
harn.role({
  name = "explorer",
  tools = { "read", "ls", "grep" },
  instructions = "Read the named paths. Do not edit files. End with a line `done: yes` after a tool returns the evidence.",
})
