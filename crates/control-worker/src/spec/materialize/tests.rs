use super::routing::{DomainRoutingSpec, LocationRoutingSpec, RoutingSpec};
use super::upstream::{UpstreamServerSpec, UpstreamSpec};
use super::{materialize_nginx_configs, publish_bundle_to_shm};
use crate::spec::schema::Spec;
use aurora_engine::{BundleShmReader, ShmReadStatus};
use aurora_plugin::compile_bundle_from_shm;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

#[tokio::test]
async fn test_v5_materialize_nginx_and_publish_ab_shm() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("aurora-cw-v5-test-{unique}"));
    let policy_dir = base.join("policy");
    let routing_dir = base.join("routing");
    let shm_path = base.join("bundle.shm");
    fs::create_dir_all(&policy_dir).unwrap();
    fs::create_dir_all(&routing_dir).unwrap();

    let spec_json = serde_json::json!({
        "version": 5,
        "release_id": 77,
        "upstreams": [{
            "name": "backend_api",
            "servers": [{"addr": "127.0.0.1:9000", "weight": 1}]
        }],
        "routing": {
            "domains": [{
                "host": "api.test",
                "locations": [{
                    "name": "api-v1-route",
                    "path": "/v1",
                    "upstream": "backend_api",
                    "ingress": ["hm0"],
                    "egress": ["rhm0"]
                }]
            }]
        },
        "ingress_plugins": [{
            "id": "hm0",
            "kind": "header_mutation",
            "config": {"set_headers": {"x-cw": "v5"}}
        }],
        "egress_plugins": [{
            "id": "rhm0",
            "kind": "response_header_mutation",
            "config": {
                "remove_headers": [],
                "set_headers": {"x-served-by": "aurora-cw-v5"},
                "append_headers": {},
                "set_if_missing": {}
            }
        }]
    });

    let spec = Spec::parse_json(&spec_json.to_string()).unwrap();
    let nginx_changed = materialize_nginx_configs(&spec, &policy_dir, &routing_dir)
        .await
        .unwrap();
    assert!(nginx_changed);
    assert!(policy_dir.join("active-upstreams.conf").exists());
    assert!(routing_dir.join("active-domain-routing.conf").exists());
    assert!(routing_dir.join("active-l4-streams.conf").exists());

    let seq = publish_bundle_to_shm(&spec, &shm_path).await.unwrap();
    assert_eq!(seq % 2, 0);

    let mut reader = BundleShmReader::new(shm_path.to_str().unwrap()).unwrap();
    let mut raw = Vec::new();
    match reader.try_read_into(&mut raw) {
        ShmReadStatus::Updated { generation, .. } => assert_eq!(generation, 77),
        other => panic!("unexpected shm read status: {other:?}"),
    }

    let space = compile_bundle_from_shm(&raw, None).unwrap();
    assert_eq!(space.lookup_plan(b"api.test", b"/v1/users"), Some(0));

    let _ = fs::remove_dir_all(base);
}

#[tokio::test]
async fn test_publish_rejects_invalid_plugin_config_before_shm() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let shm_path = std::env::temp_dir().join(format!("aurora-cw-invalid-{unique}.shm"));

    let bad_spec = Spec {
        version: 5,
        release_id: 1,
        upstreams: vec![UpstreamSpec {
            name: "p".into(),
            servers: vec![UpstreamServerSpec {
                addr: "127.0.0.1:80".into(),
                weight: 1,
            }],
        }],
        routing: RoutingSpec {
            domains: vec![DomainRoutingSpec {
                host: "*".into(),
                locations: vec![LocationRoutingSpec {
                    name: "root-route".into(),
                    path: "/".into(),
                    upstream: "p".into(),
                    ingress: vec!["nonexistent".into()],
                    ..Default::default()
                }],
            }],
        },
        ..Default::default()
    };

    let err = publish_bundle_to_shm(&bad_spec, &shm_path).await.unwrap_err();
    assert!(err.to_string().contains("bundle validation failed"));
    assert!(!shm_path.exists());
}

#[tokio::test]
async fn proof_cw_bug_injection_and_path_traversal_rejected() {
    let base = std::env::temp_dir().join("aurora-cw-inject-test");
    let mut bad = Spec::default();
    bad.routing.domains = vec![DomainRoutingSpec {
        host: "evil.com;\n}".to_string(),
        locations: vec![LocationRoutingSpec {
            name: "inject-route".to_string(),
            path: "/".to_string(),
            upstream: "../../etc/passwd".to_string(),
            ..Default::default()
        }],
    }];
    let err = materialize_nginx_configs(&bad, &base.join("p"), &base.join("r"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("forbidden"));
}

#[tokio::test]
async fn proof_cw_bug_origin_tls_ca_collision_isolated() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("aurora-cw-ca-uniq-{unique}"));
    let policy_dir = base.join("policy");
    let routing_dir = base.join("routing");

    let spec = Spec {
        version: 5,
        routing: RoutingSpec {
            domains: vec![
                DomainRoutingSpec {
                    host: "a.example".to_string(),
                    locations: vec![LocationRoutingSpec {
                        name: "alpha-route".to_string(),
                        path: "/".to_string(),
                        upstream: "shared_pool".to_string(),
                        origin_tls: Some(super::routing::OriginTLSSpec {
                            enabled: true,
                            verify_cert: true,
                            ca_cert: "CA_PEM_ALPHA".to_string(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                },
                DomainRoutingSpec {
                    host: "b.example".to_string(),
                    locations: vec![LocationRoutingSpec {
                        name: "beta-route".to_string(),
                        path: "/".to_string(),
                        upstream: "shared_pool".to_string(),
                        origin_tls: Some(super::routing::OriginTLSSpec {
                            enabled: true,
                            verify_cert: true,
                            ca_cert: "CA_PEM_BETA".to_string(),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                },
            ],
        },
        ..Default::default()
    };

    materialize_nginx_configs(&spec, &policy_dir, &routing_dir)
        .await
        .unwrap();
    let conf = fs::read_to_string(routing_dir.join("active-domain-routing.conf")).unwrap();
    let alpha_file = super::origin_tls_ca_filename("shared_pool", "CA_PEM_ALPHA");
    let beta_file = super::origin_tls_ca_filename("shared_pool", "CA_PEM_BETA");
    assert_ne!(alpha_file, beta_file);
    assert!(routing_dir.join("origin-tls").join(&alpha_file).exists());
    assert!(routing_dir.join("origin-tls").join(&beta_file).exists());
    assert!(conf.contains(&alpha_file) && conf.contains(&beta_file));

    let _ = fs::remove_dir_all(base);
}
