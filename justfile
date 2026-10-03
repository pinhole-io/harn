# Start the server, wait until it is listening, then open the TUI
default: tui-setup
	#!/usr/bin/env bash
	set -euo pipefail
	cargo run -p harn -- server &
	server_pid=$!
	trap 'kill "$server_pid" 2>/dev/null || true; wait "$server_pid" 2>/dev/null || true' EXIT INT TERM
	while ! (echo >/dev/tcp/127.0.0.1/4097) >/dev/null 2>&1; do
		if ! kill -0 "$server_pid" 2>/dev/null; then
			echo "server exited before it was ready" >&2
			exit 1
		fi
		sleep 0.2
	done
	cargo run -p harn --

# Install TUI packages and generate protobuf
[private]
[working-directory: 'crates/harn-tui']
tui-setup:
	bun install
	bun run proto:generate

# Open the terminal client
tui *args: tui-setup
	cargo run -p harn -- {{args}}

# Listen on the configured loopback address
server *args:
	cargo run -p harn -- server {{args}}
