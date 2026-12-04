#!/usr/bin/env bash
set -euo pipefail

mkdir -p /data

if [ ! -f /data/admin.token ]; then
    if [ -n "${AURORA_ADMIN_TOKEN:-}" ]; then
        printf '%s' "${AURORA_ADMIN_TOKEN}" > /data/admin.token
    else
        openssl rand -hex 32 > /data/admin.token
    fi
    chmod 600 /data/admin.token
fi

if [ ! -f /data/sync.token ]; then
    if [ -n "${AURORA_SYNC_TOKEN:-}" ]; then
        printf '%s' "${AURORA_SYNC_TOKEN}" > /data/sync.token
    else
        openssl rand -hex 32 > /data/sync.token
    fi
    chmod 600 /data/sync.token
fi

exec /usr/local/bin/aurora-controller
