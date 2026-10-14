# Compile optional plugin modules when the environment selects plugins.
plugin-feature-args := `if [ -n "${HARN_PLUGINS:-}" ]; then printf '%s' '--all-features'; fi`

export REDIS_URL := env_var_or_default("REDIS_URL", "redis://127.0.0.1:6379/")
export QDRANT_URL := env_var_or_default("QDRANT_URL", "http://127.0.0.1:6334")
export QDRANT_COLLECTION := env_var_or_default("QDRANT_COLLECTION", "porque_mem")
export QDRANT_DIMS := env_var_or_default("QDRANT_DIMS", "1536")
export PORQUE_GRAPHITI_URL := env_var_or_default("PORQUE_GRAPHITI_URL", "http://127.0.0.1:18000")

# Start the server, wait until it is listening, then open the TUI
default: porque-infra tui-setup
	#!/usr/bin/env bash
	set -euo pipefail
	umask 077
	harn_home="${HARN_HOME:-${HOME:-.}/.harn}"
	log_dir="$harn_home/logs"
	server_log="$log_dir/server.log"
	mkdir -p "$log_dir"
	: >"$server_log"
	chmod 600 "$server_log"
	cargo run -p harn {{plugin-feature-args}} -- --debug server >>"$server_log" 2>&1 &
	server_pid=$!
	trap 'kill "$server_pid" 2>/dev/null || true; wait "$server_pid" 2>/dev/null || true' EXIT INT TERM
	while ! (echo >/dev/tcp/127.0.0.1/4097) >/dev/null 2>&1; do
		if ! kill -0 "$server_pid" 2>/dev/null; then
			echo "server exited before it was ready; see $server_log" >&2
			exit 1
		fi
		sleep 0.2
	done
	cargo run -p harn {{plugin-feature-args}} -- --debug

[private]
porque-infra:
	#!/usr/bin/env bash
	set -euo pipefail
	plugins="${HARN_PLUGINS//[[:space:]]/}"
	if [[ ",$plugins," == *",porque,"* ]]; then
		make --directory ../porque wait-infra
	fi

# Install TUI packages and generate protobuf
[private]
[working-directory: 'crates/harn-tui']
tui-setup:
	bun install
	bun run proto:generate

# Open the terminal client
tui *args: tui-setup
	cargo run -p harn {{plugin-feature-args}} -- --debug {{args}}

# Listen on the configured loopback address
server *args: porque-infra
	cargo run -p harn {{plugin-feature-args}} -- --debug server {{args}}
