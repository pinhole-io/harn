# Compile every optional plugin. The config list can name porque and charlotte.
plugin-feature-args := "--all-features"

export PORQUE_DATABASE_URL := env_var_or_default("PORQUE_DATABASE_URL", "postgres://postgres:postgres@127.0.0.1:5432/porque")
export REDIS_URL := env_var_or_default("REDIS_URL", "redis://127.0.0.1:6379/")
export QDRANT_URL := env_var_or_default("QDRANT_URL", "http://127.0.0.1:6334")
export QDRANT_COLLECTION := env_var_or_default("QDRANT_COLLECTION", "porque_mem")
export QDRANT_DIMS := env_var_or_default("QDRANT_DIMS", "1536")
export PORQUE_GRAPHITI_URL := env_var_or_default("PORQUE_GRAPHITI_URL", "http://127.0.0.1:18000")

# Operator file first. Project env files override it.
# This recipe uses the local gateway on 127.0.0.1:8080.
load-env := '''
set -a
if [[ -f "${HOME}/.superglue/gateway.env" ]]; then
  # shellcheck source=/dev/null
  source "${HOME}/.superglue/gateway.env"
fi
if [[ -f ../../.env ]]; then
  # shellcheck source=/dev/null
  source ../../.env
fi
if [[ -f .env ]]; then
  # shellcheck source=/dev/null
  source .env
fi
set +a
if [[ -z "${SUPERGLUE_GATEWAY_KEY:-}" && -n "${GATEWAY_MASTER_KEY:-}" ]]; then
  export SUPERGLUE_GATEWAY_KEY="${GATEWAY_MASTER_KEY}"
fi
case "${SUPERGLUE_GATEWAY_URL:-}" in
  ""|https://gateway.myharn.sh|https://gateway.myharn.sh/*)
    export SUPERGLUE_GATEWAY_URL="http://127.0.0.1:8080"
    ;;
esac
'''

# Start the server, wait until it is listening, then open the TUI
default: porque-infra tui-setup
	#!/usr/bin/env bash
	set -euo pipefail
	umask 077
	{{load-env}}
	if [[ -f "${HOME}/.harn/keel.env" ]]; then
		set -a
		# shellcheck source=/dev/null
		source "${HOME}/.harn/keel.env"
		set +a
	fi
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
	make --directory ../porque wait-infra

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
	#!/usr/bin/env bash
	set -euo pipefail
	{{load-env}}
	if [[ -f "${HOME}/.harn/keel.env" ]]; then
		set -a
		# shellcheck source=/dev/null
		source "${HOME}/.harn/keel.env"
		set +a
	fi
	cargo run -p harn {{plugin-feature-args}} -- --debug server {{args}}
