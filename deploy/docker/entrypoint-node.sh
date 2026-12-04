#!/usr/bin/env bash
set -euo pipefail

export WORKER_MODE="${WORKER_MODE:-control-plane}"
export LOCAL_SPEC_FILE="${LOCAL_SPEC_FILE:-/etc/aurora/dataplane.json}"
export CONTROLLER_URL="${CONTROLLER_URL:-http://controller:8080}"
export POLICY_DIR="${POLICY_DIR:-/var/lib/aurora-policy}"
export ROUTING_DIR="${ROUTING_DIR:-/var/lib/aurora-routing}"
export GATEWAY_CONF="${GATEWAY_CONF:-/etc/nginx/nginx.conf}"
GATEWAY_BIN="${GATEWAY_BIN:-/usr/local/bin/aurora-gateway}"

if [ "${WORKER_MODE}" != "local" ] && [ -z "${AUTH_TOKEN:-}" ]; then
    echo "FATAL: AUTH_TOKEN must be provided in WORKER_MODE=${WORKER_MODE}" >&2
    exit 1
fi

if [ -z "${NGINX_RESOLVER:-}" ]; then
    NGINX_RESOLVER="$(awk '/^nameserver[[:space:]]+/ { print $2; exit }' /etc/resolv.conf || true)"
fi
export NGINX_RESOLVER="${NGINX_RESOLVER:-127.0.0.1}"

: > /etc/nginx/access-trusted-proxies.conf
for cidr in ${TRUSTED_PROXY_CIDRS:-}; do
    printf 'set_real_ip_from %s;\n' "$cidr" >> /etc/nginx/access-trusted-proxies.conf
done

envsubst '${NGINX_RESOLVER}' < /etc/nginx/nginx-node.conf.template > "${GATEWAY_CONF}"
chmod 600 "${GATEWAY_CONF}"

mkdir -p "${POLICY_DIR}" "${ROUTING_DIR}" /etc/aurora /run/aurora /var/lib/aurora/client_temp /var/lib/aurora/proxy_temp
[ -f "${POLICY_DIR}/active-upstreams.conf" ] || printf '# Initial active upstreams\n' > "${POLICY_DIR}/active-upstreams.conf"
[ -f "${ROUTING_DIR}/active-domain-routing.conf" ] || printf '# Initial domain routing\n' > "${ROUTING_DIR}/active-domain-routing.conf"
[ -f "${ROUTING_DIR}/active-l4-streams.conf" ] || printf '# Initial L4 streams\n' > "${ROUTING_DIR}/active-l4-streams.conf"

cat > /etc/nginx/gateway-pipeline.conf <<EOF
gateway on;
real_ip_header X-Real-IP;
set_real_ip_from 127.0.0.1;
set_real_ip_from ::1;
EOF

EXEC_ARGS=(
    --mode "${WORKER_MODE}"
    --gateway-bin "${GATEWAY_BIN}"
    --gateway-conf "${GATEWAY_CONF}"
    --policy-dir "${POLICY_DIR}"
    --routing-dir "${ROUTING_DIR}"
)

if [ "${WORKER_MODE}" = "local" ]; then
    if [ ! -f "${LOCAL_SPEC_FILE}" ]; then
        echo "FATAL: LOCAL_SPEC_FILE not found: ${LOCAL_SPEC_FILE}" >&2
        exit 1
    fi
    EXEC_ARGS+=(--spec-file "${LOCAL_SPEC_FILE}" --watch-ms "${LOCAL_WATCH_MS:-500}")
else
    EXEC_ARGS+=(--controller-url "${CONTROLLER_URL}" --auth-token "${AUTH_TOKEN}")
    [ -n "${TLS_CA_CERT:-}" ] && EXEC_ARGS+=(--ca-cert "${TLS_CA_CERT}")
    [ -n "${TLS_CLIENT_CERT:-}" ] && EXEC_ARGS+=(--client-cert "${TLS_CLIENT_CERT}")
    [ -n "${TLS_CLIENT_KEY:-}" ] && EXEC_ARGS+=(--client-key "${TLS_CLIENT_KEY}")
    [ -n "${TLS_DOMAIN:-}" ] && EXEC_ARGS+=(--tls-domain "${TLS_DOMAIN}")
fi

"${GATEWAY_BIN}" -t -c "${GATEWAY_CONF}"

/usr/local/bin/aurora-control-worker "${EXEC_ARGS[@]}" &
WORKER_PID=$!
trap 'kill -TERM "$WORKER_PID" 2>/dev/null || true' SIGTERM SIGINT

exec "${GATEWAY_BIN}" -g "daemon off;" -c "${GATEWAY_CONF}"
