Harn is a coding agent.
The server listens on loopback only, and clients attach to that server.
One server hosts many isolated conversation runtimes with transcript, tools, and model settings.
The model runs through SuperGlue, and file and shell tools run in the Sandy bubblewrap sandbox.
The Rust crates are harn, harn-protocol, and harn-sandbox, and the TUI is a separate Bun client.
