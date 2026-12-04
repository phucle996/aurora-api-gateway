ALTER TABLE obs_connections ADD COLUMN tls_ca_cert_pem     TEXT NOT NULL DEFAULT '';
ALTER TABLE obs_connections ADD COLUMN tls_client_cert_pem TEXT NOT NULL DEFAULT '';
ALTER TABLE obs_connections ADD COLUMN tls_client_key_pem  TEXT NOT NULL DEFAULT '';
ALTER TABLE obs_connections ADD COLUMN tls_server_name     TEXT NOT NULL DEFAULT '';
