#!/usr/bin/env bash
set -euo pipefail

export WORKER_MODE="${WORKER_MODE:-control-plane}"
export LOCAL_SPEC_FILE="${LOCAL_SPEC_FILE:-/etc/aurora/dataplane.json}"
export CONTROLLER_URL="${CONTROLLER_URL:-http://controller:8080}"
export HEARTBEAT_INTERVAL="${HEARTBEAT_INTERVAL:-5}"
export POLICY_DIR="${POLICY_DIR:-/var/lib/aurora-policy}"
export ROUTING_DIR="${ROUTING_DIR:-/var/lib/aurora-routing}"
export GATEWAY_CONF="${GATEWAY_CONF:-${NGINX_CONF:-/etc/nginx/nginx.conf}}"

GATEWAY_BIN="${GATEWAY_BIN:-${NGINX_BIN:-/usr/local/bin/aurora-gateway}}"
NGINX_RAW_VER=$("${GATEWAY_BIN}" -v 2>&1 | sed -n 's/.*nginx\/\([0-9.]*\).*/\1/p' || true)
export NODE_VERSION="${NODE_VERSION:-${NGINX_RAW_VER:-1.30.4}}"

if [ "${WORKER_MODE}" != "local" ] && [ -z "${AUTH_TOKEN:-}" ]; then
    echo "FATAL: AUTH_TOKEN must be explicitly provided in WORKER_MODE=${WORKER_MODE}!" >&2
    exit 1
fi
export AUTH_TOKEN="${AUTH_TOKEN:-}"
export AURORA_SERVER_URL="${CONTROLLER_URL}"
export AURORA_AUTH_TOKEN="${AUTH_TOKEN}"

if [ -z "${NGINX_RESOLVER:-}" ]; then
    NGINX_RESOLVER="$(awk '/^nameserver[[:space:]]+/ { print $2; exit }' /etc/resolv.conf || true)"
fi
if [ -z "${NGINX_RESOLVER:-}" ]; then
    NGINX_RESOLVER="127.0.0.1"
fi
if [[ ! "${NGINX_RESOLVER}" =~ ^[0-9a-fA-F:.]+$ ]]; then
    echo "FATAL: NGINX_RESOLVER must be an IP address" >&2
    exit 1
fi
export NGINX_RESOLVER

if [ -x "/usr/local/bin/aurora-tune-network.sh" ]; then
    /usr/local/bin/aurora-tune-network.sh || true
fi

echo "[Aurora Dataplane v5] Mode=${WORKER_MODE} SHM=/dev/shm/aurora_bundle.shm..."

# Trust only explicitly configured proxy IPs/CIDRs.
: > /etc/nginx/access-trusted-proxies.conf
for aurora_proxy in ${TRUSTED_PROXY_CIDRS:-}; do
    if [[ ! "$aurora_proxy" =~ ^[0-9a-fA-F:./]+$ ]]; then
        echo "Invalid trusted proxy address: $aurora_proxy" >&2
        exit 1
    fi
    printf 'set_real_ip_from %s;\n' "$aurora_proxy" >> /etc/nginx/access-trusted-proxies.conf
done

# Materialize nginx.conf from template.
envsubst '${CONTROLLER_URL} ${AUTH_TOKEN} ${HEARTBEAT_INTERVAL} ${NGINX_RESOLVER}' \
    < /etc/nginx/nginx-node.conf.template > "${GATEWAY_CONF}"
chmod 600 "${GATEWAY_CONF}"

mkdir -p "${POLICY_DIR}" "${ROUTING_DIR}" /etc/aurora
chown root:root "${POLICY_DIR}" "${ROUTING_DIR}"
chmod 755 "${POLICY_DIR}" "${ROUTING_DIR}"

if [ ! -f "${POLICY_DIR}/active-upstreams.conf" ]; then
    printf '%s\n' '# Aurora API Gateway initial active upstreams' > "${POLICY_DIR}/active-upstreams.conf"
fi
if [ ! -f "${ROUTING_DIR}/active-domain-routing.conf" ]; then
    printf '# No configured domains yet\n' > "${ROUTING_DIR}/active-domain-routing.conf"
fi
if [ ! -f "${ROUTING_DIR}/active-l4-streams.conf" ]; then
    printf '# No configured L4 streams yet\n' > "${ROUTING_DIR}/active-l4-streams.conf"
fi

# Server-level pipeline snippet included by materialized domain servers.
cat > /etc/nginx/gateway-pipeline.conf <<EOF
gateway on;
real_ip_header proxy_protocol;
set_real_ip_from 127.0.0.1;
set_real_ip_from ::1;
EOF
chmod 644 /etc/nginx/gateway-pipeline.conf

EXEC_ARGS=(
    --mode "${WORKER_MODE}"
    --gateway-bin "${GATEWAY_BIN}"
    --gateway-conf "${GATEWAY_CONF}"
    --policy-dir "${POLICY_DIR}"
    --routing-dir "${ROUTING_DIR}"
)

if [ "${WORKER_MODE}" = "local" ]; then
    if [ ! -f "${LOCAL_SPEC_FILE}" ]; then
        echo "FATAL: WORKER_MODE=local requires existing LOCAL_SPEC_FILE (${LOCAL_SPEC_FILE})" >&2
        exit 1
    fi
    EXEC_ARGS+=(--spec-file "${LOCAL_SPEC_FILE}" --watch-ms "${LOCAL_WATCH_MS:-500}")
    echo "[Aurora Dataplane v5] Performing initial local bundle compile & SHM publish..."
    /usr/local/bin/aurora-control-worker "${EXEC_ARGS[@]}" --once
else
    EXEC_ARGS+=(--controller-url "${CONTROLLER_URL}" --auth-token "${AUTH_TOKEN}")
    if [ -n "${TLS_CA_CERT:-}" ]; then
        EXEC_ARGS+=(--ca-cert "${TLS_CA_CERT}")
    fi
    if [ -n "${TLS_CLIENT_CERT:-}" ]; then
        EXEC_ARGS+=(--client-cert "${TLS_CLIENT_CERT}")
    fi
    if [ -n "${TLS_CLIENT_KEY:-}" ]; then
        EXEC_ARGS+=(--client-key "${TLS_CLIENT_KEY}")
    fi
    if [ -n "${TLS_DOMAIN:-}" ]; then
        EXEC_ARGS+=(--tls-domain "${TLS_DOMAIN}")
    fi
fi

# Validate Gateway syntax before starting workers.
"${GATEWAY_BIN}" -t -c "${GATEWAY_CONF}"

echo "[Aurora Dataplane v5] Starting Control Worker (SCHED_OTHER out-of-band sync)..."
/usr/local/bin/aurora-control-worker "${EXEC_ARGS[@]}" &
WORKER_PID=$!

trap 'echo "[Aurora Dataplane v5] Stopping Control Worker ($WORKER_PID)..."; kill -TERM "$WORKER_PID" 2>/dev/null || true' SIGTERM SIGINT

echo "[Aurora Dataplane v5] Starting Aurora Gateway Core (Traffic Path)..."
exec "${GATEWAY_BIN}" -g "daemon off;" -c "${GATEWAY_CONF}"
